//! What a machine from somebody else brings along. Each test says what
//! should hold.
#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs,
    os::unix::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{self, Command},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use vblub_manager::{
    AssistantChoice, AssistantSettings, Automatic, CloneKind, Condition, Disk, Entry,
    KnownMachines, Library, Network, Often, PreferencesFile, Running, Settings, System,
    ViewerSettings, Want,
};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("foreign-{name}-{}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("rom"), "firmware").unwrap();
        Self(path)
    }

    fn library(&self, name: &str) -> Library {
        Library::open(&self.0.join(name)).unwrap()
    }

    fn settings_of_vblub(&self) -> PreferencesFile {
        let file = PreferencesFile::in_folder(&self.0.join("home"));
        let own = self.0.join("own").to_str().unwrap().to_string();
        file.change(|all| all.machines = Some(own)).unwrap();
        file
    }

    fn settings(&self, name: &str) -> Settings {
        let firmware = self.0.join("rom").to_str().unwrap().into();
        Settings::new(name.into(), System::MacOsX, firmware)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn private(path: &Path, text: &str) {
    let mut options = fs::File::options();
    options.write(true).create_new(true).mode(0o600);
    let mut file = options.open(path).unwrap();
    std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
}

/// What this returns, or None if it does not end. A thread that hangs ends with the test.
fn ends<T: Send + 'static>(action: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || _ = sender.send(action()));
    // Long enough for a computer with a lot to do
    receiver.recv_timeout(Duration::from_secs(20)).ok()
}

fn pipe(path: &Path) {
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
}

#[test]
fn a_foreign_machine_gets_no_folder_of_the_person() {
    let folder = Folder::new("reach");
    let documents = folder.0.join("documents");
    fs::create_dir(&documents).unwrap();
    fs::write(documents.join("letter"), "precious").unwrap();
    let secret = folder.0.join("secret");
    fs::write(&secret, "precious").unwrap();
    // Somebody else makes it, and the person puts it among the own ones.
    let settings = Settings {
        network: Network::Nat,
        shared_folder: Some(documents.to_str().unwrap().into()),
        dvd: Some(secret.to_str().unwrap().into()),
        ..folder.settings("Game")
    };
    let other = folder.library("other");
    let made = other.create(&settings, 1 << 30).unwrap();
    let own = folder.library("own");
    let file = folder.settings_of_vblub();
    KnownMachines::beside(&file).begin(&own).unwrap();
    fs::rename(&made.folder, folder.0.join("own/machines/game")).unwrap();

    // Instead of `vblub`, something that writes down what it may use
    let (program, seen) = (folder.0.join("program"), folder.0.join("seen"));
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", seen.display());
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    // The machine names a firmware of its own, too.
    let included = folder.0.join("openbios-ppc");
    fs::write(&included, "firmware").unwrap();
    let entry = own.find("Game").unwrap();
    _ = Running::start(own.claim(&entry).unwrap(), &program, Some(file));
    let seen = fs::read_to_string(seen).unwrap();
    assert!(seen.contains(included.to_str().unwrap()), "{seen}");
    for path in [&documents, &secret, &folder.0.join("rom")] {
        assert!(!seen.contains(path.to_str().unwrap()), "{seen}");
    }
}

#[test]
fn switches_of_a_foreign_machine_do_not_count() {
    let folder = Folder::new("switches");
    // Somebody else switches everything on, and the person puts the folder among the
    // own ones. Archives keep the rights of `vnc.json`.
    let other = folder.library("other");
    let made = other.create(&folder.settings("Game"), 1 << 30).unwrap();
    let viewers = ViewerSettings {
        is_on: true,
        ..other.viewers(&made).unwrap()
    };
    other.set_viewers(&made, &viewers).unwrap();
    let choice = AssistantChoice {
        is_on: true,
        abilities: Default::default(),
    };
    other.set_assistants(&made, &choice).unwrap();
    let library = folder.library("own");
    let known = KnownMachines::beside(&folder.settings_of_vblub());
    known.begin(&library).unwrap();
    fs::rename(&made.folder, folder.0.join("own/machines/game")).unwrap();
    let entry = library.find("Game").unwrap();
    // The files are still there, but nobody comes in before the person has said yes.
    let wants = known.wants_of(&library, &entry);
    assert!(
        wants
            .iter()
            .any(|want| matches!(want, Want::Viewers { port, .. } if *port == viewers.port))
            && wants.contains(&Want::Assistants(Default::default()))
    );
    // Only its firmware has to be another one first.
    let kept = library.keep_firmware(&folder.0.join("rom")).unwrap();
    let settings = Settings {
        firmware: kept,
        ..entry.settings.clone().unwrap()
    };
    library.change(&entry, &settings).unwrap();
    assert_eq!(known.accept_without(&library, &entry.id), Ok(true));
    let viewers = library.viewers(&entry).map(|own| own.is_on);
    let choice = library.assistants(&entry);
    let choice = choice.map(|own| own.choice(&AssistantSettings::default()).is_on);
    assert_eq!((viewers, choice), (Ok(false), Ok(false)));
}

