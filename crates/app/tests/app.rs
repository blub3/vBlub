//! Controls machines as the window does. This program plays `vblub`, too, so it
//! needs its own `main`; the content of the "firmware" is what goes wrong.

use std::{
    env, fs,
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    process::{self, ExitCode},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use vblub_app::{
    app::{App, News, Places},
    model::{
        Action, AssistantChange, AssistantSwitch, Draft, FileFor, LastVersions, MachineChange,
        NewDisk, Page, Power, Preference, ProgramTab, SnapshotUse, Status, Tab,
    },
};
use vblub_control::{
    Answer, ErrorKind, Event, Line, MachineMessage, MachineState, PROTOCOL, Request, Sandbox,
    ShareNotice, Usage,
    advice::may_be_sandbox,
    graphics, local, parse_request,
    picture::{PictureWriter, SharedPicture},
    read_line, to_line,
};
use vblub_manager::{
    Ability, AssistantChoice, AssistantSettings, AssistantsFile, Automatic, CAN_READ_REAL_DISKS,
    ChosenDisk, CloneKind, Disk, DiskCondition, Graphics, HostNews, Input, KnownMachines, Library,
    Network, Often, OnlyHere, Openness, Others, Preferences, PreferencesFile, RealDiskNews,
    RealDiskState, Report, Settings, StartFrom, System, ViewerSettings, api::Request as Wish,
};

const PATIENCE: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args().skip(1).collect();
    if arguments.first().is_some_and(|name| name == "--control") {
        stand_in(&arguments);
        return ExitCode::SUCCESS;
    }
    // A panic ends the program with an error, so each line is a success.
    let tests = [
        ("machines_live_and_end", machines_live_and_end as fn()),
        ("problems_are_shown", problems_are_shown),
        (
            "the_last_version_needs_an_answer",
            the_last_version_needs_an_answer,
        ),
        (
            "a_silent_machine_that_can_write_needs_an_answer",
            a_silent_machine_that_can_write_needs_an_answer,
        ),
        (
            "a_question_stays_as_long_as_something_is_held",
            a_question_stays_as_long_as_something_is_held,
        ),
        ("missing_dialogs_are_noticed", missing_dialogs_are_noticed),
        ("groups_start_in_order", groups_start_in_order),
        ("closing_saves_everything", closing_saves_everything),
        ("discs_start_machines_once", discs_start_machines_once),
        ("disks_are_copied_from_images", disks_are_copied_from_images),
        (
            "unusable_discs_are_refused_at_once",
            unusable_discs_are_refused_at_once,
        ),
        ("disks_are_checked", disks_are_checked),
        ("viewers_are_let_in", viewers_are_let_in),
        ("strangers_are_asked_about", strangers_are_asked_about),
        (
            "replaced_machines_are_asked_about",
            replaced_machines_are_asked_about,
        ),
        (
            "assistants_get_their_switches",
            assistants_get_their_switches,
        ),
        #[cfg(unix)]
        (
            "assistants_find_later_versions",
            assistants_find_later_versions,
        ),
        ("clocks_can_be_slow", clocks_can_be_slow),
        ("missing_cards_stay_told", missing_cards_stay_told),
        (
            "notices_name_the_way_without_the_sandbox",
            notices_name_the_way_without_the_sandbox,
        ),
        ("disks_in_use_are_asked_about", disks_in_use_are_asked_about),
        (
            "machines_go_on_after_their_disk_is_unmounted",
            machines_go_on_after_their_disk_is_unmounted,
        ),
        ("preferences_are_used", preferences_are_used),
        ("shared_folders_are_checked", shared_folders_are_checked),
        ("other_programs_use_machines", other_programs_use_machines),
        ("home_networks_need_a_yes", home_networks_need_a_yes),
        (
            "copies_are_made_and_destroyed",
            copies_are_made_and_destroyed,
        ),
    ];
    let count = tests.len();
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
    println!("\ntest result: ok. {count} passed; 0 failed; 0 ignored;");
    ExitCode::SUCCESS
}

fn send(message: &MachineMessage) {
    let mut output = io::stdout().lock();
    _ = output.write_all(&to_line(message).unwrap());
    _ = output.flush();
}

fn stand_in(arguments: &[String]) {
    let value = |name: &str| {
        let place = arguments.iter().position(|argument| argument == name)?;
        Some(arguments[place + 1].clone())
    };
    let event = |event| send(&MachineMessage::Event(event));
    let faults = fs::read_to_string(value("--firmware").unwrap()).unwrap();
    if let Some(from) = value("--start-from") {
        eprintln!("--start-from {from}");
    }
    if let Some(folder) = value("--share") {
        eprintln!("--share {folder}");
    }
    if faults.contains("cannot start") {
        let message = "it cannot start".into();
        return event(Event::Failed { message });
    }
    let mut state = match value("--restore") {
        Some(_) => MachineState::Paused,
        None => MachineState::Running,
    };
    event(Event::Ready {
        protocol: PROTOCOL,
        program: "stand-in".into(),
        state,
        sandbox: Sandbox::default(),
    });
    if state == MachineState::Running {
        event(Event::Usage(USAGE));
    }
    if faults.contains("finds no card") {
        let message = graphics::MISSING.into();
        event(Event::Error { message });
    }
    for (fault, problem) in [("is not heard", SILENT), ("cannot draw", CANNOT_DRAW)] {
        if faults.contains(fault) {
            let message = may_be_sandbox(problem);
            event(Event::Error { message });
        }
    }
    let mut input = BufReader::new(io::stdin());
    let mut picture = None;
    let mut has_version = faults.contains("keeps a version");
    let has_two = faults.contains("keeps two versions");
    let hangs = faults.contains("can write and hangs");
    if hangs {
        event(Event::ShareWriting { problem: None });
    }
    for file in ["a", "b"].into_iter().filter(|_| has_two) {
        event(Event::ShareNotice(ShareNotice::Returning {
            file: file.into(),
        }));
    }
    while let Ok(Line::Complete(line)) = read_line(&mut input) {
        let message = parse_request(&line).unwrap();
        if hangs && matches!(message.request, Request::Pause | Request::PowerOff) {
            thread::sleep(10 * PATIENCE);
        }
        let is_quit = matches!(message.request, Request::Quit { .. }) && !has_version;
        let answer = match message.request {
            Request::Pause => {
                state = MachineState::Paused;
                Answer::Done
            }
            Request::Resume | Request::Reset => {
                if state == MachineState::Paused {
                    event(Event::StoodStill { seconds: 7200 });
                }
                state = MachineState::Running;
                Answer::Done
            }
            Request::GiveUpVersions => {
                has_version = false;
                Answer::Done
            }
            Request::PowerOff | Request::Save { .. } | Request::Quit { .. } if has_version => {
                Answer::error(ErrorKind::OnlyHere, "Letter")
            }
            Request::PowerOff if has_two => Answer::error(ErrorKind::OnlyHere, "a\nb"),
            Request::Key { usage, .. } if has_two => {
                let (a, b) = ("a".to_string(), "b".to_string());
                event(Event::ShareNotice(match usage {
                    4 => ShareNotice::Returned { file: a },
                    5 => ShareNotice::Homeless {
                        file: b,
                        is_full: true,
                    },
                    _ => ShareNotice::Copied {
                        file: b,
                        copy: "1 b".into(),
                    },
                }));
                Answer::Done
            }
            Request::Key { usage: 0xfe, .. } => {
                event(Event::PoweredOff);
                Answer::Done
            }
            Request::PowerOff => Answer::Done,
            Request::CloseToHome if faults.contains("is older") => {
                Answer::error(ErrorKind::UnknownRequest, "it is older")
            }
            Request::Save { .. } if faults.contains("cannot save") => {
                Answer::error(ErrorKind::Failed, "the disk is full")
            }
            Request::Save { path } => {
                assert_eq!(state, MachineState::Paused);
                fs::write(path, "state").unwrap();
                Answer::Done
            }
            Request::SharePicture { .. } if faults.contains("cannot save") => {
                Answer::error(ErrorKind::Failed, "no screen")
            }
            Request::SharePicture { folder } => {
                let mut writer = PictureWriter::new(Path::new(&folder)).unwrap();
                writer.show(2, &[1, 2, 3, 4]);
                let path = writer.path().to_str().unwrap().into();
                picture = Some(writer);
                event(Event::PointerKind { relative: true });
                Answer::PictureShared { path }
            }
            Request::Key { usage, pressed } => {
                // The log of the machine
                eprintln!("key {usage} {pressed}");
                Answer::Done
            }
            Request::Type { strokes } => {
                eprintln!("type {strokes:?}");
                Answer::Done
            }
            Request::StopTyping => {
                event(Event::Typed { left: 1 });
                Answer::Done
            }
            Request::Serial { text } => {
                event(Event::Serial { port: 0, text });
                Answer::Done
            }
            _ => Answer::Done,
        };
        let id = Some(message.id);
        send(&MachineMessage::Answer { id, answer });
        if is_quit {
            drop(picture);
            return;
        }
    }
}

const USAGE: Usage = Usage {
    processor: 35,
    screen: 0,
    disks: 1_200_000,
    network: 10,
    speed: None,
    busy: None,
};

struct Test {
    places: Places,
    app: App,
    wakes: Receiver<()>,
    folder: PathBuf,
}

impl Test {
    fn new(name: &str) -> Self {
        let name = format!("app-{name}-{}", process::id());
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        // Of an older process with the same number, which was stopped
        _ = fs::remove_dir_all(&folder);
        fs::create_dir(&folder).unwrap();
        let (sender, wakes) = mpsc::channel();
        let program = env::current_exe().unwrap();
        let wake = move || _ = sender.send(());
        let library = folder.join("library");
        Library::open(&library).unwrap();
        let places = || Places {
            folder: Some(library.clone()),
            program: program.clone(),
            preferences: Some(PreferencesFile::in_folder(&folder.join("settings"))),
            api: None,
        };
        let app = App::new(places(), wake);
        let places = places();
        let mut test = Self {
            places,
            app,
            wakes,
            folder,
        };
        test.wait(|app| app.model.machines.is_some());
        test
    }

    /// Lives like the window: sleeps until something happens.
    #[track_caller]
    fn wait(&mut self, is_done: impl Fn(&App) -> bool) {
        let end = Instant::now() + PATIENCE;
        while !is_done(&self.app) {
            let now = Instant::now();
            assert!(now < end, "{:?}", self.app.model.notice);
            let next = self.app.next_time().map_or(end, |time| time.min(end));
            _ = self.wakes.recv_timeout(next.saturating_duration_since(now));
            self.app.go_on();
            self.app.handle_news();
        }
    }

