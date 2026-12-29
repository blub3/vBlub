//! Never with the bus of this computer: that would show a window for the password.

mod outside;

use super::*;
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use std::{
    env,
    io::{IoSlice, Read},
    os::fd::AsFd,
    os::unix::{fs::MetadataExt, net::UnixListener},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

/// A message from the other side
fn from_bus(kind: u8, answers: u32, error: &str, signature: &str, body: &[u8]) -> Vec<u8> {
    let mut head = Body(vec![b'l', kind, 1, 1]);
    head.number(body.len() as u32);
    head.number(77);
    head.number(0);
    head.0.push(5);
    head.signature("u");
    head.number(answers);
    for (code, kind, text) in [(4, "s", error), (7, "s", ":1.5"), (8, "g", signature)] {
        if text.is_empty() {
            continue;
        }
        head.align(8);
        head.0.push(code);
        head.signature(kind);
        match kind {
            "g" => head.signature(text),
            _ => head.text(text),
        }
    }
    let length = (head.0.len() - 16) as u32;
    head.0[12..16].copy_from_slice(&length.to_le_bytes());
    head.align(8);
    head.0.extend(body);
    head.0
}

fn text(text: &str) -> Vec<u8> {
    let mut body = Body::default();
    body.text(text);
    body.0
}

/// Plays the bus up to the question for the disk, which it returns. Then it sends these
/// messages, each with so many files.
fn bus_that_stays(
    socket: UnixStream,
    answers: Vec<(Vec<u8>, usize)>,
    is_asked: Arc<AtomicBool>,
) -> thread::JoinHandle<(Vec<u8>, UnixStream)> {
    thread::spawn(move || {
        let line = || {
            let mut line = vec![];
            while !line.ends_with(b"\r\n") {
                let mut byte = [0];
                (&socket).read_exact(&mut byte).unwrap();
                line.push(byte[0]);
            }
            String::from_utf8(line).unwrap()
        };
        assert!(line().starts_with("\0AUTH EXTERNAL 3"));
        (&socket).write_all(b"OK 1234\r\n").unwrap();
        assert_eq!(line(), "NEGOTIATE_UNIX_FD\r\n");
        (&socket).write_all(b"AGREE_UNIX_FD\r\n").unwrap();
        assert_eq!(line(), "BEGIN\r\n");
        let question = || {
            let mut start = [0; 16];
            (&socket).read_exact(&mut start).unwrap();
            let number = |at: usize| u32::from_le_bytes(start[at..at + 4].try_into().unwrap());
            let length = number(12).next_multiple_of(8) + number(4);
            let mut rest = vec![0; length as usize];
            (&socket).read_exact(&mut rest).unwrap();
            [&start[..], &rest].concat()
        };
        question();
        // News that nobody asked for, and then the answer to "Hello"
        let news = from_bus(4, 0, "", "s", &text(":1.9"));
        (&socket).write_all(&news).unwrap();
        let hello = from_bus(ANSWER, 1, "", "s", &text(":1.9"));
        (&socket).write_all(&hello).unwrap();
        let asked = question();
        is_asked.store(true, Ordering::Relaxed);
        for (answer, count) in answers {
            let file = File::open(env::current_exe().unwrap()).unwrap();
            let files = vec![file.as_fd(); count];
            let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(4))];
            let mut along = SendAncillaryBuffer::new(&mut space);
            if count > 0 {
                assert!(along.push(SendAncillaryMessage::ScmRights(&files)));
            }
            // In two pieces, as a stream may come
            let (first, second) = answer.split_at(answer.len().min(20));
            let parts = [IoSlice::new(first)];
            // After nonsense, nobody may listen any more.
            _ = sendmsg(&socket, &parts, &mut along, SendFlags::NOSIGNAL);
            _ = (&socket).write_all(second);
        }
        (asked, socket)
    })
}

/// The same, but it says nothing more then. Also returns both questions for the disk; the
/// second one is empty if nobody asked again.
fn ask_only(answers: Vec<(Vec<u8>, usize)>) -> (io::Result<File>, [Vec<u8>; 2]) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let bus = thread::spawn(move || bus_that_ends(theirs, answers));
    let file = open_through(ours, "sdb", &Patience::default());
    (file, bus.join().unwrap())
}

/// Returns both questions, too.
fn bus_that_ends(socket: UnixStream, answers: Vec<(Vec<u8>, usize)>) -> [Vec<u8>; 2] {
    let bus = bus_that_stays(socket, answers, Arc::default());
    let (first, mut socket) = bus.join().unwrap();
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    let mut second = vec![];
    // An end with something that nobody read is an error here.
    _ = socket.read_to_end(&mut second);
    [first, second]
}

/// A bus for the one who comes to this path first
pub fn bus_at(path: &Path, answers: Vec<(Vec<u8>, usize)>) -> thread::JoinHandle<[Vec<u8>; 2]> {
    let listener = UnixListener::bind(path).unwrap();
    thread::spawn(move || bus_that_ends(listener.accept().unwrap().0, answers))
}