/// Everything in a folder: what each name is, who may use it, and what is in it
fn all_of(folder: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let mut all = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for item in fs::read_dir(&folder).unwrap() {
            let path = item.unwrap().path();
            let metadata = path.symlink_metadata().unwrap();
            let contents = if metadata.is_dir() {
                folders.push(path.clone());
                vec![]
            } else if metadata.is_symlink() {
                fs::read_link(&path).unwrap().into_os_string().into_vec()
            } else {
                fs::read(&path).unwrap()
            };
            all.insert(path, (metadata.mode(), contents));
        }
    }
    all
}

fn copy_all(from: &Path, to: &Path) {
    let status = Command::new("cp").arg("-a").arg(from).arg(to).status();
    assert!(status.unwrap().success());
}

const OPERATIONS: [&str; 16] = [
    "look",
    "claim",
    "change",
    "template",
    "viewers",
    "assistants",
    "automatic",
    "not automatic",
    "take a snapshot",
    "delete the snapshot",
    "discard changes",
    "keep changes",
    "detach",
    "clone",
    "discard the state",
    "delete for good",
];

fn operate(library: &Library, entry: &Entry, what: &str) -> Result<(), String> {
    match what {
        "look" => {
            _ = library.condition(entry);
            _ = library.space_of_machine(entry);
            _ = library.disk_sizes(entry);
            library.history(entry).map(drop)
        }
        "claim" => library.claim(entry).map(drop),
        "change" => {
            let settings = entry.settings.clone()?;
            let name = "Other".into();
            library.change(entry, &Settings { name, ..settings })
        }
        "template" => library.set_template(entry, true),
        "viewers" => {
            let viewers = library.viewers(entry)?;
            let is_on = !viewers.is_on;
            library.set_viewers(entry, &ViewerSettings { is_on, ..viewers })
        }
        "assistants" => {
            let choice = AssistantChoice {
                is_on: true,
                abilities: Default::default(),
            };
            library.set_assistants(entry, &choice)
        }
        "automatic" => {
            let (often, kept) = (Often::Day, 3);
            library.set_automatic(entry, Some(Automatic { often, kept }))
        }
        "not automatic" => library.set_automatic(entry, None),
        "take a snapshot" => library.take_snapshot(entry, "two").map(drop),
        "delete the snapshot" => library.delete_snapshot(entry, "one").map(drop),
        "discard changes" => library.set_discards_changes(entry, true),
        "keep changes" => library.set_discards_changes(entry, false),
        "detach" => library.detach(entry),
        "clone" => {
            let clone = library.clone_machine(entry, "Copy", CloneKind::Full, false);
            clone.map(drop)
        }
        "discard the state" => library.discard_state(entry).map(drop),
        "delete for good" => {
            library.delete(entry)?;
            library.empty_trash(&library.trash()?)
        }
        _ => unreachable!(),
    }
}

/// Three machines with all files that one can have: a snapshot, frozen disks to go back
/// to, and a saved one. Also what is left if the manager is killed.
fn machines(folder: &Folder, library: &Library) -> Vec<Entry> {
    ["snapshot", "discards", "saved"]
        .into_iter()
        .map(|name| {
            let settings = folder.settings(name);
            // Small, because all of it is copied again and again. Otherwise, a computer with
            // two cores needs so long that it looks as if it waits.
            let entry = library.create(&settings, 1 << 24).unwrap();
            library.add_disk(&entry, Disk::Growing, 1 << 24).unwrap();
            fs::write(entry.folder.join("run/nvram"), "settings").unwrap();
            library.take_snapshot(&entry, "one").unwrap();
            operate(library, &entry, "viewers").unwrap();
            operate(library, &entry, "assistants").unwrap();
            operate(library, &entry, "automatic").unwrap();
            for left in [
                "log.txt",
                "disk.qcow2.new",
                "layer-0123456789abcdef.qcow2.new",
                "layer-0123456789abcdef.qcow2.saved",
                "layer-0123456789abcdee.qcow2",
                "vnc.json.new",
                "assistants.json.new",
                "nvram.new",
                "state.lock",
            ] {
                private(&entry.folder.join(left), "left");
            }
            match name {
                "discards" => library.set_discards_changes(&entry, true).unwrap(),
                "saved" => private(&entry.folder.join("run/state"), "saved"),
                _ => {}
            }
            library.with_id(&entry.id).unwrap()
        })
        .collect()
}

