//! Measures how much a machine uses, by itself: the systems of the host count
//! this in different ways, and not for each guest.

use crate::naps::Naps;
use std::{
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use vblub_control::Usage;
use vblub_machine::Drive;
use vblub_net::Network;
use vblub_state::{Reader, State, StateError, Writer};

const TIME_PER_REPORT: Duration = Duration::from_secs(1);

/// Bytes that went through something, or nanoseconds that something worked
#[derive(Clone, Default)]
pub struct Counter(Arc<AtomicU64>);

impl Counter {
    fn add(&self, bytes: usize) {
        self.0.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Something worked since `start`.
    pub fn add_work(&self, start: Instant) {
        let time = start.elapsed().as_nanos() as u64;
        self.0.fetch_add(time, Ordering::Relaxed);
    }

    fn take(&self) -> u64 {
        self.0.swap(0, Ordering::Relaxed)
    }
}

struct Counted<T> {
    inner: T,
    counter: Counter,
}

impl<T: Read> Read for Counted<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let result = self.inner.read(buffer);
        self.counter.add(*result.as_ref().unwrap_or(&0));
        result
    }
}

impl<T: Write> Write for Counted<T> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let result = self.inner.write(data);
        self.counter.add(*result.as_ref().unwrap_or(&0));
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<T: Seek> Seek for Counted<T> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

impl<T: State> State for Counted<T> {
    fn save(&self, to: &mut Writer) {
        self.inner.save(to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.inner.restore(from)
    }
}

impl<T: Network> Network for Counted<T> {
    fn send(&mut self, frame: &[u8], now: Duration) {
        self.counter.add(frame.len());
        self.inner.send(frame, now);
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        let frame = self.inner.receive(now);
        self.counter.add(frame.as_ref().map_or(0, Vec::len));
        frame
    }

    fn next_event(&self) -> Option<Duration> {
        self.inner.next_event()
    }
}

pub struct Meter {
    disks: Counter,
    network: Counter,
    screen: Counter,
    start: Instant,
    /// How long the processor worked since `start`
    busy: Duration,
    last: Option<Usage>,
}

impl Meter {
    pub fn new() -> Self {
        Self {
            disks: Counter::default(),
            network: Counter::default(),
            screen: Counter::default(),
            start: Instant::now(),
            busy: Duration::ZERO,
            last: None,
        }
    }

    /// Counts what the guest reads and writes.
    pub fn watch_drive(&self, drive: Drive) -> Drive {
        let counted = |inner| {
            let counter = self.disks.clone();
            Box::new(Counted { inner, counter })
        };
        match drive {
            Drive::HardDisk(image) => Drive::HardDisk(counted(image)),
            Drive::Disc(image) => Drive::Disc(counted(image)),
            Drive::NoDisc => Drive::NoDisc,
        }
    }

    pub fn watch_network<T: Network>(&self, inner: T) -> impl Network + use<T> {
        let counter = self.network.clone();
        Counted { inner, counter }
    }

    /// For the thread that watches the screen
    pub fn screen(&self) -> Counter {
        self.screen.clone()
    }

    /// Forgets what was measured. For the time when the machine starts or goes on
    pub fn restart(&mut self) {
        self.disks.take();
        self.network.take();
        self.screen.take();
        self.start = Instant::now();
        self.busy = Duration::ZERO;
        self.last = None;
    }

    /// The processor worked since `start`.
    pub fn add_work(&mut self, start: Instant) {
        self.busy += start.elapsed();
    }

    /// The use during the last second, once in each, if it is not as before
    pub fn report(&mut self, naps: &mut Naps) -> Option<Usage> {
        let time = self.start.elapsed();
        if time < TIME_PER_REPORT {
            return None;
        }
        let per_second = |bytes: u64| (bytes as f64 / time.as_secs_f64()) as u64;
        let percent = |work: Duration| {
            let share = work.as_secs_f64() / time.as_secs_f64();
            (100.0 * share).round().min(100.0) as u8
        };
        let speed = naps.take_speed();
        let usage = Usage {
            processor: percent(self.busy),
            screen: percent(Duration::from_nanos(self.screen.take())),
            disks: per_second(self.disks.take()),
            network: per_second(self.network.take()),
            speed: speed.map(|(speed, _)| speed),
            busy: speed.map(|(_, busy)| busy),
        };
        self.start = Instant::now();
        self.busy = Duration::ZERO;
        (self.last.replace(usage) != Some(usage)).then_some(usage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::naps::Time;
    use vblub_net::Isolated;

    #[test]
    fn use_is_measured_per_second() {
        let mut meter = Meter::new();
        // A machine that does not run has no speed.
        let naps = &mut Naps::new(Time::Host);
        let image = Box::new(io::Cursor::new(vec![7; 5000]));
        let Drive::HardDisk(mut image) = meter.watch_drive(Drive::HardDisk(image)) else {
            panic!("another drive");
        };
        let mut network = meter.watch_network(Isolated::new());
        image.write_all(&[1; 1000]).unwrap();
        image.seek(SeekFrom::Start(500)).unwrap();
        let mut data = [0; 1000];
        image.read_exact(&mut data).unwrap();
        assert_eq!((data[499], data[500]), (1, 7));
        network.send(&[0; 3000], Duration::ZERO);
        assert_eq!(meter.report(naps), None);

        // As if two seconds had passed
        let two = Duration::from_secs(2);
        let earlier = |time| Instant::now().checked_sub(time).unwrap();
        meter.start = earlier(two);
        meter.add_work(earlier(two / 4));
        meter.screen().add_work(earlier(two / 10));
        let usage = meter.report(naps).unwrap();
        assert_eq!((usage.processor, usage.screen), (25, 10));
        assert!((990..=1000).contains(&usage.disks), "{usage:?}");
        assert!((1485..=1500).contains(&usage.network), "{usage:?}");

        let idle = Usage {
            processor: 0,
            screen: 0,
            disks: 0,
            network: 0,
            speed: None,
            busy: None,
        };
        for expected in [Some(idle), None] {
            meter.start = earlier(two);
            assert_eq!(meter.report(naps), expected);
        }
        image.write_all(&[1; 1000]).unwrap();
        meter.screen().add_work(earlier(two));
        meter.restart();
        meter.start = earlier(two);
        assert_eq!(meter.report(naps), Some(idle));
    }
}