    #[track_caller]
    fn wait_for(&mut self, id: &str, status: Status) {
        self.wait(|app| app.model.machine(id).is_some_and(|m| m.status == status));
    }

    #[track_caller]
    fn wait_for_notice(&mut self, part: &str) {
        let has_part = |app: &App| {
            let notice = app.model.notice.as_ref();
            notice.is_some_and(|notice| notice.text.contains(part))
        };
        self.wait(has_part);
        self.app.act(Action::CloseNotice);
    }

    /// Chooses a firmware with these faults and creates a machine.
    fn create(&mut self, name: &str, faults: &str, start: bool) {
        let firmware = self.folder.join(format!("firmware {faults}"));
        fs::write(&firmware, faults).unwrap();
        self.app.act(Action::Open(Page::New));
        self.app.model.new.name = name.into();
        let path = firmware.to_str().unwrap().into();
        self.app.model.choose_file(FileFor::NewFirmware, path);
        self.app.act(Action::Create { start });
        assert_eq!(self.app.model.creating.as_deref(), Some(name));
        self.wait(|app| app.model.creating.is_none());
    }

    fn set_group(&mut self, id: &str, place: u32, head_start: u32) {
        let settings = &self.app.model.machine(id).unwrap().settings;
        let mut draft = vblub_app::model::Draft::new(settings.as_ref().unwrap());
        (draft.place, draft.head_start) = (place, head_start);
        draft.group = "Daily".into();
        self.app.act(Action::Open(Page::Machine(id.into())));
        self.app.model.drafts.insert(id.into(), draft);
        self.app.act(Action::SaveSettings);
        self.wait_for_notice("Saved the settings");
        self.wait(|app| !app.model.group("Daily").is_empty());
        self.wait(|app| app.model.group("Daily").iter().any(|m| m.id == id));
    }

    fn power(&mut self, id: &str, power: Power) {
        self.app.act(Action::Power(id.into(), power));
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.folder);
    }
}

fn machines_live_and_end() {
    let mut test = Test::new("life");
    test.create("One", "", true);
    // Its page is open, so that its screen can be seen.
    assert_eq!(test.app.model.page, Page::Machine("one".into()));
    test.wait_for("one", Status::Running);
    test.wait(|app| app.model.usage.get("one") == Some(&USAGE));
    test.power("one", Power::Pause);
    test.wait_for("one", Status::Paused);
    // What it used does not count any more.
    assert!(test.app.model.usage.is_empty());
    // Its screen, and back
    test.wait(|app| app.model.is_relative("one"));
    let mut picture = SharedPicture::default();
    assert!(test.app.picture("one").unwrap().read(&mut picture));
    assert_eq!(picture.pixels, [1, 2, 3, 4]);
    test.app.act(Action::Open(Page::All));
    test.app.act(Action::UseScreen("one".into()));
    assert_eq!(test.app.model.keyboard, None);
    test.app.act(Action::OpenSettings("one".into()));
    assert_eq!(test.app.model.visible_screen(), None);
    test.app.act(Action::Show(Tab::Screen));
    test.app.act(Action::UseScreen("one".into()));
    // A paused machine gets no keyboard.
    assert_eq!(test.app.model.keyboard, None);
    assert_eq!(test.app.model.chosen.as_deref(), Some("one"));
    let log = test.app.model.machine("one").unwrap().folder.clone();
    let key = |pressed| Input::Key { usage: 4, pressed };
    test.app.send_input("one", key(true));
    test.power("one", Power::Resume);
    test.app.send_input("one", key(true));
    test.power("one", Power::Pause);
    test.wait_for("one", Status::Paused);
    // Looks do not change what is known about a machine of our own.
    test.app.look();
    test.power("one", Power::Resume);
    test.wait_for("one", Status::Running);
    test.power("one", Power::ShutDown);
    test.wait_for_notice("Asked One to shut down.");
    let consoles = &mut test.app.model.consoles;
    consoles.entry("one".into()).or_default().line = "boot".into();
    test.app.act(Action::SendSerial("one".into()));
    assert_eq!(test.app.model.consoles["one"].line, "");
    test.wait(|app| app.model.consoles["one"].log.text() == "boot");
    let typed = |test: &mut Test, text: &str| {
        test.app.type_text("one".into(), Some(text.into()));
        test.app.model.typing.contains("one")
    };
    assert!(!typed(&mut test, ""));
    assert!(!typed(&mut test, "→"));
    test.wait_for_notice("One: the US keyboard has no keys for");
    assert!(!typed(&mut test, "a\n"));
    test.app.act(Action::CancelQuestion);
    test.app.act(Action::TypeLines);
    assert!(!typed(&mut test, "a\n"));
    test.app.act(Action::TypeLines);
    assert!(test.app.model.typing.contains("one"));
    test.app.act(Action::StopTyping("one".into()));
    test.wait_for_notice("Typing into One stopped before the end");
    assert!(test.app.model.typing.is_empty());
    let disc = test.folder.join("disc").to_str().unwrap().to_string();
    fs::write(&disc, "disc").unwrap();
    let chosen = News::File(FileFor::OtherDisc, Some(disc.clone().into()));
    test.app.act(Action::ChooseFile(FileFor::OtherDisc));
    // It is for the machine that it was opened for.
    let page = std::mem::replace(&mut test.app.model.page, Page::All);
    test.app.messenger().send(chosen);
    test.wait_for_notice("Changed the disc of One");
    test.app.model.page = page;
    let has = |app: &App, disc: Option<&str>| {
        let machine = app.model.machine("one").unwrap();
        machine.settings.as_ref().unwrap().dvd.as_deref() == disc
    };
    test.wait(|app| has(app, Some(&disc)));
    test.app.act(Action::ChangeDisc("one".into(), None));
    test.wait(|app| has(app, None));
    // The graphs go on without news from the machine.
    test.wait(|app| app.model.history.get("one").is_some_and(|h| h.len() > 1));
    test.power("one", Power::Suspend);
    test.wait_for("one", Status::Suspended);
    assert!(test.app.model.consoles.is_empty() && test.app.model.history.is_empty());
    let log = fs::read_to_string(Path::new(&log).join("log.txt")).unwrap();
    let expected = "key 4 true\nkey 102 true\nkey 102 false\ntype [[0, 4], [0, 40]]\n";
    assert_eq!(log, expected, "only while it runs");
    assert!(test.app.model.screens.is_empty());
    // Whoever starts it wants to see it.
    test.app.act(Action::Open(Page::Machine("one".into())));
    test.app.act(Action::Show(Tab::Copies));
    test.power("one", Power::Start);
    assert_eq!(test.app.model.tab, Tab::Screen);
    test.wait_for("one", Status::Running);
    // Its system switches it off, which the window says until it starts again.
    let is_told = |app: &App| {
        let notice = app.model.notice.as_ref();
        notice.is_some_and(|notice| notice.text == "One was switched off by its system")
    };
    let key = Input::Key {
        usage: 0xfe,
        pressed: true,
    };
    test.app.send_input("one", key);
    test.wait_for("one", Status::Off);
    assert!(is_told(&test.app));
    test.app.act(Action::Open(Page::All));
    assert!(is_told(&test.app));
    test.power("one", Power::Start);
    test.wait_for("one", Status::Running);
    assert_eq!(test.app.model.notice, None);
    test.app.act(Action::Open(Page::Machine("one".into())));
    // The first press only asks.
    test.power("one", Power::Off);
    assert_eq!(
        test.app.model.machine("one").unwrap().status,
        Status::Running
    );
    test.power("one", Power::Off);
    test.wait_for("one", Status::Off);

    let machine = test.app.model.machine("one").unwrap();
    let mut draft = vblub_app::model::Draft::new(machine.settings.as_ref().unwrap());
    draft.memory = 256;
    draft.name = "Uno".into();
    test.app.model.drafts.insert("one".into(), draft);
    test.app.act(Action::SaveSettings);
    test.wait_for_notice("Saved the settings of Uno");
    test.wait(|app| app.model.machine("one").unwrap().name() == "Uno");
    assert!(test.app.model.drafts.is_empty());

    test.app.act(Action::Lock("one".into(), true));
    test.wait_for_notice("Saved the settings of Uno");
    test.power("one", Power::Delete);
    test.power("one", Power::Delete);
    test.wait_for_notice("locked");
    test.app.act(Action::Lock("one".into(), false));
    test.wait_for_notice("Saved the settings of Uno");
    test.power("one", Power::Delete);
    test.power("one", Power::Delete);
    test.wait_for_notice("trash");
    test.wait(|app| app.model.machines().is_empty());
    assert_eq!(test.app.model.page, Page::All);
}

/// Only the process has the person's version of a file.
fn the_last_version_needs_an_answer() {
    let mut test = Test::new("versions");
    let files = || vec!["Letter".to_string()];
    let question = |power, closes| LastVersions {
        machine: "one".into(),
        files: files(),
        are_returning: false,
        is_unknown: false,
        power,
        closes,
    };
    let is_asked = |test: &mut Test, wanted: LastVersions| {
        test.wait(|app| !app.model.last_versions.is_empty());
        assert_eq!(test.app.model.last_versions, [wanted]);
    };
    test.create("One", "keeps a version", true);
    test.wait_for("one", Status::Running);
    test.power("one", Power::Suspend);
    is_asked(&mut test, question(Power::Suspend, false));
    test.wait_for("one", Status::Running);
    test.app.act(Action::KeepVersions("one".into()));
    assert!(test.app.model.last_versions.is_empty());
    // An answer to nothing does nothing.
    test.app.act(Action::LoseVersions("one".into()));
    test.power("one", Power::Off);
    test.power("one", Power::Off);
    is_asked(&mut test, question(Power::Off, false));
    // The window stays open, and goes on closing after the answer.
    test.app.close();
    test.wait(|app| app.model.last_versions == [question(Power::Suspend, true)]);
    assert!(!test.app.model.is_closing && !test.app.may_end());
    test.app.act(Action::LoseVersions("one".into()));
    test.wait(App::may_end);

    let mut test = Test::new("versions-off");
    test.create("One", "keeps a version", true);
    test.wait_for("one", Status::Running);
    // The guest shuts itself down.
    let key = Input::Key {
        usage: 0xfe,
        pressed: true,
    };
    test.app.send_input("one", key);
    is_asked(&mut test, question(Power::Off, false));
    let held = OnlyHere {
        files: files(),
        are_returning: false,
        is_unknown: false,
    };
    assert_eq!(test.app.model.holding.get("one"), Some(&held));
    test.app.act(Action::KeepVersions("one".into()));
    test.app.act(Action::AskForVersions("one".into()));
    is_asked(&mut test, question(Power::Off, false));
    test.app.act(Action::LoseVersions("one".into()));
    test.wait_for("one", Status::Off);
    assert!(test.app.model.holding.is_empty());

    // What was saved beside the machine does not go to the trash without a word.
    let rescued = test.folder.join("library/machines/one/rescued");
    fs::create_dir(&rescued).unwrap();
    fs::write(rescued.join("1 Letter"), "mine").unwrap();
    test.app.look();
    test.wait(|app| {
        let machine = app.model.machine("one");
        machine.is_some_and(|machine| machine.share.rescued.is_some())
    });
    test.power("one", Power::Delete);
    test.power("one", Power::Delete);
    let files = &test.app.model.last_versions[0].files;
    assert_eq!(files, &["1 Letter"]);
    test.app.act(Action::LoseVersions("one".into()));
    test.wait_for_notice("trash");
}

