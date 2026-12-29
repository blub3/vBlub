//! The number that a disk gives a folder. It stays the same when the folder is renamed or
//! moved on this disk, and a copy has another one. After a folder is deleted, a new one can
//! get its number, so whoever keeps one also needs the time when the folder was made.

use std::{io, path::Path};

#[cfg(unix)]
pub(crate) fn of(folder: &Path) -> io::Result<u64> {
    std::fs::metadata(folder).map(|metadata| std::os::unix::fs::MetadataExt::ino(&metadata))
}

/// The time alone does not tell folders apart here: two that are made one after the other
/// can have the same.
#[cfg(windows)]
#[allow(unsafe_code, reason = "only the system's interface of C can do it")]
pub(crate) fn of(folder: &Path) -> io::Result<u64> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };
    let folder = std::fs::OpenOptions::new()
        // Not even to read: this is only to ask about it.
        .access_mode(0)
        // Folders cannot be opened without this.
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)?;
    let mut about = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the folder stays open until after the call, and Windows writes one structure
    // of this type.
    if unsafe { GetFileInformationByHandle(folder.as_raw_handle(), &mut about) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from(about.nFileIndexHigh) << 32 | u64::from(about.nFileIndexLow))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, process};

    #[test]
    fn folders_keep_their_numbers() {
        let top = env::temp_dir().join(format!("vblub-number-{}", process::id()));
        let paths: Vec<_> = (0..20).map(|n| top.join(n.to_string())).collect();
        fs::create_dir(&top).unwrap();
        for path in &paths {
            fs::create_dir(path).unwrap();
        }
        let mut numbers: Vec<_> = paths.iter().map(|path| of(path).unwrap()).collect();
        // Also with something in it, under another name, and elsewhere on the disk
        fs::write(paths[0].join("file"), "abc").unwrap();
        let moved = paths[1].join("moved");
        fs::rename(&paths[0], &moved).unwrap();
        assert_eq!(of(&moved).unwrap(), numbers[0]);
        assert_eq!(of(&paths[0]).unwrap_err().kind(), io::ErrorKind::NotFound);

        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), paths.len());
        assert_ne!(numbers[0], 0);
        fs::remove_dir_all(top).unwrap();
    }
}
