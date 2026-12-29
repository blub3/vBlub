//! The viewer is a small one of our own, on this computer.

use super::*;
use crate::{
    password::{CHALLENGE, answer_for_tests},
    pixels::Format,
    zrle::tests::Decoder,
};
use std::{
    io::{Read, Write},
    process::{self, Command},
    sync::atomic::{AtomicBool, Ordering},
};

const PASSWORD: &str = "abcdefgh";
const NAME: &str = "Leopard at home";
/// How long something may take that should come soon
const PATIENCE: Duration = Duration::from_secs(60);
const DESKTOP_SIZE: i32 = -223;

/// The machine, for the tests
#[derive(Clone, Default)]
struct Fake(Arc<FakeState>);

#[derive(Default)]
struct FakeState {
    /// Counts the pictures
    picture: Mutex<(u64, Picture)>,
    inputs: Mutex<Vec<Input>>,
    news: Mutex<Vec<News>>,
    only_looks: AtomicBool,
    screen_fails: AtomicBool,
    hands_fail: AtomicBool,
}

struct View(Fake, u64);

impl Screen for View {
    fn look(&mut self, picture: &mut Picture) -> bool {
        let Self(fake, last) = self;
        if *last != 0 && fake.0.screen_fails.load(Ordering::Relaxed) {
            panic!("the screen fails, as this test wants");
        }
        let now = lock(&fake.0.picture);
        let is_new = std::mem::replace(last, now.0) != now.0;
        if is_new {
            picture.clone_from(&now.1);
        }
        is_new
    }
}

impl Hands for Fake {
    fn input(&mut self, input: Input) {
        lock(&self.0.inputs).push(input);
        if input != Input::Release && self.0.hands_fail.load(Ordering::Relaxed) {
            panic!("the hands fail, as this test wants");
        }
    }
}

/// A layout with small letters only
fn letters(character: char) -> Vec<Stroke> {
    let place = ('a'..='z').position(|own| own == character);
    let stroke = place.map(|place| Stroke {
        usage: 4 + place as u8,
        shift: false,
        option: false,
    });
    stroke.into_iter().collect()
}

impl Desk for Fake {
    fn sit_down(&self) -> Option<Place> {
        let only_looks = self.0.only_looks.load(Ordering::Relaxed);
        Some(Place {
            name: NAME.into(),
            screen: Box::new(View(self.clone(), 0)),
            layout: Box::new(letters),
            hands: (!only_looks).then(|| Box::new(self.clone()) as Box<dyn Hands>),
        })
    }

    fn tell(&self, news: News) {
        lock(&self.0.news).push(news);
    }
}

impl Fake {
    /// With a picture where all pixels are different
    fn new(width: usize, height: usize) -> Self {
        let fake = Self::default();
        fake.show(width, height, |at| at as u32);
        fake
    }

    fn show(&self, width: usize, height: usize, pixel: impl Fn(usize) -> u32) {
        let mut picture = lock(&self.0.picture);
        picture.0 += 1;
        picture.1 = Picture {
            width,
            height,
            pixels: (0..width * height).map(pixel).collect(),
        };
    }

    fn open(&self) -> Server {
        let password = Password::parse(PASSWORD).unwrap();
        Server::open(0, password, Box::new(self.clone())).unwrap()
    }

    fn wait(&self, what: &str, is_true: impl Fn(&FakeState) -> bool) {
        let start = Instant::now();
        while !is_true(&self.0) {
            assert!(start.elapsed() < PATIENCE, "it never happens: {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn has_told(&self, news: News) -> bool {
        lock(&self.0.news).contains(&news)
    }
}

struct Viewer {
    stream: TcpStream,
    size: [usize; 2],
    /// As it was sent, in the format that ours has at the start
    pixels: Vec<u32>,
    decoder: Decoder,
    /// For "Zlib", which is a stream of its own
    zlib: Decoder,
    /// How the areas came whose pixels have all bytes
    whole: Vec<i32>,
}

fn connect(server: &Server) -> TcpStream {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    stream
}

#[track_caller]
fn read<const N: usize>(mut stream: &TcpStream) -> [u8; N] {
    let mut data = [0; N];
    stream.read_exact(&mut data).unwrap();
    data
}

/// Whether the other side ends the connection. What it still says is skipped.
fn is_ended(mut stream: &TcpStream) -> bool {
    let mut data = vec![0; 1 << 16];
    let start = Instant::now();
    while start.elapsed() < PATIENCE {
        match stream.read(&mut data) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(error) => {
                return !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut);
            }
        }
    }
    false
}