/// Nobody knows what would be lost with its process.
fn a_silent_machine_that_can_write_needs_an_answer() {
    let asks = |test: &mut Test, id: &str, power, closes| {
        // The machine has a minute for the first answer.
        let begin = Instant::now();
        while test.app.model.last_versions.is_empty() && begin.elapsed() < 2 * PATIENCE {
            _ = test.wakes.recv_timeout(Duration::from_millis(50));
            test.app.go_on();
            test.app.handle_news();
        }
        let question = LastVersions {
            machine: id.into(),
            files: vec![],
            are_returning: false,
            is_unknown: true,
            power,
            closes,
        };
        assert_eq!(test.app.model.last_versions, [question]);
        assert!(test.app.model.notice.is_none());
    };
    let mut test = Test::new("silent");
    test.create("One", "can write and hangs", true);
    test.wait_for("one", Status::Running);
    test.power("one", Power::Suspend);
    asks(&mut test, "one", Power::Suspend, false);
    test.app.act(Action::KeepVersions("one".into()));
    test.wait_for("one", Status::Running);
    // The window stays open. One that does not answer cannot be saved, so it is switched off.
    test.app.close();
    asks(&mut test, "one", Power::Suspend, true);
    assert!(!test.app.model.is_closing && !test.app.may_end());
    test.app.act(Action::LoseVersions("one".into()));
    test.wait(App::may_end);
}

/// One of two files is back. The other one still needs an answer.
fn a_question_stays_as_long_as_something_is_held() {
    let mut test = Test::new("two-versions");
    test.create("One", "keeps two versions", true);
    test.wait_for("one", Status::Running);
    test.power("one", Power::Off);
    test.power("one", Power::Off);
    let is_asked = |test: &mut Test, files: &[&str], are_returning: bool| {
        test.wait(|app| {
            let questions = &app.model.last_versions;
            let is_it = |one: &LastVersions| {
                one.files == files && one.are_returning == are_returning && one.power == Power::Off
            };
            questions.len() == 1 && is_it(&questions[0])
        });
    };
    let key = |test: &mut Test, usage| {
        let pressed = true;
        test.app.send_input("one", Input::Key { usage, pressed });
    };
    is_asked(&mut test, &["a", "b"], true);
    key(&mut test, 4);
    is_asked(&mut test, &["b"], true);
    key(&mut test, 5);
    is_asked(&mut test, &["b"], false);
    key(&mut test, 6);
    test.wait(|app| app.model.last_versions.is_empty());
    assert_eq!(
        test.app.model.machine("one").unwrap().status,
        Status::Running
    );
}

fn problems_are_shown() {
    let mut test = Test::new("problems");
    test.create("Bad", "cannot start", true);
    test.wait_for_notice("Bad: it cannot start");
    test.wait_for("bad", Status::Off);
    test.create("Full", "cannot save", true);
    test.wait_for("full", Status::Running);
    test.wait_for_notice("Full: no screen");
    test.power("full", Power::Suspend);
    test.wait_for_notice("Full: the disk is full");
    test.wait_for("full", Status::Running);
    // The program stays if a machine would be lost.
    test.app.close();
    test.wait_for_notice("Full: the disk is full");
    assert!(!test.app.may_end() && !test.app.model.is_closing);
    test.power("full", Power::Off);
    test.power("full", Power::Off);
    test.wait_for("full", Status::Off);

    // Names are taken only once, and somebody else runs this machine.
    test.app.act(Action::Open(Page::New));
    test.app.model.new.name = "full".into();
    test.app.act(Action::Create { start: false });
    test.wait_for_notice("already a machine");
    let library = Library::open(&test.folder.join("library")).unwrap();
    let claim = library.claim(&library.find("full").unwrap()).unwrap();
    test.app.look();
    test.wait_for("full", Status::InUse);
    drop(claim);
    // Noticed without anybody asking
    test.wait_for("full", Status::Off);
}

/// The dialogs of a system without any end like those where nobody chose something, but at once.
fn missing_dialogs_are_noticed() {
    let mut test = Test::new("dialogs");
    let mut after = |path: Option<&str>, milliseconds| {
        test.app.model.notice = None;
        let time = Duration::from_millis(milliseconds);
        let news = News::after_dialog(FileFor::OtherDisc, path.map(PathBuf::from), time);
        test.app.messenger().send(news);
        // It is there already.
        assert!(test.app.handle_news());
        test.app.model.notice.as_ref().map(|own| own.text.clone())
    };
    let told = after(None, 20);
    let is_told = told.is_some_and(|text| text.contains("this desktop has none for files"));
    assert_eq!(is_told, cfg!(target_os = "linux"));
    // Somebody closed it, or chose something.
    assert_eq!(after(None, 1000), None);
    assert_eq!(after(Some("/images/disc.iso"), 20), None);
}

fn groups_start_in_order() {
    let mut test = Test::new("groups");
    for (name, place) in [("A", 2), ("B", 1), ("C", 3)] {
        test.create(name, "", false);
        let id = name.to_lowercase();
        test.wait_for(&id, Status::Off);
        test.set_group(&id, place, u32::from(name == "B"));
    }
    let status = |app: &App, id: &str| app.model.machine(id).unwrap().status;
    let start = Instant::now();
    test.app.act(Action::StartGroup("daily".into()));
    assert_eq!(status(&test.app, "b"), Status::Starting);
    test.wait_for("b", Status::Running);
    assert_eq!(status(&test.app, "a"), Status::Off);
    assert!(test.app.model.starting.contains("daily"));
    test.wait_for("a", Status::Running);
    assert!(start.elapsed() >= Duration::from_secs(1));
    test.wait_for("c", Status::Running);
    test.wait(|app| app.model.starting.is_empty());

    test.app.act(Action::PauseAll);
    for id in ["a", "b", "c"] {
        test.wait_for(id, Status::Paused);
    }
    test.power("a", Power::Resume);
    test.wait_for("a", Status::Running);
    // While the second one waits
    test.app.act(Action::StartGroup("Daily".into()));
    test.wait_for("b", Status::Running);
    test.app.act(Action::StopStarting("Daily".into()));
    assert!(test.app.model.starting.is_empty());
    assert_eq!(status(&test.app, "c"), Status::Paused);
    test.app.act(Action::SuspendGroup("Daily".into()));
    for id in ["a", "b", "c"] {
        test.wait_for(id, Status::Suspended);
    }

    // The first failure ends it.
    test.create("Bad", "cannot start", false);
    test.wait_for("bad", Status::Off);
    test.set_group("bad", 1, 0);
    test.app.act(Action::StartGroup("Daily".into()));
    test.wait_for("b", Status::Running);
    test.wait_for_notice("Bad: ");
    test.wait(|app| app.model.starting.is_empty());
    test.wait_for("bad", Status::Off);
    assert_eq!(status(&test.app, "a"), Status::Suspended);
    test.app.close();
    test.wait(App::may_end);
}

fn disks_are_copied_from_images() {
    let mut test = Test::new("images");
    let image = test.folder.join("image");
    let mut data = vec![0; 1 << 20];
    data[512..514].copy_from_slice(b"PM");
    fs::write(&image, &data).unwrap();
    let choose = |test: &mut Test, name: &str| {
        let firmware = test.folder.join("firmware");
        fs::write(&firmware, "").unwrap();
        test.app.act(Action::Open(Page::New));
        test.app.model.new.name = name.into();
        test.app.model.new.disk = NewDisk::Copy;
        let firmware = firmware.to_str().unwrap().into();
        test.app.model.choose_file(FileFor::NewFirmware, firmware);
    };
    choose(&mut test, "Copy");
    test.app.act(Action::Create { start: false });
    test.wait_for_notice("choose the image");
    assert!(test.app.model.creating.is_none());

    let chosen = News::File(FileFor::NewDisk, Some(image.clone()));
    test.app.messenger().send(chosen);
    let check = |app: &App| {
        app.model
            .new
            .image
            .as_ref()
            .and_then(|own| own.check.clone())
    };
    test.wait(|app| check(app).is_some());
    assert_eq!(check(&test.app).unwrap().unwrap().size, 1 << 20);
    test.app.act(Action::Create { start: false });
    assert!(test.app.model.copying.is_some());
    test.wait(|app| app.model.creating.is_none());
    assert_eq!(test.app.model.page, Page::Machine("copy".into()));
    let folder = &test.app.model.machine("copy").unwrap().folder;
    assert!(fs::read(Path::new(folder).join("disk.img")).unwrap() == data);

    // Closing the window cancels it, and waits until nothing is left of it.
    choose(&mut test, "Two");
    let chosen = News::File(FileFor::NewDisk, Some(image));
    test.app.messenger().send(chosen);
    test.wait(|app| check(app).is_some());
    test.app.act(Action::Create { start: true });
    test.app.close();
    assert!(!test.app.may_end());
    test.wait(App::may_end);
}

fn unusable_discs_are_refused_at_once() {
    let mut test = Test::new("discs");
    let write = |name: &str, data: &[u8]| {
        let path = test.folder.join(name);
        fs::write(&path, data).unwrap();
        path
    };
    let raw = write("raw", &[1; 4096]);
    let secret = write("secret.iso", &b"encrcdsa".repeat(512));
    let send = |test: &Test, purpose, path: &Path| {
        let news = News::File(purpose, Some(path.into()));
        test.app.messenger().send(news);
    };
    let is = |disc: Option<&String>| disc.map(Path::new) == Some(&raw);
    test.create("One", "", false);
    test.app.act(Action::Open(Page::New));
    send(&test, FileFor::NewDvd, &raw);
    test.wait(|app| is(app.model.new.dvd.as_ref()));
    send(&test, FileFor::NewDvd, &secret);
    test.wait_for_notice("encryption");
    assert!(is(test.app.model.new.dvd.as_ref()));

    test.app.act(Action::Open(Page::Machine("one".into())));
    test.app.act(Action::Show(Tab::Settings));
    // The page makes it when it is drawn.
    let settings = test.app.model.machine("one").unwrap().settings.clone();
    let draft = Draft::new(&settings.unwrap());
    test.app.model.drafts.insert("one".into(), draft);
    send(&test, FileFor::Dvd, &secret);
    test.wait_for_notice("encryption");
    assert_eq!(test.app.model.drafts["one"].dvd, None);
    send(&test, FileFor::Dvd, &raw);
    test.wait(|app| is(app.model.drafts["one"].dvd.as_ref()));
}

