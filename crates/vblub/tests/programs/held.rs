//! A shared folder in which only the process of the machine has the owner's version of a
//! file. For that a real guest saves, the process stops for a moment as only tests can let
//! it, and meanwhile somebody removes the old versions and forbids everything.

use super::compile_firmware;
use std::{
    fs, iter,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

pub const OWNERS: &str = "the version of the owner";
/// As in the program of the guest
pub const GUESTS: &str = "the guest wrote this";

/// Waits for something that another process does.
#[track_caller]
pub fn wait_until(mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "it took too long"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

pub struct Place {
    path: PathBuf,
    pub shared: PathBuf,
    /// The firmware that saves
    pub firmware: PathBuf,
    /// While this file exists, the process stops in the middle of saving.
    stop: PathBuf,
}

impl Place {
    /// None where no machine may write
    pub fn new(name: &str) -> Option<Self> {
        vblub_sandbox::can_change_below().ok()?;
        // The folder of the tests can be in a hidden one, which nobody can share.
        let path = std::env::temp_dir().join(format!("vblub-{name}-{}", process::id()));
        fs::create_dir(&path).unwrap();
        let [shared, firmware, stop] = ["shared", "elf", "stop"].map(|name| path.join(name));
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("Letter"), OWNERS).unwrap();
        let program = compile_firmware("tests/guest/saving.rs");
        fs::write(&firmware, program.elf()).unwrap();
        fs::write(&stop, "").unwrap();
        Some(Self {
            path,
            shared,
            firmware,
            stop,
        })
    }

    /// The environment for the program
    pub fn variable(&self) -> (&str, &Path) {
        ("VBLUB_TRIAL_STOP", &self.stop)
    }

    pub fn letter(&self) -> String {
        fs::read_to_string(self.shared.join("Letter")).unwrap_or_default()
    }

    /// Whether the owner's version has a name again. While nothing can be written, it cannot
    /// get one among the old versions, and goes back to its place. But the process says that
    /// before it tries, so a test that allows writing then can be faster.
    pub fn has_owners(&self) -> bool {
        let is_owners = |(_, length): &(String, u64)| *length == OWNERS.len() as u64;
        self.files().iter().any(is_owners)
    }

    /// Waits until the guest saves. Then the owner's version has no name any more, and
    /// nothing can be written into the shared folder.
    pub fn lose_version(&self) {
        self.remove_version();
        self.go_on();
    }

    /// The first half: the process still stops in the middle of saving.
    pub fn remove_version(&self) {
        wait_until(|| self.letter() == GUESTS);
        for kept in self.folders().skip(1) {
            let files = fs::read_dir(kept).unwrap().map(|item| item.unwrap());
            for file in files.filter(|item| item.file_type().unwrap().is_file()) {
                fs::remove_file(file.path()).unwrap();
            }
        }
        self.forbid(true);
    }

    pub fn go_on(&self) {
        fs::remove_file(&self.stop).unwrap();
    }

    /// From now on, writing the version back takes as long as a large one would.
    pub fn slow_down(&self, is_slow: bool) {
        let stop = self.path.join("stop-back");
        match is_slow {
            true => fs::write(stop, "").unwrap(),
            false => fs::remove_file(stop).unwrap(),
        }
    }

    /// From now on, the disks of the machine take as long as slow ones to write everything.
    pub fn slow_down_end(&self, is_slow: bool) {
        let stop = self.path.join("stop-end");
        match is_slow {
            true => fs::write(stop, "").unwrap(),
            false => fs::remove_file(stop).unwrap(),
        }
    }

    pub fn forbid(&self, is_forbidden: bool) {
        for folder in self.folders().collect::<Vec<_>>() {
            forbid(&folder, is_forbidden);
        }
    }

    /// The name and length of each file in the shared folder and below
    pub fn files(&self) -> Vec<(String, u64)> {
        let items = self
            .folders()
            .flat_map(|folder| fs::read_dir(folder).unwrap());
        // One can go meanwhile.
        let files = items.filter_map(|item| {
            let item = item.ok()?;
            let metadata = item.metadata().ok().filter(|it| it.is_file())?;
            Some((
                item.file_name().to_string_lossy().into_owned(),
                metadata.len(),
            ))
        });
        files.collect()
    }

    /// The shared folder and the ones in it
    fn folders(&self) -> impl Iterator<Item = PathBuf> {
        let mut open = vec![self.shared.clone()];
        iter::from_fn(move || {
            let folder = open.pop()?;
            let items = fs::read_dir(&folder).unwrap().map(|item| item.unwrap());
            let inner = items.filter(|item| item.file_type().unwrap().is_dir());
            open.extend(inner.map(|item| item.path()));
            Some(folder)
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.forbid(false);
        _ = fs::remove_dir_all(&self.path);
    }
}

/// Nothing can be made or removed in a folder, or it is so again.
pub fn forbid(folder: &Path, is_forbidden: bool) {
    let mode = if is_forbidden { 0o500 } else { 0o700 };
    fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
}
