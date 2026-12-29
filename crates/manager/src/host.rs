//! Holds the machines that run in this program, on a thread of its own. Whoever
//! uses them sends orders and gets news, and never waits. Other programs of the user
//! can use them, too; see [`Host::listen`].

mod clients;
mod files;
mod turns;

use crate::{
    Command, KnownMachines, PreferencesFile, Report, Worker, api,
    assistants::{Gate, Heard, Permitted},
    client::{self, ClientId, FromClient, Open},
    library::{Claim, Library, StartFrom},
    real_disks::Computer,
    running::Picture,
    viewers::{Viewers, Wish},
    worker::Answer,
};
use clients::{Clients, Holding, Kind, Machine};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use turns::Turns;
use vblub_control::{ErrorKind, local::Listener};

/// For answers that are on their way at the end
const TIME_TO_ANSWER: Duration = Duration::from_secs(2);

/// Everything about one machine comes in the order in which it happened.
pub enum HostNews {
    /// The machine belongs to this program now, and its reports follow.
    Begun {
        name: String,
        /// See [`Claim::discarded`]
        discarded: bool,
    },
    /// Why a machine does not start, or None because of [`Host::save_all`].
    /// Nothing about it follows.
    Refused(Option<String>),
    Report(Report),
    /// Another program did this, and what the guest had not written was lost. Comes
    /// after the reports about it.
    ResetByOther,
    PoweredOffByOther,
    /// Another program says that it changed the library. The machine has no name.
    LibraryChanged,
}

enum Order {
    Start {
        library: PathBuf,
        id: String,
        from: StartFrom,
    },
    Claimed(String, Result<Box<Claim>, String>, Option<Asker>),
    Send(String, Command),
    Ask(String, Command, Reply),
    /// Goes through the thread, so that it comes after all news about it.
    Answer(Waiting, Outcome),
    Report(String, Report),
    SaveAll(Box<dyn FnOnce() + Send>),
    GoOn,
    UseLibrary(PathBuf, bool),
    UseComputer(Arc<dyn Computer>),
    Listens(Open),
    Client(ClientId, FromClient),
    /// Of the turn with this number, whether it is still allowed
    Looked(u64, Result<Box<Permitted>, (ErrorKind, String)>),
    /// With the number of the [`Viewers`]
    Viewer(String, u64, Wish),
    /// The [`Host`] is gone. Whoever waits for the end hears of it when this sender is
    /// dropped.
    End(Option<Sender<()>>),
}

enum Done {
    Command {
        is_typing: bool,
    },
    Picture(Picture),
    /// Something in the files of the library
    Files(api::Answer),
}

/// None if the machine had ended before.
type Outcome = Option<Result<Done, String>>;

/// A client with a request
#[derive(Clone, Copy)]
struct Asker {
    client: ClientId,
    /// The number that they gave it
    id: u64,
    /// Its place in the [`Turns`], for assistants
    turn: Option<u64>,
}

enum Waiting {
    Here(Sender<Option<Result<(), String>>>),
    /// For a text that this program types into a machine. Somebody waits for it, or not.
    Text(String, Option<Sender<Option<Result<(), String>>>>),
    Client(Asker, Kind),
}

/// Somebody who waits. They also hear of it if nobody answers.
struct Reply {
    waiting: Option<Waiting>,
    host: Sender<Order>,
}

impl Reply {
    fn send(&mut self, outcome: Outcome) {
        if let Some(waiting) = self.waiting.take() {
            _ = self.host.send(Order::Answer(waiting, outcome));
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.send(None);
    }
}

/// Dropping it lets all machines save themselves, and does not wait for that;
/// better is [`Host::save_all`].
pub struct Host(Sender<Order>, Arc<Gate>);

impl Host {
    /// `program` is `vblub`. `tell` is called on the thread with the name of the
    /// machine's folder, so it should only pass on what it gets. Machines share
    /// their screens only with somebody who shows them.
    pub fn start(
        program: PathBuf,
        preferences: Option<PreferencesFile>,
        shares_screens: bool,
        tell: impl FnMut(&str, HostNews) + Send + 'static,
    ) -> Self {
        let (sender, orders) = mpsc::channel();
        let gate = Arc::new(Gate::new(preferences.as_ref()));
        let looks = look_again(gate.clone(), sender.clone());
        let holder = Holder {
            program,
            preferences,
            shares_screens,
            tell,
            sender: sender.clone(),
            machines: BTreeMap::new(),
            is_closing: false,
            library: None,
            starts_for_clients: false,
            open: vec![],
            clients: Clients::default(),
            gate: gate.clone(),
            turns: Turns::default(),
            looks,
            disks: BTreeSet::new(),
            computer: None,
        };
        thread::spawn(move || holder.run(&orders));
        Self(sender, gate)
    }

