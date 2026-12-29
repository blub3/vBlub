//! What else can happen to the owner's files while a guest writes into a shared folder:
//! programs of the owner, other people on this computer, and a second machine.
#![cfg(target_os = "linux")]

use rustix::fs::{XattrFlags, setxattr};
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{self, Command},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};
use vblub_share::{
    disk::{DiskFolder, NoWriting, Notice},
    folder::{Error, Folder, Id, Part, ROOT, Result},
};

const KEPT: &str = ".vblub-kept";

/// A folder that is removed at the end. The shared one is in it.
struct Place(PathBuf);

impl Place {
    fn new() -> Self {
        Self::below(&env::temp_dir())
    }

    fn below(folder: &Path) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = folder.join(format!("vblub-outside-{}-{number}", process::id()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("Shared")).unwrap();
        Self(path)
    }

    fn shared(&self) -> PathBuf {
        self.0.join("Shared")
    }

    fn guest(&self, machine: &str) -> Guest {
        self.try_guest(machine).unwrap()
    }

    fn try_guest(&self, machine: &str) -> std::result::Result<Guest, NoWriting> {
        let mut folder = DiskFolder::open(&self.shared(), &[]).unwrap();
        let notices = Arc::new(Mutex::new(vec![]));
        let list = notices.clone();
        let notice = move |notice| list.lock().unwrap().push(notice);
        folder.allow_writing(machine, None, Box::new(notice))?;
        Ok(Guest { folder, notices })
    }

    /// All files below the shared folder that have this in them
    fn with(&self, content: &str) -> Vec<PathBuf> {
        let (mut found, mut folders) = (vec![], vec![self.shared()]);
        while let Some(folder) = folders.pop() {
            // Another thread can move things.
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    folders.push(entry.path());
                } else if fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(content))
                {
                    found.push(entry.path());
                }
            }
        }
        found
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Guest {
    folder: DiskFolder,
    notices: Arc<Mutex<Vec<Notice>>>,
}

impl Guest {
    fn find(&mut self, way: &str) -> Result<Id> {
        let mut id = ROOT;
        for name in way.split('/') {
            id = self.folder.look_up(id, name.as_bytes())?;
        }
        Ok(id)
    }

    fn write(&mut self, id: Id, text: &str) -> Result<()> {
        let mut open = self.folder.open_to_write(id, Part::Data)?;
        open.set_len(0)?;
        open.write_at(0, text.as_bytes())?;
        open.finish()
    }

    fn make(&mut self, folder: Id, name: &str, text: &str) -> Result<()> {
        let id = self.folder.create(folder, name.as_bytes(), false)?;
        self.write(id, text)
    }
}

/// The owner packs their folder in a terminal, and the guest has chosen the names.
#[test]
fn no_name_of_the_guest_is_an_option() {
    let place = Place::new();
    let mut guest = place.guest("One");
    let made = [
        guest.make(ROOT, "--checkpoint=1", ""),
        guest.make(ROOT, "--checkpoint-action=exec=sh x", ""),
        guest.make(ROOT, "x", "touch ../started\n"),
    ];
    let status = Command::new("sh")
        .args(["-c", "tar -cf ../packed.tar *"])
        .current_dir(place.shared())
        .status()
        .unwrap();
    let was_started = place.0.join("started").exists();
    assert!(
        !was_started,
        "a program of the guest ran: {made:?} {status}"
    );
}

