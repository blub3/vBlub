//! Machines that discard what changed at each shutdown.
//!
//! When this is switched on, the disks are frozen: the layers have what stays,
//! and the empty disks above them get the changes. `kept.json` names these
//! layers, and `nvram-kept` is the settings memory of that time.
//!
//! Shutting down gives the machine new empty disks. Whoever claims it does the
//! same, unless it was saved, so nothing is left of a machine that crashed
//! either. As long as this is on, nothing else may change the disks.

use crate::{
    Entry, layers,
    library::{Claim, LOCKED, Library, cannot, claim_folder, read_settings, text, write_settings},
    run::{self, NVRAM, STATE},
    settings::{Disk, Settings},
    shaders,
    snapshots::{is_at, read_nvram},
    steps::step,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::Path,
};
use vblub_control::files;

/// What to say when somebody moves the state of such a machine to the trash
pub const STATE_IS_USELESS: &str = "The machine discards its changes, so the saved state in the \
                                    trash cannot be used any more.";

const LIST: &str = "kept.json";
const KEPT_NVRAM: &str = "nvram-kept";
/// More than the list needs
const MAX_LIST: u64 = 1 << 16;
const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Kept {
    version: u32,
    /// The layers with the contents of both disks
    disks: [Option<String>; 2],
}

impl Kept {
    /// Fails if there is anything that could discard more than it should.
    fn read(folder: &Path, settings: &Settings) -> Result<Self, String> {
        let path = folder.join(LIST);
        let wrong = |problem: String| {
            format!(
                "the machine discards its changes, but {}: {problem}. Nothing was discarded; \
                 switch that off to keep the disks as they are",
                path.display()
            )
        };
        let json = match files::read_plain(&path, MAX_LIST) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(wrong("it is missing".into()));
            }
            result => result.map_err(cannot("read", &path))?,
        };
        let kept: Self = serde_json::from_slice(&json).map_err(|error| wrong(error.to_string()))?;
        if kept.version != VERSION {
            return Err(wrong("it belongs to another version of vBlub".into()));
        }
        for (is_second, layer) in [false, true].into_iter().zip(&kept.disks) {
            let fits = match (settings.disk_at(is_second), layer) {
                (Disk::None, None) => true,
                (Disk::Growing, Some(layer)) => {
                    let file = Disk::Growing.file_at(is_second).expect("it has a file");
                    layers::is_layer(layer) && layers::below(folder, file)?.last() == Some(layer)
                }
                _ => false,
            };
            if !fits {
                return Err(wrong("the disks are not those that it names".into()));
            }
        }
        Ok(kept)
    }
}

/// Gives a machine back what it had when this was switched on, if it is on and
/// the machine is not saved. Returns whether anything was different. It can
/// stop anywhere and start again.
pub(crate) fn discard(folder: &Path, settings: &Settings) -> Result<bool, String> {
    if !settings.discards_changes || files::is_there(&folder.join(STATE)) {
        return Ok(false);
    }
    // All of it, before anything changes
    let kept = Kept::read(folder, settings)?;
    let nvram_then = read_nvram(&folder.join(KEPT_NVRAM))?;
    let mut any = false;
    shaders::forget(folder)?;
    for (is_second, layer) in [false, true].into_iter().zip(&kept.disks) {
        let Some(layer) = layer else {
            continue;
        };
        let file = Disk::Growing.file_at(is_second).expect("it has a file");
        if !is_at(folder, file, layer)? {
            layers::create_top(folder, file, layer)?;
            any = true;
            step()?;
        }
        // A state in the trash does not fit to the disk any more.
        let number = run::number_file(&folder.join(file))?;
        if files::is_there(&number) {
            layers::remove(&number)?;
            step()?;
        }
    }
    // One that cannot be read is something else, too, and this repairs it.
    if read_nvram(&folder.join(NVRAM)).as_ref() != Ok(&nvram_then) {
        write_nvram(folder, NVRAM, nvram_then.as_deref())?;
        any = true;
        step()?;
    }
    Ok(any)
}

fn write_nvram(folder: &Path, name: &str, contents: Option<&[u8]>) -> Result<(), String> {
    let path = folder.join(name);
    match contents {
        Some(contents) => files::replace(&text(&path)?, |file| file.write_all(contents)),
        None => layers::remove(&path),
    }
}

