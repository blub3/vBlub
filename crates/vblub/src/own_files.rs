//! The files that a machine depends on, so that nothing is written over them by
//! mistake.
//!
//! Files are compared, not the text of their paths: one file can have many
//! paths.

use crate::saved::{lock_file, new_file};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Which file a path leads to
#[derive(Clone, Debug)]
struct Place {
    /// Device and number of the file, if there is one. Hard links have the same.
    id: Option<(u64, u64)>,
    /// Without links and relative parts, as far as the path exists
    path: PathBuf,
}

#[cfg(unix)]
fn id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

/// Without this, hard links are not noticed. Replacing one of them leaves the
/// other, so nothing is lost.
#[cfg(not(unix))]
fn id(_: &Path) -> Option<(u64, u64)> {
    None
}

/// The path without links and relative parts. The file itself does not have to
/// exist.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    if let Ok(path) = fs::canonicalize(path) {
        return Ok(path);
    }
    let path = std::path::absolute(path)?;
    match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => {
            let folder = fs::canonicalize(folder).unwrap_or(folder.into());
            Ok(folder.join(name))
        }
        _ => Ok(path),
    }
}

impl Place {
    fn new(path: &str) -> Self {
        let path = Path::new(path);
        let resolved = resolve(path).unwrap_or(path.into());
        // These systems usually do not distinguish upper and lower case. If a
        // disk does, a few names more are refused than necessary.
        let resolved = if cfg!(any(windows, target_os = "macos")) {
            resolved.to_string_lossy().to_lowercase().into()
        } else {
            resolved
        };
        Self {
            id: id(path),
            path: resolved,
        }
    }

    fn is(&self, other: &Self) -> bool {
        self.path == other.path || self.id.is_some() && self.id == other.id
    }
}

const DISK: &str = "the hard disk";
const SECOND_DISK: &str = "the second hard disk";
const DISC: &str = "the DVD";

struct OwnFile {
    /// For messages
    name: &'static str,
    path: String,
    /// Where it was at the start
    place: Place,
    is_written: bool,
    /// It is a saved machine, which may be replaced by a newer one.
    is_state: bool,
    /// It becomes another of the files as soon as it is complete.
    is_temporary: bool,
}

impl OwnFile {
    /// Whether the place is that of this file, now or since the start
    fn is_at(&self, place: &Place) -> bool {
        // The machine replaces or removes its small files, and then the system
        // can give their numbers to any new file. It keeps the disks open.
        let is_open = matches!(self.name, DISK | SECOND_DISK);
        let keeps_number = is_open || !self.is_written && !self.is_state;
        // Somebody can have moved the others.
        let was_there = if keeps_number {
            self.place.is(place)
        } else {
            self.place.path == place.path
        };
        was_there || Place::new(&self.path).is(place)
    }
}

/// What somebody wants to write
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    State,
    Picture,
}

/// Paths from the command line
#[derive(Default)]
pub struct Paths<'a> {
    pub firmware: Option<&'a str>,
    pub disk: Option<&'a str>,
    pub second_disk: Option<&'a str>,
    /// For what this program notes about the disks
    pub number: Option<&'a str>,
    pub second_number: Option<&'a str>,
    /// What the disks are linked to
    pub bases: Vec<String>,
    pub dvd: Option<&'a str>,
    pub nvram: Option<&'a str>,
    pub gpu_rom: Option<&'a str>,
    pub restore: Option<&'a str>,
    pub save_to: Option<&'a str>,
    pub sound_file: Option<&'a str>,
}

pub struct OwnFiles(Vec<OwnFile>);

