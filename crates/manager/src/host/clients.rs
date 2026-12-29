//! What other programs of the user may do with the machines, and what they hear.

use super::{
    Asker, Done, Holder, HostNews, Order, Outcome, Reply, Waiting,
    files::{Rights, Work},
    turns::Next,
};
use crate::{
    Command, Input, Openness, Report, StartFrom, Worker,
    api::{Answer, Caller, Event, HostMessage, MachineInfo, PROTOCOL, Request, RequestMessage},
    assistants::{Abilities, Ability, Extras, Look, Permitted},
    client::{ClientId, Door, FromClient, Replaces},
    viewers::{Viewers, Wish},
    worker::PictureAnswer,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::mpsc::Sender,
};
use vblub_control::{ErrorKind, Event as FromMachine, MachineState};

/// Machines that one client can follow by name
const MAX_FOLLOWED: usize = 256;

/// What assistants hear instead of a text with the name of a disk
const DISK_TROUBLE: &str = "something is wrong with the real disk of the machine, and only the \
                            person can help";

type Refused = (ErrorKind, String);

pub(super) struct Machine {
    pub worker: Worker,
    viewers: Viewers,
    info: MachineInfo,
    /// Who waits until it runs
    starter: Option<Asker>,
    /// Whose text is being typed
    typist: Option<Typist>,
    /// Those who asked for a text and have no answer yet. A short one can end before
    /// that.
    asking: VecDeque<Typist>,
    /// What is pressed, and by whom
    held: BTreeSet<(Holding, Held)>,
}

impl Machine {
    pub fn new(
        worker: Worker,
        viewers: Viewers,
        id: String,
        name: String,
        starter: Option<Asker>,
    ) -> Self {
        let info = MachineInfo {
            machine: id,
            name,
            state: None,
            usage: None,
            openness: Openness::default(),
            muted: None,
            real_disk: None,
            picture: [0; 2],
            relative: false,
        };
        Self {
            worker,
            viewers,
            info,
            starter,
            typist: None,
            asking: VecDeque::new(),
            held: BTreeSet::new(),
        }
    }

    fn runs(&self) -> bool {
        self.info.state == Some(MachineState::Running)
    }

    /// Takes note of what clients can ask for.
    fn note(&mut self, event: &Event) {
        match event {
            Event::State { state } => {
                self.info.state = Some(*state);
                if !self.runs() {
                    self.info.usage = None;
                    // Its keys are released then, and it would get none now.
                    self.held.clear();
                }
            }
            Event::Usage(usage) if self.runs() => self.info.usage = Some(*usage),
            Event::Openness { openness } => self.info.openness = openness.clone(),
            Event::Muted { muted } => self.info.muted = Some(*muted),
            Event::RealDisk { state, .. } => self.info.real_disk = Some(*state),
            Event::PictureSize { width, height } => self.info.picture = [*width, *height],
            Event::PointerKind { relative } => self.info.relative = *relative,
            Event::Typed { .. } => self.typist = None,
            _ => {}
        }
    }

    /// Takes note of what somebody presses and releases.
    pub fn note_input(&mut self, who: Holding, input: Input) {
        if let Some((held, pressed)) = Held::of(input) {
            if pressed && self.runs() {
                self.held.insert((who, held));
            } else {
                self.held.remove(&(who, held));
            }
        } else if input == Input::ReleaseKeys {
            self.held.clear();
        }
    }

    /// Releases what a client holds, except what somebody else holds, too.
    fn release(&mut self, client: ClientId) {
        let is_theirs = |(who, _): &(Holding, Held)| *who == Holding::Client(client);
        let all: Vec<_> = self.held.extract_if(.., is_theirs).collect();
        for (_, held) in all {
            self.release_if_free(held);
        }
    }

    fn release_if_free(&self, held: Held) {
        if !self.held.iter().any(|(_, other)| *other == held) {
            self.worker.send(held.release());
        }
    }

    fn take_from_viewer(&mut self, viewer: u64, input: Input, done: Option<Sender<()>>) {
        self.note_input(Holding::Viewer(viewer), input);
        let is_needed = match Held::of(input) {
            // Even if the machine stands still: that it was pressed can be on its way.
            Some((held, false)) => !self.held.iter().any(|(_, other)| *other == held),
            _ => self.runs(),
        };
        if is_needed {
            let answer = done.map(|done| Box::new(move |_, _| _ = done.send(())) as _);
            self.worker.input(input, answer);
        }
    }
}