/// A place for folders to share. A copy of this repository can be in a hidden folder,
/// and Windows has its temporary files among those of programs: neither can be shared.
fn place_to_share() -> PathBuf {
    if cfg!(windows) {
        env!("CARGO_TARGET_TMPDIR").into()
    } else {
        env::temp_dir()
    }
}

fn shared_folders_are_checked() {
    let mut test = Test::new("shared");
    test.create("One", "", false);
    test.app.act(Action::Open(Page::Machine("one".into())));
    test.app.act(Action::Show(Tab::Settings));
    let settings = test.app.model.machine("one").unwrap().settings.clone();
    let draft = Draft::new(&settings.unwrap());
    test.app.model.drafts.insert("one".into(), draft);
    let send = |test: &Test, path: &Path| {
        let news = News::File(FileFor::Shared, Some(path.into()));
        test.app.messenger().send(news);
    };
    send(&test, &test.folder.join("library/machines"));
    test.wait_for_notice("more than a guest should see");
    assert!(!test.app.model.drafts["one"].shares);
    let shared = place_to_share().join(format!("vblub-app-shares-{}", process::id()));
    fs::create_dir(&shared).unwrap();
    send(&test, &shared);
    test.wait(|app| app.model.drafts["one"].shares);
    test.app.act(Action::SaveSettings);
    test.wait(|app| {
        let settings = app.model.machine("one").unwrap().settings.as_ref();
        settings.unwrap().shared_folder.as_deref() == shared.to_str()
    });
    let missing = test.folder.join("missing").to_str().unwrap().to_string();
    test.app.act(Action::OpenFolder(missing));
    test.wait_for_notice("is not there");
    #[cfg(unix)]
    write_into(&mut test, &shared);
    #[cfg(unix)]
    answers_only_the_question(&mut test, &shared);
    fs::remove_dir(&shared).unwrap();
}

/// The page asks about one folder. Before the answer, another program changes the settings,
/// such as `vblub-manager set --share`. The yes must not count for the other folder.
#[cfg(unix)]
fn answers_only_the_question(test: &mut Test, shared: &Path) {
    use vblub_app::model::ShareQuestion;
    use vblub_manager::ShareWriting;
    let other = place_to_share().join(format!("vblub-app-other-{}", process::id()));
    fs::create_dir(&other).unwrap();
    let asked = || shared.to_str().unwrap().to_string();
    let ask = |question| Action::AskShare("one".into(), question);
    test.app.act(ask(ShareQuestion::Write(asked())));
    let seen = test.app.model.machine("one").unwrap().settings.clone();
    assert_eq!(seen.unwrap().shared_folder.as_deref(), shared.to_str());
    let library = Library::open_existing(&test.folder.join("library")).unwrap();
    let entry = library.with_id("one").unwrap();
    let mut settings = entry.settings.clone().unwrap();
    settings.shared_folder = other.to_str().map(Into::into);
    library.change(&entry, &settings).unwrap();
    test.app.act(Action::AllowShareWriting {
        id: "one".into(),
        folder: asked(),
        with_assistant: false,
    });
    test.wait_for_notice("another folder is shared now");
    test.wait(|app| {
        let settings = app.model.machine("one").unwrap().settings.as_ref();
        settings.unwrap().shared_folder.as_deref() == other.to_str()
    });
    let file = test.places.preferences.clone().unwrap();
    let writing = file.share_writing(&entry.folder, &other);
    // Nor do the old versions in the other folder go.
    let kept = other.join(".vblub-kept");
    fs::create_dir(&kept).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    fs::set_permissions(&kept, mode).unwrap();
    test.app.act(Action::CancelQuestion);
    test.app.act(ask(ShareQuestion::Empty(asked())));
    test.app.act(Action::EmptyKept("one".into(), asked()));
    test.wait_for_notice("another folder is shared now");
    assert!(kept.exists());
    fs::remove_dir(&kept).unwrap();
    fs::remove_dir(&other).unwrap();
    assert_ne!(
        writing,
        ShareWriting::On,
        "nobody was asked about this folder"
    );
}

/// The yes of the page counts for the machine, and the old versions go.
#[cfg(unix)]
fn write_into(test: &mut Test, shared: &Path) {
    use vblub_app::model::ShareQuestion;
    use vblub_manager::ShareWriting;
    let id = || "one".to_string();
    let writing = |app: &App| app.model.machine("one").unwrap().share.writing;
    test.wait(|app| writing(app) == Some(ShareWriting::Off));
    let path = || shared.to_str().unwrap().to_string();
    let allow = Action::AllowShareWriting {
        id: id(),
        folder: path(),
        with_assistant: false,
    };
    // Not without the question
    test.app.act(allow.clone());
    let ask = |question| Action::AskShare(id(), question);
    test.app.act(ask(ShareQuestion::Write(path())));
    test.app.act(Action::CancelQuestion);
    test.app.act(allow.clone());
    test.app.act(ask(ShareQuestion::Empty(path())));
    test.app.act(allow.clone());
    let file = test.places.preferences.clone().unwrap();
    assert_eq!(file.read().unwrap().share_writers, []);
    test.app.act(ask(ShareQuestion::Write(path())));
    test.app.act(allow);
    test.wait(|app| writing(app) == Some(ShareWriting::On));
    let share = &test.app.model.machine("one").unwrap().share;
    assert_eq!(share.real_folder, fs::canonicalize(shared).ok());
    assert_eq!(file.read().unwrap().share_writers.len(), 1);
    test.app.act(Action::ForbidShareWriting(id()));
    test.wait(|app| writing(app) == Some(ShareWriting::Off));

    let kept = shared.join(".vblub-kept");
    fs::create_dir(&kept).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    fs::set_permissions(&kept, mode).unwrap();
    fs::write(kept.join("old"), "old").unwrap();
    test.app.act(Action::CountKept(path()));
    test.wait(|app| {
        let kept = app
            .model
            .kept_files
            .as_ref()
            .and_then(|(_, kept)| kept.as_ref());
        kept.is_some_and(|kept| kept.as_ref().unwrap().files == 1)
    });
    test.app.act(ask(ShareQuestion::Empty(path())));
    test.app.act(Action::EmptyKept(id(), path()));
    test.wait_for_notice("Removed the old versions");
    assert!(!kept.exists());
}

fn preferences_are_used() {
    let mut test = Test::new("preferences");
    let file = test.places.preferences.take().unwrap();
    let text = |path: &Path| Some(path.to_str().unwrap().to_string());
    // Given at the start, so it stays.
    let send = |test: &Test, purpose, path: &Path| {
        let news = News::File(purpose, Some(path.into()));
        test.app.messenger().send(news);
    };
    let other = test.folder.join("other");
    fs::create_dir(&other).unwrap();
    send(&test, FileFor::Machines, &other);
    test.wait_for_notice("started with this folder");
    assert_eq!(file.read().unwrap().machines, None);

    // From now on like somebody who chose it on the page
    let library = test.folder.join("library");
    file.change(|all| all.machines = text(&library)).unwrap();
    let places = Places {
        folder: None,
        program: env::current_exe().unwrap(),
        preferences: Some(file.clone()),
        api: None,
    };
    let (sender, wakes) = mpsc::channel();
    test.app = App::new(places, move || _ = sender.send(()));
    test.wakes = wakes;
    test.wait(|app| app.model.machines.is_some());
    assert_eq!(text(&library), Some(test.app.model.library.clone()));
    test.create("One", "", true);
    test.wait_for("one", Status::Running);
    send(&test, FileFor::Machines, &other);
    test.wait_for_notice("while machines run: One");

    let prefer = |test: &mut Test, preference| test.app.act(Action::Prefer(preference));
    prefer(&mut test, Preference::AsksBeforeClosing(true));
    prefer(&mut test, Preference::ShowsSpeed(false));
    test.wait(|app| {
        let own = &app.model.preferences;
        own.asks_before_closing && !own.shows_speed
    });
    test.app.ask_to_close();
    assert!(test.app.model.asks_to_close && !test.app.model.is_closing);
    test.app.act(Action::CancelQuestion);
    test.wait_for("one", Status::Running);
    test.power("one", Power::Suspend);
    test.wait_for("one", Status::Suspended);

    // Nothing moves. A folder with other things in it gets one for the machines.
    fs::write(other.join("letter.txt"), "mine").unwrap();
    send(&test, FileFor::Machines, &other);
    test.wait_for_notice("still there");
    test.wait(|app| app.model.machines.as_ref().is_some_and(Vec::is_empty));
    let place = other.join("vBlub");
    assert_eq!(file.read().unwrap().machines, text(&place));
    assert!(place.join("machines").is_dir() && library.join("machines/one/run/state").exists());
    send(&test, FileFor::Machines, &library.join("machines"));
    test.wait_for_notice("still there");
    test.wait_for("one", Status::Suspended);
    assert_eq!(file.read().unwrap().machines, text(&library));

    // ROMs are found by themselves, also for a page that is open.
    let mut rom = vec![0; 2048];
    rom[..2].copy_from_slice(&[0x55, 0xaa]);
    rom[0x18..0x24].copy_from_slice(b"\x1c\0\0\0PCIR\x02\x10\x44\x4e");
    rom[0x30] = 1;
    fs::write(other.join("card"), &rom).unwrap();
    test.app.act(Action::Open(Page::New));
    send(&test, FileFor::Files, &other);
    test.wait(|app| app.model.new.rom(Graphics::Radeon9700).is_some());
    send(&test, FileFor::NewGpuRom, &other.join("letter.txt"));
    test.wait_for_notice("not the ROM");
    send(&test, FileFor::NewGpuRom, &other.join("card"));
    test.wait(|app| app.model.new.card == Graphics::Radeon9700);

    test.app.act(Action::MakeReport);
    test.wait(|app| app.model.report.is_some());
    let saved = test.folder.join("report.txt");
    send(&test, FileFor::Report, &saved);
    test.wait_for_notice("Saved the report");
    let report = fs::read_to_string(saved).unwrap();
    assert_eq!(Some(&report), test.app.model.report.as_ref());
    assert!(
        !report.contains("preferences") && !report.contains("One"),
        "{report}"
    );

    // A file of a newer version stays until somebody wants to start again.
    let path = test.folder.join("settings/vblub.json");
    fs::write(&path, "{\"version\": 99}").unwrap();
    prefer(&mut test, Preference::ShowsSpeed(true));
    test.wait_for_notice("another version");
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"version\": 99}");
    test.app.model.is_library_given = true;
    test.app.act(Action::StartPreferencesAgain);
    test.wait_for_notice("vblub.json.old");
    assert_eq!(file.read(), Ok(Preferences::default()));
    // Without machines that run, there is nothing to ask.
    test.app.ask_to_close();
    test.wait(App::may_end);
}