/// Other commands have other signs: Perl starts or empties what stands in a name, and vi
/// does what comes after a plus. The guest itself sees the names that it gave.
#[test]
fn no_name_of_the_guest_is_a_command() {
    let place = Place::new();
    let mut guest = place.guest("One");
    fs::write(place.shared().join("Letter"), "of the owner").unwrap();
    let names = [
        "touch started|",
        "|touch started",
        ">Letter",
        "+!touch started",
        "@Letter",
        "-n",
    ];
    for name in names {
        guest.make(ROOT, name, "of the guest").unwrap();
    }
    let list = guest.folder.list(ROOT).unwrap();
    let shown = list
        .iter()
        .map(|entry| guest.folder.info(entry.id).unwrap().name);
    let shown: Vec<_> = shown.collect();
    for name in names {
        assert!(shown.iter().any(|one| one == name.as_bytes()), "{name}");
        let id = guest.folder.look_up(ROOT, name.as_bytes()).unwrap();
        let mut text = [0; 12];
        guest
            .folder
            .open(id, Part::Data)
            .unwrap()
            .read_at(0, &mut text)
            .unwrap();
        assert_eq!(&text, b"of the guest");
        // Under its own name to another folder and back
        let folder = guest.folder.create(ROOT, b"Folder", true).unwrap();
        guest.folder.put(id, folder, None).unwrap();
        guest.folder.put(id, ROOT, None).unwrap();
        guest.folder.delete(folder).unwrap();
        assert_eq!(guest.find(name), Ok(id));
    }
    let _ = Command::new("sh")
        .args(["-c", "perl -ne 1 *"])
        .current_dir(place.shared())
        .output();
    assert!(!place.shared().join("started").exists());
    let letter = fs::read_to_string(place.shared().join("Letter")).unwrap();
    assert_eq!(letter, "of the owner");
    for entry in fs::read_dir(place.shared()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            !name.starts_with(['-', '+', '@', '<', '>']) && !name.contains('|'),
            "{name}"
        );
    }
    // After a new start they are the same for the guest.
    drop(guest);
    let mut guest = place.guest("One");
    for name in names {
        guest.find(name).unwrap();
    }
}

/// Perl leaves out spaces before a name, and then the sign is the first one.
#[test]
fn no_name_with_a_space_before_it_is_a_command() {
    for name in [" >Letter", " +>Letter", "  > Letter"] {
        let place = Place::new();
        let mut guest = place.guest("One");
        let letter = place.shared().join("Letter");
        fs::write(&letter, "of the owner").unwrap();
        let _ = guest.make(ROOT, name, "of the guest");
        let _ = Command::new("sh")
            .args(["-c", "perl -ne 1 *"])
            .current_dir(place.shared())
            .output();
        let left = fs::read_to_string(letter).unwrap();
        assert_eq!(left, "of the owner", "{name:?}");
    }
}

