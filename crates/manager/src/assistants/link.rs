//! The connections of the server for assistants with the programs that have machines.
//! They last for one call of a tool. So whatever goes wrong meanwhile, the other side
//! sees the end of the connection, and releases every key.

use crate::{
    api::{Answer, Caller, Event, HostMessage, MachineInfo, PROTOCOL, Request, RequestMessage},
    running::{MAX_PICTURE, Picture},
};
use std::{
    io::{BufReader, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_control::{ErrorKind, Line, local, read_line, to_line};
use vblub_mcp::Stop;

/// For what needs no machine
const PATIENCE: Duration = Duration::from_secs(15);
/// How soon somebody notices that nobody waits any more
const TIME_PER_LOOK: Duration = Duration::from_millis(50);
/// After that, it asks again to hear of a machine. If the switches were read a moment
/// before the first time, the program forgets it.
const TIME_TO_ASK_AGAIN: Duration = Duration::from_secs(5);
/// Messages that nobody has looked at. The other side waits then.
const MAX_UNREAD: usize = 64;

/// Until when a call may take, and whether somebody still waits for it
pub(super) struct Limit<'a> {
    pub until: Instant,
    pub stop: &'a Stop,
}

impl Limit<'_> {
    pub fn is_over(&self) -> bool {
        self.stop.is_set() || Instant::now() >= self.until
    }

    /// Waits, but not longer than the limit. False if it is over
    pub fn wait(&self, time: Duration) -> bool {
        let left = self.until.saturating_duration_since(Instant::now());
        !self.stop.wait(time.min(left)) && time <= left
    }
}

/// Why there is no answer
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    Refused(ErrorKind, String),
    /// The other program is gone or sent nonsense. What it was asked last can have
    /// happened.
    Broken,
    /// The same, because the limit is over
    Late,
}

enum Message {
    Host(HostMessage),
    Picture(u64, Picture),
}

/// A connection with one program that has machines
pub(super) struct Link {
    writer: local::Connection,
    messages: Receiver<Message>,
    /// The request for a picture that has no answer yet, or 0
    wanted: Arc<AtomicU64>,
    next: u64,
    /// Whether it also starts machines, as an open window does
    pub starts: bool,
    /// Those that are on there and that assistants may use
    pub machines: Vec<MachineInfo>,
    /// How many keys were left when the last text ended
    typed: Option<usize>,
}

impl Drop for Link {
    fn drop(&mut self) {
        // Its thread ends with this, too.
        self.writer.close();
    }
}

/// Everybody who has machines, those that can start some first. The texts are why some
/// of them did not let us in.
pub(super) fn meet(
    folder: &Path,
    program: &str,
    limit: &Limit,
) -> Result<(Vec<Link>, Vec<String>), String> {
    let mut links = vec![];
    let mut problems = vec![];
    for found in local::connect(folder)? {
        let link = found.connection.map(|connection| {
            let limit = Limit {
                until: limit.until.min(Instant::now() + PATIENCE),
                ..*limit
            };
            Link::meet(connection, program, &limit)
        });
        match link {
            Ok(Ok(link)) => links.push(link),
            // It has just ended.
            Ok(Err(Trouble::Broken)) => {}
            Ok(Err(Trouble::Late)) => problems.push("vBlub does not answer".into()),
            Ok(Err(Trouble::Refused(_, reason))) => problems.push(reason),
            // It can have a path in it.
            Err(_) => problems.push("a program of vBlub cannot be reached".into()),
        }
    }
    links.sort_by_key(|link| !link.starts);
    Ok((links, problems))
}

impl Link {
    fn meet(connection: local::Connection, program: &str, limit: &Limit) -> Result<Self, Trouble> {
        let broken = |_| Trouble::Broken;
        let writer = connection.clone();
        let (sender, messages) = mpsc::sync_channel(MAX_UNREAD);
        let wanted = Arc::<AtomicU64>::default();
        let its_wanted = wanted.clone();
        let read = move || {
            let its_connection = connection.clone();
            read_all(connection, &its_wanted, &sender);
            // They wait for it, so that we do not miss anything.
            its_connection.close();
        };
        let thread = thread::Builder::new().name("assistant link".into());
        thread.spawn(read).map_err(broken)?;
        let mut link = Self {
            writer,
            messages,
            wanted,
            next: 1,
            starts: false,
            machines: vec![],
            typed: None,
        };
        let hello = Request::Hello {
            protocol: PROTOCOL,
            program: program.into(),
            // There is no way to say anything else here.
            caller: Caller::Assistant,
        };
        if let Answer::Hello { starts, .. } = link.ask(None, hello, limit)? {
            link.starts = starts;
        }
        link.look(limit)?;
        Ok(link)
    }

