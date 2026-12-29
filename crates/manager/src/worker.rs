//! Runs a machine on a thread of its own, for programs that must never wait.

use crate::{
    Automatic, Layout, Openness, PreferencesFile, Running, ShareState, Times,
    automatic::{self, Timer},
    library::Claim,
    real_disks::{Patience, RealDiskNews},
    rescued::OnlyHere,
    running::Picture,
    snapshots,
    usb_devices::{UsbNews, UsbReport},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_control::{Event, MachineState, Pad, picture::PictureReader};

/// What the user does with the keyboard and pointer of the guest; the fields are
/// those of [`vblub_control::Request`]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Key {
        usage: u8,
        pressed: bool,
    },
    ReleaseKeys,
    MovePointer {
        x: u16,
        y: u16,
    },
    /// Only for guests that do not understand places; see
    /// [`Event::PointerKind`]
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
    /// Has no effect without a gamepad in the machine
    Gamepad(Pad),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Pause,
    Resume,
    Reset,
    /// See [`Running::ask_to_shut_down`]
    AskToShutDown,
    /// These two also end the process.
    Save,
    PowerOff,
    /// Before one of these: the person knows that versions of their files get lost with the
    /// process, see [`Report::OnlyHere`]. Nothing for assistants
    GiveUpVersions,
    /// Takes a snapshot with this name and with the memory. For that, the process
    /// ends and another one goes on, so the machine stands still for a moment, and
    /// connections of the guest to other computers break. [`Report::Started`]
    /// comes once more.
    Snapshot(String),
    /// Has no report, not even if the machine is off.
    Input(Input),
    /// For the first serial port; see [`Running::send_serial`]
    Serial(String),
    /// See [`Running::type_text`]
    Type(String, Layout),
    StopTyping,
    /// See [`Running::mute`]. It also counts after [`Command::Snapshot`].
    Mute(bool),
    /// See [`Running::change_disc`]
    ChangeDisc(Option<String>),
    /// See [`Running::take_picture`]
    TakePicture(PathBuf),
    /// See [`Running::go_on_without_real_disk`]. While something is wrong with the
    /// real disk, [`Command::Resume`] means to look at it again.
    GoOnWithoutRealDisk,
    /// Hands a USB device of this computer over; [`Report::Usb`] says how far that is.
    /// The system asks the person for a password, so this is nothing for assistants.
    GiveUsb {
        /// See [`crate::UsbDevice`]
        plugged_in: u64,
        /// Where this computer used it when the person agreed that it stops that. If
        /// that is different now, nothing happens.
        ejects: Vec<String>,
        /// Whether the question said that there is no medium in it. The same counts for that.
        is_empty: bool,
    },
    /// Also while the system still asks for the password
    TakeUsbBack {
        plugged_in: u64,
    },
    /// Like [`Command::Resume`], but it fails while something is wrong with the real
    /// disk. Looking at it can open a window that asks the person for a password, and
    /// assistants must not cause that.
    ResumeForAssistant,
    /// Without waiting for the next time; see [`Running::look_at_preferences`]
    LookAtPreferences,
}

/// What became of a machine. Everything comes in the order in which it happened.
pub enum Report {
    /// The first one, unless the machine cannot start, and again after
    /// [`Command::Snapshot`], because the screen is another one then. The screen is missing if
    /// nobody wanted it, or if sharing it failed; [`Report::Problem`] says why.
    Started(Option<PictureReader>),
    State(MachineState),
    Event(Event),
    /// Comes right after the first state, and whenever it changes
    Openness(Openness),
    /// Whether the guest can change its shared folder
    Share(ShareState),
    /// The same for the speakers; see [`Running::is_muted`]. Only for a machine
    /// that uses them.
    Muted(bool),
    /// The same for its real disk; see [`Running::real_disk`]. Only for a machine that
    /// has one.
    RealDisk(RealDiskNews),
    /// The same for each of its USB devices of this computer
    Usb(UsbNews),
    /// The settings say which disc is in the drive now.
    DiscChanged,
    /// A command failed that has no [`Answer`], and the machine is as it was before.
    Problem(String),
    /// The machine did not get a USB device, and nothing happened to it, for this reason. What
    /// somebody knows of the devices can be old.
    UsbRefused(String),
    /// The process did not end, although a command or the guest wanted it: nobody else has
    /// the person's version of these files from the shared folder. It goes on trying to write
    /// them back. If the machine is off, it ends as soon as that has worked.
    OnlyHere(OnlyHere),
    /// What only the process has now, after each change, whether somebody wants to end it or
    /// not. Without files, nothing keeps it any more.
    StillHeld(OnlyHere),
    /// The machine ends and goes on for a snapshot. What it reports until
    /// [`Report::Started`] is only about that; a problem without that means that it
    /// goes on as before.
    TakingSnapshot,
    /// The last one: the process is gone, and the machine free. The text says
    /// what went wrong, if anything did.
    Ended(Option<String>),
}

