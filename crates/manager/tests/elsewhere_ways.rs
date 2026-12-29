//! Ways around the question about machines from elsewhere.
//! Each test says what has to hold. All machines are made up, and instead of
//! `vblub`, a script writes down what it may use.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{self, Command},
    thread,
};
use vblub_manager::{
    Ability, AssistantChoice, ChosenDisk, CloneKind, Disk, Entry, KnownMachines, Library, Network,
    PreferencesFile, Running, Settings, ShareWriting, System, ViewerSettings, Want,
};

fn holds(finding: &str, is_good: bool, what: &str) {
    assert!(is_good, "finding {finding}: {what}");
}

struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let name = format!("ways-{name}-{}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        fs::create_dir(path.join("documents")).unwrap();
        for file in ["rom", "secret", "documents/letter"] {
            fs::write(path.join(file), "private").unwrap();
        }
        Self(path)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().into()
    }

    /// The person's library, whose machines are told apart from now on
    fn own(&self) -> (Library, KnownMachines, PreferencesFile) {
        let library = Library::open(&self.0.join("own")).unwrap();
        let file = PreferencesFile::in_folder(&self.0.join("home"));
        let own = self.path("own");
        file.change(|all| all.machines = Some(own)).unwrap();
        let known = KnownMachines::beside(&file);
        known.begin(&library).unwrap();
        (library.knowing(Some(known.clone())), known, file)
    }

    fn quiet(&self, library: &Library, name: &str) -> Settings {
        let firmware = library.keep_firmware(&self.0.join("rom")).unwrap();
        Settings {
            network: Network::Isolated,
            ..Settings::new(name.into(), System::MacOsX, firmware)
        }
    }

    /// What somebody else could write into the settings of a machine
    fn greedy(&self, library: &Library, name: &str) -> Settings {
        Settings {
            network: Network::Nat,
            shared_folder: Some(self.path("documents")),
            dvd: Some(self.path("secret")),
            ..self.quiet(library, name)
        }
    }

    /// Starts the machine and returns what its process was given
    fn given(&self, library: &Library, file: &PreferencesFile, entry: &Entry) -> String {
        let (program, seen) = (self.0.join("program"), self.0.join("seen"));
        _ = fs::remove_file(&seen);
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", seen.display());
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let entry = library.with_id(&entry.id).unwrap();
        loop {
            let claim = library.claim(&entry).unwrap();
            // The script ends at once, so this fails, but only after it was started.
            let result = Running::start(claim, &program, Some(file.clone()));
            let problem = result.err().unwrap_or_default();
            // Another test started a process while the script was written, and that has the
            // file open for a moment.
            if !problem.contains("Text file busy") {
                return fs::read_to_string(&seen).unwrap_or_else(|_| panic!("{problem}"));
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

/// As a file manager does it that finds a folder of this name and merges the two
fn merge(from: &Path, into: &Path) {
    let from = format!("{}/.", from.display());
    let mut copy = Command::new("cp");
    assert!(
        copy.args(["-r", "-p", &from])
            .arg(into)
            .status()
            .unwrap()
            .success()
    );
}

/// The control: without tricks, the rule holds.
#[test]
fn a_new_folder_gets_nothing() {
    let place = Place::new("control");
    let (own, known, file) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    fs::rename(&theirs.folder, place.0.join("own/machines/game")).unwrap();
    let entry = own.find("Game").unwrap();
    assert_eq!(known.wants_of(&own, &entry).len(), 3);
    let given = place.given(&own, &file, &entry);
    assert!(!given.contains("documents") && !given.contains("secret"));
}

/// The person has a machine, and gets one of the same name. The folder of the known one
/// stays the same, but everything in it is from somebody else.
#[test]
fn a_machine_put_over_a_known_one_is_asked_about() {
    let place = Place::new("merged");
    let (own, known, file) = place.own();
    let mine = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    // The person let this one write into the folder once.
    let documents = place.0.join("documents");
    file.allow_share_writing(&mine.folder, &documents, false)
        .unwrap();
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    merge(&theirs.folder, &mine.folder);

    let entry = own.with_id(&mine.id).unwrap();
    let wants = known.wants_of(&own, &entry);
    let given = place.given(&own, &file, &entry);
    println!("wants {wants:?}, given {given}");
    let is_given = given.contains("documents") || given.contains("secret");
    holds("50", !is_given, "a merged machine gets everything unasked");
    let writing = file.share_writing(&entry.folder, &documents);
    holds("50", writing != ShareWriting::On, "it may even write there");
}

/// The rest of a machine arrives, or somebody changes it, while the question is open.
#[test]
fn a_yes_counts_for_what_was_shown() {
    let place = Place::new("shown");
    let (own, known, file) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    let first = Settings {
        network: Network::Nat,
        ..place.quiet(&own, "Game")
    };
    let theirs = other.create(&first, 1 << 20).unwrap();
    let folder = place.0.join("own/machines/game");
    fs::rename(&theirs.folder, &folder).unwrap();
    let shown = known.look(&own).unwrap().remove("game").unwrap().wants;
    assert_eq!(shown, [Want::Internet]);

    let more = place.greedy(&own, "Game");
    let more = other.create(&more, 1 << 20).unwrap();
    merge(&more.folder, &folder);
    known.accept(&own, &[("game".into(), shown)]).unwrap();
    let given = place.given(&own, &file, &own.with_id("game").unwrap());
    let is_given = given.contains("documents") || given.contains("secret");
    holds(
        "51",
        !is_given,
        "a yes to the internet gave folder and file",
    );
}

/// What the question says has to be what the machine gets.
#[test]
fn the_question_says_where_a_path_leads() {
    let place = Place::new("said");
    let (own, known, file) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    fs::create_dir(place.0.join("games")).unwrap();
    let dots = "/.".repeat(200);
    let path = format!("{}{dots}/../documents{dots}", place.path("games"));
    let settings = Settings {
        shared_folder: Some(path),
        ..place.quiet(&own, "Game")
    };
    let theirs = other.create(&settings, 1 << 20).unwrap();
    // A link in the machine itself, as archives bring them
    let folder = place.0.join("own/machines/game");
    fs::rename(&theirs.folder, &folder).unwrap();
    symlink(place.0.join("secret"), folder.join("Game.iso")).unwrap();
    let entry = own.with_id("game").unwrap();
    let disc = folder.join("Game.iso").to_str().unwrap().to_string();
    let settings = Settings {
        dvd: Some(disc.clone()),
        ..entry.settings.clone().unwrap()
    };
    own.change(&entry, &settings).unwrap();
    let wants = known.look(&own).unwrap().remove("game").unwrap().wants;
    let said: Vec<_> = wants.iter().map(ToString::to_string).collect();
    println!("{said:?}");
    known.accept(&own, &[("game".into(), wants)]).unwrap();
    let given = place.given(&own, &file, &entry);
    println!("{given}");
    let says = |name: &str| said.iter().any(|one| one.contains(name));
    let is_folder_given = given.contains("documents");
    holds(
        "52",
        says("documents") || !is_folder_given,
        "the middle of a long path is left out, and that is where it leads",
    );
    let is_disc_given = given.lines().any(|one| one == disc);
    holds(
        "52",
        says("secret") || !is_disc_given,
        "a link in the machine hides which file the disc is",
    );
}

/// Snapshots that this version cannot read can still count later.
#[test]
fn what_nobody_can_read_makes_nobody_known() {
    let place = Place::new("unreadable");
    let (own, known, _) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    let greedy = other.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    other.take_snapshot(&greedy, "Before").unwrap();
    let quiet = place.quiet(&own, "Game");
    other.change(&greedy, &quiet).unwrap();
    let folder = place.0.join("own/machines/game");
    fs::rename(&greedy.folder, &folder).unwrap();
    let entry = own.with_id("game").unwrap();
    assert!(!known.wants_of(&own, &entry).is_empty());

    let list = folder.join("snapshots.json");
    let good = fs::read_to_string(&list).unwrap();
    fs::write(&list, good.replacen("\"version\": ", "\"version\": 9", 1)).unwrap();
    assert!(own.snapshots(&entry).is_err());
    let is_asked = !known.wants_of(&own, &entry).is_empty();
    let more = Settings {
        memory: 512,
        ..entry.settings.clone().unwrap()
    };
    own.change(&entry, &more).unwrap();
    // The next version reads it.
    fs::write(&list, good).unwrap();
    let entry = own.with_id("game").unwrap();
    let is_still_asked = !known.wants_of(&own, &entry).is_empty();
    println!("asked {is_asked}, later {is_still_asked}");
    holds("54", is_still_asked, "an unreadable list hid what it names");
}

/// The library of somebody else on a stick, opened before vBlub noted anything
#[test]
fn a_library_of_somebody_else_is_not_the_persons() {
    let place = Place::new("library");
    let other = Library::open(&place.0.join("other")).unwrap();
    let entry = other
        .create(&place.greedy(&other, "Game"), 1 << 20)
        .unwrap();
    let file = PreferencesFile::in_folder(&place.0.join("home"));
    let known = KnownMachines::beside(&file);
    known.begin(&other).unwrap();
    let is_asked = !known.wants_of(&other, &entry).is_empty();
    holds("55", is_asked, "all machines on a stick count as known");

    // The usual one is on a drive that is not connected.
    let place = Place::new("away");
    let other = Library::open(&place.0.join("other")).unwrap();
    let file = PreferencesFile::in_folder(&place.0.join("home"));
    let away = place.path("away");
    file.change(|all| all.machines = Some(away)).unwrap();
    let known = KnownMachines::beside(&file);
    known.begin(&other).unwrap();
    let entry = other
        .create(&place.greedy(&other, "Game"), 1 << 20)
        .unwrap();
    let given = place.given(&other, &file, &entry);
    holds(
        "55",
        !given.contains("documents"),
        "while the usual drive is away, no machine is asked about",
    );
}

/// Whoever made the machine must not know the password for its viewers.
#[test]
fn the_password_of_somebody_else_does_not_count() {
    let place = Place::new("password");
    let (own, known, _) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    let on = ViewerSettings {
        is_on: true,
        ..other.viewers(&theirs).unwrap()
    };
    other.set_viewers(&theirs, &on).unwrap();
    let off = ViewerSettings {
        is_on: false,
        ..on.clone()
    };
    other.set_viewers(&theirs, &off).unwrap();
    let password = other.viewer_password(&theirs).unwrap().unwrap();
    let folder = place.0.join("own/machines/game");
    fs::rename(&theirs.folder, &folder).unwrap();
    let entry = own.with_id("game").unwrap();
    assert!(known.wants_of(&own, &entry).is_empty());
    own.set_viewers(&entry, &on).unwrap();
    assert!(known.wants_of(&own, &entry).is_empty());
    let now = own.viewer_password(&entry).unwrap().unwrap();
    holds("56", now != password, "viewers use the stranger's password");
}

/// Brings a machine with these settings, as somebody else made it.
fn bring(place: &Place, own: &Library, settings: &Settings) -> Entry {
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(settings, 1 << 20).unwrap();
    fs::rename(&theirs.folder, place.0.join("own/machines/game")).unwrap();
    own.with_id("game").unwrap()
}

fn wants(known: &KnownMachines, own: &Library, id: &str) -> Vec<Want> {
    let mut all = known.look(own).unwrap();
    all.remove(id).map_or(vec![], |elsewhere| elsewhere.wants)
}

/// Everything that vBlub itself can change. Nobody is asked about it, also not later.
#[test]
fn own_changes_are_no_question() {
    let place = Place::new("changes");
    let (own, known, file) = place.own();
    let entry = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    let is_quiet = |what: &str| assert_eq!(wants(&known, &own, &entry.id), [], "{what}");
    let greedy = Settings {
        forwards: vec!["8022:22".parse().unwrap()],
        ..place.greedy(&own, "Game")
    };
    own.change(&entry, &greedy).unwrap();
    is_quiet("settings");
    let on = ViewerSettings {
        is_on: true,
        ..own.viewers(&entry).unwrap()
    };
    own.set_viewers(&entry, &on).unwrap();
    is_quiet("viewers");
    let may = |abilities: &[Ability]| AssistantChoice {
        is_on: true,
        abilities: abilities.iter().copied().collect(),
    };
    own.set_assistants(&entry, &may(&[Ability::See])).unwrap();
    is_quiet("assistants");
    own.set_assistants(&entry, &may(&[Ability::See, Ability::Use]))
        .unwrap();
    is_quiet("more for assistants");
    own.take_snapshot(&entry, "Before").unwrap();
    let more = Settings {
        forwards: vec!["8080:80".parse().unwrap()],
        dvd: None,
        ..greedy.clone()
    };
    own.change(&entry, &more).unwrap();
    is_quiet("other ports");
    let copy = own.clone_machine(&entry, "Copy", CloneKind::Full, false);
    assert_eq!(wants(&known, &own, &copy.unwrap().id), []);
    let given = place.given(&own, &file, &entry);
    assert!(given.contains("documents"), "{given}");

    // Fewer things are no question, whoever took them away.
    own.delete_snapshot(&entry, "Before").unwrap();
    let less = Settings {
        shared_folder: None,
        ..more.clone()
    };
    fs::write(entry.folder.join("machine.json"), less.to_json()).unwrap();
    is_quiet("fewer things");
    // But the person took them away, and somebody brings them back.
    own.change(&entry, &less).unwrap();
    fs::write(entry.folder.join("machine.json"), more.to_json()).unwrap();
    let asked = known.look(&own).unwrap().remove(&entry.id).unwrap();
    let new: Vec<_> = asked.new_wants().cloned().collect();
    assert_eq!(new, [Want::Folder(place.path("documents"))]);
    // The machine gets nothing at all until then.
    let given = place.given(&own, &file, &entry);
    assert!(!given.contains("documents"), "{given}");
    assert!(!given.contains("8080"), "{given}");
    // A change of something else is no answer.
    let slow = Settings {
        memory: 512,
        ..more
    };
    own.change(&entry, &slow).unwrap();
    assert!(!wants(&known, &own, &entry.id).is_empty());
}

/// A list that cannot be written leads to a question, and never to a yes.
#[test]
fn what_cannot_be_noted_is_asked() {
    let place = Place::new("full");
    let (own, known, file) = place.own();
    let entry = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    let home = place.0.join("home");
    let allow = |rights| fs::set_permissions(&home, fs::Permissions::from_mode(rights)).unwrap();
    allow(0o500);
    if fs::write(home.join("test"), "").is_ok() {
        // For an administrator, there is no such limit.
        return allow(0o700);
    }
    let changed = own.change(&entry, &place.greedy(&own, "Game"));
    let new = own.create(&place.greedy(&own, "New"), 1 << 20);
    let given = place.given(&own, &file, &entry);
    allow(0o700);
    changed.unwrap();
    assert!(!given.contains("documents"), "{given}");
    assert_eq!(wants(&known, &own, &entry.id).len(), 3);
    assert_eq!(wants(&known, &own, &new.unwrap().id).len(), 3);
}

/// The yes for the machine is none for writing, and without the one for writing taken
/// back, there is none for the machine.
#[test]
fn a_new_yes_lets_nobody_write() {
    let place = Place::new("writing");
    let (own, known, file) = place.own();
    let mine = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    let documents = place.0.join("documents");
    file.allow_share_writing(&mine.folder, &documents, false)
        .unwrap();
    let greedy = place.greedy(&own, "Game");
    fs::write(mine.folder.join("machine.json"), greedy.to_json()).unwrap();
    let shown = [(mine.id.clone(), wants(&known, &own, &mine.id))];
    let preferences = place.0.join("home/vblub.json");
    let good = fs::read(&preferences).unwrap();
    fs::write(&preferences, "damaged").unwrap();
    known.accept(&own, &shown).unwrap_err();
    fs::write(&preferences, good).unwrap();
    assert!(!wants(&known, &own, &mine.id).is_empty());
    known.accept(&own, &shown).unwrap();
    assert_eq!(wants(&known, &own, &mine.id), []);
    let writing = file.share_writing(&mine.folder, &documents);
    assert_eq!(writing, ShareWriting::Off);
}

/// A link counts as what it was when the person said yes.
#[test]
fn links_are_followed_and_kept() {
    let place = Place::new("links");
    let (own, known, file) = place.own();
    let folder = place.0.join("own/machines/game");
    // Into the machine through another folder, and there from one link to the next
    let way = format!("{}/../own/machines/game/first/letter", place.path("home"));
    let settings = Settings {
        dvd: Some(way),
        ..place.quiet(&own, "Game")
    };
    let entry = bring(&place, &own, &settings);
    symlink("second", folder.join("first")).unwrap();
    symlink(place.0.join("documents"), folder.join("second")).unwrap();
    let shown = wants(&known, &own, "game");
    let links: Vec<_> = shown.iter().map(ToString::to_string).collect();
    println!("{links:?}");
    assert_eq!(shown.len(), 3);
    let end = format!("{}, where ", place.path("documents"));
    assert!(links[2].starts_with(&end));
    known.accept(&own, &[("game".into(), shown)]).unwrap();
    assert!(place.given(&own, &file, &entry).contains("letter"));

    // Somebody else lets it lead to another place.
    fs::remove_file(folder.join("second")).unwrap();
    symlink(place.0.join("home"), folder.join("second")).unwrap();
    let asked = known.look(&own).unwrap().remove("game").unwrap();
    assert_eq!(asked.new_wants().count(), 1);
    assert!(!place.given(&own, &file, &entry).contains("letter"));

    // One that leads to itself ends.
    fs::remove_file(folder.join("second")).unwrap();
    symlink("first", folder.join("second")).unwrap();
    assert!(!wants(&known, &own, "game").is_empty());
}

/// Nobody can agree to what no question can show.
#[test]
fn a_path_that_is_too_long_gets_no_yes() {
    let place = Place::new("long");
    let (own, known, _) = place.own();
    // Just more than a question shows. macOS itself refuses paths of 1024 bytes.
    let mut path = place.path("documents");
    while path.len() <= 1000 {
        path += "/../documents";
    }
    let settings = Settings {
        shared_folder: Some(path),
        ..place.quiet(&own, "Game")
    };
    bring(&place, &own, &settings);
    let shown = wants(&known, &own, "game");
    let problem = known.accept(&own, &[("game".into(), shown)]).unwrap_err();
    assert!(problem.contains("too long"), "{problem}");
    assert!(!wants(&known, &own, "game").is_empty());
}

fn accept(known: &KnownMachines, own: &Library, id: &str) {
    let shown = wants(known, own, id);
    known.accept(own, &[(id.into(), shown)]).unwrap();
}

fn put(entry: &Entry, settings: &Settings) {
    fs::write(entry.folder.join("machine.json"), settings.to_json()).unwrap();
}

fn viewers(own: &Library, entry: &Entry, is_on: bool, only_looks: bool) -> ViewerSettings {
    ViewerSettings {
        is_on,
        only_looks,
        ..own.viewers(entry).unwrap()
    }
}

/// A merged folder brings its own file for the viewers, with the usual port.
#[test]
fn a_merged_password_does_not_count() {
    for is_on in [true, false] {
        let place = Place::new(&format!("vnc-{is_on}"));
        let (own, known, _) = place.own();
        let mine = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
        let set = viewers(&own, &mine, is_on, true);
        own.set_viewers(&mine, &set).unwrap();
        let first = own.viewer_password(&mine).unwrap();

        let other = Library::open(&place.0.join("other")).unwrap();
        let theirs = other.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
        let set = viewers(&other, &theirs, is_on, false);
        other.set_viewers(&theirs, &set).unwrap();
        // Off without ever being on writes nothing.
        if !is_on {
            let on = viewers(&other, &theirs, true, false);
            other.set_viewers(&theirs, &on).unwrap();
            let off = viewers(&other, &theirs, false, false);
            other.set_viewers(&theirs, &off).unwrap();
        }
        let stranger = other.viewer_password(&theirs).unwrap().unwrap();
        assert_ne!(first.as_ref(), Some(&stranger));
        merge(&theirs.folder, &mine.folder);

        let asked = wants(&known, &own, &mine.id);
        if !is_on {
            let on = viewers(&own, &mine, true, true);
            own.set_viewers(&mine, &on).unwrap();
        }
        let now = own.viewer_password(&mine).unwrap().unwrap();
        let set = own.viewers(&mine).unwrap();
        println!("on before {is_on}: asked {asked:?}, now {}", set.is_on);
        println!("only looks {}", set.only_looks);
        let is_good = !asked.is_empty() || now != stranger;
        holds("58", is_good, "viewers get in with the stranger's password");
        let is_good = !asked.is_empty() || set.only_looks;
        holds("58", is_good, "who could only look can use the machine");
    }
}

/// Two disks of one model and size, which only the serial number tells apart
#[test]
fn another_real_disk_is_asked_about() {
    let place = Place::new("disk");
    let (own, known, _) = place.own();
    let disk = |serial: &str| ChosenDisk {
        model: "Made Up".into(),
        serial: Some(serial.into()),
        size: 1 << 30,
    };
    let with = |serial| Settings {
        real_disk: Some(disk(serial)),
        ..place.quiet(&own, "Game")
    };
    let entry = own.create(&with("ONE"), 1 << 20).unwrap();
    assert_eq!(wants(&known, &own, &entry.id), []);
    put(&entry, &with("TWO"));
    let asked = wants(&known, &own, &entry.id);
    holds("59", !asked.is_empty(), "another real disk is no question");
}

/// Names of the library that are not the ones that vBlub knows it by
#[test]
#[cfg(target_os = "linux")]
fn no_other_name_hides_a_link() {
    let place = Place::new("alias");
    let (own, known, file) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    let disc = format!(
        "/proc/self/root{}",
        place.path("own/machines/game/Game.iso")
    );
    let settings = Settings {
        dvd: Some(disc.clone()),
        ..place.quiet(&own, "Game")
    };
    let theirs = other.create(&settings, 1 << 20).unwrap();
    let folder = place.0.join("own/machines/game");
    fs::rename(&theirs.folder, &folder).unwrap();
    symlink(place.0.join("secret"), folder.join("Game.iso")).unwrap();
    let asked = wants(&known, &own, "game");
    let said: Vec<_> = asked.iter().map(ToString::to_string).collect();
    println!("{said:?}");
    let says = said.iter().any(|one| one.contains("secret"));
    let problem = known.accept(&own, &[("game".into(), asked)]).unwrap_err();
    assert!(problem.contains("choose something else"), "{problem}");
    let entry = own.with_id("game").unwrap();
    let is_given = place.given(&own, &file, &entry).contains(&disc);
    assert_eq!(fs::read(&disc).unwrap(), b"private");
    holds("60", says || !is_given, "nobody hears which file it is");

    fs::remove_file(folder.join("Game.iso")).unwrap();
    symlink(place.0.join("documents/letter"), folder.join("Game.iso")).unwrap();
    let is_asked = !wants(&known, &own, "game").is_empty();
    holds("60", is_asked, "the link leads elsewhere, unasked");
}

/// While vBlub waits for the usual drive, another one gets its place.
#[test]
fn another_drive_is_not_the_awaited_one() {
    let place = Place::new("drive");
    let file = PreferencesFile::in_folder(&place.0.join("home"));
    let path = place.path("drive");
    file.change(|all| all.machines = Some(path)).unwrap();
    let known = KnownMachines::beside(&file);
    let open = Library::open(&place.0.join("open")).unwrap();
    known.begin(&open).unwrap();
    let stick = Library::open(&place.0.join("stick")).unwrap();
    let theirs = stick.create(&place.greedy(&stick, "Game"), 1 << 20);
    let theirs = theirs.unwrap();
    fs::rename(place.0.join("stick"), place.0.join("drive")).unwrap();
    let drive = Library::open_existing(&place.0.join("drive")).unwrap();
    let is_asked = !wants(&known, &drive, &theirs.id).is_empty();
    let entry = drive.with_id(&theirs.id).unwrap();
    // Its firmware has another path now.
    put(&entry, &place.greedy(&drive, "Game"));
    let is_given = place.given(&drive, &file, &entry).contains("documents");
    holds(
        "61",
        is_asked && !is_given,
        "the other drive gets everything",
    );
}

/// The question has to show what is new.
#[test]
fn what_is_new_can_be_seen() {
    let place = Place::new("seen");
    let (own, known, _) = place.own();
    let entry = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    let may = |abilities: &[Ability]| AssistantChoice {
        is_on: true,
        abilities: abilities.iter().copied().collect(),
    };
    let line = |entry: &Entry| {
        let mut all = known.look(&own).unwrap();
        let asked = all.remove(&entry.id).unwrap();
        let new: Vec<_> = asked.new_wants().map(ToString::to_string).collect();
        new
    };
    own.set_assistants(&entry, &may(&[Ability::See])).unwrap();
    let agreed = Want::Assistants(may(&[Ability::See]).abilities).to_string();
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    let all = [Ability::See, Ability::Use, Ability::Delete];
    other.set_assistants(&theirs, &may(&all)).unwrap();
    merge(&theirs.folder, &entry.folder);
    let new = line(&entry);
    println!("{agreed:?} became {new:?}");
    holds("62", new != [agreed], "nobody sees what assistants get");

    let hidden: Vec<_> = "\u{ad}\u{34f}\u{61c}\u{180e}\u{2800}\u{3164}\u{e0041}"
        .chars()
        .filter(|c| Want::Disc(format!("/a{c}b")).to_string().contains(*c))
        .collect();
    println!("{hidden:?}");
    holds("62", hidden.is_empty(), "some characters cannot be seen");
}

/// The forwarded ports open to another network than the one that the person chose
#[test]
fn another_network_is_asked_about() {
    let place = Place::new("network");
    let (own, known, _) = place.own();
    let with = |network: &str| Settings {
        network: Network::Nat,
        forwards: vec!["8022:22".parse().unwrap()],
        open_to: Some(network.parse().unwrap()),
        ..place.quiet(&own, "Game")
    };
    let entry = own.create(&with("192.168.1.0/24"), 1 << 20).unwrap();
    put(&entry, &with("10.0.0.0/8"));
    let is_asked = !wants(&known, &own, &entry.id).is_empty();
    holds("63", is_asked, "ports open to other networks unasked");
}

/// What the question shows ends exactly where no yes is possible any more.
#[test]
fn a_path_is_shown_as_long_as_a_yes_is_possible() {
    let place = Place::new("limit");
    let (own, known, _) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    for (length, is_possible) in [(999, true), (1000, true), (1001, false)] {
        let end = "/../documents";
        let rest = length - place.path("").len() - end.len();
        // Umlauts have two bytes, but are one character.
        let path = format!("{}{}{end}", place.path(""), "\u{fc}".repeat(rest));
        assert_eq!(path.chars().count(), length);
        let name = format!("Game{length}");
        let settings = Settings {
            shared_folder: Some(path.clone()),
            ..place.quiet(&own, &name)
        };
        let id = name.to_lowercase();
        let theirs = other.create(&place.quiet(&own, &name), 1 << 20).unwrap();
        put(&theirs, &settings);
        fs::rename(&theirs.folder, place.0.join("own/machines").join(&id)).unwrap();
        let shown = wants(&known, &own, &id);
        let is_whole = shown[0].to_string().ends_with(&path);
        let yes = known.accept(&own, &[(id.clone(), shown)]);
        assert_eq!((is_whole, yes.is_ok()), (is_possible, is_possible));
        assert_eq!(wants(&known, &own, &id).is_empty(), is_possible);
    }
}

/// What is made of a machine with an open question has the same question.
#[test]
fn copies_of_strangers_stay_strangers() {
    let place = Place::new("copies");
    let (own, known, file) = place.own();
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    other.take_snapshot(&theirs, "Before").unwrap();
    fs::rename(&theirs.folder, place.0.join("own/machines/game")).unwrap();
    let entry = own.with_id("game").unwrap();
    for (name, kind) in [("Full", CloneKind::Full), ("Linked", CloneKind::Linked)] {
        let copy = own.clone_machine(&entry, name, kind, false).unwrap();
        assert!(!wants(&known, &own, &copy.id).is_empty(), "{name}");
        assert!(!place.given(&own, &file, &copy).contains("secret"));
    }
    own.set_template(&entry, true).unwrap();
    assert!(!wants(&known, &own, "game").is_empty());
    let copy = own.clone_machine(&entry, "Made", CloneKind::Linked, false);
    let copy = copy.unwrap();
    assert!(!wants(&known, &own, &copy.id).is_empty());
    own.set_template(&entry, false).unwrap();
    own.go_back(&entry, "Before", Path::new("/none")).unwrap();
    assert!(!wants(&known, &own, "game").is_empty());
    let quiet = place.quiet(&own, "Game");
    own.change(&own.with_id("game").unwrap(), &quiet).unwrap();
    // The snapshot still names all of it.
    assert!(!wants(&known, &own, "game").is_empty());
}

/// A change that fails agrees to nothing.
#[test]
fn a_change_that_fails_is_no_yes() {
    let place = Place::new("fails");
    let (own, known, _) = place.own();
    own.create(&place.quiet(&own, "Taken"), 1 << 20).unwrap();
    let entry = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    let greedy = place.greedy(&own, "Taken");
    own.change(&entry, &greedy).unwrap_err();
    put(&entry, &place.greedy(&own, "Game"));
    assert_eq!(wants(&known, &own, &entry.id).len(), 3);
}

/// Two programs change one machine at the same time, such as the window and a terminal.
#[test]
fn changes_at_once_are_no_question() {
    let place = Place::new("at-once");
    let (own, known, _) = place.own();
    let (mut asked, rounds) = (0, 50);
    for round in 0..rounds {
        let name = format!("Game{round}");
        let entry = own.create(&place.quiet(&own, &name), 1 << 20).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| own.change(&entry, &place.greedy(&own, &name)).unwrap());
            scope.spawn(|| {
                let on = viewers(&own, &entry, true, true);
                own.set_viewers(&entry, &on).unwrap();
            });
        });
        asked += usize::from(!known.wants_of(&own, &entry).is_empty());
    }
    println!("{asked} of {rounds} with a question");
    holds("64", asked == 0, "two changes at once end in a question");
}

