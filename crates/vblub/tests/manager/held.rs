//! The last version of a file from the shared folder: the manager with the real process, in
//! which a real guest saved.

use super::{
    Folder, PATIENCE, Settings,
    programs::held::{GUESTS, OWNERS, Place, forbid, wait_until},
    settings, text,
};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use vblub_control::{Event, MachineState, ShareNotice};
use vblub_manager::{
    Command, Condition, Entry, Library, PreferencesFile, Report, Running, ShareState, Worker,
};

struct Test {
    folder: Folder,
    place: Place,
    library: Library,
    entry: Entry,
    preferences: PreferencesFile,
}

impl Test {
    /// None where no machine may write
    fn new(name: &str) -> Option<Self> {
        let place = Place::new(name)?;
        let folder = format!("{name}-{}", process::id());
        let folder = Folder(Path::new(env!("CARGO_TARGET_TMPDIR")).join(folder));
        _ = fs::remove_dir_all(&folder.0);
        fs::create_dir(&folder.0).unwrap();
        let library = Library::open(&folder.0.join("library")).unwrap();
        let settings = Settings {
            shared_folder: Some(text(&place.shared)),
            dvd: None,
            ..settings(&place.firmware, Path::new(""))
        };
        let entry = library.create(&settings, 1 << 20).unwrap();
        let preferences = PreferencesFile::in_folder(&folder.0.join("own"));
        // So the machine in it is the person's from the first look on.
        let usual = text(&folder.0.join("library"));
        preferences
            .change(|all| all.machines = Some(usual))
            .unwrap();
        preferences
            .allow_share_writing(&entry.folder, &place.shared, false)
            .unwrap();
        Some(Self {
            folder,
            place,
            library,
            entry,
            preferences,
        })
    }