    fn order(&self, order: Order) {
        // The thread only ends with this.
        _ = self.0.send(order);
    }

    /// Lets other programs of the user find the machines in this folder, and use them
    /// as [`crate::api`] says. Only the user may have rights for the folder, which is
    /// created if necessary. What this returns does it, and can wait for the disk.
    pub fn listen(&self, folder: PathBuf) -> impl FnOnce() -> Result<(), String> + Send + use<> {
        let (sender, gate) = (self.0.clone(), self.1.clone());
        move || {
            let clients = sender.clone();
            let tell = move |id, what| _ = clients.send(Order::Client(id, what));
            let open = client::listen(Listener::open(&folder)?, gate, tell)?;
            // If the host has gone meanwhile, this ends it again.
            _ = sender.send(Order::Listens(open));
            Ok(())
        }
    }

    /// Says to other programs where the machines are, and whether they can start some
    /// here, too.
    pub fn use_library(&self, library: PathBuf, starts_for_others: bool) {
        self.order(Order::UseLibrary(library, starts_for_others));
    }

    /// The last assistant that came to this program since it began, also if everything
    /// was refused
    pub fn last_heard(&self) -> Option<Heard> {
        self.1.last_heard()
    }

    /// For tests, which have no real disks
    #[doc(hidden)]
    pub fn use_computer(&self, computer: Arc<dyn Computer>) {
        self.order(Order::UseComputer(computer));
    }

    /// Starts a machine of the library in this folder, or continues it if it was
    /// saved.
    pub fn start_machine(&self, library: PathBuf, id: String, from: StartFrom) {
        self.order(Order::Start { library, id, from });
    }

    /// Has no effect if the machine is not here.
    pub fn send(&self, id: &str, command: Command) {
        if matches!(command, Command::Type(..)) {
            // Nobody else may hear how much of it was left.
            let waiting = Some(Waiting::Text(id.into(), None));
            let host = self.0.clone();
            let reply = Reply { waiting, host };
            return self.order(Order::Ask(id.into(), command, reply));
        }
        self.order(Order::Send(id.into(), command));
    }

    /// Waits until a machine has done something. Afterwards, everything that it
    /// reported until then was told. None if it is not here, or had ended before it
    /// came to this. Must not be called by `tell`.
    pub fn ask(&self, id: &str, command: Command) -> Option<Result<(), String>> {
        self.begin_to_ask(id, command)()
    }

    /// The same, but only what this returns waits, which can happen on another
    /// thread.
    pub fn begin_to_ask(
        &self,
        id: &str,
        command: Command,
    ) -> impl FnOnce() -> Option<Result<(), String>> + Send + use<> {
        let (sender, outcome) = mpsc::channel();
        let waiting = match command {
            Command::Type(..) => Waiting::Text(id.into(), Some(sender)),
            _ => Waiting::Here(sender),
        };
        let reply = Reply {
            waiting: Some(waiting),
            host: self.0.clone(),
        };
        self.order(Order::Ask(id.into(), command, reply));
        move || outcome.recv().ok().flatten()
    }

    /// Saves and ends all machines. `then` is called once that has begun; after
    /// it, no machine begins any more.
    pub fn save_all(&self, then: impl FnOnce() + Send + 'static) {
        self.order(Order::SaveAll(Box::new(then)));
    }

    /// Machines can start again after [`Host::save_all`].
    pub fn go_on(&self) {
        self.order(Order::GoOn);
    }

