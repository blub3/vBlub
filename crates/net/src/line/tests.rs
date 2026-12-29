use super::*;
use crate::{
    Isolated, Service, Stream, WithService,
    test_guest::{Guest, pattern},
};
use smoltcp::{iface::SocketHandle, socket::tcp::State as TcpState};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

const HERE: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 4);
const PORT: u16 = 548;
const ALL: [Quality; 4] = [
    Quality::Dsl,
    Quality::Isdn,
    Quality::Modem,
    Quality::BadWifi,
];

/// Repeats every frame at once, and remembers when it came
#[derive(Clone, Default)]
struct Mirror {
    came: Arc<Mutex<Vec<(Duration, usize)>>>,
    waiting: VecDeque<Vec<u8>>,
}

impl Network for Mirror {
    fn send(&mut self, frame: &[u8], now: Duration) {
        self.came.lock().unwrap().push((now, frame.len()));
        self.waiting.push_back(frame.to_vec());
    }

    fn receive(&mut self, _: Duration) -> Option<Vec<u8>> {
        self.waiting.pop_front()
    }

    fn next_event(&self) -> Option<Duration> {
        (!self.waiting.is_empty()).then_some(Duration::ZERO)
    }
}

impl State for Mirror {
    fn save(&self, to: &mut Writer) {
        save_frames(self.waiting.iter(), to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        let mut frames = Frames::default();
        frames.restore(from)?;
        self.waiting = frames.0;
        Ok(())
    }
}

/// Everything that arrives until nothing more happens, and when
fn all(network: &mut impl Network, mut now: Duration) -> Vec<(Duration, Vec<u8>)> {
    let mut all = vec![];
    while let Some(next) = network.next_event() {
        now = now.max(next);
        while let Some(frame) = network.receive(now) {
            all.push((now, frame));
        }
        assert!(network.next_event().is_none_or(|next| next > now));
    }
    all
}

#[test]
fn frames_need_their_time() {
    let mirror = Mirror::default();
    let mut line = Line::new(mirror.clone(), Quality::Isdn);
    let start = Duration::from_secs(5);
    // 8000 bytes in a second, so 125 ms each
    for number in 0..2 {
        line.send(&[number; 1000], start);
    }
    assert_eq!(line.receive(start), None);
    let got = all(&mut line, start);
    let ms = |ms| start + Duration::from_millis(ms);
    assert_eq!(
        *mirror.came.lock().unwrap(),
        [(ms(140), 1000), (ms(265), 1000)]
    );
    let expected = [(ms(280), vec![0; 1000]), (ms(405), vec![1; 1000])];
    assert_eq!(got, expected);
    // A pause of the machine is none for its guest, and a quiet line is free.
    let later = Duration::from_secs(1000);
    line.send(&[7; 80], later);
    let got = all(&mut line, later);
    assert_eq!(got, [(later + Duration::from_millis(50), vec![7; 80])]);
}

#[test]
fn only_so_much_waits() {
    // Modem: 2 s are 8400 bytes, and one more begins.
    let mirror = Mirror::default();
    let mut line = Line::new(mirror.clone(), Quality::Modem);
    for _ in 0..100 {
        line.send(&[1; 1000], Duration::ZERO);
    }
    all(&mut line, Duration::ZERO);
    assert_eq!(mirror.came.lock().unwrap().len(), 9);

    // What is for the guest waits in the network and is not lost.
    let mut mirror = Mirror::default();
    mirror.waiting.extend((0..100).map(|n| vec![n; 1000]));
    let mut line = Line::new(mirror, Quality::Modem);
    assert_eq!(line.receive(Duration::ZERO), None);
    assert_eq!(line.to_guest.under_way.len(), 13);
    let got = all(&mut line, Duration::ZERO);
    let numbers: Vec<u8> = got.iter().map(|(_, frame)| frame[0]).collect();
    assert_eq!(numbers, (0..100).collect::<Vec<u8>>());
    let (last, _) = got[99];
    assert_eq!(last.as_millis(), 100 * 8_000_000 / 48_000 + 75);
}

#[test]
fn many_small_frames_have_an_end() {
    let mut mirror = Mirror::default();
    mirror.waiting.extend((0..1000).map(|_| vec![1; 20]));
    let mut line = Line::new(mirror, Quality::Dsl);
    assert_eq!(line.receive(Duration::ZERO), None);
    assert_eq!(line.to_guest.under_way.len(), MAX_FRAMES);
    assert_eq!(all(&mut line, Duration::ZERO).len(), 1000);
}

#[test]
fn losses_can_be_repeated() {
    let run = || {
        let mut mirror = Mirror::default();
        let frames = (0..5000u16).map(|n| n.to_be_bytes().to_vec());
        mirror.waiting.extend(frames);
        all(&mut Line::new(mirror, Quality::BadWifi), Duration::ZERO)
    };
    let first = run();
    assert!((4860..4940).contains(&first.len()), "{}", first.len());
    assert!(first == run());
    let is_ordered = first.windows(2).all(|two| two[0].1 < two[1].1);
    assert!(is_ordered);
}

/// Gives a lot to everybody who comes, and counts what it hears
#[derive(Clone)]
struct Source {
    data: Vec<u8>,
    heard: Arc<AtomicUsize>,
}

struct Talk {
    source: Source,
    at: usize,
}

impl Service for Source {
    fn accept(&mut self) -> Box<dyn Stream> {
        Box::new(Talk {
            source: self.clone(),
            at: 0,
        })
    }
}

impl Read for Talk {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = (&self.source.data[self.at..]).read(buffer)?;
        self.at += count;
        if count == 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        Ok(count)
    }
}