fn home_networks_need_a_yes() {
    let mut test = Test::new("home");
    let file = test.places.preferences.take().unwrap();
    let ids = ["one", "two"];
    for (name, faults) in [("One", ""), ("Two", "is older")] {
        test.create(name, faults, false);
        let id = name.to_lowercase();
        test.wait_for(&id, Status::Off);
        let settings = &test.app.model.machine(&id).unwrap().settings;
        let mut draft = vblub_app::model::Draft::new(settings.as_ref().unwrap());
        draft.network = Network::Nat;
        draft.forwards = vec![["50080".into(), "80".into()]];
        // Made up, and the stand-in opens nothing.
        (draft.is_open, draft.open_to) = (true, "10.1.2.0/24".into());
        test.app.act(Action::Open(Page::Machine(id.clone())));
        test.app.model.drafts.insert(id, draft);
        test.app.act(Action::SaveSettings);
        test.wait_for_notice("Saved the settings");
    }
    let is = |app: &App, id: &str, wanted: &Openness| app.model.openness.get(id) == Some(wanted);
    let allow = |test: &mut Test, may| {
        let preference = Preference::HomeNetwork(may);
        test.app.act(Action::Prefer(preference));
        test.wait(|app| app.model.preferences.allowed.home_network == may);
    };
    test.power("one", Power::Start);
    test.wait(|app| is(app, "one", &Openness::Closed));
    allow(&mut test, true);
    test.power("one", Power::Suspend);
    test.wait_for("one", Status::Suspended);
    assert!(!test.app.model.openness.contains_key("one"));
    for id in ids {
        test.power(id, Power::Start);
        test.wait(|app| is(app, id, &Openness::Open));
    }

    // Somebody else switches it off, and this window notices.
    file.change(|all| all.allowed.home_network = false).unwrap();
    test.wait_for_notice("One is closed to your home network now");
    test.wait(|app| !app.model.preferences.allowed.home_network);
    let problem = Openness::StillOpen("it is older".into());
    test.wait(|app| is(app, "two", &problem));
    test.power("two", Power::Suspend);
    test.wait_for("two", Status::Suspended);
    assert!(!test.app.model.openness.contains_key("two"));

    // A file of a newer version allows nothing, and stays.
    allow(&mut test, true);
    let path = test.folder.join("settings/vblub.json");
    let newer = r#"{"version": 99, "allowed": {"home-network": true}}"#;
    fs::write(&path, newer).unwrap();
    test.app.act(Action::Open(Page::Settings));
    test.wait(|app| app.model.preferences_problem.is_some());
    assert_eq!(test.app.model.preferences, Preferences::default());
    test.power("two", Power::Start);
    test.wait(|app| is(app, "two", &Openness::Closed));
    assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    test.app.close();
    test.wait(App::may_end);
}

fn disks_are_checked() {
    let mut test = Test::new("checks");
    test.create("One", "", false);
    test.wait_for("one", Status::Off);
    let disk = || ("one".to_string(), false);
    let is_done = |app: &App| app.model.jobs.iter().all(|job| job.result.is_some());
    test.app.act(Action::CheckDisk("one".into(), false));
    // Nothing else uses its disks meanwhile.
    assert_eq!(test.app.model.machine("one").unwrap().status, Status::Busy);
    test.app.act(Action::CheckDisk("one".into(), false));
    assert_eq!(test.app.model.jobs.len(), 1);
    test.wait(is_done);
    // Nobody has erased it yet.
    let found = &test.app.model.checks[&disk()];
    assert_eq!(found.condition, DiskCondition::Unknown);
    test.wait_for("one", Status::Off);

    // Only after the question, and it changes nothing then.
    test.app.act(Action::ShrinkDisk("one".into(), false));
    assert!(is_done(&test.app));
    test.app.act(Action::AskShrinking("one".into(), false));
    test.app.act(Action::ShrinkDisk("one".into(), false));
    test.wait(is_done);
    let jobs = &test.app.model.jobs;
    let result = jobs[0].result.clone().unwrap();
    assert!(jobs.len() == 1 && result.unwrap_err().contains("Nothing was changed"));
    let number = jobs[0].number;
    test.app.act(Action::CloseJob(number));
    assert!(test.app.model.jobs.is_empty());

    // Nothing is left of one that somebody cancels.
    test.app.act(Action::CheckDisk("one".into(), false));
    let number = test.app.model.jobs[0].number;
    test.app.act(Action::CancelJob(number));
    assert!(test.app.model.jobs[0].is_cancelled);
    test.wait(is_done);
    // Unless it was faster
    let model = &test.app.model;
    assert_eq!(model.checks.contains_key(&disk()), !model.jobs.is_empty());

    // Whoever uses the machine can change everything.
    test.app.act(Action::CheckDisk("one".into(), false));
    test.wait(is_done);
    test.wait_for("one", Status::Off);
    assert!(test.app.model.checks.contains_key(&disk()));
    test.power("one", Power::Start);
    assert!(test.app.model.checks.is_empty());
    test.wait_for("one", Status::Running);
    // Not while it runs
    test.app.act(Action::CheckDisk("one".into(), false));
    assert!(is_done(&test.app));

    // Closing the window waits until nothing works on a disk.
    test.power("one", Power::Off);
    // The first press only asks.
    test.power("one", Power::Off);
    test.wait_for("one", Status::Off);
    test.app.act(Action::CheckDisk("one".into(), false));
    test.app.close();
    assert!(!test.app.may_end());
    test.wait(App::may_end);
}

fn disks_in_use_are_asked_about() {
    let mut test = Test::new("real-disk");
    test.create("One", "", false);
    let settings = &test.app.model.machine("one").unwrap().settings;
    let mut draft = Draft::new(settings.as_ref().unwrap());
    // Nobody has this one, so nothing can happen to a disk of this computer.
    draft.real_disk = Some(ChosenDisk {
        model: "vBlub test, does not exist".into(),
        serial: Some("none".into()),
        size: 512 * 12_345,
    });
    test.app.act(Action::Open(Page::Machine("one".into())));
    test.app.model.drafts.insert("one".into(), draft);
    test.app.act(Action::SaveSettings);
    test.wait_for_notice("Saved the settings");
    let has_disk = |app: &App| {
        let settings = &app.model.machine("one").unwrap().settings;
        settings.as_ref().unwrap().real_disk.is_some()
    };
    test.wait(has_disk);

    // A missing one is no question: the start itself says so.
    test.power("one", Power::Start);
    // Whoever has a window needs no command.
    test.wait_for_notice(if CAN_READ_REAL_DISKS {
        "or no machine may get it; \"Choose disk…\" in its settings"
    } else {
        "One: "
    });
    test.wait_for("one", Status::Off);
    assert_eq!(test.app.model.disk_in_use, None);

    let volumes = |names: &[&str]| {
        let names = names.iter().map(|name| (*name).into()).collect();
        News::DiskPlaces("one".into(), StartFrom::Disc, Ok(names))
    };
    test.app.messenger().send(volumes(&["/Volumes/Old"]));
    test.wait(|app| app.model.disk_in_use.is_some());
    test.app.act(Action::EjectAndStart);
    assert!(test.app.model.disk_in_use.as_ref().unwrap().is_ejecting);
    // It cannot be ejected. The question stays, and nothing has started.
    test.wait(|app| app.model.notice.as_ref().is_some_and(|it| it.is_problem));
    let question = test.app.model.disk_in_use.clone().unwrap();
    assert!(!question.is_ejecting && question.from == StartFrom::Disc);
    test.wait_for("one", Status::Off);
    test.app.act(Action::KeepDisk);
    assert_eq!(test.app.model.disk_in_use, None);
    // An answer that nobody waits for any more starts nothing.
    test.app.messenger().send(News::DiskEjected(Ok(())));
    test.app.handle_news();
    test.wait_for("one", Status::Off);
}

fn machines_go_on_after_their_disk_is_unmounted() {
    let mut test = Test::new("unmounted");
    test.create("One", "", true);
    test.wait_for("one", Status::Running);
    let is_mounted = || {
        let news = RealDiskNews {
            state: RealDiskState::Mounted,
            disk: "Old Disk (40.0 GB)".into(),
            message: Some("/media/me/Old".into()),
        };
        HostNews::Report(Report::RealDisk(news))
    };
    test.app
        .messenger()
        .send(News::Host("one".into(), is_mounted()));
    test.wait(|app| app.model.disk_trouble("one").is_some());
    // It has no real disk, so that nothing of this computer is unmounted.
    test.app.act(Action::EjectAndGoOn("one".into()));
    assert!(test.app.model.ejecting.contains("one"));
    test.wait_for_notice("One: One has no real disk");
    assert!(test.app.model.ejecting.is_empty());
    test.wait_for("one", Status::Running);

    // Once nothing is mounted any more, it looks at its disk again, which means to go on.
    test.power("one", Power::Pause);
    test.wait_for("one", Status::Paused);
    let unmounted = || News::DiskEjectedAgain("one".into(), Ok(()));
    test.app.messenger().send(unmounted());
    test.wait_for("one", Status::Running);

    // It has noticed that by itself and goes on already.
    test.app.model.real_disk_news.clear();
    test.power("one", Power::Pause);
    test.wait_for("one", Status::Paused);
    test.app.messenger().send(unmounted());
    test.app.handle_news();
    thread::sleep(Duration::from_millis(100));
    test.app.handle_news();
    test.wait_for("one", Status::Paused);
}

const SILENT: &str = "the guest is not heard: no reason";
const CANNOT_DRAW: &str = "the Radeon draws no 3D pictures: no reason";

