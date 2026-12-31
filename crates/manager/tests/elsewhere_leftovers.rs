//! Machines from elsewhere: what is left after the list has all of what
//! a machine names. All machines are made up.
#![cfg(target_os = "linux")]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{self, Command},
    sync::atomic::{AtomicBool, Ordering},
    thread,
};
use vblub_manager::{
    Ability, AssistantChoice, Entry, KnownMachines, Library, Network, PreferencesFile, Running,
    Settings, System, ViewerSettings, Want,
};

/// What does not hold yet is printed, and only fails if `VBLUB_FINDINGS` names it, as in
/// `69,70`.
fn holds(finding: &str, is_good: bool, what: &str) {
    println!("finding {finding}: {}", if is_good { "good" } else { what });
    let asked = std::env::var("VBLUB_FINDINGS").unwrap_or_default();
    let is_asked = asked.split(',').any(|one| one == finding);
    assert!(is_good || !is_asked, "finding {finding}: {what}");
}

struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let name = format!("left-{name}-{}", process::id());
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

fn wants(known: &KnownMachines, own: &Library, id: &str) -> Vec<Want> {
    let mut all = known.look(own).unwrap();
    all.remove(id).map_or(vec![], |elsewhere| elsewhere.wants)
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

fn bring(place: &Place, own: &Library, settings: &Settings) -> Entry {
    let other = Library::open(&place.0.join("other")).unwrap();
    let theirs = other.create(settings, 1 << 20).unwrap();
    fs::rename(&theirs.folder, place.0.join("own/machines/game")).unwrap();
    own.with_id("game").unwrap()
}

#[test]
fn a_new_password_is_no_question() {
    let place = Place::new("renew");
    let (own, known, _) = place.own();
    let entry = own.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    own.set_viewers(&entry, &viewers(&own, &entry, true, false))
        .unwrap();
    own.renew_viewer_password(&entry).unwrap();
    assert_eq!(wants(&known, &own, &entry.id), []);
}

/// The first link is seen, and leads over the system to the next one.
#[test]
fn no_link_hides_behind_another_name() {
    let place = Place::new("chain");
    let (own, known, file) = place.own();
    let folder = place.0.join("own/machines/game");
    let disc = folder.join("Game.iso").to_str().unwrap().to_string();
    let settings = Settings {
        dvd: Some(disc.clone()),
        ..place.quiet(&own, "Game")
    };
    let entry = bring(&place, &own, &settings);
    let second = folder.join("second");
    symlink(place.0.join("secret"), &second).unwrap();
    let way = format!("/proc/self/root{}", second.display());
    symlink(way, folder.join("Game.iso")).unwrap();
    let shown = wants(&known, &own, "game");
    let said: Vec<_> = shown.iter().map(ToString::to_string).collect();
    println!("{said:?}");
    let says = said.iter().any(|one| one.contains("secret"));
    let yes = known.accept(&own, &[("game".into(), shown)]);
    let is_given = place.given(&own, &file, &entry).contains(&disc);
    assert_eq!(fs::read(&disc).unwrap(), b"private");
    println!("yes: {yes:?}, given: {is_given}");
    assert!(says || !is_given, "nobody hears where the second leads");
    fs::remove_file(&second).unwrap();
    symlink(place.0.join("documents/letter"), &second).unwrap();
    let is_given = place.given(&own, &file, &entry).contains(&disc);
    assert!(!is_given, "it leads elsewhere later, unasked");
}

/// On Windows, the link could lead to another computer, and the path does not say it.
#[test]
fn a_rom_behind_a_link_is_a_question() {
    let place = Place::new("card");
    let (own, known, file) = place.own();
    let rom = place.0.join("own/machines/game/card.rom");
    let rom = rom.to_str().unwrap().to_string();
    let settings = |rom: &str| Settings {
        gpu_rom: Some(rom.into()),
        ..place.quiet(&own, "Game")
    };
    let entry = bring(&place, &own, &settings(&rom));
    symlink(place.0.join("secret"), &rom).unwrap();
    let shown = wants(&known, &own, "game");
    assert!(shown.contains(&Want::CardRom(rom.clone())), "{shown:?}");
    let says = shown.iter().any(|one| one.to_string().contains("secret"));
    assert!(says, "nobody hears where it leads: {shown:?}");
    assert!(!place.given(&own, &file, &entry).contains("--gpu-rom"));
    accept(&known, &own, "game");
    assert!(place.given(&own, &file, &entry).contains(&rom));
    // One of the person without any link is no question, as before.
    put(&entry, &settings(&place.path("secret")));
    assert_eq!(wants(&known, &own, "game"), []);
}

/// The same over a link of the person's own, for a folder, and with a link in the middle
#[test]
fn no_link_leads_back_unseen() {
    let place = Place::new("back");
    let (own, known, file) = place.own();
    let shortcut = place.0.join("shortcut");
    symlink(place.0.join("own"), &shortcut).unwrap();
    let folder = place.0.join("own/machines/game");
    let first = folder.join("first").to_str().unwrap().to_string();
    let through = folder.join("first/second").to_str().unwrap().to_string();
    let behind = shortcut.join("machines/game");
    // What the settings name, where the first link leads, and where both lead
    let cases = [
        (&first, behind.join("second"), "documents"),
        (&through, behind, "documents"),
        (&first, folder.join("second"), "documents"),
    ];
    let settings = place.quiet(&own, "Game");
    let entry = bring(&place, &own, &settings);
    symlink(place.0.join("documents"), folder.join("second")).unwrap();
    for (named, leads, to) in cases {
        _ = fs::remove_file(folder.join("first"));
        symlink(&leads, folder.join("first")).unwrap();
        let settings = Settings {
            shared_folder: Some(named.clone()),
            ..settings.clone()
        };
        fs::write(folder.join("machine.json"), settings.to_json()).unwrap();
        assert!(Path::new(named).join("letter").exists());
        let shown = wants(&known, &own, "game");
        let says = shown.iter().any(|one| one.to_string().contains(to));
        let yes = known.accept(&own, &[("game".into(), shown.clone())]);
        // Either the question says it, or there is no yes.
        assert_eq!(says, yes.is_ok(), "{shown:?}: {yes:?}");
        let given = place.given(&own, &file, &entry);
        assert_eq!(given.contains("--share"), says, "{given}");
    }
}

/// A list of a version before, which something made before the update, and five machines
/// that were there all the time
#[test]
fn a_list_of_before_leads_to_no_question() {
    for version in [1, 2] {
        let place = Place::new(&format!("before-{version}"));
        let (own, known, file) = place.own();
        for name in ["One", "Two", "Three", "Four", "Five"] {
            own.create(&place.greedy(&own, name), 1 << 20).unwrap();
        }
        assert!(known.look(&own).unwrap().is_empty());
        let list = file.api_folder().with_file_name("known-machines.json");
        let json = fs::read_to_string(&list).unwrap();
        let mut json: serde_json::Value = serde_json::from_str(&json).unwrap();
        json["version"] = version.into();
        for machine in json["machines"].as_array_mut().unwrap() {
            // Version 1 did not have it, and the names of version 2 were others.
            machine.as_object_mut().unwrap().remove("agreed").unwrap();
        }
        fs::write(&list, json.to_string()).unwrap();
        let entry = own.with_id("one").unwrap();
        let is_given = place.given(&own, &file, &entry).contains("secret");
        let all = known.look(&own).unwrap();
        assert!(all.is_empty() && is_given, "number {version}: {all:?}");
    }
}

/// Neither says which machines are the person's, so nobody guesses it.
#[test]
fn other_lists_are_not_taken_for_none() {
    let place = Place::new("other-lists");
    let (own, known, file) = place.own();
    own.create(&place.greedy(&own, "One"), 1 << 20).unwrap();
    let list = file.api_folder().with_file_name("known-machines.json");
    for text in [
        r#"{"version":4,"machines":[]}"#,
        r#"{"version":0}"#,
        "",
        "{",
    ] {
        fs::write(&list, text).unwrap();
        _ = known.begin(&own);
        assert_eq!(wants(&known, &own, "one").len(), 3, "{text}");
        assert_eq!(fs::read_to_string(&list).unwrap(), text);
    }
}

/// What one thing does not name any more, another still names.
#[test]
fn taking_away_leaves_what_others_name() {
    let place = Place::new("away");
    let (own, known, file) = place.own();
    let entry = own.create(&place.greedy(&own, "Game"), 1 << 20).unwrap();
    let is_quiet = |what: &str| assert_eq!(wants(&known, &own, &entry.id), [], "{what}");
    own.set_viewers(&entry, &viewers(&own, &entry, true, false))
        .unwrap();
    let may = |is_on| AssistantChoice {
        is_on,
        abilities: [Ability::See, Ability::Use].into_iter().collect(),
    };
    own.set_assistants(&entry, &may(true)).unwrap();
    own.take_snapshot(&entry, "Greedy").unwrap();
    own.change(&entry, &place.quiet(&own, "Game")).unwrap();
    is_quiet("fewer settings");
    own.set_viewers(&entry, &viewers(&own, &entry, false, false))
        .unwrap();
    is_quiet("no viewers");
    own.set_assistants(&entry, &may(false)).unwrap();
    is_quiet("no assistants");
    own.set_viewers(&entry, &viewers(&own, &entry, true, true))
        .unwrap();
    own.set_viewers(&entry, &viewers(&own, &entry, true, false))
        .unwrap();
    is_quiet("viewers again");
    own.change(&entry, &place.greedy(&own, "Game")).unwrap();
    own.delete_snapshot(&entry, "Greedy").unwrap();
    is_quiet("without the snapshot");
    assert!(place.given(&own, &file, &entry).contains("secret"));
    // And what nobody names any more is a question again.
    own.change(&entry, &place.quiet(&own, "Game")).unwrap();
    put(&entry, &place.greedy(&own, "Game"));
    let asked = known.look(&own).unwrap().remove(&entry.id).unwrap();
    assert_eq!(asked.new_wants().count(), 3);
}

/// Somebody else writes the settings while the person changes others.
#[test]
fn nothing_of_somebody_else_is_agreed_to() {
    let place = Place::new("between");
    let (own, known, _) = place.own();
    let entry = own.create(&place.quiet(&own, "Game"), 1 << 20).unwrap();
    // The window still shows the settings from before.
    put(&entry, &place.greedy(&own, "Game"));
    let more = |memory| Settings {
        memory,
        ..place.quiet(&own, "Game")
    };
    own.change(&entry, &more(256)).unwrap();
    assert_eq!(wants(&known, &own, &entry.id), []);
    put(&entry, &place.greedy(&own, "Game"));
    assert_eq!(wants(&known, &own, &entry.id).len(), 3);
    put(&entry, &more(256));

    let (mut unasked, rounds) = (0, 150);
    let over = AtomicBool::new(false);
    let write = |settings: &Settings| {
        let new = place.0.join("new");
        fs::write(&new, settings.to_json()).unwrap();
        fs::rename(&new, entry.folder.join("machine.json")).unwrap();
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                write(&place.greedy(&own, "Game"));
                write(&more(256));
            }
        });
        for round in 0..rounds {
            let set = viewers(&own, &entry, round % 2 == 0, round % 3 == 0);
            _ = own.set_viewers(&entry, &set);
            let list = place.0.join("home").join("known-machines.json");
            let list = fs::read_to_string(list).unwrap();
            unasked += usize::from(list.contains("documents") || list.contains("secret"));
        }
        over.store(true, Ordering::Relaxed);
    });
    println!("{unasked} of {rounds} with the stranger's in the list");
    write(&place.greedy(&own, "Game"));
    assert!(!wants(&known, &own, &entry.id).is_empty());
    assert_eq!(unasked, 0);
}

