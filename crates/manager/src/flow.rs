//! Limits for what comes from a machine's process. It may be under the control of its
//! guest, and could send more than this computer has room for. Nothing here ends
//! it: it has to wait at its end of a pipe, or loses what nobody could read anyway.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    process::{Child, ChildStderr},
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
    time::{Duration, Instant},
};
use vblub_control::{Event, orders::Orders};

/// So many orders wait at most until the process reads them.
const MAX_ORDERS: usize = 256;

/// A line for a process, and a file that goes with it
type Order = (Vec<u8>, Option<File>);

/// Hands orders to a process on a thread of its own: writing them would take for ever
/// if the process did not read. Dropping it closes the connection after the last one.
#[derive(Debug)]
pub(crate) struct Sending(SyncSender<Order>);

pub(crate) enum Unsent {
    /// The process does not read, at least not now. This is the order again.
    NoRoom(Order),
    /// It is gone.
    Closed,
}

impl Sending {
    pub(crate) fn new(mut orders: Orders) -> Self {
        let (sender, waiting) = mpsc::sync_channel::<Order>(MAX_ORDERS);
        thread::spawn(move || {
            for (line, file) in waiting {
                let sent = match file {
                    Some(file) => orders.send_with(&line, &file),
                    None => orders.send(&line),
                };
                if sent.is_err() {
                    break;
                }
            }
        });
        Self(sender)
    }

    /// Never waits.
    pub(crate) fn send(&self, order: Order) -> Result<(), Unsent> {
        self.0.try_send(order).map_err(|error| match error {
            TrySendError::Full(order) => Unsent::NoRoom(order),
            TrySendError::Disconnected(_) => Unsent::Closed,
        })
    }
}

/// How long a process may go on that nobody controls any more. It should be saving its
/// machine, and could need long for that on a slow disk.
const TIME_ALONE: Duration = Duration::from_secs(3600);

/// The process of a machine. If it is dropped before its end, somebody goes on to look
/// after it, as long as this program runs.
#[derive(Debug)]
pub(crate) struct Process(Option<Child>);

impl Process {
    pub(crate) fn new(process: Child) -> Self {
        Self(Some(process))
    }

    pub(crate) fn has_ended(&mut self) -> bool {
        // An error means that there is nothing to wait for.
        let process = self.0.as_mut();
        process.is_none_or(|process| !matches!(process.try_wait(), Ok(None)))
    }

    /// Whatever it does at the moment
    pub(crate) fn kill(&mut self) {
        if let Some(mut process) = self.0.take() {
            _ = process.kill();
            _ = process.wait();
        }
    }

    fn look_after(mut self, time: Duration) {
        let start = Instant::now();
        while !self.has_ended() && start.elapsed() < time {
            thread::sleep(Duration::from_millis(50));
        }
        self.kill();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.has_ended() {
            let process = Self(self.0.take());
            thread::spawn(move || process.look_after(TIME_ALONE));
        }
    }
}

/// Slows down whoever reads, to an average.
pub(crate) struct Pace {
    /// Bytes in a second
    rate: f64,
    /// So many may come at once.
    most: f64,
    left: f64,
    last: Instant,
}

impl Pace {
    pub(crate) fn new(rate: u32, most: u32) -> Self {
        let (rate, most) = (rate.into(), most.into());
        Self {
            rate,
            most,
            left: most,
            last: Instant::now(),
        }
    }

    /// How long to wait after so many bytes
    fn take(&mut self, bytes: usize, now: Instant) -> Duration {
        let passed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.left = (self.left + passed * self.rate).min(self.most) - bytes as f64;
        Duration::from_secs_f64((-self.left / self.rate).max(0.0))
    }

    pub(crate) fn wait(&mut self, bytes: usize) {
        let time = self.take(bytes, Instant::now());
        if !time.is_zero() {
            thread::sleep(time);
        }
    }
}

/// Bytes of events that wait until somebody asks for them
const MAX_EVENTS: usize = 16 << 20;

/// Events that came while the machine did something else for its manager
#[derive(Debug, Default)]
pub(crate) struct Events {
    list: Vec<Event>,
    bytes: usize,
}

/// About what it needs
fn space(event: &Event) -> usize {
    let text = match event {
        Event::UnknownHardware { message }
        | Event::Error { message }
        | Event::Failed { message }
        | Event::NoRoom { message }
        | Event::Serial { text: message, .. } => message.len(),
        _ => 0,
    };
    size_of::<Event>() + text
}

impl Events {
    pub(crate) fn add(&mut self, event: Event) {
        self.bytes += space(&event);
        self.list.push(event);
        if self.bytes <= MAX_EVENTS {
            return;
        }
        // The newest say how the machine is now.
        let mut count = 0;
        while self.bytes > MAX_EVENTS / 2 {
            self.bytes -= space(&self.list[count]);
            count += 1;
        }
        let message = "the machine sent more than vBlub could take, and part of it is missing";
        let missing = Event::Error {
            message: message.into(),
        };
        self.bytes += space(&missing);
        drop(self.list.splice(..count, [missing]));
    }

    pub(crate) fn take(&mut self) -> Vec<Event> {
        self.bytes = 0;
        std::mem::take(&mut self.list)
    }
}

/// The file with the messages of a machine. If they are too many, those in the middle
/// go: the first ones say how the machine was started, and the last ones how it ended.
struct Log {
    file: File,
    length: u64,
    /// The first part, once something was left out
    head: Option<u64>,
}