/// For 3D pictures only if the window itself finds a card
fn notices_name_the_way_without_the_sandbox() {
    let mut test = Test::new("way");
    let way = ". If this began with an update of your system, try it without Protection in \
               the settings of vBlub";
    for (count, (fault, problem, has_card, no_sandbox, is_named)) in [
        ("is not heard", SILENT, false, false, true),
        ("is not heard", SILENT, true, true, false),
        ("cannot draw", CANNOT_DRAW, true, false, true),
        ("cannot draw", CANNOT_DRAW, false, false, false),
        ("cannot draw", CANNOT_DRAW, true, true, false),
    ]
    .into_iter()
    .enumerate()
    {
        test.app.model.has_card = has_card;
        let preference = Preference::NoSandbox(no_sandbox);
        test.app.act(Action::Prefer(preference));
        test.wait(|app| app.model.preferences.allowed.no_sandbox == no_sandbox);
        let name = format!("M{count}");
        test.create(&name, fault, true);
        let expected = format!("{name}: {problem}{}", if is_named { way } else { "" });
        test.wait(|app| {
            let notice = app.model.notice.as_ref();
            notice.is_some_and(|notice| notice.text == expected)
        });
        test.app.act(Action::CloseNotice);
    }
}

fn missing_cards_stay_told() {
    let mut test = Test::new("no-card");
    test.create("One", "finds no card", true);
    test.wait_for("one", Status::Running);
    test.wait(|app| app.model.no_cards.contains_key("one"));
    // For pages that do not say it themselves
    test.wait_for_notice("One: Games and other 3D pictures are missing");

    // Other news replaces the notice, and what the machine does changes nothing.
    test.app.model.tell("something else");
    test.power("one", Power::Pause);
    test.wait_for("one", Status::Paused);
    test.power("one", Power::Resume);
    test.wait_for("one", Status::Running);
    test.power("one", Power::Reset);
    test.power("one", Power::Reset);
    test.wait_for("one", Status::Running);
    let text = |app: &App| app.model.no_card("one");
    assert_eq!(text(&test.app).unwrap(), graphics::MISSING);

    // Each new process looks again.
    test.power("one", Power::Suspend);
    test.wait_for("one", Status::Suspended);
    assert_eq!(text(&test.app), None);
    test.power("one", Power::Start);
    test.wait_for("one", Status::Running);
    test.wait(|app| text(app).is_some());
    test.app.act(Action::CloseNoCard("one".into()));
    assert_eq!(text(&test.app), None);
    assert_eq!(test.app.model.notice, None);
}

fn clocks_can_be_slow() {
    let mut test = Test::new("clocks");
    test.create("One", "", true);
    test.wait_for("one", Status::Running);
    let slow = |app: &App| app.model.slow_clocks.get("one").copied();
    assert_eq!(slow(&test.app), None);
    let go_on = |test: &mut Test, power: Power| {
        test.power("one", Power::Pause);
        test.wait_for("one", Status::Paused);
        test.power("one", power);
        if power.question().is_some() {
            test.power("one", power);
        }
        test.wait_for("one", Status::Running);
    };
    go_on(&mut test, Power::Resume);
    assert_eq!(slow(&test.app), Some(7200));
    // The guest does not catch up by itself.
    go_on(&mut test, Power::Resume);
    assert_eq!(slow(&test.app), Some(14_400));
    // It starts again, although it goes on for that first.
    go_on(&mut test, Power::Reset);
    assert_eq!(slow(&test.app), None);
    go_on(&mut test, Power::Resume);
    assert_eq!(slow(&test.app), Some(7200));
    test.app.act(Action::CloseClock("one".into()));
    assert_eq!(slow(&test.app), None);

    // Suspending changes nothing about it, but switching off does.
    go_on(&mut test, Power::Resume);
    test.power("one", Power::Suspend);
    test.wait_for("one", Status::Suspended);
    test.power("one", Power::Start);
    test.wait_for("one", Status::Running);
    // A machine that was saved runs before its events are read.
    test.wait(|app| slow(app) == Some(14_400));
    // The first one asks.
    test.power("one", Power::Off);
    test.power("one", Power::Off);
    test.wait_for("one", Status::Off);
    assert_eq!(slow(&test.app), None);
}

fn assistants_get_their_switches() {
    let mut test = Test::new("assistants");
    test.create("One", "", false);
    test.wait(|app| app.model.machine("one").is_some());
    let choice = |app: &App| {
        let all = app.model.assistants.as_ref().unwrap();
        let machine = app.model.machine("one").unwrap();
        machine.assistants.as_ref().unwrap().choice(all)
    };
    assert_eq!(choice(&test.app), AssistantChoice::default());
    let one = |change| Action::SetMachineAssistants("one".into(), change);
    let all = |switch, is_on| Action::SetAssistants(AssistantChange { switch, is_on });
    // Without waiting in between: none of them may undo another one.
    for action in [
        all(AssistantSwitch::All, true),
        all(AssistantSwitch::Ability(Ability::See), true),
        all(AssistantSwitch::Ability(Ability::Use), true),
        all(AssistantSwitch::Create, true),
        all(AssistantSwitch::Ability(Ability::Use), false),
        one(MachineChange::All(true)),
        one(MachineChange::Ability(Ability::See, true)),
        one(MachineChange::Ability(Ability::Power, true)),
        one(MachineChange::Ability(Ability::See, false)),
    ] {
        test.app.act(action);
    }
    let expected = AssistantChoice {
        is_on: true,
        abilities: [Ability::Power].into(),
    };
    test.wait(|app| choice(app) == expected);
    let expected = AssistantSettings {
        is_on: true,
        abilities: [Ability::See].into(),
        creates: true,
        ..AssistantSettings::default()
    };
    test.wait(|app| app.model.assistants.as_ref() == Ok(&expected));

    // Less than what counts for a machine that an assistant made is always possible.
    test.create("Two", "", false);
    test.wait(|app| app.model.machine("two").is_some());
    let library = Library::open(&test.folder.join("library")).unwrap();
    let entry = library.with_id("two").unwrap();
    let mut settings = entry.settings.clone().unwrap();
    settings.locked = true;
    library.change(&entry, &settings).unwrap();
    let made = "{\"version\": 1, \"made\": [\"see\", \"power\"]}";
    let file = entry.folder.join("assistants.json");
    fs::write(&file, made).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Some systems let the group change new files, and vBlub refuses those.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    test.app.act(all(AssistantSwitch::UseOwn, true));
    test.wait(|app| app.model.assistants.as_ref().unwrap().uses_own);
    let less = MachineChange::Ability(Ability::Power, false);
    test.app
        .act(Action::SetMachineAssistants("two".into(), less));
    let expected = AssistantChoice {
        is_on: true,
        abilities: [Ability::See].into(),
    };
    test.wait(|app| {
        let all = app.model.assistants.as_ref().unwrap();
        let two = app.model.machine("two").unwrap().assistants.as_ref();
        // The app can have looked while the test wrote half of the file above.
        two.is_ok_and(|two| two.choice(all) == expected)
    });
    test.app.act(all(AssistantSwitch::UseOwn, false));
    // Otherwise its change could come after the damage below, and repair the file.
    test.wait(|app| !app.model.assistants.as_ref().unwrap().uses_own);

    // Nobody can read them, but switching off works.
    let folder = PathBuf::from(&test.app.model.machine("one").unwrap().folder);
    fs::write(folder.join("assistants.json"), "{").unwrap();
    let preferences = test.places.preferences.as_ref().unwrap();
    let file = preferences.api_folder().with_file_name("assistants.json");
    fs::write(&file, "{").unwrap();
    test.app.look();
    test.app.act(Action::ShowProgram(ProgramTab::Assistants));
    test.wait(|app| app.model.assistants.is_err());
    test.wait(|app| app.model.machine("one").unwrap().assistants.is_err());
    test.app.act(one(MachineChange::All(false)));
    test.app.act(Action::ForgetAssistants);
    test.wait(|app| app.model.assistants == Ok(AssistantSettings::default()));
    test.wait(|app| app.model.machine("one").unwrap().assistants.is_ok());
    assert_eq!(choice(&test.app), AssistantChoice::default());

    // The page sees what others do.
    AssistantsFile::beside(test.places.preferences.as_ref().unwrap())
        .change(|all| all.empties_trash = true)
        .unwrap();
    test.wait(|app| app.model.assistants.as_ref().unwrap().empties_trash);
    // Only after a question
    let list = file.with_file_name("assistants-log.jsonl");
    fs::write(&list, "").unwrap();
    test.app.act(Action::ForgetDeeds);
    test.app.act(Action::AskForgetDeeds);
    assert!(list.exists());
    test.app.act(Action::ForgetDeeds);
    test.wait(|_| !list.exists());
}

/// The installer of the Linux package replaces the folder of a version.
#[cfg(unix)]
fn assistants_find_later_versions() {
    let test = Test::new("lasting");
    let place = test.folder.join("vblub-app");
    let line = |folder: &str| {
        let places = Places {
            folder: Some(test.folder.join("library")),
            program: place.join(folder).join("vblub"),
            preferences: None,
            api: None,
        };
        let setup = App::new(places, || ()).model.assistant_setup;
        setup.map(|setup| setup.program)
    };
    let expected = |folder: &str| {
        let path = place.join(folder).join("vblub-manager");
        Ok(format!("{} assistant", path.display()))
    };
    for version in ["1", "2"] {
        fs::create_dir_all(place.join(version)).unwrap();
        assert!(line(version).unwrap_err().contains("is missing"));
        fs::write(place.join(version).join("vblub-manager"), "").unwrap();
    }
    // An unpacked package without an installation
    assert_eq!(line("1"), expected("1"));
    let current = place.join("current");
    for version in ["1", "2"] {
        _ = fs::remove_file(&current);
        std::os::unix::fs::symlink(version, &current).unwrap();
        assert_eq!(line(version), expected("current"));
        assert_eq!(line("current"), expected("current"));
    }
    // It is not the one that counts, so it stays what it is.
    assert_eq!(line("1"), expected("1"));
}