    /// The program with the variable that lets it stop. The manager has no way to say that.
    fn program(&self) -> PathBuf {
        let path = self.folder.0.join("vblub");
        let (variable, value) = self.place.variable();
        let vblub = env!("CARGO_BIN_EXE_vblub");
        let script = format!(
            "#!/bin/sh\necho $$ > '{}'\n{variable}='{}' exec '{vblub}' \"$@\"\n",
            self.folder.0.join("number").display(),
            value.display()
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    /// To the last process that [`Test::program`] became
    fn signal(&self, name: &str) {
        let number = fs::read_to_string(self.folder.0.join("number")).unwrap();
        let mut kill = process::Command::new("kill");
        assert!(kill.args([name, number.trim()]).status().unwrap().success());
    }

    fn spare(&self) -> PathBuf {
        self.entry.folder.join("run/spare")
    }

    fn start(&self) -> (Worker, Receiver<Report>) {
        let (sender, reports) = mpsc::channel();
        let claim = self.library.claim(&self.entry).unwrap();
        let report = move |report| _ = sender.send(report);
        let preferences = Some(self.preferences.clone());
        let worker = Worker::start(claim, self.program(), preferences, false, report);
        (worker, reports)
    }

    /// A machine of which only the process has the owner's version
    fn start_and_lose(&self) -> (Worker, Receiver<Report>) {
        let (worker, reports) = self.start();
        wait_for(&reports, |report| {
            matches!(report, Report::State(MachineState::Running)).then_some(())
        });
        forbid(&self.spare(), true);
        self.place.lose_version();
        wait_until(|| self.told("is only in the running machine now") == 1);
        (worker, reports)
    }

    /// How many notices for the person say this
    fn told(&self, part: &str) -> usize {
        let notices = self.entry.share_notices();
        notices.iter().filter(|one| one.text.contains(part)).count()
    }

    fn rescued(&self) -> Vec<String> {
        let (place, names) = self.entry.rescued().unwrap_or_default();
        let read = |name: &String| fs::read_to_string(place.join(name)).unwrap();
        assert!(names.iter().all(|name| read(name) == OWNERS));
        names
    }
}

impl Test {
    /// The process, if it has not ended
    fn process(&self) -> Option<String> {
        let number = fs::read_to_string(self.folder.0.join("number")).ok()?;
        let number = number.trim();
        let command = fs::read(format!("/proc/{number}/cmdline")).ok()?;
        // The number can be that of another one by now.
        let is_own = String::from_utf8_lossy(&command).contains(&*text(&self.entry.folder));
        is_own.then(|| number.into())
    }
}

impl Drop for Test {
    /// A process that holds a version waits for a place, which it never gets after this.
    fn drop(&mut self) {
        if self.spare().exists() {
            forbid(&self.spare(), false);
        }
        if let Some(number) = self.process() {
            _ = process::Command::new("kill")
                .args(["-KILL", &number])
                .status();
        }
    }
}

/// Also if the test fails before it ends its machine
#[test]
fn no_process_outlives_its_test() {
    let Some(test) = Test::new("outlives") else {
        return;
    };
    let mut running = start_running(&test);
    forbid(&test.spare(), true);
    test.place.lose_version();
    wait_until(|| {
        running.events().unwrap();
        test.told("is only in the running machine now") == 1
    });
    drop(running);
    thread::sleep(Duration::from_secs(2));
    let number = test.process().expect("it waits for a place");
    drop(test);
    let is_there = || {
        let command = fs::read(format!("/proc/{number}/cmdline")).unwrap_or_default();
        String::from_utf8_lossy(&command).contains("outlives")
    };
    wait_until(|| !is_there());
}

#[track_caller]
fn wait_for<T>(reports: &Receiver<Report>, choose: impl Fn(&Report) -> Option<T>) -> T {
    loop {
        let report = reports.recv_timeout(PATIENCE).unwrap();
        if let Some(found) = choose(&report) {
            return found;
        }
        if let Report::Ended(problem) = report {
            panic!("it ended: {problem:?}");
        }
    }
}

#[track_caller]
fn wait_for_question(reports: &Receiver<Report>) {
    let files = wait_for(reports, |report| match report {
        Report::OnlyHere(only_here) => {
            assert!(!only_here.are_returning);
            Some(only_here.files.clone())
        }
        Report::Problem(problem) => panic!("{problem}"),
        _ => None,
    });
    assert_eq!(files, ["Letter"]);
}

#[track_caller]
fn wait_for_end(reports: &Receiver<Report>) {
    let problem = wait_for(reports, |report| match report {
        Report::Ended(problem) => Some(problem.clone()),
        _ => None,
    });
    assert_eq!(problem, None);
}

/// Whoever wants to end it is asked, and the version comes back when it can.
#[test]
fn the_real_process_is_asked_about() {
    let Some(test) = Test::new("asked") else {
        return;
    };
    let (worker, reports) = test.start_and_lose();
    for command in [Command::PowerOff, Command::Save, Command::PowerOff] {
        worker.send(command);
        wait_for_question(&reports);
        assert_eq!(test.library.condition(&test.entry), Ok(Condition::InUse));
    }
    assert!(!test.entry.folder.join("run/state").exists());
    assert_eq!(test.place.letter(), GUESTS);
    test.place.forbid(false);
    worker.send(Command::Save);
    wait_for_end(&reports);
    assert_eq!(test.library.condition(&test.entry), Ok(Condition::Saved));
    assert_eq!(test.place.letter(), OWNERS);
    assert_eq!(test.told("is back in its place"), 1);
    assert!(test.rescued().is_empty());

    // The saved machine goes on, and can lose nothing at its end.
    let (worker, reports) = test.start();
    worker.send(Command::PowerOff);
    wait_for_end(&reports);
}

#[test]
fn the_real_process_loses_a_version_on_purpose() {
    let Some(test) = Test::new("lost") else {
        return;
    };
    let (worker, reports) = test.start_and_lose();
    worker.send(Command::PowerOff);
    wait_for_question(&reports);
    worker.send(Command::GiveUpVersions);
    worker.send(Command::PowerOff);
    wait_for_end(&reports);
    assert_eq!(test.place.letter(), GUESTS);
    assert!(test.rescued().is_empty());
}

/// The answer counts for the save and for the end of the process after it.
#[test]
fn the_real_process_loses_a_version_and_is_saved() {
    let Some(test) = Test::new("lost-saved") else {
        return;
    };
    let (worker, reports) = test.start_and_lose();
    worker.send(Command::Save);
    wait_for_question(&reports);
    worker.send(Command::GiveUpVersions);
    worker.send(Command::Save);
    wait_for_end(&reports);
    assert_eq!(test.library.condition(&test.entry), Ok(Condition::Saved));
    assert_eq!(test.place.letter(), GUESTS);
    assert!(test.rescued().is_empty());
}

/// There is room only in the machine's folder: nobody is asked, and a notice says where
/// the version is.
#[test]
fn versions_of_the_real_process_are_rescued() {
    let Some(test) = Test::new("rescued") else {
        return;
    };
    let (worker, reports) = test.start_and_lose();
    forbid(&test.spare(), false);
    worker.send(Command::PowerOff);
    wait_for_end(&reports);
    assert_eq!(test.rescued(), ["1 Letter"]);
    assert_eq!(test.told("“1 Letter” in "), 1);
    let refused = test.library.delete(&test.entry).unwrap_err();
    assert!(refused.contains("“1 Letter”"), "{refused}");
}

/// A large version needs its time, and nobody knows yet whether it finds its way back.
#[test]
fn the_real_process_is_not_killed_while_it_writes() {
    let Some(test) = Test::new("slow") else {
        return;
    };
    let claim = test.library.claim(&test.entry).unwrap();
    let preferences = Some(test.preferences.clone());
    let mut running = Running::start(claim, &test.program(), preferences).unwrap();
    test.place.slow_down(true);
    test.place.lose_version();
    wait_until(|| {
        let events = running.events().unwrap();
        let is_said = |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Returning { file }) if file == "Letter");
        events.iter().any(is_said)
    });
    test.place.forbid(false);
    running.limit_patience(Duration::from_secs(2));
    for _ in 0..2 {
        let refused = running.power_off().unwrap_err();
        assert!(refused.contains("“Letter”"), "{refused}");
        assert!(refused.contains("still being written back"), "{refused}");
        assert_eq!(running.only_here().files, ["Letter"]);
        assert!(running.only_here().are_returning);
    }
    assert_eq!(test.library.condition(&test.entry), Ok(Condition::InUse));
    test.place.slow_down(false);
    wait_until(|| test.place.has_owners());
    running.limit_patience(PATIENCE);
    running.power_off().unwrap();
    assert!(test.place.has_owners());
    // There was nothing to worry about.
    assert!(test.entry.share_notices().is_empty());
}