    /// For the end of the program: waits a moment until other programs have their
    /// answers. Better than dropping it, which does not wait.
    pub fn end(self) {
        let (sender, end) = mpsc::channel();
        self.order(Order::End(Some(sender)));
        _ = end.recv();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.order(Order::End(None));
    }
}

/// What the thread has
struct Holder<T> {
    program: PathBuf,
    preferences: Option<PreferencesFile>,
    shares_screens: bool,
    tell: T,
    /// For what other threads find out
    sender: Sender<Order>,
    machines: BTreeMap<String, Machine>,
    is_closing: bool,
    /// For clients
    library: Option<PathBuf>,
    starts_for_clients: bool,
    open: Vec<Open>,
    clients: Clients,
    /// Decides what they may do
    gate: Arc<Gate>,
    turns: Turns,
    /// To the thread that decides again
    looks: Sender<(u64, Permitted)>,
    /// The names of all real disks that machines had here. Whoever made such a disk
    /// chose the name, so assistants never hear it.
    disks: BTreeSet<String>,
    /// For tests, which have no real disks
    computer: Option<Arc<dyn Computer>>,
}

/// Starts a thread that decides again about requests that had to wait. It reads files,
/// which the host must not wait for.
fn look_again(gate: Arc<Gate>, host: Sender<Order>) -> Sender<(u64, Permitted)> {
    let (sender, waiting) = mpsc::channel();
    thread::spawn(move || {
        while let Ok((number, permitted)) = waiting.recv() {
            _ = host.send(Order::Looked(number, gate.renew(permitted).map(Box::new)));
        }
    });
    sender
}

impl<T: FnMut(&str, HostNews)> Holder<T> {
    fn run(mut self, orders: &Receiver<Order>) {
        while let Ok(order) = orders.recv() {
            if let Order::End(end) = order {
                self.finish(orders);
                drop(end);
                break;
            }
            self.handle(order);
            self.go_on_with_turns();
        }
    }

    /// Nobody new comes in, and those who are here get their last answers.
    fn finish(&mut self, orders: &Receiver<Order>) {
        self.open.clear();
        self.is_closing = true;
        // Usually, there are none left. They save themselves.
        self.drop_machines();
        self.refuse_turns();
        let end = Instant::now() + TIME_TO_ANSWER;
        while self.clients.wait_for_answers() {
            let left = end.saturating_duration_since(Instant::now());
            match orders.recv_timeout(left) {
                Ok(order) => {
                    self.handle(order);
                    self.refuse_turns();
                }
                Err(_) => break,
            }
        }
        self.clients.finish();
        self.turns.clear();
        self.gate.finish();
    }

    fn handle(&mut self, order: Order) {
        match order {
            Order::Start { library, id, from } => self.claim(library, id, from, None),
            Order::Claimed(id, Ok(claim), asker) if !self.is_closing => {
                self.begin(id, *claim, asker);
            }
            // Nothing has started, so there is nothing to save.
            Order::Claimed(id, claim, None) => {
                (self.tell)(&id, HostNews::Refused(claim.err()));
            }
            Order::Claimed(_, claim, Some(asker)) => self.refuse_start(asker, claim.err()),
            Order::Send(id, command) => {
                if let Some(machine) = self.machines.get_mut(&id) {
                    if let Command::Input(input) = command {
                        machine.note_input(Holding::Program, input);
                    }
                    machine.worker.send(command);
                }
            }
            Order::Ask(id, command, reply) => {
                if let Some(Waiting::Text(..)) = reply.waiting {
                    self.note_text_of_program(&id);
                }
                self.ask(&id, command, reply);
            }
            // Nobody may wait for it any more.
            Order::Answer(Waiting::Here(waiting), outcome) => {
                _ = waiting.send(outcome.map(|result| result.map(|_| ())));
            }
            Order::Answer(Waiting::Text(id, waiting), outcome) => {
                self.answer_text_of_program(id, waiting, outcome);
            }
            Order::Answer(Waiting::Client(asker, kind), outcome) => {
                self.answer_client(asker, kind, outcome);
            }
            Order::Report(id, report) => {
                self.tell_clients(&id, &report);
                if matches!(report, Report::Ended(_)) {
                    self.machines.remove(&id);
                }
                (self.tell)(&id, HostNews::Report(report));
            }
            Order::SaveAll(then) => {
                self.close_for_clients(true);
                self.is_closing = true;
                for machine in self.machines.values() {
                    machine.worker.send(Command::Save);
                }
                then();
            }
            Order::GoOn => {
                self.close_for_clients(false);
                self.is_closing = false;
            }
            Order::UseLibrary(library, starts) => {
                self.gate.use_library(library.clone());
                self.library = Some(library);
                self.starts_for_clients = starts;
            }
            Order::UseComputer(computer) => self.computer = Some(computer),
            Order::Listens(open) => self.open.push(open),
            Order::Client(id, what) => self.handle_client(id, what),
            Order::Looked(number, result) => {
                self.do_after_look(number, result.map(|permitted| *permitted))
            }
            Order::Viewer(id, number, wish) => self.handle_viewer(id, number, wish),
            // See `run`.
            Order::End(_) => {}
        }
    }