impl OwnFiles {
    /// Refuses paths of which one would be written over another. To be called
    /// before anything is written.
    pub fn new(paths: &Paths) -> Result<Self, String> {
        let mut files = Vec::new();
        let mut add = |name, path: Option<String>, is_written, is_state| {
            files.extend(path.map(|path| OwnFile {
                name,
                place: Place::new(&path),
                path,
                is_written,
                is_state,
                is_temporary: false,
            }));
        };
        let text = |path: Option<&str>| path.map(String::from);
        let number = text(paths.number);
        let second_number = text(paths.second_number);
        add("the firmware", text(paths.firmware), false, false);
        add(DISK, text(paths.disk), true, false);
        let second_disk = text(paths.second_disk);
        add(SECOND_DISK, second_disk, true, false);
        for base in &paths.bases {
            add("a layer of a hard disk", Some(base.clone()), false, false);
        }
        add(DISC, text(paths.dvd), false, false);
        add("the settings memory", text(paths.nvram), true, false);
        let gpu_rom = text(paths.gpu_rom);
        add("the ROM of the graphics card", gpu_rom, false, false);
        add("the saved machine", text(paths.restore), false, true);
        add("the file of --save-to", text(paths.save_to), true, true);
        let sound_file = text(paths.sound_file);
        add("the file of --sound-file", sound_file, true, false);
        let new_number = number.as_deref().map(new_file);
        let new_second_number = second_number.as_deref().map(new_file);
        add("the number of the hard disk", number, true, false);
        let name = "the number of the second hard disk";
        add(name, second_number, true, false);
        add(
            "a file that vBlub needs",
            paths.nvram.map(lock_file),
            true,
            false,
        );
        add(
            "a file that vBlub needs",
            paths.save_to.map(lock_file),
            true,
            false,
        );
        for path in [
            new_number,
            new_second_number,
            paths.nvram.map(new_file),
            paths.save_to.map(new_file),
        ] {
            files.extend(path.map(|path| OwnFile {
                name: "a file that vBlub needs",
                place: Place::new(&path),
                path,
                is_written: true,
                is_state: false,
                is_temporary: true,
            }));
        }

        for (n, one) in files.iter().enumerate() {
            for other in &files[..n] {
                let harmless =
                    !one.is_written && !other.is_written || one.is_state && other.is_state;
                if !harmless && one.place.is(&other.place) {
                    return Err(format!(
                        "{} ({}) and {} ({}) are the same file",
                        other.name, other.path, one.name, one.path
                    ));
                }
            }
        }
        Ok(Self(files))
    }

    /// Refuses a new disc that the machine writes.
    pub fn check_disc(&self, path: &str) -> Result<(), String> {
        let place = Place::new(path);
        let mut written = self.0.iter().filter(|file| file.is_written);
        match written.find(|file| file.is_at(&place)) {
            Some(file) => Err(format!("{path} is {} already", file.name)),
            None => Ok(()),
        }
    }

    /// Takes note of another disc, or that there is none any more.
    pub fn set_disc(&mut self, path: Option<&str>) {
        self.0.retain(|file| file.name != DISC);
        self.0.extend(path.map(|path| OwnFile {
            name: DISC,
            path: path.into(),
            place: Place::new(path),
            is_written: false,
            is_state: false,
            is_temporary: false,
        }));
    }