impl Library {
    /// Lets a machine lose everything that changes from now on at each
    /// shutdown, for good. A disk of fixed size becomes a growing one. Without
    /// this, the machine goes on with what its disks have then.
    pub fn set_discards_changes(&self, entry: &Entry, discards: bool) -> Result<(), String> {
        if !discards {
            return self.keep_changes(entry);
        }
        let mut claim = self.claim_disks(entry)?;
        if claim.settings.locked {
            return Err(LOCKED.into());
        }
        if [claim.settings.disk, claim.settings.second_disk] == [Disk::None; 2] {
            return Err("the machine has no disk".into());
        }
        let mut disks = [None, None];
        for (is_second, layer) in [false, true].into_iter().zip(&mut disks) {
            self.freeze(entry, &mut claim, is_second)?;
            if let Some(file) = claim.settings.disk_at(is_second).file_at(is_second) {
                *layer = layers::below(&claim.folder, file)?.pop();
            }
        }
        step()?;
        let nvram = read_nvram(&claim.folder.join(NVRAM))?;
        write_nvram(&claim.folder, KEPT_NVRAM, nvram.as_deref())?;
        step()?;
        let kept = Kept {
            version: VERSION,
            disks,
        };
        let mut json = serde_json::to_vec_pretty(&kept).expect("texts and numbers");
        json.push(b'\n');
        let list = claim.folder.join(LIST);
        files::replace(&text(&list)?, |file| file.write_all(&json))?;
        step()?;
        // Last, when everything to go back to is on the host's disk
        let settings = Settings {
            discards_changes: true,
            ..claim.settings.clone()
        };
        claim.change(settings)
    }

    /// Works also if the machine cannot be claimed because `kept.json` is wrong.
    fn keep_changes(&self, entry: &Entry) -> Result<(), String> {
        let _library = self.lock()?;
        let _lock = claim_folder(&entry.folder)?;
        let old = read_settings(&entry.folder)?;
        if old.locked {
            return Err(LOCKED.into());
        }
        if files::is_there(&entry.folder.join(STATE)) {
            return Err("the machine is saved; start it and switch it off first".into());
        }
        if Kept::read(&entry.folder, &old).is_ok() {
            // What a machine left that crashed
            discard(&entry.folder, &old)?;
        }
        let settings = Settings {
            discards_changes: false,
            ..old
        };
        write_settings(&entry.folder, &settings)?;
        step()?;
        for name in [LIST, KEPT_NVRAM] {
            layers::remove(&entry.folder.join(name))?;
        }
        Ok(())
    }
}