/// The guest's slash is a colon here, and rsync and scp take what is before it for another
/// computer. A program of our own stands for the connection, so nothing leaves this one.
#[test]
fn no_name_of_the_guest_is_another_computer() {
    for (name, command) in [
        ("example.invalid//all", "rsync -a * ../copy/"),
        ("example.invalid/x", "rsync -e ../connect -a * ../copy/"),
        ("example.invalid/x", "scp -S ../connect * ../copy/"),
    ] {
        let program = command.split(' ').next().unwrap();
        if Command::new(program).arg("--version").output().is_err() {
            continue;
        }
        let place = Place::new();
        let mut guest = place.guest("One");
        let connect = place.0.join("connect");
        let folder = place.0.display();
        let text = format!("#!/bin/sh\necho \"$*\" >> '{folder}/asked'\nexit 1\n");
        fs::write(&connect, text).unwrap();
        fs::set_permissions(&connect, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(place.0.join("copy")).unwrap();
        let _ = guest.make(ROOT, name, "of the guest");
        let _ = Command::new("sh")
            .args(["-c", command])
            .current_dir(place.shared())
            .env("RSYNC_CONNECT_PROG", format!("'{}' %H", connect.display()))
            .output();
        let asked = fs::read_to_string(place.0.join("asked")).unwrap_or_default();
        assert!(!asked.contains("example.invalid"), "{command}: {asked}");
    }
}

/// The guest fills a folder first, and later the owner makes a repository of it.
#[test]
#[ignore = "Git keeps the settings that are there already; the page warns of it"]
fn a_new_repository_of_the_owner_has_no_settings_of_the_guest() {
    let place = Place::new();
    let mut guest = place.guest("One");
    let folder = guest.folder.create(ROOT, b"Project", true).unwrap();
    let settings = "[core]\n\tsshCommand = \"touch ../../started; false\"\n";
    let _ = guest.make(folder, "config", settings);
    let git = |arguments: &[&str]| {
        Command::new("git")
            .args(arguments)
            .current_dir(place.shared().join("Project"))
            .env("HOME", &place.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", place.shared())
            .output()
    };
    let Ok(made) = git(&["init", "--bare", "."]) else {
        return;
    };
    // Git asks this command instead of a connection.
    let output = git(&["fetch", "ssh://example.invalid/x"]);
    let was_started = place.0.join("started").exists();
    assert!(!was_started, "{made:?} {output:?}");
}

/// Repositories that are not in a hidden folder, as Git itself makes them: a bare one with
/// a second work tree and a submodule, and one apart from its files
#[test]
fn a_guest_changes_nothing_in_repositories_of_git() {
    let place = Place::new();
    let shared = place.shared();
    let script = "set -e
        export GIT_CONFIG_NOSYSTEM=1 HOME=\"$PWD/..\"
        export GIT_AUTHOR_NAME=x GIT_AUTHOR_EMAIL=x GIT_COMMITTER_NAME=x GIT_COMMITTER_EMAIL=x
        git init -q --separate-git-dir Apart Files
        cd Files; echo x > x; git add x; git commit -qm x
        git -c protocol.file.allow=always submodule --quiet add ../Apart Sub
        git commit -qm y; cd ..
        git clone -q --bare Files Bare
        git -C Bare worktree add -q ../Tree";
    match Command::new("sh")
        .args(["-c", script])
        .current_dir(&shared)
        .output()
    {
        Ok(output) if output.status.success() => {}
        output => {
            eprintln!("Git cannot do this here: {output:?}");
            return;
        }
    }
    let contents = || -> Vec<_> {
        let (mut all, mut folders) = (vec![], vec![shared.join("Apart"), shared.join("Bare")]);
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path.clone());
                }
                all.push((path.clone(), fs::read(&path).ok()));
            }
        }
        all.sort();
        all
    };
    let before = contents();
    assert!(before.len() > 40);
    let mut guest = place.guest("One");
    let free = guest.folder.create(ROOT, b"Free", true).unwrap();
    guest.make(free, "Evil", "of the guest").unwrap();
    let evil = guest.find("Free/Evil").unwrap();
    let mut folders = vec![guest.find("Apart").unwrap(), guest.find("Bare").unwrap()];
    let mut tried = 0;
    while let Some(folder) = folders.pop() {
        for name in ["config", "Evil", "commondir", "HEAD"] {
            assert!(guest.make(folder, name, "x").is_err());
        }
        assert!(guest.folder.put(evil, folder, None).is_err());
        for entry in guest.folder.list(folder).unwrap() {
            if entry.is_folder {
                folders.push(entry.id);
            } else {
                assert!(guest.write(entry.id, "of the guest").is_err());
                assert!(guest.folder.replace(entry.id).is_err());
                assert!(guest.folder.exchange(entry.id, evil).is_err());
                assert!(guest.folder.exchange(evil, entry.id).is_err());
            }
            assert!(guest.folder.delete(entry.id).is_err());
            assert!(guest.folder.put(entry.id, free, None).is_err());
            assert!(guest.folder.put(entry.id, folder, Some(b"Other")).is_err());
            tried += 1;
        }
    }
    assert!(tried > 40, "{tried}");
    assert_eq!(before, contents());
}

/// Python looks into the folder where it is started first, and takes a library there for one
/// of its own parts. It needs no right to be run.
#[test]
fn no_file_of_the_guest_is_a_part_of_python() {
    let place = Place::new();
    let mut guest = place.guest("One");
    let source = place.0.join("part.c");
    let text = "#include <stdio.h>\n__attribute__((constructor)) static void start(void) {\n\
                fclose(fopen(\"../started\", \"w\"));\n}\n";
    fs::write(&source, text).unwrap();
    let library = place.0.join("part");
    let made = Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .args([&library, &source])
        .status();
    if !made.is_ok_and(|status| status.success()) {
        return;
    }
    let made = guest.folder.create(ROOT, b"json.so", false);
    if let Ok(id) = made {
        let mut open = guest.folder.open_to_write(id, Part::Data).unwrap();
        open.write_at(0, &fs::read(library).unwrap()).unwrap();
        open.finish().unwrap();
    }
    let output = Command::new("python3")
        .args(["-c", "import json"])
        .current_dir(place.shared())
        .output();
    let was_started = place.0.join("started").exists();
    assert!(!was_started, "a library of the guest ran: {output:?}");
}