/// The manager is gone, as if it was killed. The process saves the machine and stays until
/// there is room. The next start says where the version is. The manager can also go in the
/// middle of saving.
#[test]
fn the_next_start_finds_what_a_process_rescued_alone() {
    for is_in_the_middle in [false, true] {
        let Some(test) = Test::new(&format!("alone-{is_in_the_middle}")) else {
            return;
        };
        let start = || {
            let claim = test.library.claim(&test.entry).unwrap();
            let preferences = Some(test.preferences.clone());
            Running::start(claim, &test.program(), preferences).unwrap()
        };
        let running = start();
        forbid(&test.spare(), true);
        test.place.remove_version();
        // This closes the connection, and says nothing before.
        let running = if is_in_the_middle {
            drop(running);
            None
        } else {
            Some(running)
        };
        test.place.go_on();
        if let Some(mut running) = running {
            wait_until(|| {
                running.events().unwrap();
                test.told("is only in the running machine now") == 1
            });
        }
        wait_until(|| test.entry.folder.join("run/state").exists());
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(test.library.condition(&test.entry), Ok(Condition::InUse));
        assert!(test.rescued().is_empty());
        forbid(&test.spare(), false);
        wait_until(|| test.library.condition(&test.entry) == Ok(Condition::Saved));
        assert_eq!(test.told("“1 Letter” in "), 0);
        // It is still where the process has put it.
        let refused = test.library.delete(&test.entry).unwrap_err();
        assert!(refused.contains("“1 Letter”"), "{refused}");
        assert_eq!(test.rescued(), ["1 Letter"]);

        let mut running = start();
        assert_eq!(test.rescued(), ["1 Letter"]);
        assert_eq!(test.told("“1 Letter” in "), 1);
        running.power_off().unwrap();
        assert_eq!(test.told("“1 Letter” in "), 1);
    }
}

/// Somebody removes the old version before it has its name, and nothing is in the way of
/// writing it once more. That is the usual case, and takes as long as any other writing of
/// a large file.
#[test]
fn outside_the_first_writing_has_its_time() {
    for gives_up in [false, true] {
        let Some(test) = Test::new(&format!("first-{gives_up}")) else {
            return;
        };
        let claim = test.library.claim(&test.entry).unwrap();
        let preferences = Some(test.preferences.clone());
        let mut running = Running::start(claim, &test.program(), preferences).unwrap();
        test.place.slow_down(true);
        test.place.remove_version();
        test.place.forbid(false);
        test.place.go_on();
        let unfinished = || {
            test.place
                .files()
                .into_iter()
                .find(|(_, length)| *length == 0)
        };
        wait_until(|| unfinished().is_some());
        // It writes. A part must not look like an old version.
        let (name, _) = unfinished().unwrap();
        assert!(name.contains("(from "), "{name}");
        running.limit_patience(Duration::from_secs(2));
        running.power_off().unwrap_err();
        assert_eq!(running.only_here().files, ["Letter"]);
        assert!(running.only_here().are_returning);
        if gives_up {
            running.give_up_versions();
            running.power_off().unwrap();
            assert!(unfinished().is_none_or(|(name, _)| name.contains("(from ")));
            continue;
        }
        test.place.slow_down(false);
        let is_whole =
            |(name, length): &(String, u64)| name == "Letter" && *length == OWNERS.len() as u64;
        // The guest's has another length.
        assert_ne!(OWNERS.len(), GUESTS.len());
        wait_until(|| test.place.files().iter().any(is_whole));
        running.limit_patience(PATIENCE);
        running.power_off().unwrap();
        assert!(test.entry.share_notices().is_empty());
    }
}

/// The question comes because the process is still writing, and the person answers "Leave
/// it on", for which the window sends nothing. No order may be left in the process.
#[test]
fn outside_a_machine_that_is_left_on_stays_on() {
    let Some(test) = Test::new("left-on") else {
        return;
    };
    let (claim, preferences) = (test.library.claim(&test.entry).unwrap(), &test.preferences);
    let mut running = Running::start(claim, &test.program(), Some(preferences.clone())).unwrap();
    test.place.slow_down(true);
    test.place.lose_version();
    wait_until(|| {
        let events = running.events().unwrap();
        let is_said =
            |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Returning { .. }));
        events.iter().any(is_said)
    });
    test.place.forbid(false);
    // The process answers before the manager gives up.
    let refused = running.power_off().unwrap_err();
    assert!(refused.contains("still being written back"), "{refused}");
    assert_eq!(running.only_here().files, ["Letter"]);
    assert_eq!(running.state(), MachineState::Running);
    // "Leave it on"
    test.place.slow_down(false);
    // To its place, or among the old versions if the folders were open again before the
    // process tried it the first time; see the next test.
    let is_whole = |(_, length): &(String, u64)| *length == OWNERS.len() as u64;
    let begin = std::time::Instant::now();
    while !test.place.files().iter().any(is_whole) {
        let files = test.place.files();
        assert!(begin.elapsed() < PATIENCE, "it does not come: {files:?}");
        thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..30 {
        let events = running.events().unwrap();
        if !events.is_empty() {
            println!("{events:?}, {:?}", running.state());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let result = running.pause();
    println!("pause: {result:?}");
    assert_eq!(
        result,
        Ok(()),
        "it is off, although the answer was to leave it on"
    );
}

/// Nobody has the old version any more, but the process can write it once more at once. Then
/// the guest's save is good, and the owner's version is an old one like any other.
#[test]
fn a_version_that_is_written_at_once_is_an_old_one() {
    let Some(test) = Test::new("at-once") else {
        return;
    };
    let mut running = start_running(&test);
    test.place.slow_down(true);
    test.place.remove_version();
    test.place.forbid(false);
    test.place.go_on();
    wait_until(|| {
        let events = running.events().unwrap();
        let is_said =
            |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Returning { .. }));
        events.iter().any(is_said)
    });
    test.place.slow_down(false);
    let is_whole = |(_, length): &(String, u64)| *length == OWNERS.len() as u64;
    wait_until(|| test.place.files().iter().any(is_whole));
    // Nobody is asked, and it stays so.
    running.power_off().unwrap();
    let files = test.place.files();
    println!("{files:?}");
    assert_eq!(test.place.letter(), GUESTS);
    assert!(files.iter().any(is_whole), "{files:?}");
}