/// Until the server says whether the password was right. The version has only one
/// digit that matters.
fn try_password(mut stream: &TcpStream, version: u8, password: &str) -> u32 {
    assert_eq!(&read(stream), b"RFB 003.008\n");
    let own = format!("RFB 003.00{version}\n");
    stream.write_all(own.as_bytes()).unwrap();
    if version == 3 {
        assert_eq!(read(stream), [0, 0, 0, 2]);
    } else {
        assert_eq!(read(stream), [1, 2]);
        stream.write_all(&[2]).unwrap();
    }
    let challenge: [u8; CHALLENGE] = read(stream);
    let answer = answer_for_tests(password, &challenge);
    stream.write_all(&answer).unwrap();
    u32::from_be_bytes(read(stream))
}

impl Viewer {
    fn new(server: &Server) -> Self {
        Self::with(connect(server), 8)
    }

    fn with(mut stream: TcpStream, version: u8) -> Self {
        assert_eq!(try_password(&stream, version, PASSWORD), 0);
        stream.write_all(&[0]).unwrap();
        let [a, b, c, d] = read(&stream);
        assert_eq!(read(&stream), Format::message());
        assert_eq!(read(&stream), (NAME.len() as u32).to_be_bytes());
        assert_eq!(&read::<{ NAME.len() }>(&stream), NAME.as_bytes());
        let mut viewer = Self {
            stream,
            size: [0; 2],
            pixels: vec![],
            decoder: Decoder::new(),
            zlib: Decoder::new(),
            whole: vec![],
        };
        viewer.resize([[a, b], [c, d]].map(|length| u16::from_be_bytes(length).into()));
        viewer
    }

    fn resize(&mut self, size: [usize; 2]) {
        self.size = size;
        self.pixels = vec![u32::MAX; size[0] * size[1]];
    }

    fn send(&mut self, message: &[u8]) {
        self.stream.write_all(message).unwrap();
    }

    fn ask(&mut self, is_new: bool) {
        let [width, height] = self.size.map(|length| length as u16);
        self.send(&request(!is_new, [0, 0, width, height]));
    }

    /// Reads one update, and returns the areas in it.
    fn update(&mut self) -> Vec<[usize; 4]> {
        let [kind, _, high, low] = read(&self.stream);
        assert_eq!(kind, 0);
        let mut areas = vec![];
        for _ in 0..u16::from_be_bytes([high, low]) {
            let head: [u8; 8] = read(&self.stream);
            let number = |at: usize| usize::from(u16::from_be_bytes([head[at], head[at + 1]]));
            let [x, y, width, height] = [0, 2, 4, 6].map(number);
            let encoding = i32::from_be_bytes(read(&self.stream));
            if encoding == DESKTOP_SIZE {
                self.resize([width, height]);
            } else {
                let new = if encoding == 16 {
                    let length = u32::from_be_bytes(read(&self.stream));
                    let mut data = vec![0; length as usize];
                    self.stream.read_exact(&mut data).unwrap();
                    self.decoder.read(&data, width, height)
                } else {
                    let data = if encoding == 6 {
                        let length = u32::from_be_bytes(read(&self.stream));
                        let mut data = vec![0; length as usize];
                        self.stream.read_exact(&mut data).unwrap();
                        self.zlib.inflate(&data)
                    } else {
                        assert_eq!(encoding, 0);
                        let mut data = vec![0; 4 * width * height];
                        self.stream.read_exact(&mut data).unwrap();
                        data
                    };
                    assert_eq!(data.len(), 4 * width * height);
                    self.whole.push(encoding);
                    let pixels = data.chunks(4);
                    pixels
                        .map(|pixel| u32::from_le_bytes(pixel.try_into().unwrap()))
                        .collect()
                };
                let mut pixels = new.into_iter();
                for row in y..y + height {
                    for column in x..x + width {
                        self.pixels[row * self.size[0] + column] = pixels.next().unwrap();
                    }
                }
            }
            areas.push([x, y, width, height]);
        }
        areas
    }
}

