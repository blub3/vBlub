//! The folder of this computer that a machine can read

use crate::{
    Condition, Entry,
    library::{Library, cannot},
};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use vblub_share::disk::{DiskFolder, KeptFiles};

/// A folder that is only for this. It need not exist; saving it makes it.
pub fn proposed_share() -> Option<PathBuf> {
    let home = std::env::home_dir().filter(|home| home.is_absolute())?;
    Some(home.join("vBlub Shared"))
}

/// Says why a machine must not see this folder. `library` has the machines, and the
/// usual one has the settings of vBlub, too: neither they nor what is around them
/// can be shared.
pub fn check_share(folder: &Path, library: &Path) -> Result<(), String> {
    find(folder, &[library]).map(|_| ())
}

/// Where the folder really is, so that a link cannot lead somewhere else afterwards.
/// `own` are places of vBlub, besides the usual one.
pub(crate) fn find(folder: &Path, own: &[&Path]) -> Result<PathBuf, String> {
    let usual = Library::usual_folder();
    let own: Vec<_> = own.iter().copied().chain(usual.as_deref()).collect();
    let problem = |error: String| format!("{} cannot be shared: {error}", folder.display());
    DiskFolder::open(folder, &own).map_err(|error| problem(error.to_string()))?;
    fs::canonicalize(folder).map_err(|error| problem(error.to_string()))
}

/// Before a machine gets this folder. Only the proposed one is made if it is missing;
/// another one may be on a disk that is not connected.
pub(crate) fn prepare(
    folder: &Path,
    library: &Path,
    proposed: Option<&Path>,
) -> Result<(), String> {
    if Some(folder) == proposed {
        match fs::create_dir(folder) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(cannot("create", folder)(error));
            }
            _ => {}
        }
    }
    check_share(folder, library)
}

/// The old versions in a shared folder, which nobody has to share now
pub fn kept_files(folder: &Path) -> Result<KeptFiles, String> {
    let open = DiskFolder::open(folder, &[]).map_err(|error| error.to_string())?;
    let kept = open.kept_files();
    kept.map_err(|_| "the old versions cannot be counted".into())
}

impl Library {
    /// Removes the old versions in the shared folder of a machine for good. Fails while a
    /// machine runs that shares it, because its guest could be writing.
    pub fn empty_kept_files(&self, entry: &Entry) -> Result<(), String> {
        let folder_of = |entry: &Entry| {
            let settings = entry.settings.as_ref().ok()?;
            fs::canonicalize(settings.shared_folder.as_ref()?).ok()
        };
        let named = |entry: &Entry| entry.settings.as_ref().ok()?.shared_folder.clone();
        let folder = folder_of(entry).ok_or("the shared folder is not there")?;
        let all = self.list()?;
        for (other, condition) in all.iter().zip(self.conditions(&all)?) {
            // Nobody looks for what a stranger names, but it can be the same path.
            let is_same = || {
                named(other) == named(entry)
                    || (self.is_theirs(&other.folder) && folder_of(other).as_ref() == Some(&folder))
            };
            if condition == Condition::InUse && is_same() {
                let name = other.settings.as_ref().map_or(&other.id, |own| &own.name);
                return Err(format!(
                    "{name} is on and uses this folder: shut it down first"
                ));
            }
        }
        let open = DiskFolder::open(&folder, &[&self.folder]).map_err(|error| error.to_string())?;
        open.empty_kept_files()
            .map_err(|_| "some of the old versions could not be removed".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_of_vblub_are_refused() {
        let name = format!("vblub-manager-share-{}", std::process::id());
        // Windows has its temporary files among those of programs, which cannot be
        // shared, and elsewhere the program can be in a hidden folder.
        let place = if cfg!(windows) {
            let program = std::env::current_exe().unwrap();
            program.parent().unwrap().to_path_buf()
        } else {
            std::env::temp_dir()
        };
        let top = place.join(name);
        let library = top.join("vBlub");
        let machine = library.join("machines/one");
        let (good, proposed) = (top.join("good"), top.join("proposed"));
        fs::create_dir_all(&machine).unwrap();
        fs::create_dir(&good).unwrap();
        fs::write(top.join("file"), "").unwrap();
        assert_eq!(check_share(&good, &library), Ok(()));
        let refused = |folder: &Path, part: &str| {
            let problem = check_share(folder, &library).unwrap_err();
            assert!(problem.contains(part), "{problem}");
        };
        // The library, what is in it, and what is around it
        for folder in [&library, &machine, &top] {
            refused(folder, "more than a guest should see");
        }
        refused(&top.join("file"), "not a folder");
        refused(&proposed, "cannot be shared");
        #[cfg(unix)]
        {
            let link = top.join("link");
            std::os::unix::fs::symlink(&machine, &link).unwrap();
            refused(&link, "more than a guest should see");
            fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&good, &link).unwrap();
            assert_eq!(find(&link, &[]), Ok(fs::canonicalize(&good).unwrap()));
        }

        // Only the proposed one is made.
        assert!(prepare(&proposed, &library, Some(&good)).is_err());
        assert!(!proposed.exists());
        for _ in 0..2 {
            assert_eq!(prepare(&proposed, &library, Some(&proposed)), Ok(()));
        }
        assert!(proposed.is_dir());
        fs::remove_dir_all(&top).unwrap();
    }
}