/// The person takes the permission to write away while a version is written back, and then
/// wants to switch the machine off, but leaves it on when the question comes.
#[test]
fn outside_no_order_waits_behind_the_end_of_writing() {
    let Some(test) = Test::new("behind") else {
        return;
    };
    let (claim, preferences) = (test.library.claim(&test.entry).unwrap(), &test.preferences);
    let mut running = Running::start(claim, &test.program(), Some(preferences.clone())).unwrap();
    test.place.slow_down(true);
    test.place.lose_version();
    wait_until(|| {
        let events = running.events().unwrap();
        let is_said =
            |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Returning { .. }));
        events.iter().any(is_said)
    });
    test.place.forbid(false);
    preferences
        .forbid_share_writing(&test.entry.folder)
        .unwrap();
    let begin = std::time::Instant::now();
    running.look_at_preferences();
    println!(
        "forbidden: {:?}, {:?}",
        running.share_state(),
        begin.elapsed()
    );
    let refused = running.power_off().unwrap_err();
    println!("power off: {refused}, {:?}", begin.elapsed());
    assert_eq!(running.only_here().files, ["Letter"]);
    // "Leave it on"
    test.place.slow_down(false);
    wait_until(|| test.place.has_owners());
    for _ in 0..30 {
        running.events().unwrap();
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        running.pause(),
        Ok(()),
        "it is off, although it was left on"
    );
}

/// The process stands still while the guest saves, and somebody has removed the old version.
/// It says that the order came too late, but does not know yet what it holds.
#[test]
fn a_process_that_is_awake_again_is_not_killed() {
    let Some(test) = Test::new("awake") else {
        return;
    };
    let claim = test.library.claim(&test.entry).unwrap();
    let preferences = Some(test.preferences.clone());
    let mut running = Running::start(claim, &test.program(), preferences).unwrap();
    test.place.remove_version();
    test.place.forbid(false);
    test.signal("-STOP");
    // The order counts for 10 seconds of these.
    running.limit_patience(Duration::from_secs(12));
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(10_700));
            test.signal("-CONT");
            thread::sleep(Duration::from_millis(500));
            test.place.go_on();
        });
        running.power_off()
    });
    // What the process says gets to the log by another way than its answer.
    let log = || fs::read_to_string(test.entry.folder.join("log.txt")).unwrap();
    wait_until(|| log().contains("came too late"));
    if result.is_err() {
        assert_eq!(running.only_here().files, ["Letter"]);
        running.limit_patience(PATIENCE);
        ask_again(|| running.power_off()).unwrap();
    }
    // In its place, or among the old ones
    let files = test.place.files();
    let is_owners = |(_, length): &(String, u64)| *length == OWNERS.len() as u64;
    assert!(files.iter().any(is_owners), "{result:?}, {files:?}");
}

/// It stands still and has said nothing. If it may write into the shared folder, nobody knows
/// what would be lost with it.
#[test]
fn a_silent_process_that_can_write_is_asked_about() {
    let Some(test) = Test::new("silent") else {
        return;
    };
    let claim = test.library.claim(&test.entry).unwrap();
    let preferences = Some(test.preferences.clone());
    let mut running = Running::start(claim, &test.program(), preferences).unwrap();
    let log = || fs::read_to_string(test.entry.folder.join("log.txt")).unwrap();
    assert!(running.only_here().is_nothing());
    // It says this before its guest begins. Until then, nothing can be lost with it.
    wait_until(|| {
        running.events().unwrap();
        running.share_state() == &ShareState::Writes
    });
    test.signal("-STOP");
    running.limit_patience(Duration::from_millis(500));
    for _ in 0..2 {
        for end in [Running::save, Running::power_off] {
            let refused = end(&mut running).unwrap_err();
            assert!(vblub_manager::is_about_versions(&refused), "{refused}");
            let only_here = running.only_here();
            assert!(only_here.is_unknown && only_here.files.is_empty());
            assert_eq!(running.state(), MachineState::Running);
        }
    }
    // "Leave it on", and it answers again. Then nobody has to be asked.
    test.signal("-CONT");
    running.limit_patience(PATIENCE);
    ask_again(|| running.pause()).unwrap();
    running.resume().unwrap();
    test.place.go_on();
    wait_until(|| test.place.letter() == GUESTS);
    let condition = |it: &Test| it.library.condition(&it.entry);
    assert_eq!(condition(&test), Ok(Condition::InUse), "{}", log());
    // "Switch it off anyway"
    test.signal("-STOP");
    running.limit_patience(Duration::from_millis(500));
    running.power_off().unwrap_err();
    running.limit_patience(PATIENCE);
    let begin = std::time::Instant::now();
    running.give_up_versions();
    running.power_off().unwrap();
    let waited = begin.elapsed();
    assert!(waited < Duration::from_secs(4), "{waited:?}");
    assert!(running.only_here().is_nothing());
    drop(running);
    assert_eq!(condition(&test), Ok(Condition::Off));
}