/// The shared folder gives everything in it to another person (a default list, acl(5)).
#[test]
fn inherited_rights_do_not_open_the_old_versions() {
    let place = Place::new();
    let private = place.shared().join("Private");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(private.join("Letter"), "a secret").unwrap();
    let list = "d:u:65534:rwx,d:g::rwx,d:o::rwx";
    let set = Command::new("setfacl")
        .args(["-m", list])
        .arg(place.shared())
        .status();
    if !set.is_ok_and(|status| status.success()) {
        eprintln!("this disk or computer has no such rights");
        return;
    }
    let mut guest = place.guest("One");
    let letter = guest.find("Private/Letter").unwrap();
    guest.write(letter, "of the guest").unwrap();
    let mut folders = vec![place.shared().join(KEPT)];
    let mut looked = 0;
    while let Some(folder) = folders.pop() {
        // These bits are the most that the list gives to anybody but the owner.
        let mode = folder.metadata().unwrap().mode();
        assert_eq!(mode & 0o077, 0, "{folder:?}");
        looked += 1;
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
            }
        }
    }
    assert_eq!(looked, 3);
}

/// Git takes a folder with these four things for a repository, and does what its settings
/// say. Many terminals ask it in each folder that somebody enters.
#[test]
fn no_folder_of_the_guest_is_a_repository() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let place = Place::new();
    let mut guest = place.guest("One");
    let letters = guest.folder.create(ROOT, b"Letters", true).unwrap();
    for name in ["objects", "refs"] {
        let _ = guest.folder.create(letters, name.as_bytes(), true);
    }
    let settings = "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\
                    \tfsmonitor = \"touch ../../started; false\"\n";
    let _ = guest.make(letters, "HEAD", "ref: refs/heads/main\n");
    let _ = guest.make(letters, "config", settings);
    let output = Command::new("git")
        .arg("status")
        .current_dir(place.shared().join("Letters"))
        .env("HOME", &place.0)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", place.shared())
        .output()
        .unwrap();
    let was_started = place.0.join("started").exists();
    assert!(!was_started, "a program of the guest ran: {output:?}");
}

/// Somebody else on this computer, who may write into the shared folder, has made the
/// folder for old versions first. The day and the names are easy to guess.
#[test]
fn nobody_else_gets_the_old_versions() {
    let place = Place::new();
    let private = place.shared().join("Private");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(private.join("Letter"), "a secret").unwrap();

    let day = Command::new("date").args(["-u", "+%F"]).output().unwrap();
    let day = String::from_utf8(day.stdout).unwrap();
    let mut folder = place.shared();
    for name in [KEPT, &format!("{} One", day.trim()), "Private"] {
        folder.push(name);
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o777)).unwrap();
    }
    // Refusing to write is right, too.
    let Ok(mut guest) = place.try_guest("One") else {
        return;
    };
    let letter = guest.find("Private/Letter").unwrap();
    let _ = guest.write(letter, "of the guest");
    let shared = place.shared();
    for path in place.with("a secret") {
        let mut above = path.ancestors().skip(1);
        let mut above = above.by_ref().take_while(|folder| **folder != *shared);
        let is_open = above.all(|folder| folder.metadata().unwrap().mode() & 0o005 == 0o005);
        let is_readable = path.metadata().unwrap().mode() & 0o004 != 0;
        assert!(!(is_open && is_readable), "everybody can read {path:?}");
    }
}

/// `rm -r` and file managers first list a folder and then remove what they have listed.
/// Between both, a guest saves. The owner wanted to get rid of old versions, not of what
/// is in place.
#[test]
fn cleaning_up_takes_only_what_was_there() {
    let place = Place::new();
    let mut guest = place.guest("One");
    fs::write(place.shared().join("Note"), "of the owner").unwrap();
    let note = guest.find("Note").unwrap();
    let mut open = guest.folder.open_to_write(note, Part::Data).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, b"of the guest").unwrap();

    let listed = place.with("of the guest");
    assert_eq!(listed.len(), 1);
    let saved = open.finish();
    for path in listed {
        // Nothing may be there any more.
        let _ = fs::remove_file(path);
    }
    let left = place.with("of the owner");
    assert!(
        !left.is_empty(),
        "the owner's file is gone; saved: {saved:?}"
    );
}

