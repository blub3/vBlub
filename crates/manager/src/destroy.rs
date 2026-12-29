//! Destroys folders for good, and never what a link leads to.
//!
//! The standard library does not follow links inside of a folder, but it does on the way
//! there. If somebody puts a link in place of the trash after vBlub looked at it, other
//! files of the person would go. So on Unix, the folder around is opened first, not
//! through a link, and everything is removed relative to it.
//!
//! What this cannot notice is a real folder in place of the trash. Whoever can put it
//! there can also change the library, and mostly delete the files alone.

use std::{io, path::Path};

/// Destroys a file, a link or a folder with everything in it. Fails if the folder around
/// it is a link.
#[cfg(unix)]
pub(crate) fn destroy(path: &Path) -> io::Result<()> {
    let (Some(around), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    unix::destroy_in(&unix::open(rustix::fs::CWD, around)?, name)
}

#[cfg(unix)]
mod unix {
    use rustix::{
        ffi::CStr,
        fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat, unlinkat},
        path::Arg,
    };
    use std::{
        io,
        os::fd::{AsFd, OwnedFd},
    };

    pub fn open(around: impl AsFd, name: impl Arg) -> io::Result<OwnedFd> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(around, name, flags, Mode::empty())?)
    }

    pub fn destroy_in(around: &OwnedFd, name: impl Arg + Copy) -> io::Result<()> {
        let found = statat(around, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(found.st_mode) != FileType::Directory {
            return Ok(unlinkat(around, name, AtFlags::empty())?);
        }
        // If it has become a link meanwhile, this fails.
        let folder = open(around, name)?;
        // All names first: some systems leave out others while they go.
        let mut names = vec![];
        for item in Dir::read_from(&folder)? {
            let item = item?;
            if ![c".", c".."].contains(&item.file_name()) {
                names.push(item.file_name().to_owned());
            }
        }
        for name in &names {
            let name: &CStr = name;
            destroy_in(&folder, name)?;
        }
        Ok(unlinkat(around, name, AtFlags::REMOVEDIR)?)
    }
}

#[cfg(not(unix))]
pub(crate) fn destroy(path: &Path) -> io::Result<()> {
    use std::fs;
    if path.parent().is_some_and(crate::library::is_link) {
        return Err(io::Error::other("the folder around it is a link"));
    }
    let metadata = path.symlink_metadata()?;
    if metadata.is_symlink() {
        // Windows has two kinds of them. This removes no folder with something in it.
        return fs::remove_file(path).or_else(|_| fs::remove_dir(path));
    }
    match metadata.is_dir() {
        true => fs::remove_dir_all(path),
        false => fs::remove_file(path),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{env, fs, os::unix::fs::symlink, process};

    #[test]
    fn links_lead_nowhere() {
        let top = env::temp_dir().join(format!("vblub-destroy-{}", process::id()));
        let (own, trash) = (top.join("own"), top.join("trash"));
        fs::create_dir_all(own.join("photos")).unwrap();
        fs::write(own.join("photos/one"), "precious").unwrap();
        let is_there = || fs::read(own.join("photos/one")).is_ok_and(|one| one == b"precious");

        // Inside, and at the end of the way
        fs::create_dir_all(trash.join("machine/run/.deep")).unwrap();
        fs::write(trash.join("machine/run/.deep/file"), "").unwrap();
        symlink(&own, trash.join("machine/run/link")).unwrap();
        symlink(own.join("photos/one"), trash.join("machine/link")).unwrap();
        symlink("nowhere", trash.join("machine/dangling")).unwrap();
        symlink(&own, trash.join("linked")).unwrap();
        for name in ["machine", "linked"] {
            destroy(&trash.join(name)).unwrap();
            assert!(is_there(), "{name}");
        }
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
        let gone = destroy(&trash.join("machine")).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);

        // Somebody has put a link there since the last look.
        fs::remove_dir(&trash).unwrap();
        symlink(&own, &trash).unwrap();
        destroy(&trash.join("photos")).unwrap_err();
        assert!(is_there());
        fs::remove_dir_all(&top).unwrap();
    }
}