/// The same with the thread that the window uses, and its real patience
#[test]
fn the_question_about_a_silent_process_reaches_the_window() {
    let Some(test) = Test::new("silent-window") else {
        return;
    };
    let (worker, reports) = test.start();
    wait_for(&reports, |report| {
        matches!(report, Report::Share(ShareState::Writes)).then_some(())
    });
    test.signal("-STOP");
    worker.send(Command::Save);
    let is_unknown = |report: &Report| match report {
        Report::OnlyHere(only_here) => Some(only_here.is_unknown),
        Report::Problem(problem) => panic!("{problem}"),
        _ => None,
    };
    assert!(wait_for(&reports, is_unknown));
    worker.send(Command::GiveUpVersions);
    worker.send(Command::PowerOff);
    wait_for_end(&reports);
}

/// Without the switch, nothing keeps a process that hangs.
#[test]
fn a_silent_process_that_only_reads_ends() {
    let Some(test) = Test::new("silent-reads") else {
        return;
    };
    test.preferences
        .forbid_share_writing(&test.entry.folder)
        .unwrap();
    let claim = test.library.claim(&test.entry).unwrap();
    let preferences = Some(test.preferences.clone());
    let mut running = Running::start(claim, &test.program(), preferences).unwrap();
    assert_eq!(running.share_state(), &ShareState::ReadOnly);
    test.signal("-STOP");
    running.limit_patience(Duration::from_millis(500));
    let refused = running.save().unwrap_err();
    assert!(!vblub_manager::is_about_versions(&refused), "{refused}");
    running.power_off().unwrap();
    assert!(running.only_here().is_nothing());
}

/// Without a stop: a real writing, and "Force off" with very little patience at any moment
/// of it, also before the process knows what it holds. Either the person is asked, or the
/// version is there.
#[test]
fn outside_no_moment_of_writing_loses_a_version() {
    const LENGTH: u64 = 48 << 20;
    let (mut asked, mut unknown) = (0, 0);
    for round in 0..12 {
        let Some(test) = Test::new(&format!("moment-{round}")) else {
            return;
        };
        let letter = test.place.shared.join("Letter");
        let file = fs::File::options().write(true).open(&letter).unwrap();
        file.set_len(LENGTH).unwrap();
        drop(file);
        let claim = test.library.claim(&test.entry).unwrap();
        let preferences = Some(test.preferences.clone());
        let mut running = Running::start(claim, &test.program(), preferences).unwrap();
        test.place.remove_version();
        test.place.forbid(false);
        test.place.go_on();
        thread::sleep(Duration::from_millis(round * 7));
        running.limit_patience(Duration::from_millis(20));
        let result = running.power_off();
        let asks = !running.only_here().is_nothing();
        asked += usize::from(asks);
        unknown += usize::from(running.only_here().is_unknown);
        assert_eq!(result.is_err(), asks);
        running.limit_patience(PATIENCE);
        if asks {
            running.power_off().unwrap();
        }
        let files = test.place.files();
        assert!(
            files.iter().any(|(_, length)| *length == LENGTH) || test.entry.rescued().is_some(),
            "round {round}, asked: {asks}, {files:?}"
        );
        // A part must not have the name of an old version.
        let is_part = |(name, length): &&(String, u64)| {
            *length != LENGTH && *length != GUESTS.len() as u64 && !name.contains("(from ")
        };
        assert_eq!(files.iter().find(is_part), None);
    }
    println!("asked {asked} times, {unknown} of them without knowing");
}

/// The same with "Save and close", which has failed for the person. A state that is written
/// later is older than the disks, and the next start must not go on with it.
#[test]
fn outside_no_late_save_stays_beside_a_running_machine() {
    let Some(test) = Test::new("late-save") else {
        return;
    };
    let (claim, preferences) = (test.library.claim(&test.entry).unwrap(), &test.preferences);
    let mut running = Running::start(claim, &test.program(), Some(preferences.clone())).unwrap();
    test.place.slow_down(true);
    test.place.lose_version();
    wait_until(|| {
        let events = running.events().unwrap();
        let is_said =
            |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Returning { .. }));
        events.iter().any(is_said)
    });
    test.place.forbid(false);
    preferences
        .forbid_share_writing(&test.entry.folder)
        .unwrap();
    running.look_at_preferences();
    // The end of writing keeps nothing waiting.
    running.pause().unwrap();
    let refused = running.save().unwrap_err();
    println!("save: {refused}");
    test.place.slow_down(false);
    wait_until(|| test.place.has_owners());
    for _ in 0..30 {
        running.events().unwrap();
        thread::sleep(Duration::from_millis(100));
    }
    let state = test.entry.folder.join("run/state");
    println!("{:?}, state: {}", running.state(), state.exists());
    println!("resume: {:?}, {:?}", running.resume(), running.state());
    running.power_off().unwrap();
    println!("after the end, state: {}", state.exists());
    assert!(
        !state.exists(),
        "the next start would go on with an old state"
    );
}