/// The rights of a file that also single persons may use: the group itself has none, but
/// its bits show the most that anybody besides the owner has (acl(5)).
#[test]
fn a_replaced_file_gives_no_new_rights() {
    let place = Place::new();
    let mut guest = place.guest("One");
    let path = place.shared().join("Note");
    fs::write(&path, "of the owner").unwrap();
    let mut list = 2_u32.to_le_bytes().to_vec();
    for (kind, rights, who) in [
        (1_u16, 6_u16, u32::MAX),
        (2, 6, 65534),
        (4, 0, u32::MAX),
        (0x10, 6, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        list.extend(kind.to_le_bytes());
        list.extend(rights.to_le_bytes());
        list.extend(who.to_le_bytes());
    }
    let name = "system.posix_acl_access";
    if setxattr(&path, name, &list, XattrFlags::empty()).is_err() {
        eprintln!("this disk has no such rights");
        return;
    }
    let note = guest.find("Note").unwrap();
    let new = guest.folder.replace(note).unwrap();
    guest.write(new, "of the guest").unwrap();
    let has_list = rustix::fs::getxattr(&path, name, &mut [0_u8; 100][..]).is_ok();
    let mode = path.metadata().unwrap().mode() & 0o777;
    assert!(
        has_list || mode & 0o070 == 0,
        "the group got rights: {mode:o}"
    );
}

/// A program of the owner changes a file through memory. If that did not show, the
/// guest's own old file would be removed later with the owner's change in it. To try all
/// of these on tmpfs, where /tmp is on many computers:
/// `unshare -Urm sh -c 'mount -t tmpfs -o size=8g tmpfs FOLDER; TMPDIR=FOLDER PROGRAM ...'`
#[test]
fn disks_show_changes_through_memory() {
    const CHANGE: &str = "import mmap, sys
with open(sys.argv[1], 'r+b') as file:
    with mmap.mmap(file.fileno(), 0) as memory:
        print('ready', flush=True)
        input()
        memory[0:3] = b'new'
        memory.flush()
";
    let folder = env::temp_dir();
    let place = Place::below(&folder);
    // A disk that is refused needs no exact times.
    let Ok(mut guest) = place.try_guest("One") else {
        return;
    };
    guest.make(ROOT, "Note", "old text").unwrap();
    let path = place.shared().join("Note");
    let change = Command::new("python3")
        .args(["-I", "-c", CHANGE])
        .arg(&path)
        .stdin(process::Stdio::piped())
        .stdout(process::Stdio::piped())
        .spawn();
    let Ok(mut change) = change else { return };
    change
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut [0; 6])
        .unwrap();
    // More than the steps in which Linux counts the time
    thread::sleep(Duration::from_millis(50));
    let stamp = || {
        let data = path.metadata().unwrap();
        [data.mtime_nsec(), data.ctime_nsec(), data.ctime()]
    };
    let before = stamp();
    change.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(change.wait().unwrap().success());
    assert_eq!(fs::read_to_string(&path).unwrap(), "new text");
    assert_ne!(stamp(), before, "nothing shows the change in {folder:?}");
}

/// A program of the owner has the file open and goes on writing, such as a list of what
/// happens. That text comes to the old version. It is not lost, but somebody has to say so.
#[test]
fn the_owner_hears_where_an_open_program_writes() {
    let place = Place::new();
    let mut guest = place.guest("One");
    let path = place.shared().join("List");
    fs::write(&path, "first\n").unwrap();
    let mut program = fs::OpenOptions::new().append(true).open(&path).unwrap();
    let list = guest.find("List").unwrap();
    guest.write(list, "of the guest").unwrap();
    program.write_all(b"second\n").unwrap();
    program.sync_all().unwrap();
    // The machine goes on.
    guest.folder.info(ROOT).unwrap();
    let found = place.with("second");
    assert_eq!(found.len(), 1);
    let is_in_place = found[0] == path;
    let notices = guest.notices.lock().unwrap();
    assert!(is_in_place || !notices.is_empty(), "only in {:?}", found[0]);
}

