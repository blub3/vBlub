//! The number of the folder where macOS keeps the shaders of a machine.
//!
//! macOS translates shaders for the graphics card and keeps the result, but
//! inside a sandbox a machine cannot use the folder that all programs share. So
//! each machine has one of its own, which is not in the machine's folder,
//! because macOS decides where. The number stands in a file of the machine that
//! its process cannot reach. It is new for a clone, and also for a copy that
//! somebody else made of the folder.

use crate::{
    folder_number,
    library::{cannot, text},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::hash_map::RandomState,
    fs,
    hash::{BuildHasher, Hasher},
    io::Write,
    path::Path,
    time::UNIX_EPOCH,
};
use vblub_control::files;
use vblub_sandbox::ShaderFolder;

const FILE: &str = "shaders.json";
const MAX_FILE: u64 = 1 << 10;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Kept {
    number: String,
    /// The folder that this was written for. A copy of it is another one.
    folder: (u64, u128),
}

/// What stays the same if a folder is renamed or goes to the trash and back
fn identity(folder: &Path) -> Option<(u64, u128)> {
    let number = folder_number::of(folder).ok()?;
    let metadata = fs::metadata(folder).ok()?;
    let created = metadata.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((number, created.as_nanos()))
}

fn read(folder: &Path) -> Option<ShaderFolder> {
    let contents = files::read_plain(&folder.join(FILE), MAX_FILE).ok()?;
    let kept: Kept = serde_json::from_slice(&contents).ok()?;
    // Another machine may have the same number, and still need its folder.
    (Some(kept.folder) == identity(folder)).then_some(())?;
    ShaderFolder::new(&kept.number)
}

/// The number for a machine that starts; a new one if it has none.
pub(crate) fn number(folder: &Path) -> Result<String, String> {
    if let Some(known) = read(folder) {
        return Ok(known.number().into());
    }
    // The standard library starts each of these with random numbers.
    let random = || RandomState::new().build_hasher().finish();
    let kept = Kept {
        number: format!("{:016x}{:016x}", random(), random()),
        folder: identity(folder).ok_or("the folder of the machine has no identity")?,
    };
    let json = serde_json::to_vec(&kept).expect("texts and numbers");
    files::replace(&text(&folder.join(FILE))?, |file| file.write_all(&json))?;
    Ok(kept.number)
}

/// Removes the shaders of a machine that goes away, or that should be as it was
/// before: whoever took over its process could have left something in them. If
/// that fails, the machine still gets another folder.
pub(crate) fn forget(folder: &Path) -> Result<(), String> {
    if let Some(known) = read(folder) {
        // Nobody can do anything about it, and it is only a cache.
        _ = known.remove();
    }
    let file = folder.join(FILE);
    match files::remove(&file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(cannot("remove", &file)(error))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, process};

    #[test]
    fn each_machine_has_its_own_number() {
        let top = env::temp_dir().join(format!("vblub-shaders-{}", process::id()));
        let [one, two, three] = ["one", "two", "three"].map(|name| top.join(name));
        fs::create_dir_all(&one).unwrap();
        fs::create_dir(&two).unwrap();
        let first = number(&one).unwrap();
        assert_eq!(number(&one).as_ref(), Ok(&first));

        // A copy, which leaves the shaders of the first one alone
        fs::copy(one.join(FILE), two.join(FILE)).unwrap();
        assert!(read(&two).is_none());
        let second = number(&two).unwrap();
        assert_ne!(first, second);

        fs::rename(&one, &three).unwrap();
        assert_eq!(number(&three).as_ref(), Ok(&first));

        forget(&three).unwrap();
        forget(&three).unwrap();
        assert!(!three.join(FILE).exists());
        assert_ne!(number(&three).unwrap(), first);

        for wrong in ["", "{}", "../../../Library"] {
            let kept = Kept {
                number: wrong.into(),
                folder: identity(&two).unwrap(),
            };
            fs::write(two.join(FILE), serde_json::to_vec(&kept).unwrap()).unwrap();
            assert!(read(&two).is_none());
            assert_ne!(number(&two).unwrap(), wrong);
        }
        fs::remove_dir_all(top).unwrap();
    }
}
