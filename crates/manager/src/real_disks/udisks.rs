//! Asks UDisks for a disk that is open for reading.
//!
//! UDisks is the service with which the desktop mounts what people plug in. It runs as
//! root, lets the desktop ask for the password of an administrator, and sends back the
//! open file. So no program of vBlub needs more rights than the person has.
//!
//! It is reached through D-Bus. This speaks just enough of it (D-Bus specification,
//! "Message Protocol" and "Authentication Protocol") for this one question.

use super::Patience;
use rustix::{
    cmsg_space,
    net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg},
};
use std::{
    fs::File,
    io::{self, IoSliceMut, Write},
    mem::MaybeUninit,
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};
use vblub_usb::linux::harmless;

/// The bus itself answers at once.
const FOR_BUS: Duration = Duration::from_secs(10);

/// UDisks may wait for a person, who looks for a password or is not there at all.
/// Otherwise a machine that starts by itself would wait for ever.
const FOR_PERSON: Duration = Duration::from_secs(300);

/// Between two looks whether somebody still waits
const PAUSE: Duration = Duration::from_millis(200);

/// Answers to the only questions here are far shorter.
const LONGEST: usize = 64 << 10;

const BUS: &str = "org.freedesktop.DBus";
const UDISKS: &str = "org.freedesktop.UDisks2";

/// Where the bus of the system listens. Only root can put something else there, so
/// nothing in the environment of this program changes it.
#[cfg(not(test))]
pub const BUS_OF_SYSTEM: &str = "/run/dbus/system_bus_socket";
/// Tests never ask for rights.
#[cfg(test)]
pub const BUS_OF_SYSTEM: &str = "/dev/null/no-bus";

/// Opens the disk with this path, such as `/dev/sdb`, over the bus that listens at `bus`;
/// see [`open_through`].
pub fn open_at(bus: &Path, path: &str, patience: &Patience) -> io::Result<File> {
    let name = path.strip_prefix("/dev/").ok_or_else(strange_name)?;
    let bus = UnixStream::connect(bus).map_err(|error| {
        io::Error::other(format!(
            "D-Bus is not there, with which vBlub asks for disks: {error}"
        ))
    })?;
    open_through(bus, name, patience)
}

/// Opens the disk with this name, such as `sdb`, for reading, and only if this computer
/// does not use it. As long as the file is open, Linux does not mount the disk. `bus` is
/// a new connection to the bus of the system. If `patience` is over, the connection
/// ends. Whoever gives the password after that opens the disk for nobody.
pub fn open_through(bus: UnixStream, name: &str, patience: &Patience) -> io::Result<File> {
    open_within(bus, name, patience, FOR_PERSON)
}

fn open_within(
    bus: UnixStream,
    name: &str,
    patience: &Patience,
    longest: Duration,
) -> io::Result<File> {
    // Others are written in another way in the name of the object.
    if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(strange_name());
    }
    let mut bus = Bus::new(bus, patience.clone())?;
    bus.wait_for(longest, "nobody answered the question for the password");
    let answer = open_disk(&mut bus, name, true)?;
    if answer.kind == ERROR {
        return Err(answer.problem());
    }
    if answer.signature != "h" {
        return Err(nonsense());
    }
    // The answer has the place of the file in the list of those that came along.
    let place = Reader::new(&answer.body).number().ok_or_else(nonsense)?;
    let mut files = answer.files.into_iter();
    let file = usize::try_from(place).ok().and_then(|n| files.nth(n));
    let file = file.ok_or_else(|| io::Error::other("UDisks sent no open disk"))?;
    check_alone(&mut bus, name)?;
    Ok(file)
}

fn open_disk(bus: &mut Bus, name: &str, may_ask: bool) -> io::Result<Message> {
    let mut body = Body::default();
    body.text("r");
    body.options(may_ask, libc::O_EXCL | libc::O_CLOEXEC);
    bus.call(&Call {
        to: UDISKS,
        path: &format!("/org/freedesktop/UDisks2/block_devices/{name}"),
        interface: "org.freedesktop.UDisks2.Block",
        method: "OpenDevice",
        signature: "sa{sv}",
        body: &body.0,
        may_ask,
    })
}

