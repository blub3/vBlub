//! Finds the images of CDs and DVDs in the folder of discs and ROMs that the person
//! chose, for programs that may not name files.
//!
//! The folder can be one like Documents. So a name counts only if it is among those
//! here: files that end like an image and are really in there.

use crate::{api::KnownDisc, library::cannot};
use std::{
    fs,
    path::{Path, PathBuf},
};

const ENDINGS: [&str; 5] = ["iso", "cdr", "dmg", "toast", "img"];
/// Whoever chose a folder with more files does not wait forever.
const MAX_FILES: usize = 20_000;

fn is_image(path: &Path) -> bool {
    let ending = path.extension().and_then(|ending| ending.to_str());
    ending.is_some_and(|ending| ENDINGS.iter().any(|one| ending.eq_ignore_ascii_case(one)))
}

/// Those directly in the folder, by their names. Not the disks of machines, which can
/// end like an image, too: they are in the `library`.
pub(crate) fn find(folder: &Path, library: Option<&Path>) -> Result<Vec<KnownDisc>, String> {
    let real = folder.canonicalize().map_err(cannot("read", folder))?;
    let library = library.and_then(|library| library.canonicalize().ok());
    let entries = fs::read_dir(folder).map_err(cannot("read", folder))?;
    let names = entries
        .take(MAX_FILES)
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        // Those with a dot at the beginning are what macOS leaves beside the others.
        .filter(|name| !name.starts_with('.') && !name.contains(char::is_control))
        .filter(|name| is_image(Path::new(name)));
    let found = names.filter_map(|name| {
        // It can be a link.
        let file = folder.join(&name).canonicalize().ok()?;
        let is_inside = file.starts_with(&real)
            && !library
                .as_ref()
                .is_some_and(|library| file.starts_with(library));
        let metadata = file.metadata().ok()?;
        let is_disc = is_inside && is_image(&file) && metadata.is_file();
        is_disc.then_some(KnownDisc {
            name,
            bytes: metadata.len(),
        })
    });
    let mut found: Vec<_> = found.collect();
    found.sort_by_cached_key(|disc| (disc.name.to_lowercase(), disc.name.clone()));
    Ok(found)
}

/// Where the one with this name is
pub(crate) fn place(folder: &Path, library: Option<&Path>, name: &str) -> Result<PathBuf, String> {
    let is_there = find(folder, library)?.iter().any(|disc| disc.name == name);
    is_there
        .then(|| folder.join(name))
        .ok_or_else(|| "there is no such disc in the folder of discs and ROMs".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_images_in_the_folder_are_discs() {
        let base = std::env::temp_dir().join(format!("vblub-discs-{}", std::process::id()));
        _ = fs::remove_dir_all(&base);
        let folder = base.join("discs");
        fs::create_dir_all(folder.join("folder.iso")).unwrap();
        fs::create_dir_all(folder.join("library/machines")).unwrap();
        for name in [
            "b.iso",
            "A.CDR",
            "letter.txt",
            "iso",
            ".hidden.iso",
            "._b.iso",
            "folder.iso/deep.iso",
            "library/disk.img",
            "../secret.iso",
        ] {
            fs::write(folder.join(name), name).unwrap();
        }
        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut expected = vec!["A.CDR", "b.iso"];
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = |to: &str, name: &str| symlink(to, folder.join(name)).unwrap();
            link("b.iso", "good link.dmg");
            link("../secret.iso", "outside.iso");
            link("letter.txt", "letter.iso");
            link("library/disk.img", "machine.img");
            link("/dev/null", "drive.iso");
            link("missing.iso", "broken.iso");
            fs::write(folder.join("new\nline.iso"), "x").unwrap();
            // Opening it would wait forever.
            let pipe = std::process::Command::new("mkfifo")
                .arg(folder.join("pipe.iso"))
                .status();
            assert!(pipe.unwrap().success());
            expected.push("good link.dmg");
        }
        let library = folder.join("library");
        let found = find(&folder, Some(&library)).unwrap();
        let names: Vec<_> = found.iter().map(|disc| &*disc.name).collect();
        assert_eq!(names, expected);
        assert_eq!(found[1].bytes, 5);
        let place = |name: &str| super::place(&folder, Some(&library), name);
        assert_eq!(place("b.iso"), Ok(folder.join("b.iso")));
        for wrong in [
            "",
            ".",
            "B.ISO",
            "./b.iso",
            "../secret.iso",
            "outside.iso",
            "letter.iso",
            "letter.txt",
            "folder.iso",
            "folder.iso/deep.iso",
            "machine.img",
            "library/disk.img",
            "pipe.iso",
        ] {
            assert!(place(wrong).is_err(), "{wrong}");
        }
        let absolute = folder.join("b.iso");
        assert!(place(absolute.to_str().unwrap()).is_err());
        fs::remove_dir_all(&base).unwrap();
        assert!(find(&folder, None).is_err());
    }
}