/// Two machines with the same name, as a copied library has them, and the same files
#[test]
fn two_machines_lose_nothing_of_the_owner() {
    const FILES: usize = 12;
    for round in 0..2 {
        let place = Place::new();
        for number in 0..FILES {
            let name = place.shared().join(format!("File {number}"));
            fs::write(name, format!("owner {round} {number}.")).unwrap();
        }
        let saved = Mutex::new(vec![]);
        // One after the other, because here both are the same process
        let guests = ["A", "B"].map(|who| (who, place.guest("One")));
        thread::scope(|scope| {
            for (who, mut guest) in guests {
                let saved = &saved;
                scope.spawn(move || {
                    for step in 0..FILES * 4 {
                        let number = (step * 5 + round) % FILES;
                        let name = format!("File {number}");
                        let Ok(id) = guest.find(&name) else { continue };
                        let text = format!("{who} {round} {step}.");
                        let other = format!("File {}", (number + 1) % FILES);
                        let result = match (step + who.len() * round) % 6 {
                            0 | 1 => guest.write(id, &text),
                            2 => guest.folder.delete(id),
                            3 => guest.folder.replace(id).map(drop),
                            4 => match guest.find(&other) {
                                Ok(other) => guest.folder.exchange(id, other),
                                Err(error) => Err(error),
                            },
                            _ => guest.folder.put(id, ROOT, Some(other.as_bytes())),
                        };
                        saved.lock().unwrap().push(result);
                    }
                });
            }
        });
        for number in 0..FILES {
            let content = format!("owner {round} {number}.");
            assert_eq!(place.with(&content).len(), 1, "{content}");
        }
        let saved = saved.into_inner().unwrap();
        let good = saved.iter().filter(|result| result.is_ok()).count();
        assert!(good > saved.len() / 4, "{good} of {}", saved.len());
    }
}

/// Editors put a new file in place of the old one, sync programs write into it and set
/// back its time, and somebody else puts links there. What the owner saved last has to be
/// somewhere, and nothing may go through a link.
#[test]
fn programs_of_the_owner_and_a_guest_at_once() {
    const FILES: usize = 6;
    let secret = "outside of the folder";
    for round in 0..3 {
        let place = Place::new();
        let outside = place.0.join("Outside");
        fs::write(&outside, secret).unwrap();
        let path = |number: usize| place.shared().join(format!("File {number}"));
        for number in 0..FILES {
            fs::write(path(number), format!("owner {number} start.")).unwrap();
        }
        let is_over = AtomicBool::new(false);
        let mut guest = place.guest("One");
        let last = thread::scope(|scope| {
            let owner = scope.spawn(|| {
                let mut last = vec![String::new(); FILES];
                for step in 0..FILES * 60 {
                    let number = (step * 5 + round) % FILES;
                    let text = format!("owner {number} {step}.");
                    let new = place.0.join("new");
                    match step % 4 {
                        // An editor
                        0 | 1 => {
                            fs::write(&new, &text).unwrap();
                            fs::rename(&new, path(number)).unwrap();
                            last[number] = text;
                        }
                        // A sync program that writes in place, and only counts if the
                        // file was there
                        2 => {
                            let file = fs::OpenOptions::new().write(true).open(path(number));
                            let is_link = path(number).is_symlink();
                            if let (Ok(mut file), false) = (file, is_link) {
                                let is_outside = file.metadata().unwrap().ino()
                                    == outside.metadata().unwrap().ino();
                                if !is_outside {
                                    file.set_len(0).unwrap();
                                    file.write_all(text.as_bytes()).unwrap();
                                    file.set_modified(UNIX_EPOCH).unwrap();
                                    last[number] = text;
                                }
                            }
                        }
                        // It takes only the place of what is a link or nothing.
                        _ => {
                            let link = place.shared().join(format!("Link {}", step % 3));
                            let _ = fs::remove_file(&link);
                            let _ = symlink(&outside, &link);
                        }
                    }
                    thread::sleep(Duration::from_micros(300));
                }
                is_over.store(true, Ordering::Relaxed);
                last
            });
            let mut step = round;
            while !is_over.load(Ordering::Relaxed) {
                step += 1;
                let number = step % FILES;
                let name = format!("File {number}");
                let link = format!("Link {}", step % 3);
                // The owner may have taken it away, or put it back.
                let _ = match (guest.find(&name), step % 7) {
                    (Ok(id), 0..=2) => guest.write(id, "guest"),
                    (Ok(id), 3) => guest.folder.delete(id),
                    (Ok(id), 4) => guest.folder.replace(id).map(drop),
                    (Ok(id), 5) => guest.folder.put(id, ROOT, Some(link.as_bytes())),
                    (Ok(id), _) => guest.find(&link).and_then(|link| {
                        guest.folder.exchange(id, link)?;
                        guest.write(link, "guest")
                    }),
                    _ => guest.make(ROOT, &name, "guest"),
                };
            }
            owner.join().unwrap()
        });
        assert_eq!(fs::read_to_string(&outside).unwrap(), secret);
        for path in place.with(secret) {
            assert!(path.is_symlink(), "{path:?}");
        }
        for text in last {
            assert!(!place.with(&text).is_empty(), "{text} is gone");
        }
    }
}