fn request(is_incremental: bool, area: [u16; 4]) -> Vec<u8> {
    let area = area.map(u16::to_be_bytes).concat();
    [&[3, is_incremental.into()][..], &area].concat()
}

fn encodings(all: &[i32]) -> Vec<u8> {
    let mut message = vec![2, 0];
    message.extend((all.len() as u16).to_be_bytes());
    message.extend(all.iter().flat_map(|one| one.to_be_bytes()));
    message
}

fn key(keysym: u32, pressed: bool) -> Vec<u8> {
    [&[4, pressed.into(), 0, 0][..], &keysym.to_be_bytes()].concat()
}

fn pointer(buttons: u8, x: u16, y: u16) -> Vec<u8> {
    [&[5, buttons][..], &x.to_be_bytes(), &y.to_be_bytes()].concat()
}

fn clipboard(length: u32, text: &[u8]) -> Vec<u8> {
    [&[6, 0, 0, 0][..], &length.to_be_bytes(), text].concat()
}

#[test]
fn every_version_shows_the_screen() {
    let fake = Fake::new(100, 70);
    let server = fake.open();
    for version in [3, 7, 8] {
        let mut viewer = Viewer::with(connect(&server), version);
        assert_eq!(viewer.size, [100, 70]);
        viewer.ask(true);
        assert_eq!(viewer.update().len(), 2);
        assert!(viewer.pixels == lock(&fake.0.picture).1.pixels);
    }
    fake.wait("all have left", |fake| {
        lock(&fake.news).last() == Some(&News::Viewers(0))
    });
}

#[test]
fn only_changes_are_sent() {
    let fake = Fake::new(200, 200);
    let server = fake.open();
    let mut viewer = Viewer::new(&server);
    viewer.ask(true);
    viewer.update();
    // Nothing is new, so there is no answer yet.
    viewer.ask(false);
    viewer
        .stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    assert!(viewer.stream.read(&mut [0]).is_err());
    viewer.stream.set_read_timeout(Some(PATIENCE)).unwrap();
    // The high byte means nothing.
    let changed = 150 * 200 + 10;
    fake.show(200, 200, |at| {
        if at == changed {
            7
        } else {
            0xaa00_0000 | at as u32
        }
    });
    assert_eq!(viewer.update(), [[0, 128, 64, 64]]);
    assert_eq!(viewer.pixels[changed], 7);

    // Only the part that was asked for, and the rest later
    fake.show(200, 200, |_| 1);
    viewer.send(&request(true, [10, 20, 30, 5]));
    assert_eq!(viewer.update(), [[10, 20, 30, 5]]);
    viewer.ask(false);
    viewer.update();
    assert!(viewer.pixels.iter().all(|pixel| *pixel == 1));
    // What was lost comes again.
    viewer.send(&request(false, [190, 190, 500, 500]));
    assert_eq!(viewer.update(), [[190, 190, 10, 2], [190, 192, 10, 8]]);
    // Nothing of nothing is an answer, too.
    viewer.send(&request(true, [500, 500, 0, 0]));
    assert_eq!(viewer.update().len(), 0);
}