/// A machine that somebody put into the folder while the window is open
fn strangers_are_asked_about() {
    let mut test = Test::new("strangers");
    test.create("Own", "", false);
    test.wait(|app| app.model.machine("own").is_some());
    let shared = test.folder.join("shared");
    fs::create_dir(&shared).unwrap();
    let library = Library::open(&test.folder.join("library")).unwrap();
    let firmware = test.folder.join("firmware ");
    let rom = test.folder.join("card.rom");
    let mut contents = [0; 0x40];
    contents[0x18] = 0x20;
    contents[0x20..0x28].copy_from_slice(b"PCIR\x02\x10\x66\x49");
    fs::write(&rom, contents).unwrap();
    for name in ["Yes", "No"] {
        let settings = Settings {
            gpu_rom: Some(rom.to_str().unwrap().into()),
            shared_folder: Some(shared.to_str().unwrap().into()),
            disk: Disk::None,
            ..Settings::new(
                name.into(),
                System::MacOsX,
                library.keep_firmware(&firmware).unwrap(),
            )
        };
        library.create(&settings, 0).unwrap();
    }
    test.app.look();
    let asks = |app: &App, id: &str| {
        let machine = app.model.machine(id);
        machine.is_some_and(|machine| machine.elsewhere.is_some())
    };
    test.wait(|app| asks(app, "yes") && asks(app, "no"));
    // One that was made here is known.
    assert!(!asks(&test.app, "own"));
    // On Windows, looking for a folder can tell another computer who the person is.
    let folder_of = |app: &App, id: &str| app.model.machine(id).unwrap().share.real_folder.clone();
    assert_eq!(folder_of(&test.app, "yes"), None);
    assert_eq!(folder_of(&test.app, "no"), None);
    // The same is true for a ROM.
    let card_of = |app: &App, id: &str| app.model.machine(id).unwrap().graphics;
    assert_eq!(card_of(&test.app, "yes"), Graphics::Unknown);
    test.power("yes", Power::Start);
    test.wait_for_notice("Yes comes from elsewhere and runs without");
    test.wait_for("yes", Status::Running);
    let entry = library.with_id("yes").unwrap();
    let log = || fs::read_to_string(entry.folder.join("log.txt")).unwrap();
    let elsewhere = test.app.model.machine("yes").unwrap().elsewhere.clone();
    let shown = vec![("yes".into(), elsewhere.unwrap().wants)];
    test.app.act(Action::AcceptMachines(shown));
    test.wait_for_notice("From its next start on");
    test.wait(|app| !asks(app, "yes"));
    assert_eq!(folder_of(&test.app, "yes"), shared.canonicalize().ok());
    assert_eq!(card_of(&test.app, "yes"), Graphics::Radeon9000);
    test.power("yes", Power::Suspend);
    test.wait_for("yes", Status::Suspended);
    assert!(!log().contains("--share"), "{}", log());
    test.power("yes", Power::Start);
    test.wait_for("yes", Status::Running);
    test.power("yes", Power::Suspend);
    test.wait_for("yes", Status::Suspended);
    assert!(log().contains("--share"), "{}", log());

    test.app.act(Action::LeaveOut("no".into()));
    test.wait_for_notice("do not name these things any more");
    test.wait(|app| !asks(app, "no"));
    let settings = library.with_id("no").unwrap().settings.unwrap();
    assert_eq!(settings.shared_folder, None);

    // If nobody can tell, nobody looks for anything, also for a machine that had its yes.
    let own = test.folder.join("settings");
    fs::remove_file(own.join("known-machines.json")).unwrap();
    fs::write(own.join("vblub.json"), "damaged").unwrap();
    test.app.look();
    let unsure = |app: &App, id: &str| app.model.machine(id).unwrap().unsure.is_some();
    test.wait(|app| unsure(app, "yes") && unsure(app, "own"));
    assert_eq!(folder_of(&test.app, "yes"), None);
}

/// Somebody replaces the folder of a machine while the window is open.
fn replaced_machines_are_asked_about() {
    let mut test = Test::new("replaced");
    let shared = test.folder.join("shared");
    fs::create_dir(&shared).unwrap();
    let library = Library::open(&test.folder.join("library")).unwrap();
    let asks = |app: &App, id: &str| app.model.machine(id).unwrap().elsewhere.is_some();
    let firmware = test.folder.join("firmware ");
    for id in ["one", "two"] {
        test.create(id, "", false);
        test.wait_for(id, Status::Off);
        // The answers to all looks so far
        for _ in 0..10 {
            test.app.handle_news();
            thread::sleep(Duration::from_millis(50));
        }
        let folder = library.with_id(id).unwrap().folder;
        let copy = folder.with_extension("copy");
        fs::create_dir(&copy).unwrap();
        for file in fs::read_dir(&folder).unwrap() {
            let file = file.unwrap();
            if file.file_type().unwrap().is_file() {
                fs::copy(file.path(), copy.join(file.file_name())).unwrap();
            }
        }
        fs::remove_dir_all(&folder).unwrap();
        fs::rename(&copy, &folder).unwrap();
        let entry = library.with_id(id).unwrap();
        let settings = Settings {
            shared_folder: Some(shared.to_str().unwrap().into()),
            // Any other one is a question, too, and it could not start without.
            firmware: library.keep_firmware(&firmware).unwrap(),
            ..entry.settings.clone().unwrap()
        };
        library.change(&entry, &settings).unwrap();
        test.app.handle_news();
        assert!(!asks(&test.app, id));
        if id == "one" {
            test.app.act(Action::Open(Page::Machine("one".into())));
            test.wait(|app| asks(app, "one"));
        }
    }
    // Nobody has looked at the page of this one.
    test.power("two", Power::Start);
    test.wait_for_notice("two comes from elsewhere and runs without");
    test.wait_for("two", Status::Running);
    assert!(asks(&test.app, "two"));
    let folder = library.with_id("two").unwrap().folder;
    test.power("two", Power::Suspend);
    test.wait_for("two", Status::Suspended);
    let log = fs::read_to_string(folder.join("log.txt")).unwrap();
    assert!(!log.contains("--share"), "{log}");
}

fn viewers_are_let_in() {
    let mut test = Test::new("viewers");
    test.create("One", "", false);
    let viewers = |app: &App| app.model.machine("one").unwrap().viewers.clone().unwrap();
    test.wait(|app| app.model.machine("one").is_some_and(|m| m.viewers.is_ok()));
    let off = viewers(&test.app);
    assert!(!off.is_on);
    // There is no password yet.
    test.app.act(Action::ShowPassword("one".into()));
    let on = ViewerSettings {
        is_on: true,
        ..off.clone()
    };
    test.app.act(Action::SetViewers("one".into(), on.clone()));
    test.wait_for_notice("Viewers can see One at port");
    test.wait(|app| viewers(app) == on);
    let show = |test: &mut Test| {
        test.app.act(Action::ShowPassword("one".into()));
        test.wait(|app| app.model.password.is_some());
        test.app.model.password.clone().unwrap().1.0
    };
    let first = show(&mut test);
    test.app.act(Action::RenewPassword("one".into()));
    assert!(test.app.model.password.is_none());
    test.wait_for_notice("There is a new password");
    assert_ne!(show(&mut test), first);
    // It is the person's own.
    test.app.look();
    let mut is_asked = false;
    for _ in 0..40 {
        test.app.handle_news();
        let machine = test.app.model.machine("one").unwrap();
        is_asked |= machine.elsewhere.is_some();
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!is_asked);
    // An answer that comes late must not show the old one again, whichever wish was
    // first.
    let wishes = [Action::ShowPassword, Action::RenewPassword];
    for n in 0..20 {
        test.app.act(wishes[n % 2]("one".into()));
        test.app.act(wishes[1 - n % 2]("one".into()));
        test.wait_for_notice("There is a new password");
        assert!(test.app.model.password.is_none());
    }
    // One of these answers can still be on its way, but not this one.
    let last = show(&mut test);
    let library = Library::open(&test.folder.join("library")).unwrap();
    let password = library.viewer_password(&library.find("One").unwrap());
    assert_eq!(password, Ok(Some(last)));
    test.app.act(Action::SetViewers("one".into(), off.clone()));
    assert!(test.app.model.password.is_none());
    test.wait_for_notice("No viewer can see One");
    test.wait(|app| viewers(app) == off);
}