/// Gets the result of one command, after all reports about it. If the machine ends
/// without having come to the command, nobody calls it. The second one says whether a
/// text is being typed at this moment.
pub(crate) type Answer = Box<dyn FnOnce(Result<(), String>, bool) + Send>;

/// The same for a picture
pub(crate) type PictureAnswer = Box<dyn FnOnce(Result<Picture, String>) + Send>;

/// Hears where the picture is that the machine shares
pub(crate) type Showing = Box<dyn Fn(&Path) + Send>;

enum Message {
    Command(Command, Option<Answer>),
    Picture(PictureAnswer),
    Show(Showing),
    /// The machine sent something.
    News,
    /// The worker is gone.
    Close,
}

/// How often a machine that is off tries to end, if versions of files keep it
const TIME_PER_TRY: Duration = Duration::from_secs(5);

/// How many commands wait that end the machine. While it starts, the system may ask
/// for a password, and nobody comes to the commands. So whoever asks looks at this.
#[derive(Clone, Default)]
struct Ends(Arc<AtomicUsize>);

impl Ends {
    fn add(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    /// The machine has come to one.
    fn take(&self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }

    fn is_wanted(&self) -> bool {
        self.0.load(Ordering::Relaxed) != 0
    }
}

fn is_end(command: &Command) -> bool {
    matches!(command, Command::Save | Command::PowerOff)
}

/// A machine and its thread. Dropping it lets the machine save itself, and does
/// not wait for that; better is [`Command::Save`] and waiting for the end.
pub struct Worker(Sender<Message>, Ends);

impl Worker {
    /// Starts a machine, or continues it if it was saved. `report` is called on
    /// the thread, so it should only pass on what it gets. `preferences` are those
    /// of [`Running::start`].
    pub fn start(
        claim: Claim,
        program: PathBuf,
        preferences: Option<PreferencesFile>,
        shares_screen: bool,
        report: impl FnMut(Report) + Send + 'static,
    ) -> Self {
        let times = Times::default();
        Self::start_with_times(claim, program, preferences, shares_screen, times, report)
    }

