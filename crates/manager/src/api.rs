//! How other programs of the user talk to the one that holds machines; see
//! [`crate::Host::listen`].
//!
//! Each line is one JSON object, as between a machine and its manager; see
//! [`vblub_control`]. What a machine is asked by its manager is not possible here:
//! nobody can make another program write a file somewhere.
//!
//! ```text
//! {"id":1,"request":"hello","protocol":1,"program":"vblub-manager 1.0.0-beta.1","for":"person"}
//! {"id":1,"answer":"hello","protocol":1,"program":"1.0.0-beta.1","library":"/home/me/vBlub"}
//! {"id":2,"request":"suspend","machine":"tiger"}
//! {"id":2,"answer":"done"}
//! {"machine":"tiger","event":"state","state":"off"}
//! ```
//!
//! `hello` comes first, and once. Every request gets exactly one answer with its
//! number, and answers can come in another order. A machine has the name of its
//! folder. The answer `picture` is followed by its pixels, which are no line.
//!
//! Nobody checks whether it is true what `for` says. All callers are programs of the
//! same user, who could also change the files of the machines.

use crate::{
    Abilities, Condition, Forward, Input, Layout, Network, Openness, Processor, RealDiskState,
    StartFrom, System,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use vblub_control::{ErrorKind, MachineState, Refusal, Usage, parse_fields};

/// Raised with every change that an older side would misunderstand
pub const PROTOCOL: u32 = 1;

/// The name of a folder is never longer.
const MAX_NAME: usize = 255;

/// For whom a program asks
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Caller {
    Person,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "kebab-case")]
pub enum Request {
    Hello {
        protocol: u32,
        /// For people
        program: String,
        #[serde(rename = "for")]
        caller: Caller,
    },
    /// Those that are on
    Machines,
    /// Those of the library, also if they are off
    AllMachines,
    /// Sends all [`Event`]s of a machine from now on, or of all without a name. The
    /// machine need not be on.
    Follow,
    /// Starts a machine, or continues it if it was saved. The answer comes when it
    /// runs.
    Start {
        /// Not for a machine that was saved
        #[serde(default, skip_serializing_if = "StartFrom::is_usual")]
        from: StartFrom,
    },
    Pause,
    Resume,
    Reset,
    /// Presses the power button. The system may then ask on its screen.
    ShutDown,
    /// Saves the machine and switches it off.
    Suspend,
    /// What the guest has not written is lost.
    PowerOff,
    /// Takes a snapshot, with the memory if the machine is on or was saved. One that is
    /// on stands still meanwhile, and connections of the guest to other computers break.
    Snapshot {
        name: String,
    },
    /// What the machine has now is kept as a snapshot. Only for one that is off or saved
    GoBack {
        snapshot: String,
    },
    /// The settings and the snapshots of a machine
    Describe,
    /// Only for a machine that is off
    ChangeSettings(Change),
    /// Makes a machine with an empty disk.
    CreateMachine(New),
    /// Makes a machine with the disks and the settings of this one, which has to be off.
    /// It gets neither its forwarded ports nor what it sees of this computer.
    CopyMachine {
        name: String,
    },
    /// Moves a machine that is off to the trash.
    DeleteMachine,
    /// Destroys what is in there for good.
    EmptyTrash {
        /// How many things the caller believes are in there. Otherwise, nothing happens.
        count: usize,
    },
    /// Like the requests of the same name to a machine
    Key {
        usage: u8,
        pressed: bool,
    },
    /// Only keys and buttons that this caller holds
    ReleaseKeys,
    MovePointer {
        x: u16,
        y: u16,
    },
    MovePointerBy {
        x: i16,
        y: i16,
    },
    PointerButton {
        button: u8,
        pressed: bool,
    },
    Scroll {
        steps: i8,
    },
    /// Types a text. The answer comes when that has begun, and the event `typed` at
    /// the end. It stops if the caller goes away.
    Type {
        text: String,
        #[serde(default)]
        layout: Layout,
    },
    StopTyping,
    /// Whether the speakers stay silent while the guest plays on. Counts until the
    /// machine ends. An error if it does not use the speakers
    Mute {
        muted: bool,
    },
    Serial {
        text: String,
    },
    /// Without a path, the drive gets empty.
    ChangeDisc {
        #[serde(default)]
        path: Option<String>,
    },
    /// Every access of the guest to its real disk fails from now on. An error unless
    /// something is wrong with that
    GoOnWithoutRealDisk,
    /// Those in the folder of discs and ROMs that the person chose
    Discs,
    /// Puts one of [`Request::Discs`] into the drive, also of a machine that is off.
    /// Without a name, the drive gets empty.
    InsertDisc {
        #[serde(default)]
        name: Option<String>,
    },
    /// What is on the screen now. One at a time: the next one is refused until all
    /// of the last one was sent.
    Picture,
    /// Somebody changed the files of the library, or what vBlub allows.
    LookAgain,
    #[serde(other, skip_serializing)]
    Unknown,
}