fn copies_are_made_and_destroyed() {
    let mut test = Test::new("copies");
    test.create("One", "", false);
    test.wait_for("one", Status::Off);
    let id = || "one".to_string();
    let snapshots = |app: &App| {
        let machine = app.model.machine("one").unwrap();
        machine.snapshots.as_ref().unwrap().len()
    };
    test.app.act(Action::TakeSnapshot(id(), " Fresh ".into()));
    // Nothing else uses its disks meanwhile.
    assert_eq!(test.app.model.machine("one").unwrap().status, Status::Busy);
    test.power("one", Power::Start);
    test.wait_for_notice("Took the snapshot “Fresh”");
    test.wait(|app| snapshots(app) == 1);
    test.wait_for("one", Status::Off);
    test.app.act(Action::TakeSnapshot(id(), "fresh".into()));
    test.wait_for_notice("One: there is already a snapshot");
    test.wait_for("one", Status::Off);

    // Of one that runs, too. It goes on afterwards.
    let has_picture = |app: &mut App| app.picture("one").is_some();
    test.power("one", Power::Start);
    test.wait_for("one", Status::Running);
    test.app.act(Action::TakeSnapshot(id(), "Open".into()));
    let status = |app: &App| app.model.machine("one").unwrap().status;
    assert_eq!(status(&test.app), Status::TakingSnapshot);
    // Not twice
    test.app.act(Action::TakeSnapshot(id(), "Again".into()));
    test.wait_for_notice("Took the snapshot “Open”");
    test.wait_for("one", Status::Running);
    assert!(has_picture(&mut test.app));
    test.wait(|app| snapshots(app) == 2);
    test.app.act(Action::TakeSnapshot(id(), "open".into()));
    test.wait_for_notice("One: there is already a snapshot");
    test.wait_for("one", Status::Running);

    // One by itself can be wanted meanwhile.
    let automatic = Automatic {
        often: Often::Day,
        kept: 3,
    };
    let is_set = move |app: &App, wanted| app.model.machine("one").unwrap().automatic == wanted;
    test.app.act(Action::SetAutomatic(id(), Some(automatic)));
    test.wait_for_notice("takes snapshots by itself");
    test.wait(|app| is_set(app, Ok(Some(automatic))));
    test.app.act(Action::SetAutomatic(id(), None));
    test.wait(|app| is_set(app, Ok(None)));

    // Back to it: the machine is suspended then.
    let go_back = || SnapshotUse::GoBack;
    test.power("one", Power::Off);
    test.power("one", Power::Off);
    test.wait_for("one", Status::Off);
    test.app
        .act(Action::AskSnapshot(id(), "Open".into(), go_back()));
    test.app
        .act(Action::UseSnapshot(id(), "Open".into(), go_back()));
    test.wait_for_notice("Went back to Open");
    test.wait_for("one", Status::Suspended);
    let now = |app: &App| app.model.machine("one").unwrap().now;
    assert_eq!(now(&test.app).before, Some(1));
    test.power("one", Power::Start);
    test.wait_for("one", Status::Running);
    test.power("one", Power::Off);
    test.power("one", Power::Off);
    test.wait_for("one", Status::Off);
    // What there was before is in the first one, so nothing had to be kept.
    assert_eq!(snapshots(&test.app), 2);
    let (open, delete) = (|| "Open".to_string(), SnapshotUse::Delete);
    test.app.act(Action::AskSnapshot(id(), open(), delete));
    test.app.act(Action::UseSnapshot(id(), open(), delete));
    test.wait(|app| snapshots(app) == 1);
    test.wait_for("one", Status::Off);

    // Its page stays open, so the one of the clone opens.
    assert_eq!(test.app.model.page, Page::Machine(id()));
    test.app.act(Action::Clone {
        id: id(),
        name: "Two".into(),
        kind: CloneKind::Linked,
        keeps_address: false,
    });
    test.wait_for_notice("Made “Two”");
    assert_eq!(test.app.model.page, Page::Machine("two".into()));
    test.wait_for("one", Status::Off);
    test.app.act(Action::Clone {
        id: id(),
        name: "two".into(),
        kind: CloneKind::Full,
        keeps_address: false,
    });
    test.wait_for_notice("One: ");
    test.wait_for("one", Status::Off);

    test.app.act(Action::SetTemplate("two".into(), true));
    test.wait_for_notice("Two is a template now");
    test.wait_for("two", Status::Template);
    test.power("two", Power::Start);
    assert_eq!(
        test.app.model.machine("two").unwrap().status,
        Status::Template
    );
    test.app.act(Action::Clone {
        id: "two".into(),
        name: "Three".into(),
        kind: CloneKind::Linked,
        keeps_address: false,
    });
    test.wait_for_notice("Made “Three”");
    test.wait_for("three", Status::Off);
    test.wait_for("two", Status::Template);

    let discards = |app: &App| {
        let machine = app.model.machine("three").unwrap();
        machine.settings.as_ref().unwrap().discards_changes
    };
    let three = || "three".to_string();
    test.app.act(Action::SetDiscarding(three(), true));
    assert_eq!(test.app.model.machine("three").unwrap().status, Status::Off);
    test.app.act(Action::AskDiscarding(three()));
    test.app.act(Action::SetDiscarding(three(), true));
    test.wait_for_notice("lost for good");
    test.wait(discards);
    test.wait_for("three", Status::Off);
    test.app.act(Action::SetDiscarding(three(), false));
    test.wait_for_notice("keeps its changes");
    test.wait(|app| !discards(app));
    test.wait_for("three", Status::Off);
    test.app.act(Action::EnlargeDisk(three(), false, 1000));
    test.wait_for_notice("has 1000 GB now");
    test.wait(|app| app.model.machine("three").unwrap().disk_sizes[0] == Some(1000 << 30));

    // Nothing happens without a question for the same thing.
    let delete = || Action::UseSnapshot(id(), "Fresh".into(), SnapshotUse::Delete);
    test.app.act(delete());
    let back = Action::AskSnapshot(id(), "Fresh".into(), SnapshotUse::GoBack);
    test.app.act(back);
    test.app.act(delete());
    assert_eq!(test.app.model.machine("one").unwrap().status, Status::Off);
    let ask = Action::AskSnapshot(id(), "Fresh".into(), SnapshotUse::Delete);
    test.app.act(ask);
    test.app.act(delete());
    test.wait_for_notice("frees no space");
    test.wait(|app| snapshots(app) == 0);
    test.wait_for("one", Status::Off);

    let count = |app: &App| app.model.trash.as_ref().unwrap().items.len();
    test.wait(|app| count(app) == 2);
    test.app.act(Action::EmptyTrash);
    test.app.act(Action::AskEmptyTrash);
    test.power("three", Power::Delete);
    test.power("three", Power::Delete);
    test.wait_for_notice("Moved Three to the trash");
    test.wait(|app| count(app) == 3);
    // It was not there when somebody asked.
    test.app.act(Action::EmptyTrash);
    test.wait_for_notice("Destroyed");
    test.wait(|app| count(app) == 1);
    test.app.act(Action::AskEmptyTrash);
    test.app.act(Action::EmptyTrash);
    test.wait_for_notice("Destroyed");
    test.wait(|app| count(app) == 0);
    let library = Library::open(&test.folder.join("library")).unwrap();
    assert_eq!(library.trash(), Ok(vec![]));
    for name in ["One", "Two"] {
        let entry = library.find(name).unwrap();
        assert_eq!(entry.settings.unwrap().disk, Disk::Growing);
    }
}

/// They do what the command line does, whose own tests are in `vblub-manager`.
fn other_programs_use_machines() {
    let mut test = Test::new("others");
    test.create("One", "", false);
    test.wait_for("one", Status::Off);
    // The path of a socket must be short.
    let place = if cfg!(unix) {
        "/tmp".into()
    } else {
        env::temp_dir()
    };
    let api = place.join(format!("vb-app-{}", process::id()));
    let library = test.folder.join("library");
    let start = |test: &mut Test, api: &Path| {
        let (sender, wakes) = mpsc::channel();
        let places = Places {
            folder: Some(library.clone()),
            program: env::current_exe().unwrap(),
            preferences: test.places.preferences.clone(),
            api: Some(api.into()),
        };
        test.app = App::new(places, move || _ = sender.send(()));
        test.wakes = wakes;
        test.wait(|app| app.model.machines.is_some());
    };
    // Without that, the window works as before, and says so.
    start(&mut test, &api.join("x".repeat(200)));
    test.wait_for_notice("cannot use the machines of this window: the path");
    start(&mut test, &api);
    let find = || Others::find(&api, &library, "test");
    // It lets others in on another thread.
    let mut others = loop {
        let others = find();
        if others.has_window() {
            break others;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    others.start("one", StartFrom::Usual).unwrap();
    test.wait_for("one", Status::Running);
    // The open page shows an assistant that was refused.
    test.app.act(Action::ShowProgram(ProgramTab::Assistants));
    test.wait(|app| app.model.assistants.is_ok());
    assert_eq!(test.app.model.last_heard, None);
    let found = local::connect(&api).unwrap().pop().unwrap();
    let mut assistant = found.connection.unwrap();
    let hello = r#"{"id":1,"request":"hello","protocol":1,"program":"Claude","for":"assistant"}"#;
    writeln!(assistant, "{hello}").unwrap();
    test.wait(|app| {
        let last = app.model.last_heard.as_ref();
        last.is_some_and(|last| last.program == "Claude")
    });
    // Both change the same machine, and the window shows it.
    let mut others = find();
    assert_eq!(others.machine("one").unwrap().name, "One");
    others.ask("one", Wish::Pause).unwrap();
    test.wait_for("one", Status::Paused);
    test.power("one", Power::Resume);
    test.wait_for("one", Status::Running);
    others.ask("one", Wish::Reset).unwrap();
    test.wait_for_notice("Another program reset One");

    // The command line made a machine, and changed the settings of vBlub.
    let entry = Library::open(&library).unwrap();
    let old = entry.find("one").unwrap().settings.unwrap();
    let new = vblub_manager::Settings {
        name: "New".into(),
        ..old
    };
    entry.create(&new, 0).unwrap();
    let file = test.places.preferences.clone().unwrap();
    file.change(|all| all.shows_speed = false).unwrap();
    others.look_again();
    test.wait_for("new", Status::Off);
    test.wait(|app| !app.model.preferences.shows_speed);

    others.ask("one", Wish::PowerOff).unwrap();
    test.wait_for("one", Status::Off);
    let notice = test.app.model.notice.clone().unwrap();
    assert_eq!(notice.text, "Another program switched One off");
    others.start("one", StartFrom::Usual).unwrap();
    test.wait_for("one", Status::Running);
    assert_eq!(test.app.model.notice, None);
    test.app.close();
    test.wait(App::may_end);
    // Whoever comes now is too late, but learns why.
    let refused = others.start("one", StartFrom::Usual).unwrap_err();
    assert!(refused.contains("closing"), "{refused}");
    // The end of the window is the end for others, too.
    let (_, wakes) = mpsc::channel();
    let places = Places {
        folder: Some(library.clone()),
        program: env::current_exe().unwrap(),
        preferences: test.places.preferences.clone(),
        api: None,
    };
    std::mem::replace(&mut test.app, App::new(places, || ())).end();
    test.wakes = wakes;
    assert!(others.ask("one", Wish::Pause).is_err());
    assert!(!find().has_window());
    _ = fs::remove_dir_all(&api);
}

fn discs_start_machines_once() {
    let mut test = Test::new("from-disc");
    test.create("One", "", false);
    test.wait_for("one", Status::Off);
    let known = test.places.preferences.as_ref().map(KnownMachines::beside);
    let library = Library::open(&test.folder.join("library")).unwrap();
    // As the command line changes it
    let library = library.knowing(known);
    let disc = test.folder.join("disc");
    fs::write(&disc, "disc").unwrap();
    let entry = library.find("one").unwrap();
    let mut settings = entry.settings.clone().unwrap();
    settings.dvd = Some(disc.to_str().unwrap().into());
    library.change(&entry, &settings).unwrap();
    test.app.act(Action::Open(Page::Machine("one".into())));
    for (power, is_from_disc) in [(Power::StartFromDisc, true), (Power::Start, false)] {
        test.power("one", power);
        assert_eq!(test.app.model.tab, Tab::Screen);
        test.wait_for("one", Status::Running);
        test.power("one", Power::Suspend);
        test.wait_for("one", Status::Suspended);
        // Now it is complete.
        let log = fs::read_to_string(entry.folder.join("log.txt")).unwrap();
        assert_eq!(log.contains("--start-from"), is_from_disc, "{log}");
        // It would not begin from anywhere.
        test.power("one", Power::StartFromDisc);
        assert_eq!(
            test.app.model.machine("one").unwrap().status,
            Status::Suspended
        );
        test.power("one", Power::DiscardState);
        test.power("one", Power::DiscardState);
        test.wait_for("one", Status::Off);
    }
}

fn closing_saves_everything() {
    let mut test = Test::new("closing");
    for (name, id) in [("One", "one"), ("Two", "two")] {
        test.create(name, "", true);
        test.wait_for(id, Status::Running);
    }
    test.power("two", Power::Pause);
    test.wait_for("two", Status::Paused);
    assert!(!test.app.may_end());
    test.app.close();
    test.wait(App::may_end);
    test.wait_for("one", Status::Suspended);
    test.wait_for("two", Status::Suspended);
    // Nothing starts any more.
    test.power("one", Power::Start);
    assert_eq!(
        test.app.model.machine("one").unwrap().status,
        Status::Suspended
    );
}