    /// For tests, which cannot wait for hours
    #[doc(hidden)]
    pub fn start_with_times(
        mut claim: Claim,
        program: PathBuf,
        preferences: Option<PreferencesFile>,
        shares_screen: bool,
        times: Times,
        mut report: impl FnMut(Report) + Send + 'static,
    ) -> Self {
        let (sender, messages) = mpsc::channel();
        let news = sender.clone();
        let ends = Ends::default();
        let for_thread = ends.clone();
        thread::spawn(move || {
            let ends = for_thread;
            let for_disk = ends.clone();
            claim.patience = Patience::new(move || !for_disk.is_wanted());
            let start = |claim: Claim, goes_on: bool, is_muted: bool| {
                let news = news.clone();
                let wake = move || _ = news.send(Message::News);
                let preferences = preferences.clone();
                if goes_on && !is_muted {
                    return Running::start_with(claim, &program, preferences, wake);
                }
                let mut running = Running::start_as_saved(claim, &program, preferences, wake)?;
                if is_muted {
                    // Before it goes on. If it fails, nothing says that it is muted.
                    _ = running.mute(true);
                }
                if goes_on && running.state() == MachineState::Paused {
                    running.resume()?;
                }
                Ok(running)
            };
            let mut last = None;
            let mut showing: Option<Showing> = None;
            let mut timer = Timer::new(times);
            // The machine starts without it, too.
            let at_start = automatic::take_at_start(&mut claim).map_err(name_automatic);
            let mut started = start(claim, true, false);
            // A snapshot that was taken before that, and who waits for it
            let mut taken: Option<(Option<Answer>, Result<(), String>)> = None;
            let mut at_start = Some(at_start);
            let result = loop {
                let running = match started {
                    Ok(running) => running,
                    Err(problem) => {
                        break Err(match taken.take() {
                            Some((answer, _)) => {
                                let problem = format!(
                                    "the machine is saved, but could not go on after the \
                                     snapshot: {problem}"
                                );
                                if let Some(answer) = answer {
                                    answer(Err(problem.clone()), false);
                                }
                                problem
                            }
                            // It never ran, and that is what somebody wanted.
                            None if ends.is_wanted() => break Ok(()),
                            None => problem,
                        });
                    }
                };
                let mut machine = Machine::new(
                    running,
                    shares_screen || showing.is_some(),
                    &mut report,
                    &ends,
                );
                machine.show(showing.as_ref());
                if let Some((answer, result)) = taken.take()
                    && let Err(problem) = machine.answer(answer, result)
                {
                    break Err(problem);
                }
                if let Some(Err(problem)) = at_start.take() {
                    (machine.report)(Report::Problem(problem));
                }
                match machine.run(&messages, &mut last, &mut timer, &mut showing) {
                    Ok(Next::End) => break Ok(()),
                    Ok(Next::Snapshot(mut claim, wish, run, answer)) => {
                        let result = match wish {
                            Wish::Named(name) => {
                                snapshots::take(&mut claim, &name, false).map(|_| ())
                            }
                            Wish::Automatic(automatic) => {
                                let result = automatic::take(&mut claim, automatic);
                                if result.is_err() {
                                    timer.failed();
                                }
                                result.map_err(name_automatic)
                            }
                        };
                        taken = Some((answer, result));
                        started = start(*claim, run.goes_on, run.is_muted);
                    }
                    Err(problem) => break Err(problem),
                }
            };
            report(Report::Ended(result.err()));
            // Only now, others can use the machine.
            if let Some(answer) = last {
                answer(Ok(()), false);
            }
        });
        Self(sender, ends)
    }

    /// Commands after the end of the machine have no effect.
    pub fn send(&self, command: Command) {
        self.count(&command);
        _ = self.0.send(Message::Command(command, None));
    }

    pub(crate) fn ask(&self, command: Command, answer: Answer) {
        self.count(&command);
        _ = self.0.send(Message::Command(command, Some(answer)));
    }

    fn count(&self, command: &Command) {
        if is_end(command) {
            self.1.add();
        }
    }

    /// The answer comes once the machine has it.
    pub(crate) fn input(&self, input: Input, answer: Option<Answer>) {
        _ = self.0.send(Message::Command(Command::Input(input), answer));
    }

    /// Shares the screen from now on, and says where, again after each snapshot.
    pub(crate) fn show(&self, showing: Showing) {
        _ = self.0.send(Message::Show(showing));
    }

    /// Gets what is on the screen now, also if it is not shared.
    pub(crate) fn picture(&self, answer: PictureAnswer) {
        _ = self.0.send(Message::Picture(answer));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.1.add();
        _ = self.0.send(Message::Close);
    }
}

/// Why the process of a machine is gone
enum Next {
    End,
    /// It is saved for a snapshot.
    Snapshot(Box<Claim>, Wish, Run, Option<Answer>),
}

/// How a machine goes on after a snapshot
struct Run {
    /// Otherwise it stands still.
    goes_on: bool,
    is_muted: bool,
}

/// The same, before the machine is taken apart
enum End {
    Over,
    Snapshot(Wish, bool, Option<Answer>),
}

enum Wish {
    Named(String),
    Automatic(Automatic),
}

fn name_automatic(problem: String) -> String {
    format!("no automatic snapshot: {problem}")
}

struct Machine<'a, R> {
    running: Running,
    state: MachineState,
    share: ShareState,
    report: &'a mut R,
    /// What was reported about its real disk
    real_disk: Option<RealDiskNews>,
    /// They wait until it is known whether the real disk is usable again.
    waiting: Vec<Answer>,
    /// Texts that are not at their end yet. The end of an older one can come after the
    /// answer to a new one.
    texts: usize,
    /// The last [`Report::StillHeld`]
    held: OnlyHere,
    /// It is off, but its process has to write these files first.
    waits_for: OnlyHere,
    /// Somebody is asked because it does not answer.
    asks_in_silence: bool,
    ends: &'a Ends,
}