/// The whole process stands still and goes on after the person has left the machine on. It
/// finds the old orders then, and must not obey them.
#[test]
fn a_process_that_stood_still_obeys_no_old_order() {
    let Some(test) = Test::new("still") else {
        return;
    };
    let claim = test.library.claim(&test.entry).unwrap();
    let preferences = Some(test.preferences.clone());
    let mut running = Running::start(claim, &test.program(), preferences).unwrap();
    test.place.slow_down(true);
    test.place.lose_version();
    wait_until(|| {
        let events = running.events().unwrap();
        let is_said =
            |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Returning { .. }));
        events.iter().any(is_said)
    });
    test.place.forbid(false);
    test.signal("-STOP");
    // More than a process gets that did not answer before and holds nothing
    let patience = Duration::from_secs(7);
    running.limit_patience(patience);
    for _ in 0..2 {
        let begin = std::time::Instant::now();
        let refused = running.power_off().unwrap_err();
        assert!(refused.contains("“Letter”"), "{refused}");
        assert!(begin.elapsed() >= patience, "{:?}", begin.elapsed());
    }
    // "Leave it on"
    test.place.slow_down(false);
    test.signal("-CONT");
    wait_until(|| test.place.has_owners());
    let log = test.entry.folder.join("log.txt");
    wait_until(|| {
        running.events().unwrap();
        let log = fs::read_to_string(&log).unwrap();
        log.matches("a request to end came too late").count() == 2
    });
    running.limit_patience(PATIENCE);
    assert_eq!(running.pause(), Ok(()));
    assert_eq!(running.resume(), Ok(()));
    // A new order counts.
    running.power_off().unwrap();
    assert!(test.place.has_owners());
}

/// The manager waits only 5 seconds for a process that was silent before. One that still
/// waits for a busy disk can need longer, and does then what it is asked.
fn ask_again(mut ask: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let begin = std::time::Instant::now();
    loop {
        match ask() {
            Err(silent) if silent.contains("does not answer") && begin.elapsed() < PATIENCE => {
                println!("no answer after {:?}", begin.elapsed());
            }
            answer => return answer,
        }
    }
}

/// The process stands still and goes on at any moment of a real writing, and the manager
/// waits for any time. Once the process has said that it holds a version, the person is
/// asked, or it is safe. After a question, the machine is still on: that was the answer.
#[test]
fn outside_no_stop_at_any_moment_ends_a_machine() {
    const LENGTH: u64 = 48 << 20;
    let seed = std::env::var("VBLUB_SEED").map_or(1, |seed| seed.parse().unwrap());
    let mut random = u64::wrapping_mul(seed, 0x9e37_79b9_7f4a_7c15) | 1;
    let mut below = move |most: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % most
    };
    let (mut asked, mut late) = (0, 0);
    for round in 0..8 {
        let Some(test) = Test::new(&format!("stops-{seed}-{round}")) else {
            return;
        };
        let letter = test.place.shared.join("Letter");
        let file = fs::File::options().write(true).open(&letter).unwrap();
        file.set_len(LENGTH).unwrap();
        drop(file);
        let claim = test.library.claim(&test.entry).unwrap();
        let preferences = Some(test.preferences.clone());
        let mut running = Running::start(claim, &test.program(), preferences).unwrap();
        test.place.remove_version();
        test.place.forbid(false);
        test.place.go_on();
        wait_until(|| {
            let events = running.events().unwrap();
            let is_said =
                |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Returning { .. }));
            events.iter().any(is_said)
        });
        let [before, stands, patience] = [30, 120, 120].map(&mut below);
        thread::sleep(Duration::from_millis(before));
        test.signal("-STOP");
        running.limit_patience(Duration::from_millis(patience + 1));
        let result = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(stands));
                test.signal("-CONT");
            });
            running.power_off()
        });
        let asks = !running.only_here().is_nothing();
        let round = format!(
            "seed {seed}, round {round}: {before} ms, stands {stands} ms, patience {patience} ms, \
             asked: {asks}, {result:?}"
        );
        assert_eq!(result.is_err(), asks, "{round}");
        let is_whole = || {
            let files = test.place.files();
            files.iter().any(|(_, length)| *length == LENGTH) || test.entry.rescued().is_some()
        };
        if asks {
            asked += 1;
            running.limit_patience(PATIENCE);
            wait_until(is_whole);
            assert_eq!(ask_again(|| running.pause()), Ok(()), "{round}");
            assert_eq!(running.resume(), Ok(()), "{round}");
            running.power_off().unwrap();
        }
        assert!(is_whole(), "{round}, {:?}", test.place.files());
        let log = fs::read_to_string(test.entry.folder.join("log.txt")).unwrap();
        late += log.matches("came too late").count();
    }
    println!("asked {asked} times, {late} orders came too late");
}