/// So that nobody waits for it at the next start. If it fails, that tries again.
pub(crate) fn discard_after_run(claim: &Claim) {
    _ = discard(&claim.folder, &claim.settings);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layers::tests::{Folder, SIZE, change, contents},
        steps::kill_after,
    };
    use std::fs;

    fn example(folder: &Folder) -> (Library, Entry) {
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let settings = Settings::for_tests(firmware, Disk::Fixed);
        let entry = library.create(&settings, SIZE).unwrap();
        library.add_disk(&entry, Disk::Growing, SIZE).unwrap();
        change(&entry, Disk::Fixed, false, 1);
        change(&entry, Disk::Growing, true, 2);
        fs::write(entry.folder.join(NVRAM), "kept").unwrap();
        (library, entry)
    }

    fn state(entry: &Entry) -> ([Vec<u8>; 2], Option<Vec<u8>>) {
        let settings = read_settings(&entry.folder).unwrap();
        let disks = [false, true].map(|second| contents(entry, settings.disk_at(second), second));
        (disks, read_nvram(&entry.folder.join(NVRAM)).unwrap())
    }

    /// Like a run of the machine
    fn use_machine(entry: &Entry) {
        change(entry, Disk::Growing, false, 3);
        change(entry, Disk::Growing, true, 4);
        fs::write(entry.folder.join(NVRAM), "changed").unwrap();
    }

    #[test]
    fn unusable_settings_memory_is_discarded() {
        let folder = Folder::new("discard-nvram");
        let (library, entry) = example(&folder);
        library.set_discards_changes(&entry, true).unwrap();
        let old = state(&entry);
        let settings = read_settings(&entry.folder).unwrap();
        let nvram = entry.folder.join(NVRAM);
        let precious = folder.0.join("precious");
        fs::write(&precious, "precious").unwrap();
        fs::write(&nvram, vec![0; files::NVRAM_BYTES as usize + 1]).unwrap();
        assert_eq!(discard(&entry.folder, &settings), Ok(true));
        assert!(state(&entry) == old);
        #[cfg(unix)]
        {
            fs::remove_file(&nvram).unwrap();
            std::os::unix::fs::symlink(&precious, &nvram).unwrap();
            assert_eq!(discard(&entry.folder, &settings), Ok(true));
            assert!(state(&entry) == old);
        }
        assert_eq!(fs::read(&precious).unwrap(), b"precious");
    }

    #[test]
    fn switching_on_can_stop_anywhere() {
        for steps in 0.. {
            let folder = Folder::new("discard-on");
            let (library, entry) = example(&folder);
            let old = state(&entry);
            let result = kill_after(steps, || library.set_discards_changes(&entry, true));
            drop(library.claim(&entry).unwrap());
            assert!(state(&entry) == old, "{steps}");
            let is_on = read_settings(&entry.folder).unwrap().discards_changes;
            assert_eq!(is_on, result.is_ok(), "{steps}");
            if result.is_ok() {
                assert!(steps > 5, "{steps}");
                return;
            }
            // Nothing gets lost before it is on, and it works the next time.
            library.set_discards_changes(&entry, true).unwrap();
            assert!(state(&entry) == old, "{steps}");
        }
    }

    #[test]
    fn discarding_can_stop_anywhere() {
        let folder = Folder::new("discard");
        let (library, entry) = example(&folder);
        let old = state(&entry);
        library.set_discards_changes(&entry, true).unwrap();
        let settings = read_settings(&entry.folder).unwrap();
        for steps in 0.. {
            use_machine(&entry);
            assert!(state(&entry) != old);
            let result = kill_after(steps, || discard(&entry.folder, &settings));
            let claim = library.claim(&entry).unwrap();
            // After the last step, nothing is left to discard.
            assert_eq!(claim.discarded, steps < 2, "{steps}");
            drop(claim);
            assert!(state(&entry) == old, "{steps}");
            assert!(!library.claim(&entry).unwrap().discarded);
            if result.is_ok() {
                assert_eq!(steps, 3);
                break;
            }
        }
        // A saved machine keeps everything.
        use_machine(&entry);
        fs::write(entry.folder.join(STATE), "saved").unwrap();
        assert!(!library.claim(&entry).unwrap().discarded);
        assert!(state(&entry) != old);
        assert!(library.set_discards_changes(&entry, false).is_err());
        fs::remove_file(entry.folder.join(STATE)).unwrap();
        assert!(library.claim(&entry).unwrap().discarded);
        assert!(state(&entry) == old);
    }

    #[test]
    fn switching_off_can_stop_anywhere() {
        for steps in 0.. {
            let folder = Folder::new("discard-off");
            let (library, entry) = example(&folder);
            library.set_discards_changes(&entry, true).unwrap();
            let old = state(&entry);
            use_machine(&entry);
            let result = kill_after(steps, || library.set_discards_changes(&entry, false));
            drop(library.claim(&entry).unwrap());
            assert!(state(&entry) == old, "{steps}");
            if result.is_ok() {
                assert!(!entry.folder.join(LIST).exists());
                use_machine(&entry);
                let new = state(&entry);
                drop(library.claim(&entry).unwrap());
                assert!(state(&entry) == new);
                return;
            }
        }
    }

    /// Only what is certainly a change is destroyed.
    #[test]
    fn doubts_keep_everything() {
        let folder = Folder::new("discard-doubts");
        let (library, entry) = example(&folder);
        library.set_discards_changes(&entry, true).unwrap();
        use_machine(&entry);
        let new = state(&entry);
        let list = entry.folder.join(LIST);
        let good = fs::read_to_string(&list).unwrap();
        let version = good.replace("\"version\": 1", "\"version\": 2");
        let mut other: Kept = serde_json::from_str(&good).unwrap();
        other.disks.swap(0, 1);
        let mut outside: Kept = serde_json::from_str(&good).unwrap();
        outside.disks[0] = Some("../x".into());
        for wrong in [
            "".into(),
            version,
            serde_json::to_string(&other).unwrap(),
            serde_json::to_string(&outside).unwrap(),
        ] {
            fs::write(&list, &wrong).unwrap();
            let problem = library.claim(&entry).unwrap_err();
            assert!(problem.contains("Nothing was discarded"), "{problem}");
            assert!(state(&entry) == new, "{wrong}");
        }
        fs::remove_file(&list).unwrap();
        assert!(library.claim(&entry).is_err());
        library.set_discards_changes(&entry, false).unwrap();
        drop(library.claim(&entry).unwrap());
        assert!(state(&entry) == new);
    }

    #[test]
    fn enlarged_disks_stay_large() {
        let folder = Folder::new("discard-enlarge");
        let (library, entry) = example(&folder);
        library.enlarge_disk(&entry, false, 2 * SIZE).unwrap();
        let old = state(&entry);
        library.set_discards_changes(&entry, true).unwrap();
        use_machine(&entry);
        assert!(library.claim(&entry).unwrap().discarded);
        assert!(state(&entry) == old);
        let refused = library.enlarge_disk(&entry, false, 3 * SIZE).unwrap_err();
        assert!(refused.contains("discards"), "{refused}");
    }
}