/// As if Linux had opened the disk for us alone
fn ask(mut answers: Vec<(Vec<u8>, usize)>) -> (io::Result<File>, Vec<u8>) {
    answers.push((again("UDisks2.Error.Failed"), 0));
    let (file, [question, _]) = ask_only(answers);
    (file, question)
}

/// The answer to the second question
pub fn again(error: &str) -> Vec<u8> {
    let error = format!("org.freedesktop.{error}");
    from_bus(ERROR, 3, &error, "s", &text("Error opening /dev/sdb: busy"))
}

/// Somebody closed the window for the password.
pub fn dismissed() -> Vec<u8> {
    let error = "org.freedesktop.UDisks2.Error.NotAuthorizedDismissed";
    from_bus(ERROR, 2, error, "s", &text("Not authorized"))
}

/// The answer to the second question that must not come
pub fn opened_again() -> Vec<u8> {
    from_bus(ANSWER, 3, "", "h", &0_u32.to_le_bytes())
}

pub fn file_at(place: u32) -> Vec<u8> {
    from_bus(ANSWER, 2, "", "h", &place.to_le_bytes())
}

#[test]
fn the_open_disk_comes_along() {
    let other = from_bus(ANSWER, 99, "", "", &[]);
    let (file, question) = ask(vec![(other, 1), (file_at(0), 1)]);
    let file = file.unwrap();
    let metadata = File::open(env::current_exe().unwrap()).unwrap().metadata();
    assert_eq!(file.metadata().unwrap().ino(), metadata.unwrap().ino());
    let flags = rustix::io::fcntl_getfd(&file).unwrap();
    assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));

    // Only for reading, and only if nobody else has it. The numbers are those of the
    // specification: "r", 20 bytes of options, "flags", "i", O_EXCL | O_CLOEXEC.
    let body: &[u8] =
        b"\x01\0\0\0r\0\0\0\x14\0\0\0\0\0\0\0\x05\0\0\0flags\0\x01i\0\0\0\0\x80\0\x08\0";
    assert!(question.ends_with(body), "{question:?}");
    let words = String::from_utf8_lossy(&question);
    assert!(words.contains("/org/freedesktop/UDisks2/block_devices/sdb\0"));
    assert!(words.contains("OpenDevice\0"));
}

#[test]
fn a_no_is_explained() {
    for (name, why) in [
        (
            "org.freedesktop.UDisks2.Error.NotAuthorizedDismissed",
            "nobody gave",
        ),
        (
            "org.freedesktop.UDisks2.Error.NotAuthorized",
            "did not allow",
        ),
        (
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "UDisks is not there",
        ),
        ("org.freedesktop.DBus.Error.UnknownMethod", "older"),
        (
            "org.freedesktop.UDisks2.Error.Failed",
            "UDisks says: it is ?busy",
        ),
    ] {
        let answer = from_bus(ERROR, 2, name, "s", &text("it is \x1bbusy"));
        // A file that comes with an error is none.
        let error = ask(vec![(answer, 1)]).0.unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
    }
    // An error without a text
    let answer = from_bus(ERROR, 2, "org.example.No", "", &[]);
    assert!(ask(vec![(answer, 0)]).0.is_err());
}

