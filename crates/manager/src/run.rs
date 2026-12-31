//! `run/`, the folder with the files that the process of a machine replaces while it
//! runs. It may make and remove files there, and nowhere else.
//!
//! Until format 17, these files were beside the settings. Whoever claims such a
//! machine moves them:
//!
//! 1. The folder is made, which older versions do not mind.
//! 2. The settings get the new format. From then on, only this version takes the
//!    machine.
//! 3. The files are moved, one after the other. Each claim does what is left of it.
//!
//! So a manager can be killed between any two steps, and nothing is ever there
//! twice. Whoever only looks at a machine moves nothing and finds its state in both
//! places.

use crate::{
    layers,
    library::{cannot, is_link, read_settings, rename, settings_version, text, write_settings},
    settings::Disk,
    steps::step,
};
use std::{
    fs::DirBuilder,
    io,
    path::{Path, PathBuf},
};
use vblub_control::files::{self, Reserved};

pub(crate) const FOLDER: &str = "run";
pub(crate) const STATE: &str = "run/state";
pub(crate) const NVRAM: &str = "run/nvram";
/// Where the machine shares its screen
pub(crate) const SCREEN: &str = "run/screen";

/// Where its process puts versions of the owner's files from the shared folder that have no
/// way back
pub(crate) const SPARE: &str = "run/spare";

/// The state that a machine was started from, until it goes on. Its process can read
/// it, but not write it: a snapshot can have the same file.
pub(crate) const START: &str = "state-start";

/// The first format of the settings with this folder. Later ones do not matter here:
/// opening a machine must not take it away from a version that can still use it.
const SINCE: u32 = 17;

const OLD_STATE: &str = "state";
const OLD_NVRAM: &str = "nvram";

/// Makes the folder if it is missing, and returns whether it was. Only the user may
/// look into it.
pub(crate) fn create(folder: &Path) -> Result<bool, String> {
    create_folder(&folder.join(FOLDER))
}

/// The same for another folder in that of a machine
pub(crate) fn create_folder(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => return Ok(false),
        // The machine would write to wherever it leads.
        Ok(_) => return Err(format!("{} is not a folder", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(cannot("read", path)(error)),
    }
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .and_then(|()| files::sync_folder(path))
        .map_err(cannot("create", path))?;
    Ok(true)
}

/// The file with the number of an image. Those of the disks that a machine writes are
/// in the folder; those of all others are beside the image.
pub(crate) fn number_file(image: &Path) -> Result<PathBuf, String> {
    let name = image.file_name().and_then(|name| name.to_str());
    if name.is_some_and(layers::is_disk) {
        let folder = text(&image.with_file_name(FOLDER))?;
        if let Some(path) = files::number_file_in(&folder, &text(image)?) {
            return Ok(path.into());
        }
    }
    Ok(files::number_file(&text(image)?).into())
}

/// The name of the file with the saved machine if there is one, for those who only
/// look
pub(crate) fn find_state(folder: &Path) -> Option<&'static str> {
    // Somebody else can have made a link of the folder, and no machine starts with one.
    let has_folder = !is_link(&folder.join(FOLDER));
    [STATE, START, OLD_STATE]
        .into_iter()
        .filter(|name| has_folder || *name != STATE)
        .find(|name| files::is_there(&folder.join(name)))
}

/// Fails while the process of a machine still saves it, although its manager is gone.
/// For somebody who has the lock of the settings.
pub(crate) fn check_unused(
    folder: &Path,
    reserve: fn(&str) -> Result<Reserved, String>,
) -> Result<(), String> {
    let old = folder.join(OLD_STATE);
    // A machine that could still have it was started by an older version, which made
    // the file for the lock.
    let lock = files::lock_file(&text(&old)?);
    if Path::new(&lock).symlink_metadata().is_ok() {
        reserve(&text(&old)?)?;
    }
    // A link would make a file for the lock elsewhere, and no machine runs with one.
    let run = folder.join(FOLDER).symlink_metadata();
    if run.is_ok_and(|run| run.is_dir()) {
        reserve(&text(&folder.join(STATE))?)?;
    }
    Ok(())
}

fn is_plain(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
}

/// Takes the saved machine out of the reach of the process that will continue it.
/// Returns its new name, or None if there is none.
pub(crate) fn take_state(folder: &Path) -> Result<Option<&'static str>, String> {
    let (state, start) = (folder.join(STATE), folder.join(START));
    if state.symlink_metadata().is_err() {
        return Ok(None);
    }
    rename(&state, &start)?;
    // Now nobody can put something else in its place.
    if !is_plain(&start) {
        layers::remove(&start)?;
        return Err(format!("{} was not an ordinary file", state.display()));
    }
    Ok(Some(START))
}