/// Whose text it is
#[derive(Clone, Copy, PartialEq, Eq)]
enum Typist {
    /// The one with this host
    Program,
    Client(ClientId),
}

/// Who presses something
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Holding {
    /// The one with this host
    Program,
    Client(ClientId),
    Viewer(u64),
}

/// What has to happen with the answer to a client
pub(super) enum Kind {
    Plain,
    /// The person at the window should know who did it.
    Reset(String),
    PowerOff(String),
    /// The machine
    Text(String),
    /// What somebody presses at a machine
    Press(String, Held),
    Picture,
    /// The window shows what is in the library.
    Files,
}

/// Something that a client presses
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Held {
    Key(u8),
    Button(u8),
}

impl Held {
    fn of(input: Input) -> Option<(Self, bool)> {
        match input {
            Input::Key { usage, pressed } => Some((Self::Key(usage), pressed)),
            Input::PointerButton { button, pressed } => Some((Self::Button(button), pressed)),
            _ => None,
        }
    }

    fn release(self) -> Command {
        let pressed = false;
        Command::Input(match self {
            Self::Key(usage) => Input::Key { usage, pressed },
            Self::Button(button) => Input::PointerButton { button, pressed },
        })
    }
}

impl Machine {
    /// What an assistant learns that has these abilities
    fn info_for(&self, abilities: &Abilities) -> MachineInfo {
        let mut info = self.info.clone();
        // Only the person's business
        info.muted = None;
        info.real_disk = None;
        if !abilities.contains(&Ability::See) {
            info.usage = None;
            info.picture = [0; 2];
        }
        if !abilities.contains(&Ability::Settings) {
            info.openness = Openness::default();
        }
        info
    }

    /// Takes note of what became of a text. Without an outcome, it has nothing to do with
    /// this machine: the one that was asked had ended before.
    fn end_asking(&mut self, who: Typist, outcome: &Outcome) {
        if outcome.is_some() {
            self.asking.pop_front();
        }
        // A short text has come to its end already.
        if let Some(Ok(Done::Command { is_typing: true })) = outcome {
            self.typist = Some(who);
        }
    }

    /// Ends the text of a client.
    fn stop_typist(&mut self, client: ClientId) {
        // It is the typist until the machine says that the text has ended.
        if self.typist == Some(Typist::Client(client)) {
            self.worker.send(Command::StopTyping);
        }
    }
}

struct Client {
    outbox: Door,
    caller: Caller,
    follows_all: bool,
    follows: BTreeSet<String>,
    /// Requests without an answer
    asked: usize,
}