#[test]
fn small_pictures_show_the_same() {
    let fake = Fake::new(200, 150);
    let server = fake.open();
    let mut viewer = Viewer::new(&server);
    // The first one that we know counts.
    viewer.send(&encodings(&[7, 16, 0, 5]));
    for step in [1, 3, 7, 100, 1000, 100_000] {
        fake.show(200, 150, |at| (at / step) as u32 * step as u32);
        viewer.ask(false);
        viewer.update();
        assert!(viewer.pixels == lock(&fake.0.picture).1.pixels);
        // In between, the pixels can come as they are.
        viewer.send(&encodings(&[0, 16]));
        viewer.send(&request(false, [5, 5, 10, 10]));
        viewer.update();
        viewer.send(&encodings(&[16]));
    }
    assert!(viewer.decoder.kinds.len() > 20);
}

/// Screen Sharing of macOS 13 says that all 32 bits count, and then reads three bytes for
/// each pixel in packed tiles. The standard says four. So it gets no such tiles.
#[test]
fn nobody_gets_pixels_that_can_be_misread() {
    let fake = Fake::new(200, 150);
    let server = fake.open();
    let mut viewer = Viewer::new(&server);
    let mut format = Format::message();
    let mut show = |depth: u8, all: &[i32], step: usize| {
        format[1] = depth;
        viewer.send(&[&[0, 0, 0, 0][..], &format].concat());
        viewer.send(&encodings(all));
        fake.show(200, 150, |at| (at / step) as u32 * step as u32);
        viewer.ask(false);
        viewer.update();
        assert!(viewer.pixels == lock(&fake.0.picture).1.pixels);
        std::mem::take(&mut viewer.whole)
    };
    let mac = [16, 6, 5, DESKTOP_SIZE];
    // The stream goes on from one to the next.
    for step in [1, 7, 1000, 100_000] {
        let whole = show(32, &mac, step);
        assert!(!whole.is_empty() && whole.iter().all(|one| *one == 6));
    }
    let whole = show(32, &[16], 3);
    assert!(!whole.is_empty() && whole.iter().all(|one| *one == 0));
    // The others still get the smallest.
    assert!(show(24, &mac, 5).is_empty());
    assert_eq!(show(32, &mac, 11)[0], 6);
}

#[test]
fn the_screen_can_change_its_size() {
    let fake = Fake::default();
    let server = fake.open();
    let mut old = Viewer::new(&server);
    let mut viewer = Viewer::new(&server);
    // It is off.
    assert_eq!(viewer.size, [640, 480]);
    viewer.send(&encodings(&[0, 16, DESKTOP_SIZE]));
    for viewer in [&mut old, &mut viewer] {
        viewer.ask(true);
        viewer.update();
        assert!(viewer.pixels.iter().all(|pixel| *pixel == 0));
        viewer.ask(false);
    }
    fake.show(80, 60, |_| 5);
    assert_eq!(viewer.update(), [[0, 0, 80, 60]]);
    viewer.ask(false);
    viewer.update();
    assert!(viewer.pixels.len() == 80 * 60 && viewer.pixels.iter().all(|pixel| *pixel == 5));
    // Senseless ones are like a screen that is off.
    lock(&fake.0.picture).1.pixels.pop();
    lock(&fake.0.picture).0 += 1;
    viewer.ask(false);
    viewer.update();
    assert!(viewer.pixels.len() == 80 * 60 && viewer.pixels.iter().all(|pixel| *pixel == 0));
    // One that does not know new sizes has to come again.
    assert!(is_ended(&old.stream));
}

#[test]
fn pixels_come_as_the_viewer_wants() {
    let fake = Fake::default();
    fake.show(2, 1, |_| 0xff_0000);
    let server = fake.open();
    let mut viewer = Viewer::new(&server);
    // 16 bits, with red at the top
    let format = [16, 16, 1, 1, 0, 31, 0, 63, 0, 31, 11, 5, 0, 0, 0, 0];
    viewer.send(&[&[0, 0, 0, 0][..], &format].concat());
    viewer.ask(true);
    let update: [u8; 4 + 12 + 4] = read(&viewer.stream);
    assert_eq!(update[16..], [0xf8, 0, 0xf8, 0]);
    // Numbers of colours, which come first
    let mut format = [0; 16];
    format[0] = 8;
    viewer.send(&[&[0, 0, 0, 0][..], &format].concat());
    viewer.ask(true);
    let table: [u8; 6 + 256 * 6] = read(&viewer.stream);
    assert_eq!(table[..6], [1, 0, 0, 0, 1, 0]);
    let update: [u8; 4 + 12 + 2] = read(&viewer.stream);
    assert_eq!(update[16..], [7, 7]);
    // 24 bits do not exist.
    viewer.send(&[&[0, 0, 0, 0][..], &[24; 16]].concat());
    assert!(is_ended(&viewer.stream));
}