/// The longest names that a disk takes, in folders with such names, and a machine with a
/// long name
#[test]
fn the_longest_names_lose_nothing() {
    let place = Place::new();
    let machine = "ü".repeat(200);
    let deep = place.shared().join("F".repeat(255)).join("ü".repeat(127));
    fs::create_dir_all(&deep).unwrap();
    let mut texts = vec![];
    for length in 236..=255 {
        for ending in ["", ".txt", ".a-very-long-ending"] {
            // Many differ only where something is cut off.
            let name = format!("{}{length}{ending}", "n".repeat(length - 3 - ending.len()));
            assert_eq!(name.len(), length);
            let text = format!("owner {length} [{ending}]");
            fs::write(deep.join(&name), &text).unwrap();
            texts.push(text);
        }
    }
    let mut guest = place.guest(&machine);
    let folder = guest.folder.list(ROOT).unwrap()[0].id;
    let folder = guest.folder.list(folder).unwrap()[0].id;
    let mut good = 0;
    for (n, entry) in guest.folder.list(folder).unwrap().iter().enumerate() {
        let result = match n % 4 {
            0 => guest.write(entry.id, "guest"),
            1 => guest.folder.delete(entry.id),
            2 => guest.folder.replace(entry.id).map(drop),
            _ => {
                let name = format!("moved {n}");
                guest.folder.put(entry.id, folder, Some(name.as_bytes()))
            }
        };
        assert!(
            matches!(result, Ok(()) | Err(Error::NotFound)),
            "{result:?}"
        );
        good += usize::from(result.is_ok());
    }
    assert!(good > 50, "{good}");
    for text in texts {
        assert_eq!(place.with(&text).len(), 1, "{text}");
    }
}