/// Whether the disk that is open now is open for us alone. An open file does not tell
/// whether that was asked for. But then the same question has to fail as long as it is
/// open, for the same reason for which Linux does not mount the disk. Nobody is asked for
/// a password again: what does not work without one is a no, too.
fn check_alone(bus: &mut Bus, name: &str) -> io::Result<()> {
    bus.wait_for(FOR_BUS, "UDisks does not answer any more");
    let answer = open_disk(bus, name, false)?;
    let why = match (answer.kind, answer.error.as_str()) {
        (
            ERROR,
            "org.freedesktop.UDisks2.Error.Failed" | "org.freedesktop.UDisks2.Error.DeviceBusy",
        ) => return Ok(()),
        (ERROR, _) => {
            let problem = answer.problem();
            format!("nobody can say whether other programs could use it, too: {problem}")
        }
        _ => "other programs of this computer could use it at the same time".into(),
    };
    Err(io::Error::other(why))
}

fn strange_name() -> io::Error {
    io::Error::other("this disk has a strange name")
}

fn nonsense() -> io::Error {
    io::Error::other("nobody understands the answer of D-Bus")
}

/// What D-Bus and UDisks call an error, for people
fn problem(name: &str, message: &str) -> io::Error {
    let name = name.strip_prefix("org.freedesktop.").unwrap_or(name);
    io::Error::other(match name {
        "UDisks2.Error.NotAuthorizedDismissed" => "nobody gave the password".into(),
        "UDisks2.Error.NotAuthorized" | "UDisks2.Error.NotAuthorizedCanObtain" => {
            "Linux did not allow it, or could not ask for the password".into()
        }
        "DBus.Error.ServiceUnknown" | "DBus.Error.NameHasNoOwner" => {
            "UDisks is not there, with which Linux opens disks for people".into()
        }
        "DBus.Error.UnknownMethod" | "DBus.Error.UnknownObject" => {
            "UDisks does not know this disk, or it is older than 2.7.3".into()
        }
        _ => {
            let message: String = harmless(message).chars().take(300).collect();
            format!("UDisks says: {message}")
        }
    })
}

struct Call<'a> {
    to: &'a str,
    path: &'a str,
    interface: &'a str,
    method: &'a str,
    signature: &'a str,
    body: &'a [u8],
    /// Whether the desktop may show a window for the password
    may_ask: bool,
}

/// The parts of a message that matter here
#[derive(Debug, Default)]
struct Message {
    kind: u8,
    /// To which of our messages this is the answer
    answers: Option<u32>,
    error: String,
    signature: String,
    body: Vec<u8>,
    files: Vec<File>,
}

impl Message {
    fn problem(&self) -> io::Error {
        let has_text = self.signature.starts_with('s');
        let text = Reader::new(&self.body).text().filter(|_| has_text);
        problem(&self.error, &text.unwrap_or_default())
    }
}

const CALL: u8 = 1;
const ANSWER: u8 = 2;
const ERROR: u8 = 3;

/// A connection on which the program has said who it is
struct Bus {
    socket: UnixStream,
    /// Files that came with the message that is just read
    files: Vec<File>,
    number: u32,
    patience: Patience,
    /// When the other side has to be done, and what it means if it is not
    end: (Instant, &'static str),
}

impl Bus {
    fn new(socket: UnixStream, patience: Patience) -> io::Result<Self> {
        socket.set_read_timeout(Some(PAUSE))?;
        socket.set_write_timeout(Some(FOR_BUS))?;
        let mut bus = Self {
            socket,
            files: vec![],
            number: 0,
            patience,
            end: (Instant::now() + FOR_BUS, "D-Bus does not answer"),
        };
        // The kernel tells the bus who this is; the number only has to fit.
        let user = rustix::process::geteuid().as_raw().to_string();
        let user: String = user.bytes().map(|byte| format!("{byte:02x}")).collect();
        bus.socket.write_all(b"\0")?;
        if !bus
            .ask(&format!("AUTH EXTERNAL {user}"))?
            .starts_with("OK ")
        {
            return Err(io::Error::other("D-Bus does not accept this program"));
        }
        if bus.ask("NEGOTIATE_UNIX_FD")? != "AGREE_UNIX_FD" {
            return Err(io::Error::other("D-Bus cannot send open files"));
        }
        bus.socket.write_all(b"BEGIN\r\n")?;
        let answer = bus.call(&Call {
            to: BUS,
            path: "/org/freedesktop/DBus",
            interface: BUS,
            method: "Hello",
            signature: "",
            body: &[],
            may_ask: false,
        })?;
        match answer.kind {
            ERROR => Err(answer.problem()),
            _ => Ok(bus),
        }
    }