#[test]
fn input_reaches_the_machine_and_is_released() {
    let fake = Fake::new(101, 51);
    let server = fake.open();
    let mut viewer = Viewer::new(&server);
    viewer.send(&key(0x61, true));
    // Text of a clipboard is skipped.
    viewer.send(&clipboard(5000, &[4; 5000]));
    viewer.send(&pointer(0b101, 0, 0));
    viewer.send(&pointer(0b1010, 50, 25));
    viewer.send(&pointer(0b1000, 100, 60000));
    viewer.send(&pointer(0b1_0000, 100, 50));
    drop(viewer);
    fake.wait("the end", |fake| {
        lock(&fake.inputs).last() == Some(&Input::Release)
    });
    let button = |button, pressed| Input::Button { button, pressed };
    let place = |x, y| Input::MovePointer { x, y };
    let expected = [
        Input::Key {
            usage: 4,
            pressed: true,
        },
        place(0, 0),
        button(0, true),
        button(1, true),
        place(16383, 16383),
        button(0, false),
        button(2, true),
        button(1, false),
        Input::Scroll { steps: 1 },
        place(32767, 32767),
        button(2, false),
        place(32767, 32767),
        Input::Scroll { steps: -1 },
        Input::Release,
    ];
    assert_eq!(*lock(&fake.0.inputs), expected);

    fake.0.only_looks.store(true, Ordering::Relaxed);
    let mut viewer = Viewer::new(&server);
    viewer.send(&key(0x61, true));
    viewer.ask(true);
    viewer.update();
    drop((viewer, server));
    assert_eq!(lock(&fake.0.inputs).len(), expected.len());
}

#[test]
fn nobody_comes_in_without_the_password() {
    let fake = Fake::new(1234, 567);
    let server = fake.open();
    for version in [3, 7, 8] {
        let mut stream = connect(&server);
        assert_eq!(try_password(&stream, version, "hgfedcba"), 1);
        let mut rest = vec![];
        stream.read_to_end(&mut rest).unwrap();
        // Only the newest version has a reason.
        let reason = String::from_utf8_lossy(&rest);
        assert_eq!(reason.contains("password"), version == 8);
        assert!(version == 8 || rest.is_empty());
    }
    assert_eq!(*lock(&fake.0.news), [News::WrongPassword; 3]);

    // Another way in, or no viewer at all
    for says in [&b"RFB 003.008\n\x01"[..], b"GET / HTTP/1.1\r\n\r\n"] {
        let mut stream = connect(&server);
        stream.write_all(says).unwrap();
        let mut heard = vec![];
        _ = stream.read_to_end(&mut heard);
        // The version, and at most the only way in
        assert!(b"RFB 003.008\n\x01\x02".starts_with(&heard), "{heard:?}");
    }
    // Every challenge is another one.
    let challenges = [0; 2].map(|_| {
        let mut stream = connect(&server);
        stream.write_all(b"RFB 003.003\n").unwrap();
        read::<{ 12 + 4 + CHALLENGE }>(&stream)
    });
    assert_ne!(challenges[0], challenges[1]);
    assert_eq!(lock(&fake.0.news).len(), 3);
}