impl<'a, R: FnMut(Report)> Machine<'a, R> {
    fn new(mut running: Running, shares_screen: bool, report: &'a mut R, ends: &'a Ends) -> Self {
        let (screen, problem) = match shares_screen.then(|| running.share_picture()) {
            Some(Ok(screen)) => (Some(screen), None),
            Some(Err(problem)) => (None, Some(problem)),
            None => (None, None),
        };
        let state = running.state();
        report(Report::Started(screen));
        report(Report::State(state));
        if let Some(is_muted) = running.is_muted() {
            report(Report::Muted(is_muted));
        }
        let real_disk = running.real_disk().cloned();
        if let Some(news) = &real_disk {
            report(Report::RealDisk(news.clone()));
        }
        report(Report::Openness(running.openness().clone()));
        let share = running.share_state().clone();
        report(Report::Share(share.clone()));
        if let Some(problem) = problem {
            report(Report::Problem(problem));
        }
        Self {
            running,
            state,
            share,
            real_disk,
            waiting: Vec::new(),
            texts: 0,
            held: OnlyHere::default(),
            waits_for: OnlyHere::default(),
            asks_in_silence: false,
            report,
            ends,
        }
    }

    fn is_typing(&self) -> bool {
        self.texts != 0
    }

    fn show(&self, showing: Option<&Showing>) {
        if let (Some(showing), Some(path)) = (showing, self.running.shared_picture()) {
            showing(path);
        }
    }

    /// Reports what came until now.
    fn tell(&mut self) -> Result<(), String> {
        let news = self.running.events();
        for event in news? {
            if matches!(event, Event::Typed { .. }) {
                self.texts = self.texts.saturating_sub(1);
            }
            (self.report)(Report::Event(event));
        }
        let state = self.running.state();
        if state != self.state {
            self.state = state;
            (self.report)(Report::State(state));
        }
        if *self.running.share_state() != self.share {
            self.share = self.running.share_state().clone();
            (self.report)(Report::Share(self.share.clone()));
        }
        let held = self.running.held();
        // It answers again, so the question is another one, or there is none.
        let is_awake = self.asks_in_silence && !self.running.is_silent();
        if held != self.held || is_awake {
            if is_awake {
                self.asks_in_silence = false;
                // The next silence is a new question.
                self.waits_for = OnlyHere::default();
            }
            self.held = held.clone();
            (self.report)(Report::StillHeld(held));
        }
        self.tell_of_real_disk();
        self.tell_of_usb();
        Ok(())
    }

    fn tell_of_usb(&mut self) {
        for report in self.running.usb_reports() {
            (self.report)(match report {
                UsbReport::News(news) => Report::Usb(news),
                UsbReport::Refused(problem) => Report::UsbRefused(problem),
                UsbReport::Problem(problem) => Report::Problem(problem),
            });
        }
    }

    /// An automatic snapshot waits, and comes once after that.
    fn can_have_automatic(&self) -> bool {
        self.state == MachineState::Running && !self.is_typing() && !self.running.has_usb()
    }

    fn tell_of_real_disk(&mut self) {
        let Some(news) = self.running.real_disk() else {
            return;
        };
        if self.real_disk.as_ref() != Some(news) {
            let news = news.clone();
            self.real_disk = Some(news.clone());
            (self.report)(Report::RealDisk(news));
        }
        if !self.waiting.is_empty() && !self.running.is_opening_real_disk() {
            for answer in self.waiting.drain(..) {
                answer(self.running.check_real_disk(), false);
            }
        }
    }