impl Log {
    const MOST: u64 = 16 << 20;
    /// What stays of the beginning and of the end
    const PART: u64 = 4 << 20;

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if self.length + data.len() as u64 > Self::MOST {
            self.shorten()?;
        }
        self.file.write_all(data)?;
        self.length += data.len() as u64;
        Ok(())
    }

    fn read(&mut self, from: u64) -> io::Result<Vec<u8>> {
        let mut part = Vec::new();
        self.file.seek(SeekFrom::Start(from))?;
        (&self.file).take(Self::PART).read_to_end(&mut part)?;
        Ok(part)
    }

    fn shorten(&mut self) -> io::Result<()> {
        let is_end = |byte: &u8| *byte == b'\n';
        let head = match self.head {
            Some(head) => head,
            None => {
                let line_end = self.read(0)?.iter().rposition(is_end);
                line_end.map_or(Self::PART, |at| at as u64 + 1)
            }
        };
        let part = self.read(self.length - Self::PART)?;
        let line_end = part.iter().position(is_end);
        let end = &part[line_end.map_or(0, |at| at + 1)..];
        self.head = Some(head);
        self.file.set_len(head)?;
        self.file.seek(SeekFrom::Start(head))?;
        let missing = b"[There were too many messages; vBlub has left some out here.]\n";
        self.file.write_all(missing)?;
        self.file.write_all(end)?;
        self.length = head + (missing.len() + end.len()) as u64;
        Ok(())
    }
}

/// The end of a machine's messages
#[derive(Debug)]
pub(crate) struct LogEnd(Receiver<()>);

impl LogEnd {
    /// Waits until all of them are in the file. Somebody else could still have the
    /// other end of the pipe, so not for long.
    pub(crate) fn wait(&self) {
        // Nothing is ever sent.
        _ = self.0.recv_timeout(Duration::from_secs(1));
    }
}

/// Writes what a machine's process says into a file, until the process ends.
pub(crate) fn keep_log(mut messages: ChildStderr, file: File) -> LogEnd {
    let (sender, end) = mpsc::channel();
    thread::spawn(move || {
        let mut log = Log {
            file,
            length: 0,
            head: None,
        };
        let mut pace = Pace::new(1 << 20, 16 << 20);
        let mut data = [0; 8192];
        loop {
            match messages.read(&mut data) {
                Ok(0) => break,
                Ok(count) => {
                    // The machine goes on, also if the disk of this computer is full.
                    _ = log.write(&data[..count]);
                    pace.wait(count);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        drop(sender);
    });
    LogEnd(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, process};

    #[cfg(unix)]
    #[test]
    fn processes_do_not_go_on_for_ever() {
        let start = Instant::now();
        let start_one = || process::Command::new("sleep").arg("60").spawn().unwrap();
        Process::new(start_one()).look_after(Duration::from_millis(100));
        let mut one = Process::new(start_one());
        assert!(!one.has_ended());
        one.kill();
        assert!(one.has_ended());
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn floods_are_slowed_down() {
        let mut pace = Pace::new(1000, 5000);
        let start = pace.last;
        let after = |millis| start + Duration::from_millis(millis);
        assert_eq!(pace.take(5000, start), Duration::ZERO);
        assert_eq!(pace.take(500, start), Duration::from_millis(500));
        assert_eq!(pace.take(500, after(1000)), Duration::ZERO);
        // A long rest counts only so much.
        assert_eq!(pace.take(6000, after(100_000)), Duration::from_secs(1));
    }

    #[test]
    fn waiting_events_have_a_limit() {
        let mut events = Events::default();
        let serial = |n: usize| Event::Serial {
            port: 0,
            text: format!("{n:01000}"),
        };
        events.add(Event::PoweredOff);
        (0..1000).for_each(|n| events.add(serial(n)));
        assert_eq!(events.take().len(), 1001);
        for n in 0..100_000 {
            events.add(serial(n));
            assert!(events.bytes <= MAX_EVENTS);
        }
        let all = events.take();
        assert_eq!(all.last(), Some(&serial(99_999)));
        let is_error = |event: &&Event| matches!(event, Event::Error { .. });
        assert!(is_error(&&all[0]) && all.iter().filter(is_error).count() == 1);
        assert!(all.len() > 5000);
        assert_eq!(events.take(), []);
    }

    #[test]
    fn logs_keep_both_ends() {
        let path = env::temp_dir().join(format!("vblub-log-test-{}", process::id()));
        let mut log = Log {
            file: vblub_control::files::create(&path).unwrap(),
            length: 0,
            head: None,
        };
        let line = |n: usize| format!("message {n:08} of the machine\n");
        const COUNT: usize = 1_500_000;
        let mut data = Vec::new();
        for n in 0..COUNT {
            data.extend(line(n).bytes());
            // In pieces that do not end with a line
            if data.len() > 8192 || n + 1 == COUNT {
                let rest = if n + 1 == COUNT {
                    vec![]
                } else {
                    data.split_off(8191)
                };
                log.write(&data).unwrap();
                data = rest;
            }
        }
        let text = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(text.len() as u64, log.length);
        assert!((2 * Log::PART - 200..=Log::MOST).contains(&log.length));
        let (start, end) = text.split_once("[There were").unwrap();
        let (_, end) = end.split_once('\n').unwrap();
        assert!(!end.contains("[There were"));
        let first = 0..start.lines().count();
        let last = COUNT - end.lines().count()..COUNT;
        assert!(first.end < last.start);
        assert!(first.map(line).collect::<String>() == start);
        assert!(last.map(line).collect::<String>() == end);
    }
}