/// The process gets the order in time and obeys, but the disks are slow. Until they are done,
/// it can only be asked about versions. But nobody may believe that the machine is still on.
#[test]
fn outside_no_slow_disk_makes_a_machine_look_on() {
    let Some(test) = Test::new("slow-end") else {
        return;
    };
    test.place.go_on();
    let mut running = start_running(&test);
    wait_until(|| {
        running.events().unwrap();
        running.share_state() == &ShareState::Writes && test.place.letter() == GUESTS
    });
    test.place.slow_down_end(true);
    running.limit_patience(Duration::from_secs(3));
    let result = running.power_off();
    assert!(result.is_err() && running.only_here().is_unknown);
    assert_eq!(running.state(), MachineState::Off, "{result:?}");
    test.place.slow_down_end(false);
    running.limit_patience(PATIENCE);
    assert_eq!(running.power_off(), Ok(()));
}

/// The person gives a version up to save the machine. The process begins with that in time,
/// but stands still in the middle, so saving fails for the person and the machine goes on.
/// That answer was for this one end: the next one has to ask again.
#[test]
fn outside_an_answer_does_not_outlive_a_late_save() {
    let mut tries = 0;
    let (mut running, test) = loop {
        tries += 1;
        assert!(tries <= 20, "never in the middle of saving");
        let Some(test) = Test::new(&format!("late-answer-{tries}")) else {
            return;
        };
        let claim = test.library.claim(&test.entry).unwrap();
        let preferences = Some(test.preferences.clone());
        let mut running = Running::start(claim, &test.program(), preferences).unwrap();
        forbid(&test.spare(), true);
        test.place.lose_version();
        wait_until(|| {
            running.events().unwrap();
            test.told("is only in the running machine now") == 1
        });
        running.give_up_versions();
        running.pause().unwrap();
        running.limit_patience(Duration::from_secs(1));
        let names = || {
            let items = fs::read_dir(test.entry.folder.join("run")).unwrap();
            items
                .flatten()
                .map(|item| item.file_name())
                .collect::<Vec<_>>()
        };
        let before = names();
        let is_over = std::sync::atomic::AtomicBool::new(false);
        let result = thread::scope(|scope| {
            scope.spawn(|| {
                while names() == before && !is_over.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
                test.signal("-STOP");
            });
            let result = running.save();
            is_over.store(true, std::sync::atomic::Ordering::Relaxed);
            result
        });
        match result {
            Err(refused) => {
                println!("try {tries}: {refused}");
                break (running, test);
            }
            // It was faster.
            Ok(()) => forbid(&test.spare(), false),
        }
    };
    test.signal("-CONT");
    running.limit_patience(PATIENCE);
    ask_again(|| running.resume()).unwrap();
    assert_eq!(running.state(), MachineState::Running);
    let result = running.power_off();
    let asks = !running.only_here().is_nothing();
    let letter = test.place.letter();
    println!("power off: {result:?}, asked: {asks}, letter: {letter:?}");
    assert!(asks, "the version is lost without a question");
    // Alone, the process would try it for ever.
    running.give_up_versions();
    running.power_off().unwrap();
}

/// The process has said that it holds a version, but nobody has read that yet when the
/// patience of the manager is over.
#[test]
fn outside_what_waits_to_be_read_counts() {
    let Some(test) = Test::new("unread") else {
        return;
    };
    let claim = test.library.claim(&test.entry).unwrap();
    let preferences = Some(test.preferences.clone());
    let mut running = Running::start(claim, &test.program(), preferences).unwrap();
    test.place.slow_down(true);
    test.place.lose_version();
    // It says that at once, and then stops before it writes. Only reading would show it.
    thread::sleep(Duration::from_secs(1));
    test.place.forbid(false);
    running.limit_patience(Duration::ZERO);
    let result = running.power_off();
    println!("{result:?}");
    assert_eq!(running.only_here().files, ["Letter"]);
    test.place.slow_down(false);
    wait_until(|| test.place.has_owners());
    running.limit_patience(PATIENCE);
    running.power_off().unwrap();
}

fn start_running(test: &Test) -> Running {
    let claim = test.library.claim(&test.entry).unwrap();
    let preferences = Some(test.preferences.clone());
    Running::start(claim, &test.program(), preferences).unwrap()
}