#[test]
fn nonsense_is_no_disk() {
    let mut other_end = file_at(0);
    other_end[0] = b'B';
    let mut long = file_at(0);
    long[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut strange_fields = file_at(0);
    strange_fields[18] = b'v';
    for (answers, why) in [
        (vec![], "ended"),
        (vec![(file_at(0), 0)], "no open disk"),
        (vec![(file_at(1), 1)], "no open disk"),
        (vec![(file_at(u32::MAX), 1)], "no open disk"),
        (
            vec![(from_bus(ANSWER, 2, "", "s", &text("x")), 1)],
            "understands",
        ),
        (vec![(from_bus(ANSWER, 2, "", "h", &[]), 1)], "understands"),
        (vec![(from_bus(CALL, 2, "", "h", &[0; 4]), 1)], "ended"),
        (vec![(other_end, 1)], "understands"),
        (vec![(long, 1)], "understands"),
        (vec![(strange_fields, 1)], "understands"),
        // The file came with another message.
        (
            vec![(from_bus(ANSWER, 99, "", "", &[]), 1), (file_at(0), 0)],
            "no open disk",
        ),
    ] {
        let error = ask(answers).0.unwrap_err().to_string();
        assert!(error.contains(why), "{error}, not {why}");
    }
    let part = file_at(0)[..30].to_vec();
    let error = ask_only(vec![(part, 1)]).0.unwrap_err().to_string();
    assert!(error.contains("ended"), "{error}");
}

/// An open disk does not say whether others can mount it meanwhile.
#[test]
fn a_disk_that_others_could_use_is_not_taken() {
    let first = || (file_at(0), 1);
    for error in ["UDisks2.Error.Failed", "UDisks2.Error.DeviceBusy"] {
        let (file, [question, second]) = ask_only(vec![first(), (again(error), 0)]);
        assert!(file.is_ok(), "{error}");
        // The same question, but never with a window
        let option = b"\x18\0\0\0auth.no_user_interaction\0\x01b\0\x01\0\0\0";
        assert!(second.ends_with(option), "{second:?}");
        assert_eq!([question[2], second[2]], [4, 0]);
        let flags = b"\x05\0\0\0flags\0\x01i\0\0\0\0\x80\0\x08\0";
        for question in [&question, &second] {
            assert!(question.windows(flags.len()).any(|part| part == flags));
        }
    }
    for (answers, why) in [
        (vec![first(), (opened_again(), 1)], "at the same time"),
        (
            vec![first(), (again("UDisks2.Error.NotAuthorizedCanObtain"), 0)],
            "nobody can say",
        ),
        (
            vec![first(), (again("DBus.Error.ServiceUnknown"), 0)],
            "nobody can say",
        ),
        (vec![first()], "ended"),
    ] {
        let error = ask_only(answers).0.unwrap_err().to_string();
        assert!(error.contains(why), "{error}, not {why}");
    }
}

#[test]
fn only_plain_names_are_asked_for() {
    for name in ["", "../sda", "sd b", "mapper/x", "sd_b"] {
        let (ours, theirs) = UnixStream::pair().unwrap();
        assert!(open_through(ours, name, &Patience::default()).is_err());
        let mut said = vec![];
        (&theirs).read_to_end(&mut said).unwrap();
        assert!(said.is_empty());
    }
}

/// For a bus that somebody starts by hand, with a stand-in for UDisks on it
#[test]
#[ignore = "needs VBLUB_TEST_BUS, the socket of a private bus"]
fn a_private_bus_understands_it() {
    let path = env::var_os("VBLUB_TEST_BUS").unwrap();
    assert!(!path.to_string_lossy().starts_with("/run"));
    let open = |name| {
        let bus = UnixStream::connect(&path).unwrap();
        open_through(bus, name, &Patience::default())
    };
    let mut contents = String::new();
    open("sdb").unwrap().read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "stand-in");
    let error = open("sdc").unwrap_err().to_string();
    assert!(error.contains("nobody gave the password"), "{error}");
    // This one opens as often as somebody asks.
    let error = open("sdd").unwrap_err().to_string();
    assert!(error.contains("at the same time"), "{error}");
}

/// The window for the password stays open, and nobody is there.
#[test]
fn a_person_who_never_answers() {
    let asked = Arc::new(AtomicBool::new(false));
    let ask = |answers, patience: &Patience, longest| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let bus = bus_that_stays(theirs, answers, asked.clone());
        let result = open_within(ours, "sdb", patience, longest);
        // UDisks has got the question, and sees that nobody waits any more.
        let (question, socket) = bus.join().unwrap();
        assert!(String::from_utf8_lossy(&question).contains("OpenDevice"));
        let mut more = vec![];
        (&socket).read_to_end(&mut more).unwrap();
        assert!(more.is_empty());
        (result, socket)
    };
    let long = Duration::from_secs(600);
    let short = Duration::from_millis(300);
    let error = |result: io::Result<File>| result.unwrap_err().to_string();

    let (result, _) = ask(vec![], &Patience::default(), short);
    assert_eq!(
        error(result),
        "nobody answered the question for the password"
    );

    // Somebody has pressed "Do not start" after a while.
    asked.store(false, Ordering::Relaxed);
    let is_asked = asked.clone();
    let patience = Patience::new(move || !is_asked.load(Ordering::Relaxed));
    let start = Instant::now();
    let (result, socket) = ask(vec![], &patience, long);
    assert!(error(result).contains("nobody waits"));
    assert!(start.elapsed() < long / 2);
    // The password comes too late, and the open disk goes nowhere.
    let file = File::open(env::current_exe().unwrap()).unwrap();
    let files = [file.as_fd()];
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut along = SendAncillaryBuffer::new(&mut space);
    assert!(along.push(SendAncillaryMessage::ScmRights(&files)));
    let answer = file_at(0);
    let parts = [IoSlice::new(&answer)];
    let sent = sendmsg(&socket, &parts, &mut along, SendFlags::NOSIGNAL);
    assert_eq!(sent, Err(rustix::io::Errno::PIPE));

    // A message that stops in the middle is no answer.
    let news = from_bus(4, 0, "", "s", &text(":1.9"));
    let (result, _) = ask(vec![(news[..20].to_vec(), 0)], &Patience::default(), short);
    assert!(error(result).contains("nobody answered"));

    // The bus itself says nothing, and somebody gives up.
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let result = open_through(ours, "sdb", &Patience::new(|| false));
    assert!(error(result).contains("nobody waits"));
}