    /// Refuses to replace a file that the machine depends on.
    pub fn check(&self, path: &str, target: Target) -> Result<(), String> {
        // Both are written, the second one first.
        let places = [Place::new(path), Place::new(&new_file(path))];
        for file in &self.0 {
            for (n, place) in places.iter().enumerate() {
                let is_meant = n == 0 && target == Target::State && file.is_state;
                // The same temporary file belongs to the same target, which is
                // checked itself.
                let is_same_use = n == 1 && file.is_temporary;
                if !is_meant && !is_same_use && file.is_at(place) {
                    return Err(format!(
                        "writing to {path} would destroy {} ({})",
                        file.name, file.path
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::number_file;
    use std::{env, process};

    /// A folder with files, which goes away with this
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str, files: &[&str]) -> Self {
            let path = env::temp_dir().join(format!("vblub-{name}-{}", process::id()));
            fs::create_dir(&path).unwrap();
            for file in files {
                fs::write(path.join(file), file).unwrap();
            }
            Self(path)
        }

        fn file(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().into()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn options_must_name_different_files() {
        let folder = Folder::new("options", &["a", "b"]);
        let [a, b, new, dotted] = ["a", "b", "new", "./a"].map(|name| folder.file(name));
        let [a, b, new, dotted] = [&a, &b, &new, &dotted].map(|path| Some(path.as_str()));
        let none = Paths::default;
        let allowed = [
            Paths {
                disk: a,
                dvd: b,
                nvram: new,
                ..none()
            },
            // Saving replaces the state it came from.
            Paths {
                restore: a,
                save_to: dotted,
                ..none()
            },
            Paths {
                firmware: a,
                dvd: a,
                ..none()
            },
        ];
        for paths in allowed {
            assert!(OwnFiles::new(&paths).is_ok());
        }
        let derived = |suffix: &str| folder.file("a") + suffix;
        let [number, new_number, temporary, lock] =
            [".saved", ".saved.new", ".new", ".lock"].map(derived);
        let refused = [
            Paths {
                disk: a,
                dvd: dotted,
                ..none()
            },
            Paths {
                disk: a,
                second_disk: dotted,
                ..none()
            },
            Paths {
                second_disk: a,
                second_number: Some(&number),
                nvram: Some(&number),
                ..none()
            },
            Paths {
                disk: a,
                nvram: a,
                ..none()
            },
            Paths {
                firmware: a,
                nvram: dotted,
                ..none()
            },
            Paths {
                disk: a,
                save_to: dotted,
                ..none()
            },
            Paths {
                disk: a,
                restore: a,
                ..none()
            },
            Paths {
                dvd: b,
                save_to: b,
                ..none()
            },
            // Two disks with one name, and one folder for what is noted about them
            Paths {
                disk: a,
                number: Some(&number),
                second_disk: b,
                second_number: Some(&number),
                ..none()
            },
            // Neither exists yet.
            Paths {
                nvram: new,
                save_to: new,
                ..none()
            },
            Paths {
                save_to: new,
                sound_file: new,
                ..none()
            },
            Paths {
                disk: a,
                number: Some(&number),
                nvram: Some(&number),
                ..none()
            },
            Paths {
                disk: a,
                number: Some(&number),
                dvd: Some(&number),
                ..none()
            },
            Paths {
                disk: a,
                number: Some(&number),
                firmware: Some(&new_number),
                ..none()
            },
            Paths {
                nvram: a,
                disk: Some(&temporary),
                ..none()
            },
            Paths {
                save_to: a,
                disk: Some(&lock),
                ..none()
            },
        ];
        for (n, paths) in refused.iter().enumerate() {
            let message = OwnFiles::new(paths).err();
            let message = message.unwrap_or_else(|| panic!("case {n} was accepted"));
            assert!(message.contains("are the same file"), "{message}");
        }
    }

    #[test]
    fn targets_must_be_other_files() {
        let folder = Folder::new(
            "targets",
            &["disk", "layer", "dvd", "rom", "gpu", "state", "x.new"],
        );
        let [disk, dvd, rom, state, nvram, last] =
            ["disk", "dvd", "rom", "state", "nvram", "last"].map(|name| folder.file(name));
        let files = OwnFiles::new(&Paths {
            firmware: Some(&rom),
            disk: Some(&disk),
            second_disk: None,
            second_number: None,
            number: Some(&number_file(&disk)),
            bases: vec![folder.file("layer")],
            dvd: Some(&dvd),
            nvram: Some(&nvram),
            gpu_rom: Some(&folder.file("gpu")),
            restore: Some(&state),
            save_to: Some(&last),
            sound_file: Some(&folder.file("sound")),
        })
        .unwrap();
        let mut refused = vec![
            "disk",
            "./disk",
            "layer",
            "dvd",
            "rom",
            "gpu",
            "nvram",
            "sound",
            "disk.saved",
            "disk.saved.new",
            "nvram.new",
            "nvram.lock",
            "last.new",
            "last.lock",
        ];
        if cfg!(any(windows, target_os = "macos")) {
            refused.extend(["DISK", "Disk.Saved", "NVRAM"]);
        }
        fs::hard_link(&disk, folder.file("hard")).unwrap();
        #[cfg(unix)]
        {
            refused.push("hard");
            std::os::unix::fs::symlink(&disk, folder.file("soft")).unwrap();
            std::os::unix::fs::symlink(&folder.0, folder.file("folder")).unwrap();
            // The temporary file is a link to the disk.
            std::os::unix::fs::symlink("disk", folder.file("trap.new")).unwrap();
            refused.extend(["soft", "folder/disk", "folder/disk.saved", "trap"]);
        }
        for name in refused {
            for target in [Target::State, Target::Picture] {
                let message = files.check(&folder.file(name), target);
                assert!(message.is_err(), "{name}");
            }
        }
        for name in ["state", "last"] {
            assert_eq!(files.check(&folder.file(name), Target::State), Ok(()));
            assert!(files.check(&folder.file(name), Target::Picture).is_err());
        }
        for name in ["other", "x", "x.new", "missing/disk"] {
            assert_eq!(files.check(&folder.file(name), Target::Picture), Ok(()));
        }

        // The machine removes its small files, and new ones get their numbers.
        for (name, new) in [("state", "new state"), ("nvram.new", "new disc")] {
            let old = folder.file(name);
            if name != "state" {
                fs::write(&old, "").unwrap();
            }
            let files = OwnFiles::new(&Paths {
                nvram: Some(&nvram),
                restore: Some(&state),
                ..Paths::default()
            })
            .unwrap();
            fs::rename(&old, folder.file(new)).unwrap();
            assert_eq!(files.check(&folder.file(new), Target::Picture), Ok(()));
            assert_eq!(files.check_disc(&folder.file(new)), Ok(()));
            assert!(files.check(&old, Target::Picture).is_err());
        }

        // A disk with the name of a temporary file
        let paths = Paths {
            disk: Some(&folder.file("x.new")),
            ..Paths::default()
        };
        let files = OwnFiles::new(&paths).unwrap();
        assert!(files.check(&folder.file("x"), Target::State).is_err());
        // Somebody renamed it while the machine uses it.
        fs::rename(folder.file("x.new"), folder.file("y")).unwrap();
        if cfg!(unix) {
            assert!(files.check(&folder.file("y"), Target::State).is_err());
        }
    }
}