/// Three changes of one machine at once
#[test]
fn three_changes_at_once_are_no_question() {
    let place = Place::new("three");
    let (own, known, _) = place.own();
    let rounds = 60;
    let asked = |round: usize| {
        let name = format!("Game{round}");
        let entry = own.create(&place.quiet(&own, &name), 1 << 20).unwrap();
        let may = AssistantChoice {
            is_on: true,
            abilities: [Ability::See].into_iter().collect(),
        };
        thread::scope(|scope| {
            scope.spawn(|| own.change(&entry, &place.greedy(&own, &name)).unwrap());
            scope.spawn(|| own.set_assistants(&entry, &may).unwrap());
            scope.spawn(|| {
                let on = viewers(&own, &entry, true, true);
                own.set_viewers(&entry, &on).unwrap();
            });
        });
        let named = known.wants_of(&own, &entry);
        !named.is_empty()
    };
    let asked = (0..rounds).filter(|round| asked(*round)).count();
    println!("{asked} of {rounds} with a question");
    assert_eq!(asked, 0);
}

/// The person has discs in a folder that is called "machines", and moves the library.
#[test]
fn a_folder_with_that_name_is_no_dead_end() {
    let place = Place::new("dead-end");
    let (own, known, file) = place.own();
    let discs = place.0.join("machines/mac");
    fs::create_dir_all(&discs).unwrap();
    fs::write(discs.join("Tiger.iso"), "disc").unwrap();
    let disc = place.path("machines/mac/Tiger.iso");
    let settings = Settings {
        dvd: Some(disc.clone()),
        ..place.quiet(&own, "Game")
    };
    let entry = own.create(&settings, 1 << 20).unwrap();
    assert_eq!(wants(&known, &own, &entry.id), []);
    // Copied, as to another disk
    let copy = place.0.join("copy");
    fs::create_dir(&copy).unwrap();
    merge(&place.0.join("own"), &copy);
    let moved = Library::open_existing(&copy).unwrap();
    let moved = moved.knowing(Some(known.clone()));
    let shown = wants(&known, &moved, &entry.id);
    let yes = known.accept(&moved, &[(entry.id.clone(), shown)]);
    println!("yes: {yes:?}");
    // As the message says: something else, and then the same disc once more
    let entry = moved.with_id(&entry.id).unwrap();
    let without = Settings {
        dvd: None,
        ..entry.settings.clone().unwrap()
    };
    moved.change(&entry, &without).unwrap();
    println!("without: {:?}", wants(&known, &moved, &entry.id));
    if !wants(&known, &moved, &entry.id).is_empty() {
        accept(&known, &moved, &entry.id);
    }
    let again = Settings {
        dvd: Some(disc.clone()),
        ..without
    };
    moved.change(&entry, &again).unwrap();
    let is_given = place.given(&moved, &file, &entry).contains(&disc);
    assert!(is_given, "{:?}", wants(&known, &moved, &entry.id));
    holds("71", yes.is_ok(), "the person's own disc gets no yes");
}