/// Something in the folder of a machine that was replaced, and what to try then
struct Try<'a> {
    /// For what the test needs
    place: &'a Path,
    library: Library,
    entry: Entry,
    path: PathBuf,
    what: &'static str,
}

impl Try<'_> {
    fn is_lock(&self) -> bool {
        self.path.extension().is_some_and(|end| end == "lock")
    }
}

/// Each operation with each file and folder of each machine. Returns what is wrong.
fn try_all(folder: &Folder, test: impl Fn(&Try) -> Result<(), String> + Sync) -> Vec<String> {
    let kept = folder.0.join("kept");
    let mut work = vec![];
    for entry in machines(folder, &folder.library("kept")) {
        let names = all_of(&entry.folder).into_keys();
        let names = names.map(|path| path.strip_prefix(&entry.folder).unwrap().to_path_buf());
        let names: Vec<_> = names.collect();
        assert!(names.len() > 15, "{names:?}");
        for name in names {
            work.extend(OPERATIONS.map(|what| (entry.id.clone(), name.clone(), what)));
        }
    }
    assert!(work.len() > 700, "{}", work.len());
    let next = AtomicUsize::new(0);
    let wrong = Mutex::new(vec![]);
    // Most of the time is waiting for the disk.
    thread::scope(|scope| {
        for number in 0..16 {
            let place = folder.0.join(number.to_string());
            let (next, wrong, work, kept, test) = (&next, &wrong, &work, &kept, &test);
            scope.spawn(move || {
                while let Some((id, name, what)) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let own = place.join("own");
                    _ = fs::remove_dir_all(&place);
                    fs::create_dir(&place).unwrap();
                    copy_all(kept, &own);
                    let library = Library::open(&own).unwrap();
                    let entry = library.with_id(id).unwrap();
                    let result = test(&Try {
                        place: &place,
                        path: entry.folder.join(name),
                        library,
                        entry,
                        what,
                    });
                    if let Err(problem) = result {
                        let text = format!("{id}, {what}: {name:?}: {problem}");
                        wrong.lock().unwrap().push(text);
                    }
                }
            });
        }
    });
    wrong.into_inner().unwrap()
}