impl Request {
    /// Whether it means one machine
    pub fn is_for_machine(&self) -> bool {
        !matches!(
            self,
            Self::Hello { .. }
                | Self::Machines
                | Self::AllMachines
                | Self::Follow
                | Self::CreateMachine(_)
                | Self::EmptyTrash { .. }
                | Self::LookAgain
                | Self::Unknown
        )
    }

    /// What a person does at the machine, except releasing everything
    pub(crate) fn input(&self) -> Option<Input> {
        Some(match *self {
            Self::Key { usage, pressed } => Input::Key { usage, pressed },
            Self::MovePointer { x, y } => Input::MovePointer { x, y },
            Self::MovePointerBy { x, y } => Input::MovePointerBy { x, y },
            Self::PointerButton { button, pressed } => Input::PointerButton { button, pressed },
            Self::Scroll { steps } => Input::Scroll { steps },
            _ => return None,
        })
    }
}

/// What to change. Everything else stays as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Change {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Megabytes
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processor: Option<Processor>,
    /// Only for the networks nat, which this is, and isolated
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internet: Option<bool>,
    /// Instead of all that there are
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwards: Option<Vec<Forward>>,
    /// Whether other computers in the network at home can use them, too
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    /// The new size of the first hard disk in GB, or that of a new one if there is none
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub second_disk: Option<u32>,
}

/// A new machine. What is missing is as the window proposes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct New {
    pub name: String,
    pub system: System,
    /// Megabytes
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processor: Option<Processor>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internet: bool,
    /// Gigabytes
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<u32>,
    /// One of [`Request::Discs`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc: Option<String>,
}

