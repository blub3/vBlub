//! Machines that other programs of the user have, such as an open window; see
//! [`crate::api`] for what they are asked.

use crate::{
    Layout, Openness, StartFrom,
    api::{Answer, Caller, Event, HostMessage, MachineInfo, PROTOCOL, Request, RequestMessage},
    running::MAX_PICTURE,
};
use std::{
    fs::{self, File},
    io::{self, BufReader, ErrorKind as Trouble, Read, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use vblub_control::{Line, local, read_line, to_line};

/// For what needs no machine. A program that does not answer in this time hangs.
const PATIENCE: Duration = Duration::from_secs(5);
/// Longer than a machine may take to say that its ports are closed
const TIME_TO_CLOSE: Duration = Duration::from_secs(15);
const TIME_PER_LOOK: Duration = Duration::from_millis(100);

const NO_ANSWER: &str = "the program that runs the machine ended before it answered, so nobody knows whether it was done";

/// One of the programs
struct Other {
    reader: BufReader<local::Connection>,
    writer: local::Connection,
    next: u64,
    /// Whether its machines are in the same folder as ours
    is_same_library: bool,
    starts: bool,
    machines: Vec<MachineInfo>,
}

impl Other {
    /// None if it has just ended.
    fn meet(
        connection: local::Connection,
        library: &Path,
        program: &str,
    ) -> Result<Option<Self>, String> {
        let writer = connection.clone();
        let mut other = Self {
            reader: BufReader::new(connection),
            writer,
            next: 1,
            is_same_library: false,
            starts: false,
            machines: vec![],
        };
        let hello = Request::Hello {
            protocol: PROTOCOL,
            program: program.into(),
            caller: Caller::Person,
        };
        let Some(answer) = other.try_ask(None, hello, Some(PATIENCE))? else {
            return Ok(None);
        };
        if let Answer::Hello {
            library: Some(theirs),
            starts,
            ..
        } = answer
        {
            let real = |path: &Path| fs::canonicalize(path).ok();
            other.is_same_library =
                real(library).is_some_and(|own| real(Path::new(&theirs)) == Some(own));
            other.starts = starts;
        }
        Ok(other.look()?.then_some(other))
    }

    /// Finds out which machines it has now. False if it has just ended.
    fn look(&mut self) -> Result<bool, String> {
        let answer = self.try_ask(None, Request::Machines, Some(PATIENCE))?;
        let is_there = answer.is_some();
        if let Some(Answer::Machines { machines }) = answer {
            self.machines = machines;
        }
        Ok(is_there)
    }

    /// Returns its number, or None if nobody is there any more.
    fn send(&mut self, machine: Option<&str>, request: Request) -> Option<u64> {
        let id = self.next;
        self.next += 1;
        let message = RequestMessage {
            id,
            machine: machine.map(String::from),
            request,
        };
        let line = to_line(&message).expect("texts and numbers");
        self.writer.write_all(&line).ok().map(|()| id)
    }

    /// None at the end
    fn read(&mut self) -> Result<Option<HostMessage>, String> {
        match read_line(&mut self.reader) {
            Ok(Line::Complete(line)) => serde_json::from_slice(&line)
                .map(Some)
                .map_err(|_| "the other program sent something else than an answer".into()),
            Ok(Line::TooLong) => Err("the other program sent a line that is too long".into()),
            Err(error) if matches!(error.kind(), Trouble::WouldBlock | Trouble::TimedOut) => {
                Err("the other program does not answer".into())
            }
            Ok(Line::End) | Err(_) => {
                // They wait for it, so that we do not miss anything.
                self.writer.close();
                Ok(None)
            }
        }
    }

    /// Reads until the answer to this request. None at the end
    fn answer_to(&mut self, id: u64) -> Result<Option<Answer>, String> {
        loop {
            match self.read()? {
                None => return Ok(None),
                // Without a number, it means the last one: there is no other.
                Some(HostMessage::Answer { id: given, answer })
                    if given.is_none_or(|given| given == id) =>
                {
                    return match answer {
                        Answer::Error { message, .. } => Err(message),
                        answer => Ok(Some(answer)),
                    };
                }
                Some(_) => {}
            }
        }
    }

    fn try_ask(
        &mut self,
        machine: Option<&str>,
        request: Request,
        time: Option<Duration>,
    ) -> Result<Option<Answer>, String> {
        // macOS refuses this once the other end is gone, which reading says, too.
        _ = self.writer.set_read_timeout(time);
        let Some(id) = self.send(machine, request) else {
            // It may have said why.
            return self.answer_to(0);
        };
        self.answer_to(id)
    }

    /// Without a limit in time, because suspending can take long. The other program
    /// has its own limits.
    fn ask(&mut self, machine: &str, request: Request) -> Result<Answer, String> {
        let answer = self.try_ask(Some(machine), request, None)?;
        answer.ok_or_else(|| NO_ANSWER.into())
    }
}

/// All of them at one moment
#[derive(Default)]
pub struct Others {
    all: Vec<Other>,
    /// Why some of them could not be asked
    pub problems: Vec<String>,
}

impl Others {
    /// Asks all that wait in this folder. `library` is where our machines are, and
    /// `program` who we are.
    pub fn find(folder: &Path, library: &Path, program: &str) -> Self {
        let mut others = Self::default();
        let found = match local::connect(folder) {
            Ok(found) => found,
            Err(problem) => {
                others.problems.push(problem);
                return others;
            }
        };
        for one in found {
            let met = one.connection;
            match met.and_then(|connection| Other::meet(connection, library, program)) {
                Ok(other) => others.all.extend(other),
                Err(problem) => others.problems.push(problem),
            }
        }
        others
    }

    /// Those of our library
    pub fn machines(&self) -> impl Iterator<Item = &MachineInfo> {
        let same = self.all.iter().filter(|other| other.is_same_library);
        same.flat_map(|other| &other.machines)
    }

    /// `id` is the name of its folder.
    pub fn machine(&self, id: &str) -> Option<&MachineInfo> {
        self.machines().find(|machine| machine.machine == id)
    }

    fn with(&mut self, id: &str) -> Result<&mut Other, String> {
        let has_it = |other: &&mut Other| {
            other.is_same_library && other.machines.iter().any(|one| one.machine == id)
        };
        let other = self.all.iter_mut().find(has_it);
        other.ok_or_else(|| "no other program runs the machine".into())
    }

    /// Lets a machine do something that is answered with "done".
    pub fn ask(&mut self, id: &str, request: Request) -> Result<(), String> {
        self.with(id)?.ask(id, request).map(|_| ())
    }

    /// Whether one of them starts our machines for others
    pub fn has_window(&self) -> bool {
        let mut all = self.all.iter();
        all.any(|other| other.is_same_library && other.starts)
    }

    /// Lets a program with a window start a machine, or continue a saved one.
    pub fn start(&mut self, id: &str, from: StartFrom) -> Result<(), String> {
        let starts = |other: &&mut Other| other.is_same_library && other.starts;
        let window = self.all.iter_mut().find(starts);
        let window = window.ok_or("there is no open window with these machines")?;
        window.ask(id, Request::Start { from }).map(|_| ())
    }

    /// Types a text and waits for its end, because it stops if we go away. Returns how
    /// many keys are left, if somebody stopped it.
    pub fn type_text(&mut self, id: &str, text: String, layout: Layout) -> Result<usize, String> {
        let other = self.with(id)?;
        other.ask(id, Request::Follow)?;
        let number = other.send(Some(id), Request::Type { text, layout });
        let number = number.ok_or(NO_ANSWER)?;
        // A short text can end before the answer.
        let (mut result, mut has_begun) = (None, false);
        loop {
            match other.read()?.ok_or(NO_ANSWER)? {
                HostMessage::Event { machine, event } if machine.as_deref() == Some(id) => {
                    match event {
                        Event::Typed { left } => result = Some(Ok(left)),
                        Event::Ended { .. } => {
                            let problem = "the machine ended before the text was typed";
                            result.get_or_insert(Err(problem.into()));
                        }
                        _ => {}
                    }
                }
                HostMessage::Answer { id, answer } if id.is_none_or(|id| id == number) => {
                    if let Answer::Error { message, .. } = answer {
                        return Err(message);
                    }
                    has_begun = true;
                }
                _ => {}
            }
            if has_begun && let Some(result) = result.take() {
                return result;
            }
        }
    }

    /// Writes what is on the screen into a new file, in the format PPM.
    pub fn take_picture(&mut self, id: &str, path: &Path) -> Result<(), String> {
        let place = path.display();
        let is_there = || format!("{place} is there already");
        if path.symlink_metadata().is_ok() {
            return Err(is_there());
        }
        let other = self.with(id)?;
        let Answer::Picture {
            width,
            height,
            bytes,
        } = other.ask(id, Request::Picture)?
        else {
            return Err("the other program sent no picture".into());
        };
        let expected = u64::from(width) * u64::from(height) * 3;
        if bytes as u64 != expected || expected > MAX_PICTURE {
            return Err("the other program sent a damaged picture".into());
        }
        let mut data = format!("P6\n{width} {height}\n255\n").into_bytes();
        let start = data.len();
        data.resize(start + bytes, 0);
        let read = other.reader.read_exact(&mut data[start..]);
        read.map_err(|_| "the picture did not come as a whole")?;
        let mut file = File::create_new(path).map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => is_there(),
            _ => format!("cannot create {place}: {error}"),
        })?;
        file.write_all(&data).map_err(|error| {
            _ = fs::remove_file(path);
            format!("cannot write {place}: {error}")
        })
    }

    /// Tells all that files of the library or the settings of vBlub changed. Whoever
    /// does not hear it finds out later.
    pub fn look_again(&mut self) {
        for other in &mut self.all {
            _ = other.try_ask(None, Request::LookAgain, Some(PATIENCE));
        }
    }

    /// Waits until all machines, also those of other libraries, have closed their ports
    /// to the network at home, after that was forbidden. Returns what those say that
    /// were open: [`Openness::Open`] if there was no answer in time.
    pub fn close_to_home(&mut self) -> Vec<(String, Openness)> {
        self.look_again();
        let start = Instant::now();
        let mut results = vec![];
        for other in &mut self.all {
            let was_open = |one: &&MachineInfo| {
                matches!(one.openness, Openness::Open | Openness::StillOpen(_))
            };
            let before: Vec<_> = other.machines.iter().filter(was_open).cloned().collect();
            let is_open = |machines: &[MachineInfo]| {
                let mut now = machines.iter();
                now.any(|one| one.openness == Openness::Open)
            };
            while is_open(&other.machines) && start.elapsed() < TIME_TO_CLOSE {
                // Those of a program that has ended are closed, too.
                match other.look() {
                    Ok(true) => {}
                    Ok(false) => other.machines.clear(),
                    Err(_) => break,
                }
                if is_open(&other.machines) {
                    thread::sleep(TIME_PER_LOOK);
                }
            }
            results.extend(before.into_iter().map(|old| {
                let mut now = other.machines.iter();
                let now = now.find(|now| now.machine == old.machine);
                (
                    old.name,
                    now.map_or(Openness::Closed, |now| now.openness.clone()),
                )
            }));
        }
        results
    }
}