    fn ask(&self, id: &str, command: Command, mut reply: Reply) {
        if let Some(machine) = self.machines.get(id) {
            let answer: Answer = Box::new(move |result, is_typing| {
                reply.send(Some(result.map(|()| Done::Command { is_typing })));
            });
            machine.worker.ask(command, answer);
        }
    }

    /// Which machines are the person's
    fn known(&self) -> Option<KnownMachines> {
        let known = self.preferences.as_ref().map(KnownMachines::beside);
        known.map(|known| known.with_program(&self.program))
    }

    /// Reading the library can take time, and other machines should not wait.
    fn claim(&self, library: PathBuf, id: String, from: StartFrom, asker: Option<Asker>) {
        let sender = self.sender.clone();
        let known = self.known();
        thread::spawn(move || {
            let claim = Library::open_existing(&library)
                .map(|library| library.knowing(known))
                .and_then(|library| library.claim(&library.with_id(&id)?)?.start_from(from));
            _ = sender.send(Order::Claimed(id, claim.map(Box::new), asker));
        });
    }

    fn begin(&mut self, id: String, mut claim: Claim, asker: Option<Asker>) {
        if let Some(computer) = &self.computer {
            claim = claim.with_computer(computer.clone());
        }
        // Only requests of assistants have a turn.
        claim.is_for_assistant = asker.as_ref().is_some_and(|asker| asker.turn.is_some());
        let disk = claim.settings.real_disk.as_ref();
        self.disks.extend(disk.map(ToString::to_string));
        let asker = match asker {
            Some(asker) if claim.is_for_assistant && disk.is_some() => {
                return self.refuse_real_disk(asker);
            }
            asker => asker,
        };
        let name = claim.settings.name.clone();
        let discarded = claim.discarded;
        let (sender, own_id) = (self.sender.clone(), id.clone());
        let tell = move |number, wish| _ = sender.send(Order::Viewer(own_id.clone(), number, wish));
        let viewers = match claim.is_theirs {
            true => {
                let (known, folder) = (claim.known.clone(), claim.folder.clone());
                let is_allowed = move |want: &_| {
                    let known = known.as_ref();
                    known.is_none_or(|known| known.has_agreed_to(&folder, want))
                };
                Viewers::start(claim.folder.clone(), name.clone(), is_allowed, tell)
            }
            false => Viewers::none(),
        };
        let (sender, own_id) = (self.sender.clone(), id.clone());
        let report = move |report| _ = sender.send(Order::Report(own_id.clone(), report));
        let (program, preferences) = (self.program.clone(), self.preferences.clone());
        let screen = self.shares_screens;
        // Its first report is an order, so it comes after this.
        let worker = Worker::start(claim, program, preferences, screen, report);
        self.tell_begin(&id, &name, discarded);
        let machine = Machine::new(worker, viewers, id.clone(), name.clone(), asker);
        self.machines.insert(id.clone(), machine);
        (self.tell)(&id, HostNews::Begun { name, discarded });
    }
}