    fn tell_openness(&mut self) {
        (self.report)(Report::Openness(self.running.openness().clone()));
    }

    /// Returns when the process is gone, with an error if the machine was lost.
    /// `last` is for the command that ended it.
    fn run(
        mut self,
        messages: &Receiver<Message>,
        last: &mut Option<Answer>,
        timer: &mut Timer,
        showing: &mut Option<Showing>,
    ) -> Result<Next, String> {
        let end = self.serve(messages, last, timer, showing);
        // Also if the process was lost
        self.running.give_usb_back();
        self.tell_of_usb();
        Ok(match end? {
            End::Over => Next::End,
            End::Snapshot(wish, goes_on, answer) => self.end_for(wish, goes_on, answer),
        })
    }

    fn serve(
        &mut self,
        messages: &Receiver<Message>,
        last: &mut Option<Answer>,
        timer: &mut Timer,
        showing: &mut Option<Showing>,
    ) -> Result<End, String> {
        loop {
            // First, because news can have come before the first message
            self.tell()?;
            if matches!(self.state, MachineState::Off | MachineState::Failed) {
                let result = self.running.power_off();
                if self.running.only_here().is_nothing() {
                    return result.map(|()| End::Over);
                }
                // Each look tries it once more.
                let only_here = self.running.only_here();
                if self.waits_for != *only_here {
                    self.waits_for = only_here.clone();
                    self.asks_in_silence |= only_here.is_unknown;
                    (self.report)(Report::OnlyHere(only_here.clone()));
                }
            } else {
                self.waits_for = OnlyHere::default();
            }
            // Before the next message, because there can always be one
            if self.running.follow_preferences() {
                self.tell_openness();
            }
            if self.can_have_automatic() {
                match timer.look(self.running.claim()).map_err(name_automatic) {
                    Ok(None) => {}
                    Ok(Some(automatic)) => {
                        let possible = automatic::check_room(self.running.claim(), automatic);
                        let possible = possible.and_then(|name| self.running.check_snapshot(&name));
                        if let Err(problem) = possible.and_then(|()| self.save_for_snapshot()) {
                            timer.failed();
                            (self.report)(Report::Problem(name_automatic(problem)));
                            continue;
                        }
                        let wish = Wish::Automatic(automatic);
                        return Ok(End::Snapshot(wish, true, None));
                    }
                    Err(problem) => (self.report)(Report::Problem(problem)),
                }
            }
            let mut next = self.running.next_look();
            if !self.waits_for.is_nothing() {
                let look = Instant::now() + TIME_PER_TRY;
                next = Some(next.map_or(look, |next| next.min(look)));
            }
            if self.can_have_automatic() {
                let look = timer.next_look();
                next = Some(next.map_or(look, |next| next.min(look)));
            }
            let message = match next {
                None => messages.recv().map_err(RecvTimeoutError::from),
                Some(next) => messages.recv_timeout(next.saturating_duration_since(Instant::now())),
            };
            if let Ok(Message::Command(Command::Pause | Command::Save, _)) = &message {
                // The guest would not learn that a key is released meanwhile. If
                // this fails, so does the command.
                _ = self.running.send_input(Input::ReleaseKeys);
            }
            let (command, answer) = match message {
                Ok(Message::News) | Err(RecvTimeoutError::Timeout) => continue,
                Ok(Message::Close) | Err(RecvTimeoutError::Disconnected) => return Ok(End::Over),
                Ok(Message::Picture(answer)) => {
                    let picture = self.running.picture();
                    let told = self.tell();
                    answer(picture);
                    told?;
                    continue;
                }
                Ok(Message::Show(new)) => {
                    if self.running.shared_picture().is_none()
                        && let Err(problem) = self.running.share_picture()
                    {
                        (self.report)(Report::Problem(problem));
                    }
                    self.show(Some(&new));
                    *showing = Some(new);
                    continue;
                }
                Ok(Message::Command(command, answer)) => (command, answer),
            };
            if is_end(&command) {
                self.ends.take();
            }
            let result = match command {
                Command::Input(input) => self.running.send_input(input),
                Command::Serial(text) => self.running.send_serial(&text),
                Command::Type(text, layout) => {
                    // With a key that somebody holds, it would become another text.
                    _ = self.running.send_input(Input::ReleaseKeys);
                    let result = self.running.type_text(&text, layout);
                    self.texts += usize::from(result.is_ok());
                    result
                }
                Command::StopTyping => self.running.stop_typing(),
                Command::Mute(muted) => {
                    let result = self.running.mute(muted);
                    if result.is_ok() {
                        (self.report)(Report::Muted(muted));
                    }
                    result
                }
                Command::ChangeDisc(disc) => {
                    let result = self.running.change_disc(disc);
                    if result.is_ok() {
                        (self.report)(Report::DiscChanged);
                    }
                    result
                }
                Command::Pause => self.running.pause(),
                Command::Resume if self.running.has_disk_trouble() => {
                    self.running.look_for_real_disk();
                    // The next look at the news answers it.
                    self.waiting.extend(answer);
                    continue;
                }
                Command::Resume | Command::ResumeForAssistant => self.running.resume(),
                Command::GoOnWithoutRealDisk => self.running.go_on_without_real_disk(),
                Command::GiveUsb {
                    plugged_in,
                    ejects,
                    is_empty,
                } => self.running.give_usb(plugged_in, ejects, is_empty),
                Command::TakeUsbBack { plugged_in } => self.running.take_usb_back(plugged_in),
                Command::Reset => self.running.reset(),
                Command::AskToShutDown => self.running.ask_to_shut_down(),
                Command::TakePicture(path) => self.running.take_picture(&path),
                Command::LookAtPreferences => {
                    if self.running.look_at_preferences() {
                        self.tell_openness();
                    }
                    Ok(())
                }
                Command::Save | Command::PowerOff => {
                    let result = match command {
                        Command::Save => self.running.save(),
                        _ => self.running.power_off(),
                    };
                    if result.is_ok() {
                        *last = answer;
                        return Ok(End::Over);
                    }
                    let only_here = self.running.only_here();
                    if answer.is_none() && !only_here.is_nothing() {
                        // Somebody can answer that.
                        self.asks_in_silence |= only_here.is_unknown;
                        (self.report)(Report::OnlyHere(only_here.clone()));
                        continue;
                    }
                    result
                }
                Command::GiveUpVersions => {
                    self.running.give_up_versions();
                    Ok(())
                }
                Command::Snapshot(_) if self.is_typing() => Err(
                    "a text is being typed into the machine, and a snapshot would cut it off; \
                     wait until it is done, or stop it first"
                        .into(),
                ),
                Command::Snapshot(name) => {
                    let goes_on = self.running.state() == MachineState::Running;
                    let possible = automatic::check_other_name(&name);
                    let possible = possible.and_then(|()| self.running.check_snapshot(&name));
                    match possible.and_then(|()| self.save_for_snapshot()) {
                        Ok(()) => {
                            return Ok(End::Snapshot(Wish::Named(name), goes_on, answer));
                        }
                        Err(problem) => Err(problem),
                    }
                }
            };
            self.answer(answer, result)?;
        }
    }

    /// After [`Machine::save_for_snapshot`]
    fn end_for(self, wish: Wish, goes_on: bool, answer: Option<Answer>) -> Next {
        let is_muted = self.running.is_muted() == Some(true);
        let run = Run { goes_on, is_muted };
        Next::Snapshot(Box::new(self.running.into_claim()), wish, run, answer)
    }

    fn save_for_snapshot(&mut self) -> Result<(), String> {
        // The guest would not learn that a key is released meanwhile.
        _ = self.running.send_input(Input::ReleaseKeys);
        (self.report)(Report::TakingSnapshot);
        self.running.save()?;
        // What came until the end
        _ = self.tell();
        Ok(())
    }

    fn answer(&mut self, answer: Option<Answer>, result: Result<(), String>) -> Result<(), String> {
        match (answer, result) {
            (Some(answer), result) => {
                let told = self.tell();
                answer(result, self.is_typing());
                told?;
            }
            (None, Err(problem)) => (self.report)(Report::Problem(problem)),
            (None, Ok(())) => {}
        }
        Ok(())
    }
}