    fn wait_for(&mut self, time: Duration, otherwise: &'static str) {
        self.end = (Instant::now() + time, otherwise);
    }

    /// Before the first message, both sides speak in lines.
    fn ask(&mut self, line: &str) -> io::Result<String> {
        self.socket.write_all(format!("{line}\r\n").as_bytes())?;
        let mut answer = vec![];
        while !answer.ends_with(b"\r\n") {
            let mut byte = [0];
            self.read(&mut byte)?;
            answer.push(byte[0]);
            if answer.len() > 1024 {
                return Err(nonsense());
            }
        }
        answer.truncate(answer.len() - 2);
        String::from_utf8(answer).map_err(|_| nonsense())
    }

    /// Fills all of `data`, and keeps the files that come along.
    fn read(&mut self, mut data: &mut [u8]) -> io::Result<()> {
        while !data.is_empty() {
            // Before each piece, because one side can also talk without an end.
            if self.patience.is_over() {
                return Err(io::Error::other("nobody waits for the disk any more"));
            }
            let (end, otherwise) = self.end;
            if Instant::now() >= end {
                return Err(io::Error::other(otherwise));
            }
            let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(4))];
            let mut along = RecvAncillaryBuffer::new(&mut space);
            let mut parts = [IoSliceMut::new(data)];
            // No program that starts meanwhile gets the disk.
            let flags = RecvFlags::CMSG_CLOEXEC;
            let received = match recvmsg(&self.socket, &mut parts, &mut along, flags) {
                Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
                received => received?.bytes,
            };
            for message in along.drain() {
                if let RecvAncillaryMessage::ScmRights(files) = message {
                    self.files.extend(files.map(File::from));
                }
            }
            if received == 0 {
                return Err(io::Error::other("D-Bus ended the connection"));
            }
            data = &mut data[received..];
        }
        Ok(())
    }

    /// Sends it and waits for the answer, which can be an error.
    fn call(&mut self, call: &Call) -> io::Result<Message> {
        self.number += 1;
        self.socket.write_all(&message(self.number, call))?;
        loop {
            let Some(message) = self.message()? else {
                continue;
            };
            if message.answers == Some(self.number) {
                return Ok(message);
            }
        }
    }

    /// The next message, if it is an answer or an error. The bus only lets those through
    /// that belong to a question. Everything else can come from anybody, and with any
    /// contents: it is read over, and nothing in it is believed.
    fn message(&mut self) -> io::Result<Option<Message>> {
        let mut start = [0; 16];
        self.files.clear();
        self.read(&mut start)?;
        let [order @ (b'l' | b'B'), kind, _, 1, rest @ ..] = start else {
            return Err(nonsense());
        };
        let number = |at: usize| {
            let bytes = [0, 1, 2, 3].map(|n| rest[at + n]);
            match order {
                b'l' => u32::from_le_bytes(bytes),
                _ => u32::from_be_bytes(bytes),
            }
        };
        let [body, fields] = [number(0), number(8)].map(|length| length as usize);
        if ![ANSWER, ERROR].contains(&kind) {
            self.read_over(fields.next_multiple_of(8))?;
            self.read_over(body)?;
            return Ok(None);
        }
        // Little endian, as everything that Linux and vBlub run on
        if order != b'l' || body > LONGEST || fields > LONGEST {
            return Err(nonsense());
        }
        let mut head = vec![0; fields.next_multiple_of(8)];
        self.read(&mut head)?;
        let mut message = Message {
            kind,
            body: vec![0; body],
            ..Message::default()
        };
        fill(&mut message, &head[..fields]).ok_or_else(nonsense)?;
        self.read(&mut message.body)?;
        message.files = std::mem::take(&mut self.files);
        Ok(Some(message))
    }

    fn read_over(&mut self, mut length: usize) -> io::Result<()> {
        let mut data = [0; 4096];
        while length > 0 {
            let part = length.min(data.len());
            self.read(&mut data[..part])?;
            length -= part;
            // Nobody wants what came along.
            self.files.clear();
        }
        Ok(())
    }
}

