//! How a running machine and its manager talk to each other.
//!
//! The manager starts `vblub --control` and keeps both ends of its standard
//! input and output. Each line is one JSON object in UTF-8, at most
//! [`MAX_LINE`] bytes long:
//!
//! ```text
//! {"event":"ready","protocol":1,"program":"1.0.0-beta.2"}
//! {"id":1,"request":"save","path":"/somewhere/machine.state"}
//! {"id":1,"answer":"error","kind":"not-now","message":"pause the machine first"}
//! ```
//!
//! Every request gets exactly one answer with its number. Answers can come in
//! another order than their requests, with events between them. Unknown fields
//! are ignored, unknown requests are answered with an error, and unknown answers
//! and events can be skipped, so that both sides can be of different age.
//!
//! The manager must always read what the machine writes: a machine waits while
//! the pipe is full. If the manager closes its end or dies, the machine saves
//! itself; see `--save-to`.

pub mod advice;
pub mod closing;
mod command_key;
mod end;
pub mod files;
pub mod graphics;
pub mod handles;
pub mod local;
pub mod orders;
pub mod picture;
pub mod terminal;
pub mod usb;

pub use command_key::CommandKey;
pub use end::End;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::{self, BufRead};

/// Raised with every change that an older side would misunderstand
pub const PROTOCOL: u32 = 1;

/// Longest line without its end. Longer ones are refused unread.
pub const MAX_LINE: usize = 1 << 16;

/// So many files does [`ErrorKind::OnlyHere`] name, so that the line never gets too long.
pub const MAX_NAMED: usize = 50;

/// What the manager wants
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "kebab-case")]
pub enum Request {
    Version,
    Status,
    /// Stops the time of the machine.
    Pause,
    Resume,
    /// Like the reset button. Also starts a machine that is off or failed.
    Reset,
    /// Like holding the power button: the guest gets no chance to save anything.
    /// The process stays. The answer comes before the images are on the disk; that of
    /// [`Request::Quit`] comes after it.
    PowerOff,
    /// Writes a machine that is paused to a file, for `--restore`. The images
    /// of its drives must be kept as they are at this moment.
    Save {
        path: String,
    },
    /// Ends the process. A guest that would be lost, because it runs or changed
    /// since it was saved, is an error unless `discard` is set.
    Quit {
        #[serde(default)]
        discard: bool,
    },
    /// `usage` is a number from the keyboard page of the USB usage tables.
    Key {
        usage: u8,
        pressed: bool,
    },
    ReleaseKeys,
    /// Types keys one after the other, each once the guest took the last one.
    /// The event `typed` comes at the end. An error while others are typed, or
    /// if there are more than [`MAX_STROKES`].
    Type {
        strokes: Vec<Stroke>,
    },
    /// Also happens if somebody presses a key, or if the machine stops.
    StopTyping,
    /// From 0 at the left and upper edge to 32767 at the others
    MovePointer {
        x: u16,
        y: u16,
    },
    /// Moves the pointer to the right and down, for guests that only know mice
    /// without a place, like Mac OS 9. How far it goes on the screen is up to
    /// the guest. An error with other guests, as `move-pointer` is with these
    MovePointerBy {
        x: i16,
        y: i16,
    },
    /// 0 is the left, 1 the right, 2 the middle one.
    PointerButton {
        button: u8,
        pressed: bool,
    },
    /// Positive steps scroll up.
    Scroll {
        steps: i8,
    },
    /// All that a person does with the gamepad at this moment. An error if the
    /// machine has none
    Gamepad(Pad),
    /// Sends characters to the first serial port, each up to U+00FF as one byte.
    Serial {
        text: String,
    },
    /// Puts another disc into the drive, or only takes out the old one if there
    /// is no `path`. An error if the guest has locked the drive, as systems do
    /// while they use a disc
    ChangeDisc {
        #[serde(default)]
        path: Option<String>,
        /// The open file came with this request, see [`orders`], because the
        /// machine may not open it itself. Then `path` is only its name.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_handed_over: bool,
    },
    /// Plugs in a USB device of this computer, which is at the other end of an
    /// open socket that came with this request; see [`usb`] and [`orders`]. An
    /// error if the machine is off, or if it has no port for it
    PlugIn {
        /// Chosen by the manager
        device: u32,
        speed: usb::Speed,
    },
    /// Pulls it out and closes the socket. No error if it is gone already.
    PullOut {
        device: u32,
    },
    /// Gives the machine an open file that it needs at its start, which came with
    /// this request; see [`orders`]. `vblub --real-disk` waits for one of each
    /// [`Part`] before it starts. Later, only the disk can come once more, while the
    /// machine is paused; if it has other contents than before, the error is
    /// `invalid`, and nothing has changed.
    HandOver {
        part: Part,
    },
    /// The real disk does not come back: from now on, every access of the guest to it
    /// fails. The machine stays paused. An error if it has none
    GoOnWithoutRealDisk,
    /// Closes the forwarded ports to the network at home until the process ends,
    /// and ends the connections from there, whether the machine runs or not. No
    /// error if nothing was open.
    CloseToHome,
    /// The guest can only read the shared folder until the process ends. What it has
    /// open and has not saved stays among the kept files. No error if it could not
    /// write before.
    EndShareWriting,
    /// The person knows that versions of theirs get lost with the process, see
    /// [`ErrorKind::OnlyHere`], and wants that. Comes right before the request that ends it,
    /// and counts only for that one.
    GiveUpVersions,
    /// Whether the speakers of this computer stay silent while the guest plays on as
    /// before. An error if the machine does not use them. A saved machine does
    /// not know it.
    Mute {
        muted: bool,
    },
    /// Shows the screen in a file from now on, which it creates in this folder;
    /// see [`picture`]. Only the user should have access to the folder.
    SharePicture {
        folder: String,
    },
    /// Writes the picture on the screen to a file, in the format PPM.
    TakePicture {
        path: String,
    },
    /// Something that this version does not know
    #[serde(other, skip_serializing)]
    Unknown,
}