/// Whatever is a link in the folder of a machine: deleting removes the link, and nothing
/// changes what it leads to.
#[test]
fn links_in_a_machine_lead_nowhere() {
    let folder = Folder::new("inside");
    let wrong = try_all(&folder, |one| {
        let elsewhere = one.place.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let target = elsewhere.join(one.path.file_name().unwrap());
        fs::rename(&one.path, &target).unwrap();
        symlink(&target, &one.path).unwrap();
        let before = all_of(&elsewhere);
        let result = operate(&one.library, &one.entry, one.what);
        if all_of(&elsewhere) != before {
            return Err(format!("something changed: {result:?}"));
        }
        if one.what == "delete for good" {
            if one.is_lock() {
                // Nobody can tell whether somebody uses the machine.
                assert!(result.unwrap_err().contains("is a link"));
                return Ok(());
            }
            result?;
            assert!(one.path.symlink_metadata().is_err());
            assert_eq!(one.library.trash(), Ok(vec![]));
        }
        Ok(())
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Whoever opens a pipe waits for its other side, which nobody has.
#[test]
fn pipes_in_a_machine_stop_nothing() {
    let folder = Folder::new("pipes");
    let wrong = try_all(&folder, |one| {
        if one.path.is_dir() {
            return Ok(());
        }
        fs::remove_file(&one.path).unwrap();
        pipe(&one.path);
        let library = Library::open(one.library.folder()).unwrap();
        let (entry, what) = (one.entry.clone(), one.what);
        match ends(move || operate(&library, &entry, what)) {
            None => Err("it waits".into()),
            Some(Err(problem)) if what == "delete for good" && !one.is_lock() => Err(problem),
            Some(_) => Ok(()),
        }
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_pipe_as_the_lock_of_the_library_stops_nothing() {
    let folder = Folder::new("lock");
    let library = folder.library("own");
    let entry = library.create(&folder.settings("Game"), 1 << 30).unwrap();
    let lock = folder.0.join("own/library.lock");
    fs::remove_file(&lock).unwrap();
    pipe(&lock);
    let result = ends(move || library.delete(&entry)).expect("it waits");
    let problem = result.unwrap_err();
    assert!(problem.contains("library.lock"), "{problem}");
    assert!(problem.contains("not an ordinary file"), "{problem}");
}

/// Two links that are chosen so that vBlub would make or change something there
#[test]
fn chosen_links_lead_nowhere() {
    let folder = Folder::new("chosen");
    let library = folder.library("own");
    let precious = folder.0.join("precious");
    fs::create_dir(&precious).unwrap();
    private(&precious.join("letter"), "precious");
    let before = all_of(&precious);
    let make = |name: &str| library.create(&folder.settings(name), 1 << 30).unwrap();

    // The lock of a saved machine is in this folder.
    let run = make("Run");
    fs::remove_dir_all(run.folder.join("run")).unwrap();
    symlink(&precious, run.folder.join("run")).unwrap();
    for what in ["look", "claim", "discard the state", "delete for good"] {
        let result = operate(&library, &run, what);
        assert!(all_of(&precious) == before, "{what}: {result:?}");
        assert_eq!(result.is_ok(), ["look", "delete for good"].contains(&what));
    }

    // Nobody may write to a layer that has just got its new file.
    let layered = make("Layered");
    let layer = "layer-0123456789abcdef.qcow2";
    let list = format!(r#"{{"version":1,"layers":{{}},"replacing":"{layer}"}}"#);
    private(&layered.folder.join("layers.json"), &list);
    symlink(precious.join("letter"), layered.folder.join(layer)).unwrap();
    let result = operate(&library, &layered, "claim");
    assert!(all_of(&precious) == before, "{result:?}");
    result.unwrap_err();
    operate(&library, &layered, "delete for good").unwrap();
    assert!(all_of(&precious) == before);
}

/// A machine that is a link belongs to somebody else, or to another library.
#[test]
fn a_link_to_a_machine_changes_nothing_there() {
    let folder = Folder::new("linked");
    let own = folder.library("own");
    let other = folder.library("other");
    for entry in machines(&folder, &own) {
        let link = folder.0.join("other/machines").join(&entry.id);
        symlink(&entry.folder, &link).unwrap();
        // The person sees why it cannot be used.
        let linked = other.with_id(&entry.id).unwrap();
        let problem = linked.settings.clone().unwrap_err();
        let is_told = |problem: &str| {
            assert!(problem.contains(link.to_str().unwrap()), "{problem}");
            assert!(problem.contains("is a link"), "{problem}");
        };
        is_told(&problem);
        assert_eq!(other.condition(&linked), Ok(Condition::Off));
        // Also for somebody who looked before it became a link
        let settings = entry.settings.clone();
        let before = Entry { settings, ..linked };
        let there = all_of(&folder.0.join("own"));
        for what in OPERATIONS {
            let result = operate(&other, &before, what);
            assert!(all_of(&folder.0.join("own")) == there, "{what}: {result:?}");
            match (what, result) {
                ("discard the state" | "delete for good", result) => {
                    let problem = result.unwrap_err();
                    is_told(&problem);
                    assert!(problem.contains("Nothing was deleted"), "{problem}");
                }
                ("look", _) => {}
                (_, result) => is_told(&result.unwrap_err()),
            }
            assert!(link.symlink_metadata().unwrap().is_symlink());
        }
    }
    // One that leads nowhere does not just vanish either.
    symlink("nowhere", folder.0.join("other/machines/gone")).unwrap();
    let gone = other.with_id("gone").unwrap();
    assert!(gone.settings.unwrap_err().contains("is a link"));
    // Names of folders that are not complete, which the next new machine removes
    let unfinished = folder.0.join("other/machines/.new");
    let entry = &own.list().unwrap()[0];
    let there = all_of(&entry.folder);
    symlink(&entry.folder, &unfinished).unwrap();
    fs::create_dir(unfinished.with_file_name(".new-2")).unwrap();
    symlink(
        &entry.folder,
        unfinished.with_file_name(".new-2").join("run"),
    )
    .unwrap();
    other.create(&folder.settings("New"), 1 << 30).unwrap();
    assert!(all_of(&entry.folder) == there);
    assert!(!unfinished.with_file_name(".new-2").exists());
}