/// Puts it back if the machine never went on. For somebody who has claimed the
/// folder, or whose machine has ended.
pub(crate) fn return_state(folder: &Path) -> Result<(), String> {
    let (state, start) = (folder.join(STATE), folder.join(START));
    if start.symlink_metadata().is_err() {
        return Ok(());
    }
    if is_plain(&state) {
        // The machine was saved once more. That is the newer one, and complete.
        return layers::remove(&start);
    }
    if state.symlink_metadata().is_ok() {
        layers::remove(&state)?;
    }
    rename(&start, &state)
}

/// Moves the files of an older version, for somebody who has claimed the folder.
pub(crate) fn update(folder: &Path) -> Result<(), String> {
    let settings = read_settings(folder)?;
    if create(folder)? {
        step()?;
    }
    return_state(folder)?;
    if settings_version(folder)? < SINCE {
        write_settings(folder, &settings)?;
        step()?;
    }
    let mut moved = vec![
        (OLD_NVRAM.to_string(), NVRAM.to_string()),
        (OLD_STATE.into(), STATE.into()),
    ];
    for disk in [Disk::Growing, Disk::Fixed] {
        for file in [disk.file(), disk.second_file()].into_iter().flatten() {
            let number = files::number_file(file);
            moved.push((number.clone(), format!("{FOLDER}/{number}")));
        }
    }
    for (old, new) in moved {
        let (old, new) = (folder.join(old), folder.join(new));
        // Half of a new file, which nobody finishes any more, and the lock
        for left in [
            files::new_file(&text(&old)?),
            files::lock_file(&text(&old)?),
        ] {
            if Path::new(&left).symlink_metadata().is_ok() {
                layers::remove(Path::new(&left))?;
            }
        }
        if old.symlink_metadata().is_err() {
            continue;
        }
        if new.symlink_metadata().is_ok() {
            return Err(format!(
                "{} and {} are both there, and only one can belong to the machine; move the \
                 other one away",
                old.display(),
                new.display()
            ));
        }
        rename(&old, &new)?;
        step()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CloneKind, Condition, Entry, Library, Settings,
        layers::tests::{Folder, SIZE, change, contents, give_number, number_of},
        settings::USUAL_VERSION,
        snapshots::read_nvram,
        steps::kill_after,
    };
    use std::fs;

    /// Turns a machine into one of an older version.
    fn make_old(entry: &Entry) {
        let path = |name: &str| entry.folder.join(name);
        for item in fs::read_dir(path(FOLDER)).unwrap() {
            let item = item.unwrap();
            fs::rename(item.path(), entry.folder.join(item.file_name())).unwrap();
        }
        fs::remove_dir(path(FOLDER)).unwrap();
        let json = fs::read_to_string(path("machine.json")).unwrap();
        let new = format!("\"version\": {USUAL_VERSION}");
        assert!(json.contains(&new));
        fs::write(path("machine.json"), json.replace(&new, "\"version\": 15")).unwrap();
        fs::write(path("state.lock"), "").unwrap();
        fs::write(path("state.new"), "half").unwrap();
    }

    fn names(folder: &Path) -> Vec<String> {
        let names = fs::read_dir(folder).unwrap();
        let mut names: Vec<_> = names
            .map(|item| item.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn example(folder: &Folder, is_saved: bool, prepare: fn(&Library, &Entry)) -> Library {
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let settings = Settings::for_tests(firmware, Disk::Growing);
        let entry = library.create(&settings, SIZE).unwrap();
        change(&entry, Disk::Growing, false, 1);
        fs::write(entry.folder.join(NVRAM), "settings").unwrap();
        prepare(&library, &entry);
        if is_saved {
            give_number(&entry.folder, "disk.qcow2", "one");
            fs::write(entry.folder.join(STATE), "memory").unwrap();
        }
        make_old(&entry);
        library
    }

    /// Wherever a manager is killed, nothing is lost, and nobody thinks that a saved
    /// machine is off.
    #[test]
    fn old_machines_are_moved() {
        type Prepare = fn(&Library, &Entry);
        let cases: [(&str, bool, Prepare); 5] = [
            ("off", false, |_, _| {}),
            ("saved", true, |_, _| {}),
            ("template", false, |library, entry| {
                library.set_template(entry, true).unwrap();
            }),
            ("snapshots", true, |library, entry| {
                library.take_snapshot(entry, "One").unwrap();
                change(entry, Disk::Growing, false, 2);
            }),
            ("discards", true, |library, entry| {
                library.set_discards_changes(entry, true).unwrap();
                change(entry, Disk::Growing, false, 2);
            }),
        ];
        for (name, is_saved, prepare) in cases {
            for steps in 0.. {
                let folder = Folder::new(&format!("run-{name}-{steps}"));
                let library = example(&folder, is_saved, prepare);
                let find = || library.find("Test").unwrap();
                let entry = find();
                let old = (
                    entry.settings.clone(),
                    contents(&entry, Disk::Growing, false),
                );
                let expected = match is_saved {
                    true => Condition::Saved,
                    false => Condition::Off,
                };
                // Looking changes nothing.
                let before = names(&entry.folder);
                assert_eq!(library.condition(&entry), Ok(expected));
                library.history(&entry).unwrap();
                assert_eq!(names(&entry.folder), [before, vec![]].concat());

                let claim = || match name {
                    "template" => library.set_template(&entry, true).err(),
                    _ => library.claim(&entry).err(),
                };
                let result = kill_after(steps, claim);
                assert_eq!(library.condition(&entry), Ok(expected), "{name}, {steps}");
                assert_eq!(
                    library.history(&entry).unwrap().now.size.memory.is_some(),
                    is_saved
                );
                assert_eq!(claim(), None, "{name}, {steps}");
                assert_eq!(library.condition(&entry), Ok(expected), "{name}, {steps}");

                assert!(settings_version(&entry.folder).unwrap() >= SINCE);
                let new = (find().settings, contents(&entry, Disk::Growing, false));
                assert!(new == old, "{name}, {steps}");
                let nvram = read_nvram(&entry.folder.join(NVRAM)).unwrap();
                assert_eq!(nvram.as_deref(), Some(&b"settings"[..]));
                if is_saved {
                    assert_eq!(fs::read(entry.folder.join(STATE)).unwrap(), b"memory");
                    let number = number_of(&entry.folder, "disk.qcow2");
                    assert_eq!(number.as_deref(), Some("one"));
                }
                let left = names(&entry.folder);
                for name in [
                    "state",
                    "state.new",
                    "state.lock",
                    "nvram",
                    "disk.qcow2.saved",
                ] {
                    assert!(!left.contains(&name.to_string()), "{left:?}");
                }
                if result.is_none() {
                    // More steps than there are
                    assert!(steps >= 3);
                    break;
                }
            }
        }
    }

    /// Whatever the process did in its folder
    #[test]
    fn states_come_back() {
        let folder = Folder::new("run-start");
        let library = example(&folder, true, |_, _| {});
        let entry = library.find("Test").unwrap();
        let claim = || library.claim(&entry).map(drop);
        claim().unwrap();
        let [state, start] = [STATE, START].map(|name| entry.folder.join(name));
        let is_saved_as = |contents: &str| {
            assert_eq!(library.condition(&entry), Ok(Condition::Saved));
            claim().unwrap();
            assert!(!start.exists());
            assert_eq!(fs::read_to_string(&state).unwrap(), contents);
        };
        assert_eq!(take_state(&entry.folder), Ok(Some(START)));
        assert!(start.exists() && !state.exists());
        library.history(&entry).unwrap();
        is_saved_as("memory");
        // Saved again without going on
        take_state(&entry.folder).unwrap();
        fs::write(&state, "newer").unwrap();
        is_saved_as("newer");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let other = folder.0.join("other");
            fs::write(&other, "of the user").unwrap();
            take_state(&entry.folder).unwrap();
            symlink(&other, &state).unwrap();
            is_saved_as("newer");
            fs::remove_file(&state).unwrap();
            symlink(&other, &state).unwrap();
            let problem = take_state(&entry.folder).unwrap_err();
            assert!(problem.contains("ordinary file"), "{problem}");
            assert_eq!(library.condition(&entry), Ok(Condition::Off));
            assert_eq!(fs::read_to_string(&other).unwrap(), "of the user");
        }
        #[cfg(not(unix))]
        fs::remove_file(&state).unwrap();
        assert_eq!(take_state(&entry.folder), Ok(None));
    }

    /// As of a manager that died while its machine still saves itself
    #[test]
    fn both_locks_count() {
        let folder = Folder::new("run-locks");
        let library = example(&folder, false, |_, _| {});
        let entry = library.find("Test").unwrap();
        let lock = |name: &str| files::reserve(entry.folder.join(name).to_str().unwrap()).unwrap();
        let held = lock(OLD_STATE);
        assert_eq!(library.condition(&entry), Ok(Condition::InUse));
        assert!(library.claim(&entry).is_err());
        assert!(!entry.folder.join(FOLDER).exists());
        drop(held);
        drop(library.claim(&entry).unwrap());
        let held = lock(STATE);
        assert_eq!(library.condition(&entry), Ok(Condition::InUse));
        assert!(library.claim(&entry).is_err());
        drop(held);
        drop(library.claim(&entry).unwrap());
    }

    /// Not even for a moment, however many programs start meanwhile. Each has copies
    /// of all open files until it begins, and with them the locks.
    #[cfg(unix)]
    #[test]
    fn unused_machines_are_not_in_use() {
        use std::{
            process, thread,
            time::{Duration, Instant},
        };
        let folder = Folder::new("run-unused");
        let library = example(&folder, true, |_, _| {});
        let entry = library.find("Test").unwrap();
        let start = Instant::now();
        let is_over = || start.elapsed() > Duration::from_secs(1);
        let conditions = thread::scope(|scope| {
            scope.spawn(|| {
                while !is_over() {
                    process::Command::new("true").output().unwrap();
                }
            });
            let mut conditions = vec![];
            while !is_over() {
                drop(library.claim(&entry).unwrap());
                conditions.push(library.condition(&entry));
            }
            conditions
        });
        let wrong = conditions
            .iter()
            .filter(|one| **one != Ok(Condition::Saved));
        assert_eq!((wrong.count(), conditions.is_empty()), (0, false));
    }

    #[test]
    fn two_files_are_never_mixed_up() {
        let folder = Folder::new("run-twice");
        let library = example(&folder, true, |_, _| {});
        let entry = library.find("Test").unwrap();
        drop(library.claim(&entry).unwrap());
        // Somebody puts one back by hand.
        fs::write(entry.folder.join(OLD_STATE), "another").unwrap();
        let problem = library.claim(&entry).unwrap_err();
        assert!(problem.contains("both there"), "{problem}");
        assert_eq!(fs::read(entry.folder.join(STATE)).unwrap(), b"memory");
        assert_eq!(fs::read(entry.folder.join(OLD_STATE)).unwrap(), b"another");
    }

    /// A state in the trash must not lose its disk.
    #[test]
    fn numbers_protect_disks() {
        let folder = Folder::new("run-numbers");
        let library = example(&folder, true, |library, entry| {
            // So that there is something to detach
            library
                .clone_machine(entry, "Clone", CloneKind::Linked, false)
                .unwrap();
            change(entry, Disk::Growing, false, 2);
        });
        let entry = library.find("Test").unwrap();
        library.discard_state(&entry).unwrap();
        assert!(entry.folder.join("run/disk.qcow2.saved").exists());
        let before = contents(&entry, Disk::Growing, false);
        for result in [
            library.compact(&entry).map(|_| ()),
            library.detach(&entry),
            library.enlarge_disk(&entry, false, 2 * SIZE),
            library
                .shrink_disk(&entry, false, &mut |_, _| true)
                .map(|_| ()),
        ] {
            let problem = result.unwrap_err();
            assert!(problem.contains("saved machine may belong"), "{problem}");
        }
        assert!(contents(&entry, Disk::Growing, false) == before);
    }

    #[test]
    fn new_machines_are_as_they_should_be() {
        let folder = Folder::new("run-new");
        let library = example(&folder, false, |library, entry| {
            library.take_snapshot(entry, "One").unwrap();
        });
        let entry = library.find("Test").unwrap();
        for (kind, name) in [(CloneKind::Linked, "Linked"), (CloneKind::Full, "Full")] {
            let clone = library.clone_machine(&entry, name, kind, false).unwrap();
            assert!(clone.folder.join(NVRAM).exists() && !clone.folder.join(OLD_NVRAM).exists());
        }
        let deleted = library.delete_snapshot(&entry, "One").unwrap();
        assert!(deleted.join(NVRAM).exists() && !deleted.join(OLD_NVRAM).exists());
        assert_eq!(settings_version(&deleted), Ok(USUAL_VERSION));
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let run = entry.folder.join(FOLDER);
            let rights = run.metadata().unwrap().permissions().mode();
            assert_eq!(rights & 0o777, 0o700);
            // It must not lead anywhere else.
            fs::rename(&run, folder.0.join("away")).unwrap();
            symlink(folder.0.join("away"), &run).unwrap();
            let problem = library.claim(&entry).unwrap_err();
            assert!(problem.contains("is not a folder"), "{problem}");
        }
    }
}