/// The state of a gamepad with two sticks, a cross and twelve buttons
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pad {
    /// The left stick to the right and down, then the right one, each from 0 to
    /// 255 with 128 in the middle
    pub sticks: [u8; 4],
    /// Where the cross is pressed: 0 is up, then every 45 degrees to the right
    /// up to 7
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cross: Option<u8>,
    /// Bit 0 is the first button.
    pub buttons: u16,
}

impl Pad {
    pub const BUTTONS: u32 = 12;

    pub fn is_possible(&self) -> bool {
        self.cross.is_none_or(|cross| cross < 8) && self.buttons >> Self::BUTTONS == 0
    }
}

/// Nobody touches it.
impl Default for Pad {
    fn default() -> Self {
        Self {
            sticks: [128; 4],
            cross: None,
            buttons: 0,
        }
    }
}

/// The modifiers that are held as bits, 1 Control, 2 Shift, 4 Option and 8
/// Command, and a key; both as in the report of a USB keyboard
pub type Stroke = [u8; 2];

/// So many fit into one line.
pub const MAX_STROKES: usize = 6500;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestMessage {
    /// Chosen by the manager, and repeated in the answer
    pub id: u64,
    /// Nobody waits for the answer afterwards, and the person may have decided otherwise.
    /// So the machine must not begin with the request any more: then the error is
    /// [`ErrorKind::TooLate`]. It counts for those that end the machine or the process, and
    /// for [`Request::GiveUpVersions`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<End>,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MachineState {
    Running,
    Paused,
    /// The guest or a request switched it off.
    Off,
    /// The processor stopped because of an error.
    Failed,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// What a layer over a real disk names as its base, instead of a file
pub const REAL_DISK: &str = "real-disk";

/// An open file for the start of a machine
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Part {
    /// A disk of this computer, opened only for reading
    RealDisk,
    /// The image in qcow2 that takes what the guest writes there. Its base is
    /// called [`REAL_DISK`].
    RealDiskLayer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorKind {
    /// Not a JSON object with a number and a request
    Malformed,
    TooLong,
    UnknownRequest,
    /// A field is missing or has an impossible value.
    Invalid,
    /// Not in this state of the machine
    NotNow,
    /// The guest would be lost.
    NotSaved,
    /// Versions of files in the shared folder would be lost, which belong to the person and
    /// which nobody could write back. The message has the names, one in each line, at most
    /// [`MAX_NAMED`] of them. If there are more, the last line is a slash, which no name
    /// has, and the number of the others. An answer to [`Request::PowerOff`], [`Request::Save`] and [`Request::Quit`].
    OnlyHere,
    /// The process came to the request after [`RequestMessage::until`]. Nothing happened.
    TooLate,
    /// The computer could not do it.
    Failed,
    /// Only between managers: the caller may not do this.
    NotAllowed,
    /// Only between managers: this one does not have the machine.
    NotHere,
    #[serde(other, skip_serializing)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "kebab-case")]
pub enum Answer {
    /// It happened, and there is nothing to add.
    Done,
    Version {
        protocol: u32,
        program: String,
    },
    Status {
        state: MachineState,
        /// Megabytes of RAM
        memory: u32,
        /// Width and height, 0 if the screen is off
        picture: [u32; 2],
    },
    /// The file that now shows the screen
    PictureShared {
        path: String,
    },
    PictureTaken {
        width: u32,
        height: u32,
    },
    Error {
        kind: ErrorKind,
        /// For people
        message: String,
    },
    #[serde(other, skip_serializing)]
    Unknown,
}

impl Answer {
    pub fn error(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self::Error {
            kind,
            message: message.into(),
        }
    }
}

/// How much a running machine uses
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Percent of one core of the host that the guest's processor needs. A guest
    /// that waits without napping needs all of it.
    pub processor: u8,
    /// Percent of one core of the host that watching the screen needs
    #[serde(default)]
    pub screen: u8,
    /// Bytes per second that the guest reads from and writes to all drives
    pub disks: u64,
    /// Bytes per second that the guest sends and receives
    pub network: u64,
    /// Percent of full speed: 100 if the guest got everything done in time, also
    /// while all it does is wait for its disk. Only if that was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<u8>,
    /// Percent of its time that the guest had something to do, if that is known
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Sandbox {
    pub protection: Protection,
    /// Why it is not full, for people
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protection {
    /// The process reaches only what its machine needs.
    Full,
    /// Something of that is missing.
    Part,
    /// It can do everything that the user can.
    #[default]
    None,
}

/// What the owner of a shared folder should hear, because the guest cannot learn it.
/// The names are those on this computer, but a guest can have chosen them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "notice", rename_all = "kebab-case")]
pub enum ShareNotice {
    /// Somebody here changed a file while the guest wrote it. The version from here
    /// stayed, and the guest's is beside it with this name.
    Beside { file: String, guests: String },
    /// The same, but the guest's version is only among the kept files.
    OnlyKept { file: String },
    /// The folder for old versions was moved away while the guest wrote this file, so it
    /// could not save.
    KeptMoved { file: String },
    /// A program here has written into an old version, which has this path from the
    /// shared folder on.
    OldChanged { kept: String },
    /// Old versions were removed while the guest saved this file, and the version from here
    /// is being written again. Until `Returned` or `Homeless` follows, only the process has
    /// it. Nothing to tell anybody.
    Returning { file: String },
    /// That worked.
    Returned { file: String },
    /// Old versions were removed while the guest saved this file, and the version from here
    /// could not be written again: the disk was full, or something else was in the way.
    /// Only the process has it now, and goes on trying. The guest can only read from now
    /// on.
    Homeless { file: String, is_full: bool },
    /// That is still so, but a copy is safe in the spare folder, with this name.
    Copied { file: String, copy: String },
    /// Now it is back. If there was a copy, it is gone.
    CameBack { file: String },
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Something that happened without a request
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    /// The first message, once the machine exists
    Ready {
        protocol: u32,
        program: String,
        state: MachineState,
        /// What keeps a guest that took over the process from the user's files.
        /// Earlier versions had nothing.
        #[serde(default)]
        sandbox: Sandbox,
    },
    /// The guest switched the machine off. The process stays.
    PoweredOff,
    /// The guest started the machine again.
    Restarted,
    /// The guest uses hardware that does not exist here; reported once each.
    UnknownHardware {
        message: String,
    },
    /// Something went wrong, but the machine goes on.
    Error {
        message: String,
    },
    /// The machine cannot go on. Before `ready`, it cannot start and the process
    /// ends.
    Failed {
        message: String,
    },
    /// Both are 0 if the screen is off.
    PictureSize {
        width: u32,
        height: u32,
    },
    /// The guest changed the kind of mouse that it understands. Before the first
    /// one it understands places. If `relative`, use `move-pointer-by`, otherwise
    /// `move-pointer`.
    PointerKind {
        relative: bool,
    },
    /// The machine goes on after it was paused or saved for this long, and its clock
    /// goes on by as much. Some systems only look at that when they start or wake up.
    StoodStill {
        seconds: u64,
    },
    /// The machine is paused, because its real disk has gone. The guest does not know
    /// it. An error is the answer to `resume`, `reset` and `save` until there is
    /// another `hand-over`, or `go-on-without-real-disk`.
    RealDiskGone,
    /// The machine is paused, because the image of a drive cannot grow; the message says
    /// which, why, and what a person can do. The guest does not know it. `resume` tries
    /// again, and then this can come once more. `save` is refused until that worked.
    NoRoom {
        message: String,
    },
    /// Only with `vblub --share-writable`, soon after `ready`: whether the guest can write
    /// into the shared folder, or why it can only read it.
    ShareWriting {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    ShareNotice(ShareNotice),
    /// A device of `plug-in` is unplugged: after `pull-out`, or the socket was
    /// closed, or the machine is off.
    PulledOut {
        device: u32,
    },
    /// The keys of `type` were typed, except the last `left` ones.
    Typed {
        left: usize,
    },
    /// The use during the last second; comes at most once in each, while the
    /// machine runs, and only if it changed.
    Usage(Usage),
    /// What the guest sent to a serial port, 0 or 1. Each character up to U+00FF
    /// is one byte.
    Serial {
        port: u8,
        text: String,
    },
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Everything that the machine writes
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MachineMessage {
    Answer {
        /// None if the number of the request could not be read
        id: Option<u64>,
        #[serde(flatten)]
        answer: Answer,
    },
    Event(Event),
}

/// A message as a line, with its end
pub fn to_line(message: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    Ok(line)
}

/// Why a request cannot be read, for the answer
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// None if the number could not be read either
    pub id: Option<u64>,
    pub kind: ErrorKind,
    pub message: String,
}

/// Reads the parts that every request has: its number, and in what is left at least
/// the text "request".
pub fn parse_fields(line: &[u8]) -> Result<(u64, Map<String, Value>), Refusal> {
    let malformed = |id, message: &str| Refusal {
        id,
        kind: ErrorKind::Malformed,
        message: message.into(),
    };
    let mut fields: Map<String, Value> = serde_json::from_slice(line)
        .map_err(|error| malformed(None, &format!("not a JSON object: {error}")))?;
    // Taken first, because every other error can then name it
    let id = fields.remove("id").and_then(|id| id.as_u64());
    let id = id.ok_or_else(|| malformed(None, "\"id\" is not a number from 0 up"))?;
    match fields.get("request") {
        Some(Value::String(_)) => Ok((id, fields)),
        _ => Err(malformed(Some(id), "\"request\" is not a text")),
    }
}

/// Reads a request. The error is the message to answer with.
pub fn parse_request(line: &[u8]) -> Result<RequestMessage, MachineMessage> {
    let refuse = |id, kind, message: String| {
        let answer = Answer::Error { kind, message };
        MachineMessage::Answer { id, answer }
    };
    let (id, mut fields) =
        parse_fields(line).map_err(|refusal| refuse(refusal.id, refusal.kind, refusal.message))?;
    let until = fields.remove("until").map(End::deserialize).transpose();
    let until = until
        .map_err(|error| refuse(Some(id), ErrorKind::Invalid, format!("\"until\": {error}")))?;
    let name = fields["request"].clone();
    match Request::deserialize(Value::Object(fields)) {
        Ok(Request::Unknown) => Err(refuse(
            Some(id),
            ErrorKind::UnknownRequest,
            format!("this version does not know the request {name}"),
        )),
        Ok(request) => Ok(RequestMessage { id, until, request }),
        Err(error) => Err(refuse(Some(id), ErrorKind::Invalid, error.to_string())),
    }
}

/// Reads what a machine wrote.
pub fn parse_machine_message(line: &[u8]) -> io::Result<MachineMessage> {
    Ok(serde_json::from_slice(line)?)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// Without its end
    Complete(Vec<u8>),
    /// It was skipped.
    TooLong,
    /// Nothing follows. A line without its end was not finished by the other
    /// side and does not count.
    End,
}

/// Reads one line, without keeping more than [`MAX_LINE`] bytes.
pub fn read_line(from: &mut impl BufRead) -> io::Result<Line> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let data = match from.fill_buf() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            data => data?,
        };
        if data.is_empty() {
            return Ok(Line::End);
        }
        let end = data.iter().position(|&byte| byte == b'\n');
        let part = &data[..end.unwrap_or(data.len())];
        too_long |= line.len() + part.len() > MAX_LINE;
        if !too_long {
            line.extend(part);
        }
        let used = part.len() + usize::from(end.is_some());
        from.consume(used);
        if end.is_some() {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Complete(line)
            });
        }
    }
}