    /// Finds out which machines are on.
    pub fn look(&mut self, limit: &Limit) -> Result<(), Trouble> {
        if let Answer::Machines { machines } = self.ask(None, Request::Machines, limit)? {
            self.machines = machines;
        }
        Ok(())
    }

    pub fn machine(&self, id: &str) -> Option<&MachineInfo> {
        self.machines.iter().find(|one| one.machine == id)
    }

    fn send(&mut self, machine: Option<&str>, request: Request) -> u64 {
        let id = self.next;
        self.next += 1;
        let message = RequestMessage {
            id,
            machine: machine.map(String::from),
            request,
        };
        let line = to_line(&message).expect("texts and numbers");
        // If it is gone, it may still have said why, and then comes the end.
        _ = self.writer.write_all(&line);
        id
    }

    fn next(&mut self, limit: &Limit) -> Result<Message, Trouble> {
        loop {
            // Also if there is always one more message.
            if limit.is_over() {
                return Err(Trouble::Late);
            }
            match self.messages.recv_timeout(TIME_PER_LOOK) {
                Ok(message) => {
                    if let Message::Host(HostMessage::Event {
                        event: Event::Typed { left },
                        ..
                    }) = message
                    {
                        self.typed = Some(left);
                    }
                    return Ok(message);
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Trouble::Broken),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    pub fn ask(
        &mut self,
        machine: Option<&str>,
        request: Request,
        limit: &Limit,
    ) -> Result<Answer, Trouble> {
        let number = self.send(machine, request);
        loop {
            if let Message::Host(HostMessage::Answer { id, answer }) = self.next(limit)?
                // Without a number, it means the last one: there is no other.
                && id.is_none_or(|id| id == number)
            {
                return match answer {
                    Answer::Error { kind, message } => Err(Trouble::Refused(kind, message)),
                    answer => Ok(answer),
                };
            }
        }
    }

    pub fn picture(&mut self, machine: &str, limit: &Limit) -> Result<Picture, Trouble> {
        // Before it is sent, because the answer can be there at once.
        self.wanted.store(self.next, Ordering::SeqCst);
        let number = self.send(Some(machine), Request::Picture);
        loop {
            match self.next(limit)? {
                Message::Picture(id, picture) if id == number => return Ok(picture),
                Message::Host(HostMessage::Answer {
                    id: Some(id),
                    answer: Answer::Error { kind, message },
                }) if id == number => return Err(Trouble::Refused(kind, message)),
                _ => {}
            }
        }
    }

    /// Types a text, and waits for its end. Returns how many keys are left if somebody
    /// stopped it. Needs [`Request::Follow`] before.
    pub fn type_text(
        &mut self,
        machine: &str,
        request: Request,
        limit: &Limit,
    ) -> Result<usize, Trouble> {
        self.typed = None;
        self.ask(Some(machine), request, limit)?;
        // A short text can have ended before the answer.
        loop {
            if let Some(left) = self.typed.take() {
                return Ok(left);
            }
            let soon = Limit {
                until: limit.until.min(Instant::now() + TIME_TO_ASK_AGAIN),
                ..*limit
            };
            match self.next(&soon) {
                Err(Trouble::Late) if !limit.is_over() => {
                    self.send(Some(machine), Request::Follow);
                }
                Ok(Message::Host(HostMessage::Event {
                    event: Event::Ended { .. },
                    ..
                })) => return Err(Trouble::Broken),
                // Such as when it was switched off meanwhile
                Ok(Message::Host(HostMessage::Answer {
                    answer: Answer::Error { kind, message },
                    ..
                })) => return Err(Trouble::Refused(kind, message)),
                result => _ = result?,
            }
        }
    }
}

/// Reads until the end, or something that is no message, or a picture that nobody asked
/// for: many of them would need a lot of memory.
fn read_all(connection: local::Connection, wanted: &AtomicU64, sender: &SyncSender<Message>) {
    let mut reader = BufReader::new(connection);
    while let Ok(Line::Complete(line)) = read_line(&mut reader) {
        let Ok(message) = serde_json::from_slice(&line) else {
            return;
        };
        let message = match message {
            HostMessage::Answer {
                id: Some(id),
                answer:
                    Answer::Picture {
                        width,
                        height,
                        bytes,
                    },
            } => {
                let expected = u64::from(width) * u64::from(height) * 3;
                let is_wanted = id != 0 && wanted.swap(0, Ordering::SeqCst) == id;
                if !is_wanted || bytes as u64 != expected || expected > MAX_PICTURE {
                    return;
                }
                let mut pixels = vec![0; bytes];
                if reader.read_exact(&mut pixels).is_err() {
                    return;
                }
                Message::Picture(
                    id,
                    Picture {
                        width,
                        height,
                        pixels,
                    },
                )
            }
            message => Message::Host(message),
        };
        if sender.send(message).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Layout;
    use vblub_control::local::Listener;

    /// A program that forgets the first time that somebody wants to hear of a machine
    fn forgetful(listener: &Listener) {
        let mut writer = listener.accept().unwrap().unwrap();
        let mut reader = BufReader::new(writer.clone());
        let mut follows = 0;
        while let Ok(Line::Complete(line)) = read_line(&mut reader) {
            let message: serde_json::Value = serde_json::from_slice(&line).unwrap();
            let answer = match message["request"].as_str() {
                Some("machines") => Answer::Machines { machines: vec![] },
                _ => Answer::Done,
            };
            let id = message["id"].as_u64();
            let mut send = |message| _ = writer.write_all(&to_line(&message).unwrap());
            send(HostMessage::Answer { id, answer });
            follows += usize::from(message["request"] == "follow");
            if follows == 2 {
                let event = Event::Typed { left: 0 };
                let machine = Some("one".into());
                send(HostMessage::Event { machine, event });
            }
        }
    }

    #[test]
    fn it_asks_again_to_hear_of_a_text() {
        let folder = std::env::temp_dir().join(format!("vb-link-{}", std::process::id()));
        let listener = Listener::open(&folder).unwrap();
        let host = thread::spawn(move || forgetful(&listener));
        let stop = Stop::default();
        let limit = Limit {
            until: Instant::now() + Duration::from_secs(40),
            stop: &stop,
        };
        let (mut links, problems) = meet(&folder, "Test", &limit).unwrap();
        assert_eq!(problems, [""; 0]);
        let mut link = links.pop().unwrap();
        link.ask(Some("one"), Request::Follow, &limit).unwrap();
        let text = Request::Type {
            text: "a".into(),
            layout: Layout::Us,
        };
        assert_eq!(link.type_text("one", text, &limit), Ok(0));
        drop(link);
        host.join().unwrap();
        _ = std::fs::remove_dir_all(&folder);
    }

    /// Another program at the other end, which does whatever it wants with a request
    fn strange(
        name: &str,
        answer: impl Fn(&mut local::Connection, &serde_json::Value) + Send + 'static,
    ) -> (std::path::PathBuf, Link) {
        let folder = std::env::temp_dir().join(format!("vb-{name}-{}", std::process::id()));
        let listener = Listener::open(&folder).unwrap();
        thread::spawn(move || {
            let mut writer = listener.accept().unwrap().unwrap();
            let mut reader = BufReader::new(writer.clone());
            while let Ok(Line::Complete(line)) = read_line(&mut reader) {
                let message: serde_json::Value = serde_json::from_slice(&line).unwrap();
                match message["request"].as_str() {
                    Some("hello" | "machines") => {
                        let id = message["id"].as_u64();
                        let answer = Answer::Done;
                        let line = to_line(&HostMessage::Answer { id, answer }).unwrap();
                        _ = writer.write_all(&line);
                    }
                    _ => answer(&mut writer, &message),
                }
            }
        });
        let stop = Stop::default();
        let limit = Limit {
            until: Instant::now() + PATIENCE,
            stop: &stop,
        };
        let (mut links, _) = meet(&folder, "Test", &limit).unwrap();
        (folder, links.pop().unwrap())
    }

    #[test]
    fn many_messages_do_not_change_the_limit() {
        let (folder, mut link) = strange("flood", |_, _| {});
        let (sender, messages) = mpsc::sync_channel(1);
        link.messages = messages;
        let (event, machine) = (Event::GoingOn, None);
        let message = Message::Host(HostMessage::Event { machine, event });
        // There is always one more.
        sender.send(message).unwrap();
        let stop = Stop::default();
        let limit = Limit {
            until: Instant::now(),
            stop: &stop,
        };
        assert_eq!(link.next(&limit).err(), Some(Trouble::Late));
        _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn unwanted_pictures_end_it() {
        let (folder, mut link) = strange("pictures", |writer, message| {
            let answer = Answer::Picture {
                width: 1,
                height: 1,
                bytes: 3,
            };
            let id = message["id"].as_u64();
            let mut picture = to_line(&HostMessage::Answer { id, answer }).unwrap();
            picture.extend([1, 2, 3]);
            // One more than anybody asked for
            _ = writer.write_all(&picture.repeat(2));
        });
        let stop = Stop::default();
        let limit = Limit {
            until: Instant::now() + PATIENCE,
            stop: &stop,
        };
        assert_eq!(link.picture("one", &limit).unwrap().pixels, [1, 2, 3]);
        assert_eq!(link.next(&limit).err(), Some(Trouble::Broken));
        _ = std::fs::remove_dir_all(&folder);
    }
}