/// The person switches writing off while the guest saves, and then the machine. The end of
/// writing was answered at once, but the save is not over.
#[test]
fn outside_no_end_of_writing_hides_a_save() {
    for is_forbidden in [false, true] {
        let Some(test) = Test::new(&format!("ended-{is_forbidden}")) else {
            return;
        };
        let mut running = start_running(&test);
        // It stands in the middle of the save, and nobody has the old version any more.
        test.place.remove_version();
        test.place.forbid(false);
        wait_until(|| {
            running.events().unwrap();
            running.share_state() == &ShareState::Writes
        });
        if is_forbidden {
            let preferences = &test.preferences;
            preferences
                .forbid_share_writing(&test.entry.folder)
                .unwrap();
            running.look_at_preferences();
        }
        println!("{is_forbidden}: {:?}", running.share_state());
        running.limit_patience(Duration::from_secs(3));
        let result = running.power_off();
        let is_asked = !running.only_here().is_nothing();
        println!("{result:?}, {:?}", running.only_here());
        test.place.go_on();
        running.limit_patience(PATIENCE);
        if is_asked {
            ask_again(|| running.power_off()).unwrap();
        }
        let is_owners = |(_, length): &(String, u64)| *length == OWNERS.len() as u64;
        let files = test.place.files();
        println!("{files:?}, {:?}", test.entry.rescued());
        let is_there = files.iter().any(is_owners) || !test.rescued().is_empty();
        assert!(is_asked && is_there, "the version is lost: {files:?}");
    }
}

/// Giving up counts for one try. That one failed, because the process stood still.
#[test]
fn outside_giving_up_counts_once() {
    let Some(test) = Test::new("once") else {
        return;
    };
    let mut running = start_running(&test);
    forbid(&test.spare(), true);
    test.place.lose_version();
    wait_until(|| {
        running.events().unwrap();
        test.told("is only in the running machine now") == 1
    });
    running.pause().unwrap();
    running.save().unwrap_err();
    test.signal("-STOP");
    running.limit_patience(Duration::from_millis(500));
    running.give_up_versions();
    println!("save: {:?}", running.save());
    test.signal("-CONT");
    running.limit_patience(PATIENCE);
    for _ in 0..20 {
        running.events().unwrap();
        thread::sleep(Duration::from_millis(100));
    }
    let result = running.power_off();
    println!("power off: {result:?}, {:?}", running.only_here());
    let is_asked = !running.only_here().is_nothing();
    // Otherwise the process would wait for room after this test.
    if is_asked {
        running.give_up_versions();
        running.power_off().unwrap();
    }
    assert!(is_asked, "an old answer counts for a later end");
}

/// "Leave it on" after a save that got no answer: the machine has to go on.
#[test]
fn outside_a_machine_that_is_left_on_goes_on() {
    let Some(test) = Test::new("goes-on") else {
        return;
    };
    test.place.go_on();
    let mut running = start_running(&test);
    // The guest sends it back, if its machine runs.
    let answers = |running: &mut Running, sign: &str| {
        running.send_serial(sign).unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            let is_sign =
                |event: &Event| matches!(event, Event::Serial { text, .. } if text.contains(sign));
            if running.events().unwrap().iter().any(is_sign) {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    };
    assert!(answers(&mut running, "?"));
    test.signal("-STOP");
    running.limit_patience(Duration::from_millis(500));
    running.save().unwrap_err();
    assert!(running.only_here().is_unknown);
    test.signal("-CONT");
    running.limit_patience(PATIENCE);
    // All that waited for the process comes before this.
    let is_on = answers(&mut running, "!");
    assert_eq!(running.state(), MachineState::Running);
    assert!(is_on, "it stands still, and the manager says it runs");
    running.power_off().unwrap();
}

/// Once a silent process answers again, somebody has to hear that there is no question any
/// more.
#[test]
fn outside_only_silence_is_a_question() {
    let Some(test) = Test::new("late") else {
        return;
    };
    test.place.go_on();
    let (worker, reports) = test.start();
    wait_for(&reports, |report| {
        matches!(report, Report::Share(ShareState::Writes)).then_some(())
    });
    test.signal("-STOP");
    worker.send(Command::PowerOff);
    let is_unknown = wait_for(&reports, |report| match report {
        Report::OnlyHere(only_here) => Some(only_here.is_unknown),
        Report::Problem(problem) => panic!("{problem}"),
        _ => None,
    });
    assert!(is_unknown);
    test.signal("-CONT");
    let end = std::time::Instant::now() + Duration::from_secs(10);
    let mut is_told = false;
    while std::time::Instant::now() < end {
        if let Ok(report) = reports.recv_timeout(Duration::from_millis(100)) {
            is_told |= matches!(&report, Report::StillHeld(held) if held.is_nothing());
        }
    }
    assert!(is_told, "the question stays, although it answers again");
    worker.send(Command::PowerOff);
    wait_for_end(&reports);
}

/// A slow computer: the answer comes late, but it comes. Then nobody is asked.
#[test]
fn outside_a_late_answer_is_no_silence() {
    let Some(test) = Test::new("half-minute") else {
        return;
    };
    test.place.go_on();
    let (worker, reports) = test.start();
    wait_for(&reports, |report| {
        matches!(report, Report::Share(ShareState::Writes)).then_some(())
    });
    // Half a minute without an answer
    test.signal("-STOP");
    worker.send(Command::Pause);
    worker.send(Command::Resume);
    thread::sleep(Duration::from_secs(30));
    test.signal("-CONT");
    thread::sleep(Duration::from_secs(2));
    test.signal("-STOP");
    worker.send(Command::PowerOff);
    thread::sleep(Duration::from_secs(30));
    test.signal("-CONT");
    loop {
        match reports.recv_timeout(PATIENCE).unwrap() {
            Report::OnlyHere(only_here) => panic!("{only_here:?}"),
            Report::Ended(problem) => return assert_eq!(problem, None),
            _ => {}
        }
    }
}