/// Bytes of a serial port as text, one character for each
pub fn bytes_to_text(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The opposite of [`bytes_to_text`]. Returns None for other characters.
pub fn text_to_bytes(text: &str) -> Option<Vec<u8>> {
    text.chars().map(|c| u8::try_from(c).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(line: &str) -> (Option<u64>, ErrorKind) {
        match parse_request(line.as_bytes()) {
            Err(MachineMessage::Answer {
                id,
                answer: Answer::Error { kind, .. },
            }) => (id, kind),
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn requests_can_have_an_end() {
        let line = br#"{"id":7,"until":12,"request":"power-off"}"#;
        let message = parse_request(line).unwrap();
        assert_eq!(message.request, Request::PowerOff);
        assert!(message.until.unwrap().is_over());
        let written = to_line(&message).unwrap();
        assert_eq!(written.trim_ascii_end(), line);
        let line = r#"{"id":8,"until":"soon","request":"power-off"}"#;
        assert_eq!(refusal(line), (Some(8), ErrorKind::Invalid));
    }

    #[test]
    fn requests_have_the_documented_form() {
        let parse = |line: &str| parse_request(line.as_bytes()).unwrap();
        let path = "/a \"b\"/ä".to_string();
        for (line, id, request) in [
            (r#"{"id":1,"request":"pause"}"#, 1, Request::Pause),
            (
                r#"{"request":"save","path":"/a \"b\"/ä","id":18446744073709551615}"#,
                u64::MAX,
                Request::Save { path },
            ),
            (
                r#"{"id":0,"request":"quit"}"#,
                0,
                Request::Quit { discard: false },
            ),
            (
                r#"{"id":3,"request":"move-pointer-by","x":-5,"y":300}"#,
                3,
                Request::MovePointerBy { x: -5, y: 300 },
            ),
            (
                r#"{"id":4,"request":"change-disc"}"#,
                4,
                Request::ChangeDisc {
                    path: None,
                    is_handed_over: false,
                },
            ),
            (
                r#"{"id":5,"request":"mute","muted":true}"#,
                5,
                Request::Mute { muted: true },
            ),
            (
                r#"{"id":5,"request":"close-to-home"}"#,
                5,
                Request::CloseToHome,
            ),
            (
                r#"{"id":5,"request":"end-share-writing"}"#,
                5,
                Request::EndShareWriting,
            ),
            // Fields of a later version
            (
                r#"{"id":2,"request":"key","usage":4,"pressed":true,"new":[{}]}"#,
                2,
                Request::Key {
                    usage: 4,
                    pressed: true,
                },
            ),
        ] {
            let message = parse(line);
            let until = None;
            assert_eq!(message, RequestMessage { id, until, request });
            let written = to_line(&message).unwrap();
            assert_eq!(written.last(), Some(&b'\n'));
            assert_eq!(parse_request(&written).unwrap(), message);
        }
    }

    #[test]
    fn the_longest_text_fits_into_a_line() {
        let strokes = vec![[255; 2]; MAX_STROKES];
        let request = Request::Type { strokes };
        let id = u64::MAX;
        assert!(
            to_line(&RequestMessage {
                id,
                until: None,
                request
            })
            .unwrap()
            .len()
                <= MAX_LINE
        );
    }

    #[test]
    fn unusable_requests_are_refused() {
        use ErrorKind::*;
        for (line, id, kind) in [
            ("", None, Malformed),
            ("pause", None, Malformed),
            ("[1]", None, Malformed),
            (r#"{"id":1,"request":"pause"} x"#, None, Malformed),
            (r#"{"request":"pause"}"#, None, Malformed),
            (r#"{"id":-1,"request":"pause"}"#, None, Malformed),
            (r#"{"id":"1","request":"pause"}"#, None, Malformed),
            (r#"{"id":1}"#, Some(1), Malformed),
            (r#"{"id":1,"request":{}}"#, Some(1), Malformed),
            (r#"{"id":1,"request":"dance"}"#, Some(1), UnknownRequest),
            (r#"{"id":1,"request":"unknown"}"#, Some(1), UnknownRequest),
            (r#"{"id":1,"request":"save"}"#, Some(1), Invalid),
            (r#"{"id":1,"request":"save","path":7}"#, Some(1), Invalid),
            (
                r#"{"id":1,"request":"key","usage":256,"pressed":true}"#,
                Some(1),
                Invalid,
            ),
        ] {
            assert_eq!(refusal(line), (id, kind), "{line}");
        }
        // So deep that a parser without a limit would run out of stack
        let deep = r#"{"id":1,"a":"#.to_string() + &"[".repeat(MAX_LINE / 2);
        assert_eq!(refusal(&deep), (None, Malformed));
        let result = parse_request(b"{\"id\":1,\"request\":\"\xff\"}");
        assert!(result.is_err());
    }

    #[test]
    fn messages_of_the_machine_can_be_told_apart() {
        let status = Answer::Status {
            state: MachineState::Paused,
            memory: 256,
            picture: [1024, 768],
        };
        let error = Answer::error(ErrorKind::NotNow, "no");
        let answers = [Answer::Done, status, error].map(|answer| MachineMessage::Answer {
            id: Some(7),
            answer,
        });
        let nameless = MachineMessage::Answer {
            id: None,
            answer: Answer::error(ErrorKind::TooLong, "long"),
        };
        let events = [
            Event::PoweredOff,
            Event::Error {
                message: "m".into(),
            },
            Event::ShareWriting { problem: None },
            Event::ShareNotice(ShareNotice::Beside {
                file: "a".into(),
                guests: "b".into(),
            }),
            Event::ShareNotice(ShareNotice::Homeless {
                file: "a".into(),
                is_full: true,
            }),
            Event::ShareNotice(ShareNotice::CameBack { file: "a".into() }),
        ];
        let events = events.map(MachineMessage::Event);
        for message in answers.into_iter().chain([nameless]).chain(events) {
            let line = to_line(&message).unwrap();
            assert_eq!(parse_machine_message(&line).unwrap(), message);
        }
        let parse = |line: &str| parse_machine_message(line.as_bytes());
        assert_eq!(
            parse(r#"{"event":"new","x":1}"#).unwrap(),
            MachineMessage::Event(Event::Unknown)
        );
        assert_eq!(
            parse(r#"{"event":"share-notice","notice":"new","x":1}"#).unwrap(),
            MachineMessage::Event(Event::ShareNotice(ShareNotice::Unknown))
        );
        assert_eq!(
            parse(r#"{"id":1,"answer":"new","x":1}"#).unwrap(),
            MachineMessage::Answer {
                id: Some(1),
                answer: Answer::Unknown
            }
        );
        assert!(parse("{}").is_err() && parse("").is_err());
    }

    #[test]
    fn lines_have_a_limit() {
        let long = "x".repeat(MAX_LINE);
        let text = format!("a\n\n{long}\n{long}x\nb\nunfinished");
        // A small buffer, so that lines come in parts
        let mut from = io::BufReader::with_capacity(7, text.as_bytes());
        let complete = |text: &str| Line::Complete(text.into());
        for expected in [
            complete("a"),
            complete(""),
            complete(&long),
            Line::TooLong,
            complete("b"),
            Line::End,
        ] {
            assert!(read_line(&mut from).unwrap() == expected);
        }
    }

    #[test]
    fn serial_bytes_survive_as_text() {
        let all: Vec<_> = (0..=255).collect();
        let text = bytes_to_text(&all);
        assert_eq!(text_to_bytes(&text), Some(all));
        assert_eq!(text_to_bytes("€"), None);
    }
}