#[test]
fn silent_strangers_keep_nobody_out() {
    let fake = Fake::new(10, 10);
    let server = fake.open();
    let mut silent = vec![];
    // Some wait for the password of a person.
    for at in 0..3 * MAX_STRANGERS {
        let mut stream = connect(&server);
        if at % 3 == 0 {
            stream.write_all(b"RFB 003.003\n").unwrap();
        }
        silent.push(stream);
        if at % 5 == 0 {
            let start = Instant::now();
            Viewer::new(&server);
            assert!(start.elapsed() < Duration::from_secs(10));
        }
    }
    // The oldest was sent away for others, long before its time.
    assert!(is_ended(&silent[1]));
    // The rest has only so much time.
    let start = Instant::now();
    let greeting = silent.iter().enumerate().filter(|(at, _)| at % 3 != 0);
    assert!(greeting.into_iter().all(|(_, stream)| is_ended(stream)));
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn only_so_many_look_at_once() {
    let fake = Fake::new(10, 10);
    let server = fake.open();
    let mut viewers: Vec<_> = (0..MAX_VIEWERS).map(|_| Viewer::new(&server)).collect();
    let mut one_more = connect(&server);
    assert_eq!(try_password(&one_more, 8, PASSWORD), 1);
    let mut reason = String::new();
    one_more.read_to_string(&mut reason).unwrap();
    assert!(reason.contains("too many"));
    for viewer in &mut viewers {
        viewer.ask(true);
        viewer.update();
    }
    viewers.pop();
    fake.wait("one has left", |fake| {
        lock(&fake.news).last() == Some(&News::Viewers(MAX_VIEWERS - 1))
    });
    Viewer::new(&server);
}

#[test]
fn a_slow_viewer_stops_only_itself() {
    let fake = Fake::new(1600, 1200);
    let server = fake.open();
    let mut slow = Viewer::new(&server);
    let mut fast = Viewer::new(&server);
    slow.ask(true);
    // Its keys still arrive while the picture waits for it.
    thread::sleep(Duration::from_millis(200));
    slow.send(&key(0x62, true));
    fake.wait("the key", |fake| lock(&fake.inputs).len() == 1);
    fast.ask(true);
    fast.update();
    for number in 1..10 {
        fake.show(1600, 1200, |_| number);
        fast.ask(false);
        while fast.pixels.iter().any(|pixel| *pixel != number) {
            fast.update();
            fast.ask(false);
        }
    }
    // Somebody who takes nothing for so long is gone, whatever they still say.
    fake.wait("its key is released", |fake| {
        _ = (&slow.stream).write_all(&pointer(0, 1, 1));
        lock(&fake.inputs).last() == Some(&Input::Release)
    });
    fast.ask(true);
    fast.update();
}

#[test]
fn half_messages_do_not_last() {
    let fake = Fake::new(10, 10);
    let server = fake.open();
    let mut viewer = Viewer::new(&server);
    // Being silent between messages is no fault.
    thread::sleep(Duration::from_millis(4000));
    viewer.ask(true);
    viewer.update();
    let start = Instant::now();
    viewer.send(&clipboard(100_000, b"slow"));
    assert!(is_ended(&viewer.stream) && start.elapsed() < Duration::from_secs(10));
    // Too much is refused before anything of it comes.
    let mut viewer = Viewer::new(&server);
    let start = Instant::now();
    viewer.send(&clipboard((1 << 20) + 1, b""));
    assert!(is_ended(&viewer.stream) && start.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_mistake_ends_only_its_connection() {
    let fake = Fake::new(10, 10);
    let server = fake.open();
    let mut other = Viewer::new(&server);
    for is_screen in [true, false] {
        lock(&fake.0.inputs).clear();
        lock(&fake.0.news).clear();
        let mut viewer = Viewer::new(&server);
        let fails = if is_screen {
            viewer.send(&key(0x61, true));
            fake.wait("the key", |fake| lock(&fake.inputs).len() == 1);
            &fake.0.screen_fails
        } else {
            &fake.0.hands_fail
        };
        fails.store(true, Ordering::Relaxed);
        if is_screen {
            viewer.ask(true);
        } else {
            viewer.send(&key(0x61, true));
        }
        assert!(is_ended(&viewer.stream));
        fake.wait("it is written down", |_| fake.has_told(News::Failed));
        fails.store(false, Ordering::Relaxed);
        // What it held is released, whatever failed.
        assert_eq!(lock(&fake.0.inputs).last(), Some(&Input::Release));
    }
    other.ask(true);
    other.update();
    Viewer::new(&server);
}

#[test]
fn everything_ends_with_the_server() {
    let fake = Fake::new(10, 10);
    let server = fake.open();
    let mut viewer = Viewer::new(&server);
    let stranger = connect(&server);
    viewer.send(&key(0x61, true));
    fake.wait("the key", |fake| lock(&fake.inputs).len() == 1);
    let (start, port) = (Instant::now(), server.port());
    drop(server);
    assert!(start.elapsed() < TIME_TO_END);
    // Already now, not only soon
    assert_eq!(lock(&fake.0.inputs).last(), Some(&Input::Release));
    assert!(is_ended(&viewer.stream) && is_ended(&stranger));
    // Another test can get the port at once, but not each time.
    let is_free = |port| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err();
    let ends = || {
        let server = Fake::new(10, 10).open();
        let port = server.port();
        drop(server);
        is_free(port)
    };
    assert!(is_free(port) || (0..5).any(|_| ends()));

    let taken = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let password = Password::parse(PASSWORD).unwrap();
    assert!(Server::open(port, password, Box::new(fake)).is_err());
}

/// Kilobytes that this process has, where that is easy to find out
fn memory() -> Option<u64> {
    let id = process::id().to_string();
    let output = Command::new("ps").args(["-o", "rss=", "-p", &id]).output();
    String::from_utf8(output.ok()?.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Whatever comes, the connection ends soon, nothing fails, and the next one works.
#[test]
fn bad_viewers_do_no_harm() {
    let fake = Fake::new(300, 200);
    let server = fake.open();
    let (before, start) = (memory(), Instant::now());
    let format = [&[0, 0, 0, 0][..], &Format::message()].concat();
    let messages = [
        format,
        encodings(&[16, DESKTOP_SIZE, 0]),
        request(false, [0, 0, 300, 200]),
        key(0x61, true),
        pointer(1, 5, 5),
        clipboard(3, b"abc"),
    ];
    let end = |mut viewer: Viewer, message: &[u8]| {
        // It may be gone in the middle.
        _ = viewer.stream.write_all(message);
        _ = viewer.stream.shutdown(std::net::Shutdown::Write);
        assert!(is_ended(&viewer.stream), "{message:?}");
    };
    for message in &messages {
        for length in 0..=message.len() {
            end(Viewer::new(&server), &message[..length]);
        }
    }
    // The same numbers each time
    let mut number = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = || {
        number ^= number << 13;
        number ^= number >> 7;
        number ^= number << 17;
        (number >> 24) as u8
    };
    for round in 0..150 {
        let mut noise: Vec<u8> = (0..2000).map(|_| random()).collect();
        // Half of them begin as if they made sense.
        if round % 2 == 0 {
            noise[0] = random() % 7;
        } else {
            let good = messages[usize::from(random()) % messages.len()].clone();
            let at = usize::from(random()) % good.len();
            noise.splice(..0, good);
            noise[at] = random();
        }
        end(Viewer::new(&server), &noise);
    }
    // And before the password
    for _ in 0..15 {
        let mut stream = connect(&server);
        let noise: Vec<u8> = (0..100).map(|_| random()).collect();
        _ = stream.write_all(&[&b"RFB 003.008\n\x02"[..], &noise].concat());
        assert!(is_ended(&stream));
    }
    assert!(!fake.has_told(News::Failed));
    assert!(start.elapsed() < Duration::from_secs(300));
    if let (Some(before), Some(now)) = (before, memory()) {
        // The other tests, which run at the same time, are in it.
        assert!(now < before + 300_000, "{before} KB before, {now} KB now");
    }
    Viewer::new(&server);
}