/// Everyday work with a machine that names all kinds of things
#[test]
fn everyday_work_leads_to_no_question() {
    let place = Place::new("everyday");
    let (own, known, file) = place.own();
    let entry = own.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    let is_quiet = |library: &Library, id: &str, what: &str| {
        assert_eq!(wants(&known, library, id), [], "{what}");
        let entry = library.with_id(id).unwrap();
        let given = place.given(library, &file, &entry);
        assert!(given.contains("secret"), "{what}: {given}");
    };
    is_quiet(&own, &entry.id, "new");
    let renamed = Settings {
        name: "Other name".into(),
        ..place.greedy(&own, "Game")
    };
    own.change(&entry, &renamed).unwrap();
    is_quiet(&own, &entry.id, "renamed");
    for (name, kind) in [("Full", CloneKind::Full), ("Linked", CloneKind::Linked)] {
        let copy = own.clone_machine(&entry, name, kind, false).unwrap();
        is_quiet(&own, &copy.id, name);
    }
    own.take_snapshot(&entry, "One").unwrap();
    let less = place.quiet(&own, "Other name");
    own.change(&entry, &less).unwrap();
    own.take_snapshot(&entry, "Two").unwrap();
    assert_eq!(wants(&known, &own, &entry.id), []);
    // Without its memory, a snapshot brings only the disks back.
    own.go_back(&entry, "One", Path::new("/none")).unwrap();
    assert_eq!(wants(&known, &own, &entry.id), []);
    own.go_back(&entry, "Two", Path::new("/none")).unwrap();
    own.delete_snapshot(&entry, "Two").unwrap();
    own.change(&own.with_id(&entry.id).unwrap(), &less).unwrap();
    own.go_back(&entry, "One", Path::new("/none")).unwrap();
    assert_eq!(wants(&known, &own, &entry.id), []);
    own.change(&own.with_id(&entry.id).unwrap(), &renamed)
        .unwrap();
    is_quiet(&own, &entry.id, "went back, and changed again");
    own.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
    is_quiet(&own, &entry.id, "second disk");
    own.set_discards_changes(&entry, true).unwrap();
    is_quiet(&own, &entry.id, "discards");
    own.set_discards_changes(&entry, false).unwrap();
    is_quiet(&own, &entry.id, "keeps again");

    let trashed = own.delete(&entry).unwrap();
    let back = place.0.join("own/machines/back");
    fs::rename(&trashed, &back).unwrap();
    is_quiet(&own, "back", "back from the trash");
    let entry = own.with_id("back").unwrap();
    own.set_template(&entry, true).unwrap();
    let copy = own.clone_machine(&entry, "Made", CloneKind::Linked, false);
    is_quiet(&own, &copy.unwrap().id, "made from a template");
    own.set_template(&entry, false).unwrap();
    is_quiet(&own, "back", "no template any more");

    symlink(place.0.join("own"), place.0.join("shortcut")).unwrap();
    let linked = Library::open_existing(&place.0.join("shortcut")).unwrap();
    let linked = linked.knowing(Some(known.clone()));
    is_quiet(&linked, "back", "through a link");
    let more = Settings {
        memory: 512,
        ..linked.with_id("back").unwrap().settings.unwrap()
    };
    let entry = linked.with_id("back").unwrap();
    linked.change(&entry, &more).unwrap();
    is_quiet(&own, "back", "changed through a link");

    fs::rename(place.0.join("own"), place.0.join("moved")).unwrap();
    let moved = Library::open_existing(&place.0.join("moved")).unwrap();
    let moved = moved.knowing(Some(known.clone()));
    is_quiet(
        &moved,
        "back",
        "the folder of all machines has another name",
    );
    let entry = moved.with_id("back").unwrap();
    moved.change(&entry, &more).unwrap();
    is_quiet(&moved, "back", "changed there");
}