impl std::fmt::Display for Change {
    /// For the list of what assistants did
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let on = |on: bool| if on { "on" } else { "off" };
        let ports = |ports: &Vec<Forward>| {
            let ports: Vec<_> = ports.iter().map(ToString::to_string).collect();
            match ports.is_empty() {
                true => "none".into(),
                false => ports.join(" "),
            }
        };
        let parts = [
            self.memory.map(|size| format!("memory {size} MB")),
            self.processor
                .map(|one| format!("processor {}", one.name())),
            self.internet
                .map(|internet| format!("internet {}", on(internet))),
            self.open
                .map(|open| format!("open to the home network {}", on(open))),
            self.disk.map(|size| format!("disk {size} GB")),
            self.second_disk
                .map(|size| format!("second disk {size} GB")),
            self.name.as_ref().map(|name| format!("name {name:?}")),
            // The longest one last
            self.forwards
                .as_ref()
                .map(|all| format!("ports {}", ports(all))),
        ];
        let parts: Vec<_> = parts.into_iter().flatten().collect();
        f.write_str(&parts.join(", "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RequestMessage {
    /// Chosen by the caller, and repeated in the answer
    pub id: u64,
    /// The name of its folder
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct MachineInfo {
    /// The name of its folder
    pub machine: String,
    /// For people
    pub name: String,
    /// None while it starts
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<MachineState>,
    /// None until it was measured, and while it does not run
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    pub openness: Openness,
    /// None for a machine that does not use the speakers
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    /// None for a machine without one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_disk: Option<RealDiskState>,
    /// Width and height, 0 if the screen is off
    pub picture: [u32; 2],
    /// Whether the guest understands `move-pointer-by`, and not `move-pointer`
    pub relative: bool,
}

/// A machine of the library, as its files say
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownMachine {
    /// The name of its folder
    pub machine: String,
    /// For people
    pub name: String,
    pub system: System,
    pub condition: Condition,
    /// It never runs, but there can be copies of it.
    pub template: bool,
    /// What the caller may do with it, if that is an assistant
    pub may: Abilities,
}

/// The settings that [`Change`] is about, and some that explain why it fails. Without
/// any path
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct KnownSettings {
    pub name: String,
    pub system: System,
    /// The person has to unlock it before anything changes.
    pub locked: bool,
    /// Megabytes
    pub memory: u32,
    pub processor: Processor,
    pub network: Network,
    pub forwards: Vec<Forward>,
    /// Whether they are meant for other computers in the network at home, too
    pub open: bool,
    /// The bytes that the guest sees. None if there is no disk, or if nobody can tell
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_disk: Option<u64>,
    /// The name of the file in the drive, without its folder
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct KnownSnapshot {
    pub name: String,
    /// Seconds since 1970
    pub time: u64,
    /// The machine goes on exactly there.
    pub has_memory: bool,
    /// Nobody asked for it, so it can go by itself.
    pub is_automatic: bool,
}

/// The image of a CD or DVD
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownDisc {
    pub name: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "kebab-case")]
pub enum Answer {
    Done,
    Hello {
        protocol: u32,
        program: String,
        /// Where the machines are. Assistants do not learn it: the path has the
        /// name of the user in it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        library: Option<String>,
        /// Whether it also starts machines for others, as an open window does
        #[serde(default)]
        starts: bool,
    },
    Machines {
        machines: Vec<MachineInfo>,
    },
    AllMachines {
        machines: Vec<KnownMachine>,
        /// How many others there are that the caller may not use, or whose settings are
        /// damaged
        others: usize,
    },
    /// Without what the caller may not know
    Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<KnownSettings>,
        /// From the oldest to the newest
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshots: Option<Vec<KnownSnapshot>>,
    },
    WentBack {
        /// False if the machine was like that already
        changed: bool,
        /// The snapshot of what there was before, if there was none already
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept: Option<String>,
        /// The memory of the snapshot could not be used, so the machine starts anew.
        #[serde(rename = "only-disks")]
        only_disks: bool,
    },
    Created {
        /// The name of its folder
        machine: String,
    },
    Discs {
        discs: Vec<KnownDisc>,
        /// How many did not fit in here
        others: usize,
    },
    /// So many `bytes` follow this line at once: red, green and blue of each pixel,
    /// row by row from the top.
    Picture {
        width: u32,
        height: u32,
        bytes: usize,
    },
    Error {
        kind: ErrorKind,
        /// For people
        message: String,
    },
    #[serde(other, skip_serializing)]
    Unknown,
}

/// What happens to machines
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    /// It is being started.
    Begun {
        name: String,
        /// Whether changes of the last time were discarded now
        discarded: bool,
    },
    State {
        state: MachineState,
    },
    /// The machine is free. The problem says what went wrong, if anything did.
    Ended {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    Openness {
        openness: Openness,
    },
    /// Comes at the start of a machine that uses the speakers, and at each change
    Muted {
        muted: bool,
    },
    DiscChanged,
    /// Comes at the start of a machine with a real disk, and at each change
    RealDisk {
        state: RealDiskState,
        /// Its name and size, for people. The name comes from the disk.
        disk: String,
        /// For people
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// These are like the events of a machine to its manager.
    Restarted,
    Usage(Usage),
    PictureSize {
        width: u32,
        height: u32,
    },
    PointerKind {
        relative: bool,
    },
    Typed {
        left: usize,
    },
    Serial {
        port: u8,
        text: String,
    },
    Error {
        message: String,
    },
    /// Without a machine: all of them are being saved, and nothing else is possible.
    Closing,
    /// The same: that was cancelled.
    GoingOn,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Everything that comes from the program with the machines
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HostMessage {
    Answer {
        /// None if the number of the request could not be read
        id: Option<u64>,
        #[serde(flatten)]
        answer: Answer,
    },
    Event {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        #[serde(flatten)]
        event: Event,
    },
}

/// Reads a request, and refuses what is wrong with every machine.
pub fn parse_request(line: &[u8]) -> Result<RequestMessage, Refusal> {
    let (id, mut fields) = parse_fields(line)?;
    let refuse = |kind, message: String| Refusal {
        id: Some(id),
        kind,
        message,
    };
    let invalid = |message: &str| refuse(ErrorKind::Invalid, message.into());
    let machine = match fields.remove("machine") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if name.len() <= MAX_NAME => Some(name),
        Some(_) => return Err(invalid("\"machine\" is not the name of a folder")),
    };
    let request = Request::deserialize(Value::Object(fields));
    let request = request.map_err(|error| invalid(&error.to_string()))?;
    match &request {
        Request::Unknown => {
            let message = "this version does not know the request".into();
            return Err(refuse(ErrorKind::UnknownRequest, message));
        }
        request if request.is_for_machine() && machine.is_none() => {
            return Err(invalid("\"machine\" is missing"));
        }
        Request::CreateMachine(_) | Request::EmptyTrash { .. } if machine.is_some() => {
            return Err(invalid("this is about no machine that there is"));
        }
        Request::PointerButton { button: 3.., .. } => {
            return Err(invalid("there are the buttons 0 to 2"));
        }
        Request::ChangeDisc { path: Some(path) } if !Path::new(path).is_absolute() => {
            return Err(invalid("the path of the disc is not complete"));
        }
        Request::ChangeSettings(change) if *change == Change::default() => {
            return Err(invalid("there is nothing to change"));
        }
        _ => {}
    }
    Ok(RequestMessage {
        id,
        machine,
        request,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_control::to_line;

    #[test]
    fn requests_have_the_documented_form() {
        let hello = Request::Hello {
            protocol: 1,
            program: "x".into(),
            caller: Caller::Person,
        };
        let line = |line: &str, id, machine: Option<&str>, request: Request| {
            let message = parse_request(line.as_bytes()).unwrap();
            let expected = RequestMessage {
                id,
                machine: machine.map(String::from),
                request,
            };
            assert_eq!(message, expected);
            let again = to_line(&message).unwrap();
            assert_eq!(parse_request(&again).unwrap(), expected);
        };
        line(
            r#"{"id":1,"request":"hello","protocol":1,"program":"x","for":"person","new":2}"#,
            1,
            None,
            hello,
        );
        line(
            r#"{"machine":"a","request":"suspend","id":2}"#,
            2,
            Some("a"),
            Request::Suspend,
        );
        line(
            r#"{"machine":"a","request":"type","id":2,"text":"ä","layout":"german"}"#,
            2,
            Some("a"),
            Request::Type {
                text: "ä".into(),
                layout: Layout::German,
            },
        );
        line(
            r#"{"machine":"a","request":"mute","id":2,"muted":true}"#,
            2,
            Some("a"),
            Request::Mute { muted: true },
        );
        line(r#"{"id":3,"request":"follow"}"#, 3, None, Request::Follow);
        line(
            r#"{"machine":"a","request":"change-settings","id":2,"memory":512,"second-disk":9}"#,
            2,
            Some("a"),
            Request::ChangeSettings(Change {
                memory: Some(512),
                second_disk: Some(9),
                ..Change::default()
            }),
        );
        for (text, from) in [
            (
                r#"{"id":4,"request":"start","machine":"a"}"#,
                StartFrom::Usual,
            ),
            (
                r#"{"id":4,"request":"start","machine":"a","from":"disc"}"#,
                StartFrom::Disc,
            ),
        ] {
            line(text, 4, Some("a"), Request::Start { from });
        }
    }

    #[test]
    fn wrong_requests_are_refused() {
        let long = format!(
            r#"{{"id":1,"request":"pause","machine":"{}"}}"#,
            "a".repeat(256)
        );
        for (line, id, kind) in [
            ("", None, ErrorKind::Malformed),
            ("[1]", None, ErrorKind::Malformed),
            (r#"{"request":"machines"}"#, None, ErrorKind::Malformed),
            (r#"{"id":1}"#, Some(1), ErrorKind::Malformed),
            (
                r#"{"id":1,"request":"save","path":"/x"}"#,
                Some(1),
                ErrorKind::UnknownRequest,
            ),
            (
                r#"{"id":1,"request":"share-picture","folder":"/x"}"#,
                Some(1),
                ErrorKind::UnknownRequest,
            ),
            (r#"{"id":1,"request":"pause"}"#, Some(1), ErrorKind::Invalid),
            (
                r#"{"id":1,"request":"pause","machine":7}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            (&long, Some(1), ErrorKind::Invalid),
            (
                r#"{"id":1,"request":"start","machine":"a","from":"stick"}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            (
                r#"{"id":1,"request":"hello","protocol":1,"program":"x"}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            (
                r#"{"id":1,"request":"hello","protocol":1,"program":"x","for":"me"}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            (
                r#"{"id":1,"request":"key","machine":"a","usage":256,"pressed":true}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            (
                r#"{"id":1,"request":"pointer-button","machine":"a","button":3,"pressed":true}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            (
                r#"{"id":1,"request":"change-disc","machine":"a","path":"disc.iso"}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            (
                r#"{"id":1,"request":"change-settings","machine":"a"}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
            // Nobody may believe that it did something.
            (
                r#"{"id":1,"request":"change-settings","machine":"a","memory":64,"firmware":"/x"}"#,
                Some(1),
                ErrorKind::Invalid,
            ),
        ] {
            let refusal = parse_request(line.as_bytes()).unwrap_err();
            assert_eq!((refusal.id, refusal.kind), (id, kind), "{line}");
        }
    }

    #[test]
    fn messages_survive_their_lines() {
        let machine = MachineInfo {
            machine: "a".into(),
            name: "A".into(),
            state: Some(MachineState::Running),
            usage: Some(Usage::default()),
            openness: Openness::StillOpen("why".into()),
            muted: Some(true),
            real_disk: Some(RealDiskState::GivenUp),
            picture: [640, 480],
            relative: true,
        };
        let answer = |answer| HostMessage::Answer {
            id: Some(1),
            answer,
        };
        let event = |event| HostMessage::Event {
            machine: Some("a".into()),
            event,
        };
        for message in [
            answer(Answer::Done),
            answer(Answer::Machines {
                machines: vec![machine],
            }),
            answer(Answer::Error {
                kind: ErrorKind::NotAllowed,
                message: "no".into(),
            }),
            event(Event::Ended { problem: None }),
            event(Event::Usage(Usage::default())),
            event(Event::Openness {
                openness: Openness::Closed,
            }),
            event(Event::Muted { muted: false }),
            HostMessage::Event {
                machine: None,
                event: Event::Closing,
            },
        ] {
            let line = to_line(&message).unwrap();
            assert_eq!(
                serde_json::from_slice::<HostMessage>(&line).unwrap(),
                message
            );
        }
        // Of a newer version
        let new = br#"{"machine":"a","event":"smells","of":"smoke"}"#;
        let new: HostMessage = serde_json::from_slice(new).unwrap();
        assert_eq!(new, event(Event::Unknown));
    }
}