impl Write for Talk {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.source.heard.fetch_add(data.len(), Ordering::Relaxed);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stream for Talk {
    fn finish(&mut self) {}
}

fn with_source(quality: Quality, bytes: usize) -> (Guest, SocketHandle, Source) {
    let source = Source {
        data: pattern(bytes),
        heard: Arc::default(),
    };
    let network = WithService::new(Isolated::new(), PORT, Box::new(source.clone()));
    let mut guest = Guest::new(Line::new(network, quality));
    let handle = guest.connect(HERE, PORT);
    (guest, handle, source)
}

/// A shared folder has to work with every connection, and what is sent twice
/// must not eat it up.
#[test]
fn a_service_is_reached_over_every_line() {
    for quality in ALL {
        let (rate, back) = match quality {
            Quality::Dsl => (1_500_000, 256_000),
            Quality::Isdn => (64_000, 64_000),
            Quality::Modem => (48_000, 33_600),
            Quality::BadWifi => (2_000_000, 2_000_000),
        };
        // 20 seconds, if nothing were lost
        let bytes = rate / 8 * 20;
        let (mut guest, handle, source) = with_source(quality, bytes);
        let most = if quality == Quality::BadWifi { 60 } else { 22 };
        let mut got = vec![];
        while got.len() < bytes {
            guest.pass();
            let socket = guest.socket(handle);
            while socket.can_recv() {
                socket
                    .recv(|data| (data.len(), got.extend_from_slice(data)))
                    .unwrap();
            }
            assert!(
                guest.wire.now.as_secs() < most,
                "{quality:?}: {}",
                got.len()
            );
        }
        assert!(got == source.data);
        let down = guest.wire.now;
        assert!(down.as_secs() >= 20, "{quality:?}: {down:?}");
        let (data, mut sent) = (pattern(back / 8 * 20), 0);
        while source.heard.load(Ordering::Relaxed) < data.len() {
            let socket = guest.socket(handle);
            if socket.can_send() && sent < data.len() {
                sent += socket.send_slice(&data[sent..]).unwrap();
            }
            guest.pass();
            // This guest sends all it can at once, and much is lost before a slow
            // line. Real ones begin slowly.
            assert!((guest.wire.now - down).as_secs() < 100, "{quality:?}");
        }
        assert_eq!(guest.socket(handle).state(), TcpState::Established);
    }
}

#[test]
fn a_state_does_not_depend_on_the_line() {
    let mut mirror = Mirror::default();
    mirror.waiting.extend((0..100).map(|n| vec![n; 1000]));
    let plain = vblub_state::save(&mirror);
    let mut line = Line::new(mirror, Quality::Modem);
    let first = Duration::from_secs(1);
    line.receive(Duration::ZERO);
    let arrived = std::iter::from_fn(|| line.receive(first)).count();
    // One that will not come through
    line.send(&[200; 500], first);
    let state = vblub_state::save(&line);
    let mut other = Mirror::default();
    vblub_state::restore(&mut other, &state).unwrap();
    let frames: Vec<u8> = other.waiting.iter().map(|frame| frame[0]).collect();
    assert_eq!(frames, (arrived as u8..100).collect::<Vec<u8>>());

    // Into a line that was in use, and with a time that is earlier
    vblub_state::restore(&mut line, &plain).unwrap();
    assert!(vblub_state::save(&line) == plain);
    assert_eq!(all(&mut line, Duration::ZERO).len(), 100);
}

/// The guest learns that its connection is gone.
#[test]
fn connections_end_with_a_restore() {
    let (mut guest, handle, _) = with_source(Quality::Isdn, 100_000);
    while guest.socket(handle).recv_queue() == 0 {
        guest.pass();
    }
    let state = vblub_state::save(&*guest.wire.network);
    let (other, ..) = with_source(Quality::Isdn, 100_000);
    guest.wire.network = other.wire.network;
    vblub_state::restore(&mut *guest.wire.network, &state).unwrap();
    let start = guest.wire.now;
    while guest.socket(handle).state() != TcpState::Closed {
        guest.pass();
        assert!(guest.wire.now < start + Duration::from_secs(30));
    }
}