/// Reads the fields of the head. They start at a multiple of 8, as a body does.
fn fill(message: &mut Message, fields: &[u8]) -> Option<()> {
    let mut fields = Reader::new(fields);
    while !fields.is_at_end() {
        fields.align(8)?;
        let code = fields.byte()?;
        let kind = fields.signature()?;
        match (code, kind.as_str()) {
            (4, "s") => message.error = fields.text()?,
            (5, "u") => message.answers = Some(fields.number()?),
            (8, "g") => message.signature = fields.signature()?,
            // Those of no interest have to be read, too, to find the next one.
            (_, "s" | "o") => _ = fields.text()?,
            (_, "u") => _ = fields.number()?,
            (_, "g") => _ = fields.signature()?,
            _ => return None,
        }
    }
    Some(())
}

fn message(number: u32, call: &Call) -> Vec<u8> {
    /// `ALLOW_INTERACTIVE_AUTHORIZATION`
    const MAY_ASK: u8 = 4;
    let flags = if call.may_ask { MAY_ASK } else { 0 };
    let mut head = Body(vec![b'l', CALL, flags, 1]);
    head.number(call.body.len() as u32);
    head.number(number);
    let length_at = head.0.len();
    head.number(0);
    let start = head.0.len();
    for (code, kind, text) in [
        (1, "o", call.path),
        (2, "s", call.interface),
        (3, "s", call.method),
        (6, "s", call.to),
        (8, "g", call.signature),
    ] {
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
    let length = (head.0.len() - start) as u32;
    head.0[length_at..start].copy_from_slice(&length.to_le_bytes());
    head.align(8);
    head.0.extend(call.body);
    head.0
}

/// Writes values as D-Bus wants them. Each starts at a multiple of its size.
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    fn number(&mut self, number: u32) {
        self.align(4);
        self.0.extend(number.to_le_bytes());
    }

    fn text(&mut self, text: &str) {
        self.number(text.len() as u32);
        self.0.extend(text.as_bytes());
        self.0.push(0);
    }

    fn signature(&mut self, text: &str) {
        self.0.push(text.len() as u8);
        self.0.extend(text.as_bytes());
        self.0.push(0);
    }

    /// Those of a question for UDisks: whether the desktop may show a window, and with what
    /// Linux opens the disk
    fn options(&mut self, may_ask: bool, flags: i32) {
        self.number(0);
        let length_at = self.0.len() - 4;
        // What comes before the first option does not count.
        self.align(8);
        let start = self.0.len();
        self.text("flags");
        self.signature("i");
        self.number(flags.cast_unsigned());
        if !may_ask {
            self.align(8);
            self.text("auth.no_user_interaction");
            self.signature("b");
            self.number(1);
        }
        let length = (self.0.len() - start) as u32;
        self.0[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
    }
}

/// Reads them. None if there is too little, or something strange.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn is_at_end(&self) -> bool {
        self.at >= self.data.len()
    }

    fn align(&mut self, to: usize) -> Option<()> {
        self.at = self.at.next_multiple_of(to);
        (self.at <= self.data.len()).then_some(())
    }

    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(length)?;
        let taken = self.data.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|taken| taken[0])
    }

    fn number(&mut self) -> Option<u32> {
        self.align(4)?;
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn text(&mut self) -> Option<String> {
        let length = self.number()?;
        self.ended(length as usize)
    }

    fn signature(&mut self) -> Option<String> {
        let length = self.byte()?;
        self.ended(length.into())
    }

    /// Both end with a zero.
    fn ended(&mut self, length: usize) -> Option<String> {
        let text = String::from_utf8(self.take(length)?.into()).ok()?;
        (self.byte()? == 0).then_some(text)
    }
}

#[cfg(test)]
pub mod tests;