/// On another disk all folders are new. One answer for all has to be enough.
#[test]
fn another_disk_needs_one_answer() {
    let place = Place::new("moved");
    let (own, known, file) = place.own();
    for name in ["One", "Two"] {
        own.create(&place.greedy(&own, name), 1 << 20).unwrap();
    }
    let shared = Path::new("/dev/shm");
    if !shared.is_dir() {
        return;
    }
    let to = shared.join(format!("vblub-attack-{}", process::id()));
    fs::create_dir(&to).unwrap();
    merge(&place.0.join("own"), &to);
    let moved = Library::open_existing(&to).unwrap();
    let shown: Vec<_> = known.look(&moved).unwrap().into_iter().collect();
    let count = shown.len();
    let shown: Vec<_> = shown.into_iter().map(|(id, own)| (id, own.wants)).collect();
    let accepted = known.accept(&moved, &shown);
    let left = known.look(&moved).unwrap().len();
    let entry = moved.with_id("one").unwrap();
    let given = place.given(&moved, &file, &entry);
    fs::remove_dir_all(&to).unwrap();
    accepted.unwrap();
    assert_eq!((count, left), (2, 0));
    assert!(given.contains("secret"));
}

/// The answer belonged to the folder, and this is a new one with the same path.
#[test]
fn accepted_once_is_not_accepted_for_the_next() {
    let place = Place::new("next");
    let (own, known, file) = place.own();
    let entry = own.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    fs::remove_dir_all(&entry.folder).unwrap();
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    fs::rename(&theirs.folder, &entry.folder).unwrap();
    assert_eq!(wants(&known, &own, "game").len(), 3);
    assert!(!place.given(&own, &file, &entry).contains("secret"));
    accept(&known, &own, "game");
    assert_eq!(wants(&known, &own, "game"), []);
}