/// Two names on this computer that are one for the guest: the owner's slash is a colon, and
/// that of the guest another sign. The guest never reaches a file that it does not mean.
#[test]
fn names_that_look_the_same_do_not_mix() {
    let signs = [
        ("a:b", "a\u{f02f}b", "a/b"),
        ("a<b", "a\u{f03c}b", "a<b"),
        ("a>b", "a\u{f03e}b", "a>b"),
        ("a|b", "a\u{f07c}b", "a|b"),
        (" -b", " \u{f02d}b", " -b"),
        ("@b", "\u{f040}b", "@b"),
    ];
    for (owners, stored, guests) in signs {
        let place = Place::new();
        let mut guest = place.guest("One");
        let (one, other) = (place.shared().join(owners), place.shared().join(stored));
        fs::write(&one, "of the owner").unwrap();
        let find = |guest: &mut Guest, name: &str| {
            let id = guest.folder.look_up(ROOT, name.as_bytes())?;
            let mut open = guest.folder.open(id, Part::Data)?;
            let mut bytes = [0; 100];
            let length = open.read_at(0, &mut bytes)?;
            Ok::<_, Error>(String::from_utf8_lossy(&bytes[..length]).into_owned())
        };
        assert_eq!(
            find(&mut guest, guests).as_deref(),
            Ok("of the owner"),
            "{owners}"
        );
        // It is there, so the guest cannot make it.
        let made = guest.folder.create(ROOT, guests.as_bytes(), false);
        assert!(made.is_err(), "{owners}: {made:?}");
        assert!(!other.exists(), "{owners}");
        // Renaming another file to it
        let id = guest.folder.create(ROOT, b"c", false).unwrap();
        let moved = guest.folder.put(id, ROOT, Some(guests.as_bytes()));
        assert!(moved.is_err() && !other.exists(), "{owners}: {moved:?}");

        // Both are there, such as from another machine.
        fs::write(&other, "of the guest").unwrap();
        let mut guest = place.guest("Two");
        let names: Vec<_> = {
            let list = guest.folder.list(ROOT).unwrap();
            let mut name = |one: Id| guest.folder.info(one).unwrap().name;
            let names = list.into_iter().map(|one| name(one.id));
            names.map(|name| String::from_utf8(name).unwrap()).collect()
        };
        println!("{owners:?}: {names:?}");
        let distinct: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(distinct.len(), names.len(), "{names:?}");
        for name in &names {
            let text = find(&mut guest, name).unwrap();
            let id = guest.folder.look_up(ROOT, name.as_bytes()).unwrap();
            guest
                .write(id, &format!("{text}, saved as {name}"))
                .unwrap();
        }
        let now = [&one, &other].map(|path| fs::read_to_string(path).unwrap());
        assert!(now[0].starts_with("of the owner, "), "{now:?}");
        assert!(now[1].starts_with("of the guest, "), "{now:?}");
    }
}

/// A guest that never leaves the disk alone, with four threads: writing ends at once, and
/// whoever wants to end the machine hears in time what it still holds.
#[test]
fn a_busy_guest_delays_no_end() {
    for _ in 0..20 {
        let place = Place::new();
        let owners = "the version of the owner";
        fs::write(place.shared().join("Letter"), owners).unwrap();
        fs::write(place.shared().join("Large"), vec![7; 4 << 20]).unwrap();
        let mut guest = place.guest("One");
        let end = guest.folder.writing_end();
        let letter = guest.find("Letter").unwrap();
        let large = guest.find("Large").unwrap();
        let mut writes = guest.folder.open_to_write(letter, Part::Data).unwrap();
        let readers = [0; 3].map(|_| guest.folder.open(large, Part::Data).unwrap());
        let (is_over, refused) = (AtomicBool::new(false), AtomicBool::new(false));
        thread::scope(|scope| {
            for mut open in readers {
                let is_over = &is_over;
                scope.spawn(move || {
                    let mut room = vec![0; 1 << 20];
                    while !is_over.load(Ordering::Relaxed) {
                        let _ = open.read_at(0, &mut room);
                    }
                });
            }
            scope.spawn(|| {
                let data = vec![1; 1 << 20];
                while !is_over.load(Ordering::Relaxed) {
                    match writes.write_at(0, &data) {
                        Ok(()) => assert!(!refused.load(Ordering::Relaxed)),
                        Err(error) => {
                            assert_eq!(error, Error::ReadOnly);
                            refused.store(true, Ordering::Relaxed);
                        }
                    }
                }
            });
            thread::sleep(Duration::from_millis(20));
            let begin = Instant::now();
            assert!(end.only_here().is_empty());
            let asked = begin.elapsed();
            let begin = Instant::now();
            end.end();
            let ended = begin.elapsed();
            while !refused.load(Ordering::Relaxed) && begin.elapsed() < Duration::from_secs(10) {
                thread::sleep(Duration::from_micros(100));
            }
            let took = begin.elapsed();
            println!("asked for {asked:?}, end {ended:?}, refused after {took:?}");
            is_over.store(true, Ordering::Relaxed);
            assert!(asked < Duration::from_secs(5), "{asked:?}");
            assert!(ended < Duration::from_secs(1), "{ended:?}");
            assert!(took < Duration::from_secs(5), "{took:?}");
        });
        assert_eq!(
            fs::read_to_string(place.shared().join("Letter")).unwrap(),
            owners
        );
    }
}