impl Client {
    /// Assistants hear only what they need to go on. Problems and what the guest sends
    /// to its serial port can have anything in them.
    /// How much of a text was left is only for the one whose text it was.
    fn hears(&self, event: &Event, is_typist: bool) -> Option<Event> {
        match (self.caller, event) {
            (Caller::Person, _) | (_, Event::State { .. } | Event::Closing | Event::GoingOn) => {
                Some(event.clone())
            }
            (Caller::Assistant, Event::Typed { .. }) => is_typist.then(|| event.clone()),
            (_, Event::Ended { problem }) => Some(Event::Ended {
                problem: problem.as_ref().map(|_| "something went wrong".into()),
            }),
            (Caller::Assistant, _) => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Clients(BTreeMap<ClientId, Client>);

impl Clients {
    /// Tells it to all who follow this machine, or to all without one.
    fn tell(&self, machine: Option<&str>, event: &Event) {
        self.tell_with(machine, event, None);
    }

    /// The same, if the event can be about the text of one of them
    fn tell_with(&self, machine: Option<&str>, event: &Event, typist: Option<ClientId>) {
        let follows = |(_, client): &(&ClientId, &Client)| {
            client.follows_all || machine.is_none_or(|machine| client.follows.contains(machine))
        };
        // Of these, only the last one counts.
        let number = match event {
            Event::Usage(_) => Some(0),
            Event::PictureSize { .. } => Some(1),
            _ => None,
        };
        let replaces: Option<Replaces> = number.zip(machine.map(String::from));
        for (id, client) in self.0.iter().filter(follows) {
            let Some(event) = client.hears(event, typist == Some(*id)) else {
                continue;
            };
            let machine = machine.map(String::from);
            let message = HostMessage::Event { machine, event };
            client.outbox.tell(&message, replaces.clone());
        }
    }
}

impl Clients {
    /// Whether one of them still waits for something
    pub fn wait_for_answers(&self) -> bool {
        self.0.values().any(|client| client.asked != 0)
    }

    /// Ends all connections, and waits until everything was sent, or a moment.
    pub fn finish(&mut self) {
        let clients = std::mem::take(&mut self.0);
        let outboxes: Vec<_> = clients.values().map(|one| one.outbox.outbox()).collect();
        // This ends them.
        drop(clients);
        for outbox in outboxes {
            outbox.wait_for_end();
        }
    }
}

/// What clients hear of a report
fn event_of(report: &Report) -> Option<Event> {
    Some(match report {
        // Whether it writes into the shared folder is only for the window yet.
        Report::Started(_)
        | Report::TakingSnapshot
        | Report::Usb(_)
        | Report::Share(_)
        | Report::OnlyHere(_)
        | Report::StillHeld(_) => {
            return None;
        }
        Report::State(state) => Event::State { state: *state },
        Report::Openness(openness) => Event::Openness {
            openness: openness.clone(),
        },
        Report::Muted(muted) => Event::Muted { muted: *muted },
        Report::DiscChanged => Event::DiscChanged,
        Report::RealDisk(news) => Event::RealDisk {
            state: news.state,
            disk: news.disk.clone(),
            message: news.message.clone(),
        },
        Report::Problem(message) | Report::UsbRefused(message) => Event::Error {
            message: message.clone(),
        },
        Report::Ended(problem) => Event::Ended {
            problem: problem.clone(),
        },
        Report::Event(event) => match event.clone() {
            FromMachine::Restarted => Event::Restarted,
            FromMachine::Usage(usage) => Event::Usage(usage),
            FromMachine::PictureSize { width, height } => Event::PictureSize { width, height },
            FromMachine::PointerKind { relative } => Event::PointerKind { relative },
            FromMachine::Typed { left } => Event::Typed { left },
            FromMachine::Serial { port, text } => Event::Serial { port, text },
            FromMachine::Error { message }
            | FromMachine::Failed { message }
            | FromMachine::NoRoom { message } => Event::Error { message },
            // The state says it, it is only in the log, only the window has a use for
            // it, another report says more, or nobody hands devices over yet.
            FromMachine::Ready { .. }
            | FromMachine::PulledOut { .. }
            | FromMachine::RealDiskGone
            | FromMachine::StoodStill { .. }
            | FromMachine::ShareWriting { .. }
            | FromMachine::ShareNotice(_)
            | FromMachine::PoweredOff
            | FromMachine::UnknownHardware { .. }
            | FromMachine::Unknown => return None,
        },
    })
}

impl<T: FnMut(&str, HostNews)> Holder<T> {
    pub(super) fn tell_begin(&mut self, id: &str, name: &str, discarded: bool) {
        let name = name.into();
        let event = Event::Begun { name, discarded };
        self.clients.tell(Some(id), &event);
    }

    /// Before the program itself hears of a report
    pub(super) fn tell_clients(&mut self, id: &str, report: &Report) {
        let Some(event) = event_of(report) else {
            return;
        };
        let machine = self.machines.get(id);
        let typist = machine.and_then(|one| one.typist.or(one.asking.front().copied()));
        let typist = typist.and_then(|typist| match typist {
            Typist::Program => None,
            Typist::Client(client) => Some(client),
        });
        self.clients.tell_with(Some(id), &event, typist);
        let Some(machine) = self.machines.get_mut(id) else {
            return;
        };
        machine.note(&event);
        let starter = &mut machine.starter;
        let started = match event {
            Event::State { .. } => starter.take().map(|asker| (asker, Ok(()))),
            Event::Ended { problem } => {
                let problem = problem.unwrap_or_else(|| "the machine has ended again".into());
                let problem = (ErrorKind::Failed, problem);
                starter.take().map(|asker| (asker, Err(problem)))
            }
            _ => None,
        };
        if let Some((asker, result)) = started {
            self.reply(asker, result.map(|()| Answer::Done));
        }
    }

    pub(super) fn handle_viewer(&mut self, id: String, number: u64, wish: Wish) {
        let machine = self.machines.get_mut(&id);
        let Some(machine) = machine.filter(|machine| machine.viewers.is(number)) else {
            return;
        };
        match wish {
            Wish::Picture(tell) => machine.worker.show(tell),
            Wish::Input(viewer, input, done) => machine.take_from_viewer(viewer, input, done),
            Wish::Problem(problem) => self.handle(Order::Report(id, Report::Problem(problem))),
        }
    }

    pub(super) fn close_for_clients(&mut self, is_closing: bool) {
        if is_closing != self.is_closing {
            let event = if is_closing {
                Event::Closing
            } else {
                Event::GoingOn
            };
            self.clients.tell(None, &event);
        }
    }

    /// Lets every request of an assistant begin that has nothing before it.
    pub(super) fn go_on_with_turns(&mut self) {
        while let Some(next) = self.turns.next() {
            match next {
                Next::Do(asker, permitted) => self.do_and_reply(asker, permitted),
                // The thread is there for as long as this one.
                Next::LookAt(number, permitted) => _ = self.looks.send((number, permitted)),
            }
        }
    }

    pub(super) fn do_after_look(&mut self, number: u64, result: Result<Permitted, Refused>) {
        // Otherwise, it was taken back meanwhile.
        if let Some(asker) = self.turns.begin(number) {
            match result {
                Ok(permitted) => self.do_and_reply(asker, permitted),
                Err(refusal) => self.reply(asker, Err(refusal)),
            }
        }
    }

    /// For the end: nothing begins any more.
    pub(super) fn refuse_turns(&mut self) {
        for asker in self.turns.waiting() {
            self.reply(asker, Err((ErrorKind::NotNow, "vBlub is closing".into())));
        }
    }

    fn do_and_reply(&mut self, asker: Asker, permitted: Permitted) {
        match self.do_for_client(asker, permitted) {
            // Somebody else answers.
            Ok(None) => {}
            Ok(Some(answer)) => self.reply(asker, Ok(answer)),
            Err(refusal) => self.reply(asker, Err(refusal)),
        }
    }

    fn note_end(&mut self, asker: Asker, is_done: bool) {
        if let Some(number) = asker.turn {
            self.turns.end(number, is_done);
        }
    }

    fn reply(&mut self, asker: Asker, answer: Result<Answer, Refused>) {
        self.note_end(asker, answer.is_ok());
        let answer = answer.map_err(|(kind, message)| {
            let is_named = |disk: &String| message.contains(disk.as_str());
            if asker.turn.is_some() && self.disks.iter().any(is_named) {
                return (kind, DISK_TROUBLE.into());
            }
            (kind, message)
        });
        let Asker { client, id, .. } = asker;
        // They may be gone meanwhile.
        if let Some(client) = self.clients.0.get_mut(&client) {
            client.asked -= 1;
            match answer {
                Ok(answer) => client.outbox.answer(Some(id), answer),
                Err((kind, message)) => client.outbox.refuse(Some(id), kind, message),
            }
        }
    }

    /// Whoever waits for the start of one hears of it.
    pub(super) fn drop_machines(&mut self) {
        for machine in std::mem::take(&mut self.machines).into_values() {
            if let Some(asker) = machine.starter {
                self.refuse_start(asker, None);
            }
        }
    }

    pub(super) fn refuse_start(&mut self, asker: Asker, problem: Option<String>) {
        let refusal = match problem {
            Some(problem) => (ErrorKind::Failed, problem),
            None => (ErrorKind::NotNow, "vBlub is closing".into()),
        };
        self.reply(asker, Err(refusal));
    }

    /// Only the person starts a machine with a real disk. The system can ask for a password
    /// then, and whoever gives it should know what for: they have just started the machine.
    /// It holds whatever the switches say, and also if the last start went well.
    pub(super) fn refuse_real_disk(&mut self, asker: Asker) {
        let reason = "this machine reads a real disk of this computer, so only the person can \
                      start it";
        self.reply(asker, Err((ErrorKind::NotAllowed, reason.into())));
    }

    pub(super) fn note_text_of_program(&mut self, id: &str) {
        if let Some(machine) = self.machines.get_mut(id) {
            machine.asking.push_back(Typist::Program);
        }
    }

    pub(super) fn answer_text_of_program(
        &mut self,
        id: String,
        waiting: Option<Sender<Option<Result<(), String>>>>,
        outcome: Outcome,
    ) {
        if let Some(machine) = self.machines.get_mut(&id) {
            machine.end_asking(Typist::Program, &outcome);
        }
        match (waiting, outcome) {
            // Nobody may wait for it any more.
            (Some(waiting), outcome) => {
                _ = waiting.send(outcome.map(|result| result.map(|_| ())));
            }
            (None, Some(Err(problem))) => {
                self.handle(Order::Report(id, Report::Problem(problem)));
            }
            (None, _) => {}
        }
    }

    pub(super) fn answer_client(&mut self, asker: Asker, kind: Kind, outcome: Outcome) {
        if let Kind::Text(id) = &kind
            && let Some(machine) = self.machines.get_mut(id)
        {
            machine.end_asking(Typist::Client(asker.client), &outcome);
        }
        let ended = || (ErrorKind::NotHere, "the machine has ended".to_string());
        let result = outcome.ok_or_else(ended);
        let result = result.and_then(|result| result.map_err(|text| (ErrorKind::Failed, text)));
        // Nothing that somebody presses or types stays if they are gone meanwhile, or may
        // not do it any more.
        let is_late = !self.clients.0.contains_key(&asker.client)
            || asker.turn.is_some_and(|number| self.turns.is_late(number));
        match kind {
            Kind::Plain => {}
            // Also if it failed: a part can be done.
            Kind::Files => (self.tell)("", HostNews::LibraryChanged),
            Kind::Reset(id) if result.is_ok() => (self.tell)(&id, HostNews::ResetByOther),
            Kind::PowerOff(id) if result.is_ok() => {
                (self.tell)(&id, HostNews::PoweredOffByOther);
            }
            Kind::Reset(_) | Kind::PowerOff(_) => {}
            Kind::Text(id) => {
                if is_late && let Some(machine) = self.machines.get_mut(&id) {
                    machine.stop_typist(asker.client);
                }
            }
            Kind::Press(id, held) => {
                // Only assistants wait for this answer before they go on. Others can have
                // released it already.
                if let (Ok(_), Some(_)) = (&result, asker.turn)
                    && let Some(machine) = self.machines.get_mut(&id)
                    && machine.runs()
                {
                    // Again, because the machine can have stood still meanwhile.
                    machine.held.insert((Holding::Client(asker.client), held));
                    if is_late {
                        machine.release(asker.client);
                    }
                }
            }
            Kind::Picture => {
                self.note_end(asker, matches!(result, Ok(Done::Picture(_))));
                if let Some(client) = self.clients.0.get_mut(&asker.client) {
                    client.asked -= 1;
                    let picture = result.and_then(|done| match done {
                        Done::Picture(picture) => Ok(picture),
                        Done::Command { .. } | Done::Files(_) => {
                            Err((ErrorKind::Failed, "there is no picture".into()))
                        }
                    });
                    client.outbox.answer_picture(asker.id, picture);
                }
                return;
            }
        }
        let answer = result.map(|done| match done {
            Done::Files(answer) => answer,
            Done::Command { .. } | Done::Picture(_) => Answer::Done,
        });
        self.reply(asker, answer);
    }

    pub(super) fn handle_client(&mut self, id: ClientId, what: FromClient) {
        match what {
            FromClient::Came {
                outbox,
                caller,
                id: number,
            } => {
                let library = self.library.as_ref().and_then(|path| path.to_str());
                let library = library.filter(|_| caller == Caller::Person);
                let answer = Answer::Hello {
                    protocol: PROTOCOL,
                    program: env!("CARGO_PKG_VERSION").into(),
                    library: library.map(String::from),
                    starts: self.starts_for_clients,
                };
                outbox.answer(Some(number), answer);
                let client = Client {
                    outbox,
                    caller,
                    follows_all: false,
                    follows: BTreeSet::new(),
                    asked: 0,
                };
                self.clients.0.insert(id, client);
            }
            FromClient::Asks(permitted) => {
                let Some(client) = self.clients.0.get_mut(&id) else {
                    return;
                };
                client.asked += 1;
                if client.caller == Caller::Assistant {
                    return self.turns.add(id, *permitted);
                }
                let asker = Asker {
                    client: id,
                    id: permitted.id(),
                    turn: None,
                };
                self.do_and_reply(asker, *permitted);
            }
            FromClient::May(look) => {
                self.limit(id, &look);
                if look.is_nothing() {
                    self.clients.0.remove(&id);
                }
            }
            FromClient::Gone => {
                self.limit(id, &Look::Nothing);
                self.clients.0.remove(&id);
            }
        }
    }

    /// Ends what somebody may not do any more. What a machine has begun, such as a
    /// snapshot, goes on: half of it would be worse.
    fn limit(&mut self, id: ClientId, look: &Look) {
        for asker in self.turns.limit(id, look) {
            let reason = "it was switched off meanwhile, or the connection ended";
            self.reply(asker, Err((ErrorKind::NotAllowed, reason.into())));
        }
        for (name, machine) in &mut self.machines {
            let may_use =
                |now: Option<&Abilities>| now.is_some_and(|all| all.contains(&Ability::Use));
            if !look.at(name).is_none_or(may_use) {
                machine.release(id);
                machine.stop_typist(id);
            }
        }
        if let Some(client) = self.clients.0.get_mut(&id) {
            let is_known = |name: &String| look.at(name).is_none_or(|now| now.is_some());
            client.follows.retain(is_known);
        }
    }

    /// Returns the answer, unless it comes later.
    fn do_for_client(
        &mut self,
        asker: Asker,
        mut permitted: Permitted,
    ) -> Result<Option<Answer>, Refused> {
        let answer = permitted.take_answer();
        let is_for_these = permitted.is_for(self.library.as_deref());
        let (message, may, extras) = permitted.into_parts();
        let RequestMessage {
            machine, request, ..
        } = message;
        let not_now = |message: &str| Err((ErrorKind::NotNow, message.to_string()));
        // Whoever has said nothing may do nothing.
        let Some(client) = self.clients.0.get_mut(&asker.client) else {
            return not_now("the connection has ended");
        };
        let is_assistant = client.caller == Caller::Assistant;
        if !is_for_these {
            return not_now("the machines are in another folder now");
        }
        match (&request, &machine) {
            (Request::Hello { .. }, _) => return not_now("\"hello\" comes only once"),
            (Request::Machines, _) => {
                let machines = self.machines.iter();
                let machines = machines.filter_map(|(id, machine)| match &may {
                    None => Some(machine.info.clone()),
                    Some(may) => Some(machine.info_for(may.get(id)?)),
                });
                let machines = machines.collect();
                return Ok(Some(Answer::Machines { machines }));
            }
            // Their answers came with them.
            (Request::AllMachines | Request::Describe | Request::Discs, _) => {
                let none = (ErrorKind::NotNow, "there are no machines yet".into());
                return answer.map(Some).ok_or(none);
            }
            (Request::Follow, None) => client.follows_all = true,
            (Request::Follow, Some(id)) => {
                if client.follows.len() >= MAX_FOLLOWED {
                    return not_now("these are too many; follow all machines instead");
                }
                client.follows.insert(id.clone());
            }
            _ if self.is_closing => return not_now("vBlub is closing"),
            (Request::LookAgain, _) => {
                for machine in self.machines.values() {
                    machine.worker.send(Command::LookAtPreferences);
                }
                (self.tell)("", HostNews::LibraryChanged);
            }
            (Request::CreateMachine(new), _) => {
                let work = Work::Create(new.clone(), extras.disc.clone());
                return self.begin_work(asker, "", work, Rights::new(is_assistant, extras));
            }
            (Request::EmptyTrash { count }, _) => {
                let rights = Rights::new(is_assistant, extras);
                return self.begin_work(asker, "", Work::EmptyTrash(*count), rights);
            }
            (_, Some(id)) => {
                return self.do_with_machine(asker, id, request, extras, is_assistant);
            }
            (_, None) => return Err((ErrorKind::Invalid, "\"machine\" is missing".into())),
        }
        Ok(Some(Answer::Done))
    }

    fn start_for_client(
        &self,
        asker: Asker,
        id: &str,
        from: StartFrom,
    ) -> Result<Option<Answer>, Refused> {
        if self.machines.contains_key(id) {
            return Err((ErrorKind::NotNow, "the machine is on already".into()));
        }
        let library = self.library.clone().filter(|_| self.starts_for_clients);
        let library: PathBuf = library.ok_or_else(|| {
            let message = "this program starts no machines for others";
            (ErrorKind::NotNow, message.to_string())
        })?;
        self.claim(library, id.into(), from, Some(asker));
        Ok(None)
    }

    fn do_with_machine(
        &mut self,
        asker: Asker,
        id: &str,
        request: Request,
        extras: Extras,
        is_assistant: bool,
    ) -> Result<Option<Answer>, Refused> {
        if let Request::Start { from } = request {
            return self.start_for_client(asker, id, from);
        }
        let is_on = self.machines.contains_key(id);
        let work = match &request {
            Request::Snapshot { name } if !is_on => Some(Work::Snapshot(name.clone())),
            Request::GoBack { snapshot } => Some(Work::GoBack(snapshot.clone())),
            Request::ChangeSettings(change) => Some(Work::Change(change.clone())),
            Request::InsertDisc { .. } if !is_on => Some(Work::Disc(extras.disc.clone())),
            Request::CopyMachine { name } => Some(Work::Copy(name.clone())),
            Request::DeleteMachine => Some(Work::Delete),
            _ => None,
        };
        if let Some(work) = work {
            return self.begin_work(asker, id, work, Rights::new(is_assistant, extras));
        }
        let Some(machine) = self.machines.get_mut(id) else {
            let message = format!("this program does not have the machine {id:?}");
            return Err((ErrorKind::NotHere, message));
        };
        if is_assistant {
            // The person can have allowed it mouse and keyboard only a moment ago. Then the
            // shared folder is read-only before it does anything.
            machine.worker.send(Command::LookAtPreferences);
        }
        let mut kind = Kind::Plain;
        let command = match request {
            Request::Pause => Command::Pause,
            Request::Resume if asker.turn.is_some() => Command::ResumeForAssistant,
            Request::Resume => Command::Resume,
            Request::Reset => {
                kind = Kind::Reset(id.into());
                Command::Reset
            }
            Request::ShutDown => Command::AskToShutDown,
            Request::Suspend => Command::Save,
            Request::PowerOff => {
                kind = Kind::PowerOff(id.into());
                Command::PowerOff
            }
            Request::Snapshot { name } => Command::Snapshot(name),
            // Assistants stop only what they typed themselves.
            Request::StopTyping if asker.turn.is_some() => {
                machine.stop_typist(asker.client);
                return Ok(Some(Answer::Done));
            }
            Request::StopTyping => Command::StopTyping,
            Request::Mute { muted } => Command::Mute(muted),
            Request::GoOnWithoutRealDisk => Command::GoOnWithoutRealDisk,
            Request::Serial { text } => Command::Serial(text),
            Request::ChangeDisc { path } => Command::ChangeDisc(path),
            Request::InsertDisc { .. } => Command::ChangeDisc(extras.disc),
            Request::Type { text, layout } => {
                kind = Kind::Text(id.into());
                machine.asking.push_back(Typist::Client(asker.client));
                Command::Type(text, layout)
            }
            Request::ReleaseKeys => {
                machine.release(asker.client);
                return Ok(Some(Answer::Done));
            }
            Request::Picture => return self.take_picture(asker, id),
            request => {
                let input = request.input().ok_or_else(|| {
                    let message = "this version does not know the request";
                    (ErrorKind::UnknownRequest, message.to_string())
                })?;
                if !machine.runs() {
                    return Err((ErrorKind::NotNow, "the machine does not run".into()));
                }
                machine.note_input(Holding::Client(asker.client), input);
                if let Some((held, true)) = Held::of(input) {
                    kind = Kind::Press(id.into(), held);
                }
                Command::Input(input)
            }
        };
        self.ask(id, command, self.reply_to(asker, kind));
        Ok(None)
    }

    pub(super) fn reply_to(&self, asker: Asker, kind: Kind) -> Reply {
        Reply {
            waiting: Some(Waiting::Client(asker, kind)),
            host: self.sender.clone(),
        }
    }

    fn take_picture(&self, asker: Asker, id: &str) -> Result<Option<Answer>, Refused> {
        let client = self.clients.0.get(&asker.client);
        if !client.is_some_and(|client| client.outbox.begin_picture()) {
            let message = "the last picture is still on its way";
            return Err((ErrorKind::NotNow, message.into()));
        }
        let mut reply = self.reply_to(asker, Kind::Picture);
        let answer: PictureAnswer =
            Box::new(move |picture| reply.send(Some(picture.map(Done::Picture))));
        // Without a machine, nobody calls it, which is an answer, too.
        if let Some(machine) = self.machines.get(id) {
            machine.worker.picture(answer);
        }
        Ok(None)
    }
}
