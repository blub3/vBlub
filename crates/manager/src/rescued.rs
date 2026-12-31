//! Versions of the owner's files that found no way back into the shared folder before the
//! process of the machine ended. The process writes them into a folder where it may make
//! files, and whoever has the machine afterwards moves them out of its reach. A guest can
//! have chosen the names, and one that took over the process can have made anything there.

use crate::{
    library::{Entry, cannot, free_place, is_link, rename},
    run,
    share_notices::{self, plain},
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};
use vblub_control::{MAX_NAMED, ShareNotice, files};

/// Where they stay, in the folder of the machine
const FOLDER: &str = "rescued";
/// The name of a copy that is not whole, see `copy_to` in the crate for shared folders
const UNFINISHED: &str = "new";
/// A machine by itself holds only the versions of one moment. A process that somebody took
/// over could make any number, and the next time takes the rest.
const MAX: usize = 1000;

/// Makes the folder for the process, which has to be there before it starts.
pub(crate) fn create(folder: &Path) -> Result<PathBuf, String> {
    let path = folder.join(run::SPARE);
    run::create_folder(&path)?;
    Ok(path)
}

/// The versions that only the process has, as far as it has said. Both parts of a file have
/// the same name there.
#[derive(Debug, Default)]
pub(crate) struct Held(BTreeMap<String, Parts>);

#[derive(Debug, Default)]
struct Parts {
    /// Being written back
    returning: usize,
    /// Without a copy
    alone: usize,
    copied: usize,
}

impl Held {
    /// More names than a machine can hold at once are one without a name.
    const MAX: usize = 50;

    pub fn follow(&mut self, notice: &ShareNotice) {
        let (ShareNotice::Returning { file }
        | ShareNotice::Returned { file }
        | ShareNotice::Homeless { file, .. }
        | ShareNotice::Copied { file, .. }
        | ShareNotice::CameBack { file }) = notice
        else {
            return;
        };
        let mut file = plain(file);
        if !self.0.contains_key(&file) && self.0.len() >= Self::MAX {
            file.clear();
        }
        let parts = self.0.entry(file).or_default();
        match notice {
            ShareNotice::Returning { .. } => parts.returning += 1,
            ShareNotice::Returned { .. } => parts.returning = parts.returning.saturating_sub(1),
            ShareNotice::Homeless { .. } => {
                parts.returning = parts.returning.saturating_sub(1);
                parts.alone += 1;
            }
            ShareNotice::Copied { .. } if parts.alone > 0 => {
                parts.alone -= 1;
                parts.copied += 1;
            }
            // It does not say which part. So this is the one with a copy: a question too
            // many does no harm.
            ShareNotice::CameBack { .. } if parts.copied > 0 => parts.copied -= 1,
            ShareNotice::CameBack { .. } => parts.alone = parts.alone.saturating_sub(1),
            _ => {}
        }
        self.0
            .retain(|_, parts| parts.returning + parts.alone + parts.copied > 0);
    }

    /// Whether all of them are still being written back, so that nothing has failed yet
    pub fn are_returning(&self) -> bool {
        let mut parts = self.0.values();
        parts.any(|parts| parts.returning > 0) && self.0.values().all(|parts| parts.alone == 0)
    }

    /// The files of which nobody else has the version
    pub fn names(&self) -> Vec<String> {
        let alone = self
            .0
            .iter()
            .filter(|(_, parts)| parts.returning + parts.alone > 0);
        alone.map(|(file, _)| file.clone()).collect()
    }
}

/// Takes them out of the reach of the next process, and says where they are. For somebody
/// who has claimed the machine, or whose process has ended.
///
/// Nothing is deleted but the copy that a process had not finished: whatever else cannot be
/// moved stays where it is, and this fails.
pub(crate) fn collect(folder: &Path) -> Result<(), String> {
    let spare = folder.join(run::SPARE);
    match spare.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        // Not where a link leads
        Ok(it) if it.is_dir() => {}
        _ => return Err(format!("{} is not a folder", spare.display())),
    }
    let mut notices = vec![];
    let moved = move_all(&spare, &folder.join(FOLDER), &mut notices);
    // Also of those before a problem
    let told = match notices.is_empty() {
        true => Ok(()),
        false => share_notices::add(folder, notices),
    };
    // Only an empty one goes.
    let is_left = |error| {
        format!(
            "versions of your files from the shared folder can still be in {}: {error}",
            spare.display()
        )
    };
    moved.map_err(is_left)?;
    fs::remove_dir(&spare).map_err(|error| is_left(error.to_string()))?;
    told
}

/// Goes on after a problem, and returns the first one.
fn move_all(spare: &Path, place: &Path, notices: &mut Vec<String>) -> Result<(), String> {
    let mut result = Ok(());
    let items = fs::read_dir(spare).map_err(cannot("read", spare))?;
    for item in items.take(MAX) {
        let item = item.map_err(cannot("read", spare))?;
        let (name, path) = (item.file_name(), item.path());
        let kind = item.file_type().map_err(cannot("read", &path))?;
        let done = if !kind.is_file() {
            Err(format!("“{}” there is not a file", shown(&name)))
        } else if name == UNFINISHED {
            files::remove(&path).map_err(cannot("remove", &path))
        } else {
            run::create_folder(place).and_then(|_| {
                let new = free_place(place, &name);
                rename(&path, &new)?;
                notices.push(format!(
                    "A version of yours found no way back into the shared folder before the \
                     machine ended. It is “{}” in {} now.",
                    shown(new.file_name().unwrap_or_default()),
                    place.display()
                ));
                Ok(())
            })
        };
        result = result.and(done);
    }
    result
}

fn shown(name: &OsStr) -> String {
    plain(&name.to_string_lossy())
}

/// The names of what is in a folder, for people. One that is no text gets signs for what
/// nobody can read, so this is not for paths.
fn names(folder: &Path) -> io::Result<Vec<String>> {
    match folder.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        // Not where a link leads
        Ok(it) if !it.is_dir() => return Ok(vec![]),
        it => it?,
    };
    let mut names = vec![];
    for item in fs::read_dir(folder)? {
        names.push(item?.file_name().to_string_lossy().into_owned());
    }
    // The Finder makes that one in each folder that somebody opens.
    names.retain(|name| name != ".DS_Store");
    names.sort();
    Ok(names)
}

impl Entry {
    /// Versions of the person that are only in the folder of this machine, and where. Until
    /// the next start, some can still be where a process has put them whose manager was gone.
    /// None also if that cannot be read; then [`crate::Library::delete`] says so.
    pub fn rescued(&self) -> Option<(PathBuf, Vec<String>)> {
        self.look_for_rescued().ok().flatten()
    }

    fn look_for_rescued(&self) -> Result<Option<(PathBuf, Vec<String>)>, String> {
        let [place, spare] = [FOLDER, run::SPARE].map(|name| self.folder.join(name));
        let names = |place: &Path| names(place).map_err(cannot("read", place));
        // What a link leads to is no part of the machine, and stays when that is deleted.
        let run = Some(self.folder.join(run::FOLDER)).filter(|run| !is_link(run));
        let waiting = run.map(|_| names(&spare)).transpose()?;
        let (mut rescued, mut waiting) = (names(&place)?, waiting.unwrap_or_default());
        waiting.retain(|name| name != UNFINISHED);
        let place = match (rescued.is_empty(), waiting.is_empty()) {
            (true, true) => return Ok(None),
            (false, true) => place,
            (true, false) => spare,
            (false, false) => self.folder.clone(),
        };
        rescued.append(&mut waiting);
        Ok(Some((place, rescued)))
    }

    /// Why the machine should not go into the trash
    pub(crate) fn refuse_with_rescued(&self) -> Result<(), String> {
        let rescued = self.look_for_rescued().map_err(|error| {
            format!("versions of your files from the shared folder can be in its folder: {error}")
        })?;
        rescued.map_or(Ok(()), |(place, names)| {
            Err(format!(
                "versions of your files from the shared folder are only in {}: {}. Take them out \
                 first if you need them",
                place.display(),
                in_words(&names)
            ))
        })
    }
}

/// Some names of files for a sentence
pub fn in_words(files: &[String]) -> String {
    const MOST: usize = 3;
    // One that nobody knows is empty.
    let names = files.iter().filter(|name| !name.is_empty()).take(MOST);
    let names: Vec<_> = names.map(|name| format!("“{}”", plain(name))).collect();
    let more = files.len().saturating_sub(MOST);
    match (&names[..], more) {
        ([], _) => "a file".into(),
        (all, 1..) => format!("{} and {more} more", all.join(", ")),
        ([one], _) => one.clone(),
        ([first @ .., last], _) => format!("{} and {last}", first.join(", ")),
    }
}

/// How a refusal begins that is about [`crate::Report::OnlyHere`]
const ONLY_HERE: &str = "only the running machine has your version";
/// The same if nobody knows
const MAYBE_HERE: &str = "the machine's process does not answer, and could have the only copy \
                          of a version of yours";

/// Files of which only the process of a machine has the person's version
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnlyHere {
    pub files: Vec<String>,
    /// They are still being written back, for the first time. Otherwise that has failed.
    pub are_returning: bool,
    /// The process may write into the shared folder and does not answer. So nobody knows
    /// whether it has one, and `files` is empty.
    pub is_unknown: bool,
}

impl OnlyHere {
    /// Whether nothing would be lost with the process
    pub fn is_nothing(&self) -> bool {
        self.files.is_empty() && !self.is_unknown
    }

    pub(crate) const UNKNOWN: Self = Self {
        files: vec![],
        are_returning: false,
        is_unknown: true,
    };
}

/// The files of an [`vblub_control::ErrorKind::OnlyHere`]. Those that it only counts have
/// no name.
pub(crate) fn files_of(message: &str) -> Vec<String> {
    // The process could say any number.
    const MOST: usize = 10_000;
    let mut files = vec![];
    for line in message.lines().take(MAX_NAMED + 1) {
        match line.strip_prefix('/').map(str::parse::<usize>) {
            Some(Ok(others)) => files.resize(files.len() + others.min(MOST), String::new()),
            _ => files.push(line.into()),
        }
    }
    files
}

/// Whether [`crate::Command::GiveUpVersions`] helps against this refusal
pub fn is_about_versions(problem: &str) -> bool {
    problem.starts_with(ONLY_HERE) || problem.starts_with(MAYBE_HERE)
}

/// Why the process of a machine does not end
pub(crate) fn only_here(only_here: &OnlyHere) -> String {
    if only_here.is_unknown {
        return format!(
            "{MAYBE_HERE}: it may be changing files in the shared folder. Wait a little and try \
             again"
        );
    }
    let files = &only_here.files;
    let (s, it, comes) = match files.len() {
        0 | 1 => ("", "it", "it comes back by itself"),
        _ => ("s", "they", "they come back by themselves"),
    };
    if only_here.are_returning {
        let (is, comes) = match files.len() {
            0 | 1 => ("is", "comes"),
            _ => ("are", "come"),
        };
        return format!(
            "{ONLY_HERE}{s} of {}: the machine saved there, and {it} {is} still being written \
             back. Together with the machine, {it} would be lost. Wait until {it} {comes} back",
            in_words(files)
        );
    }
    format!(
        "{ONLY_HERE}{s} of {}: the machine saved there, and {it} could not be written back yet. \
         Together with the machine, {it} would be lost. Make room on the disk, and {comes}",
        in_words(files)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Self {
            let name = format!("vblub-rescued-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(path.join(run::FOLDER)).unwrap();
            Self(path)
        }

        fn entry(&self) -> Entry {
            Entry {
                id: "one".into(),
                folder: self.0.clone(),
                settings: Err("not needed".into()),
                newer: None,
            }
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn files_without_a_name_are_counted() {
        assert_eq!(files_of("a\nb"), ["a", "b"]);
        let files = files_of("a\nb\nc\n/1950");
        assert_eq!(files.len(), 1953);
        assert_eq!(in_words(&files), "“a”, “b”, “c” and 1950 more");
        // Whatever a process says that somebody took over
        assert_eq!(files_of(&format!("/{}", usize::MAX)).len(), 10_000);
        assert_eq!(files_of("/x"), ["/x"]);
    }

    #[test]
    fn whole_versions_leave_the_reach_of_the_process() {
        let place = Place::new("whole");
        let entry = place.entry();
        collect(&place.0).unwrap();
        assert_eq!(entry.rescued(), None);
        for text in ["first", "second"] {
            let spare = create(&place.0).unwrap();
            fs::write(spare.join("1 Letter"), text).unwrap();
            fs::write(spare.join("new"), "only the beg").unwrap();
            collect(&place.0).unwrap();
            assert!(!spare.exists());
        }
        // The one of an earlier run stays.
        let (folder, names) = entry.rescued().unwrap();
        assert_eq!(names, ["1 Letter", "1 Letter-2"]);
        assert_eq!(
            fs::read_to_string(folder.join("1 Letter")).unwrap(),
            "first"
        );
        let notices = entry.share_notices();
        assert_eq!(notices.len(), 2);
        assert!(notices[1].text.contains("“1 Letter-2” in "), "{notices:?}");
        // They are said once.
        collect(&place.0).unwrap();
        assert_eq!(entry.share_notices().len(), 2);
        assert!(
            entry
                .refuse_with_rescued()
                .unwrap_err()
                .contains("“1 Letter”")
        );
        fs::remove_dir_all(folder).unwrap();
        entry.refuse_with_rescued().unwrap();
    }

    /// The names of files on old disks are often in Latin-1, and there can be many.
    #[test]
    #[cfg(target_os = "linux")]
    fn every_version_is_rescued() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let place = Place::new("every");
        let spare = create(&place.0).unwrap();
        let old = OsStr::from_bytes(b"1 Gr\xfc\xdfe");
        for name in [old, OsStr::from_bytes(b"._1 Gr\xfc\xdfe")] {
            fs::write(spare.join(name), "mine").unwrap();
        }
        for number in 2..=150 {
            fs::write(spare.join(format!("{number} Letter")), "mine").unwrap();
        }
        let count = |folder: &Path| fs::read_dir(folder).map_or(0, Iterator::count);
        let rescued = place.0.join(FOLDER);
        collect(&place.0).unwrap();
        assert_eq!(count(&rescued), 151);
        assert!(rescued.join(old).exists() && !spare.exists());
        assert!(place.entry().rescued().is_some());
        // Too many for once
        create(&place.0).unwrap();
        for number in 0..MAX + 5 {
            fs::write(spare.join(format!("{number} Other")), "mine").unwrap();
        }
        let problem = collect(&place.0).unwrap_err();
        assert!(problem.contains("can still be in"), "{problem}");
        assert_eq!(count(&spare), 5);
        collect(&place.0).unwrap();
        assert_eq!((count(&rescued), spare.exists()), (151 + MAX + 5, false));
    }

    /// Nobody knows what is in there, so it is not "nothing".
    #[test]
    #[cfg(unix)]
    fn what_cannot_be_read_is_not_thrown_away() {
        use std::os::unix::fs::PermissionsExt;
        for name in [FOLDER, run::SPARE] {
            let place = Place::new("closed");
            let closed = place.0.join(name);
            fs::create_dir_all(&closed).unwrap();
            place.entry().refuse_with_rescued().unwrap();
            fs::write(closed.join("1 Letter"), "mine").unwrap();
            let set = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode));
            set(0o000).unwrap();
            let is_everything_open = fs::read_dir(&closed).is_ok();
            let result = place.entry().refuse_with_rescued();
            set(0o700).unwrap();
            let expected = match is_everything_open {
                true => "1 Letter",
                false => "cannot read",
            };
            assert!(result.unwrap_err().contains(expected));
        }
    }

    #[test]
    fn what_cannot_be_moved_stays() {
        let place = Place::new("stays");
        let spare = create(&place.0).unwrap();
        fs::create_dir(spare.join("2 folder")).unwrap();
        fs::write(spare.join("2 folder/inner"), "mine").unwrap();
        fs::write(spare.join("1 Letter"), "mine").unwrap();
        assert!(collect(&place.0).unwrap_err().contains("“2 folder”"));
        assert!(spare.join("2 folder/inner").exists());
        let (whole, names) = place.entry().rescued().unwrap();
        assert_eq!(
            (whole, &names[..]),
            (place.0.clone(), &["1 Letter".into(), "2 folder".into()][..])
        );
        assert_eq!(place.entry().share_notices().len(), 1);
        // The next process can use the folder all the same.
        create(&place.0).unwrap();
        fs::remove_dir_all(&spare).unwrap();
        // No place to move them to
        create(&place.0).unwrap();
        fs::write(spare.join("1 Letter"), "mine, too").unwrap();
        fs::remove_dir_all(place.0.join(FOLDER)).unwrap();
        fs::write(place.0.join(FOLDER), "").unwrap();
        collect(&place.0).unwrap_err();
        assert!(spare.join("1 Letter").exists());
    }

    #[test]
    #[cfg(unix)]
    fn links_of_a_process_lead_nowhere() {
        use std::os::unix::fs::symlink;
        let place = Place::new("links");
        let outside = place.0.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("1 Letter"), "mine").unwrap();
        let spare = create(&place.0).unwrap();
        symlink(outside.join("1 Letter"), spare.join("1 link")).unwrap();
        collect(&place.0).unwrap_err();
        assert_eq!(place.entry().rescued().unwrap().1, ["1 link"]);
        fs::remove_dir_all(&spare).unwrap();
        symlink(&outside, &spare).unwrap();
        assert!(create(&place.0).is_err());
        collect(&place.0).unwrap_err();
        assert_eq!(place.entry().rescued(), None);
        assert!(outside.join("1 Letter").exists());
    }

    /// The process has said that this version is safe, so it could end. Linux allows names
    /// that are no text.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_version_whose_name_is_no_text_is_not_removed() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let place = Place::new("no-text");
        let spare = create(&place.0).unwrap();
        let name = OsString::from_vec(b"1 Br\xfccke.txt".to_vec());
        fs::write(spare.join(&name), "the only version").unwrap();
        let result = collect(&place.0);
        let is_left = spare.join(&name).exists() || place.0.join(FOLDER).exists();
        assert!(is_left, "it is gone, and collect says {result:?}");
    }

    #[test]
    fn only_versions_without_a_copy_are_held() {
        let mut held = Held::default();
        let file = || "a".to_string();
        let homeless = ShareNotice::Homeless {
            file: file(),
            is_full: true,
        };
        let copied = ShareNotice::Copied {
            file: file(),
            copy: "1 a".into(),
        };
        let back = ShareNotice::CameBack { file: file() };
        let returning = ShareNotice::Returning { file: file() };
        let returned = ShareNotice::Returned { file: file() };
        let mut check = |notice: &ShareNotice, is_held: bool| {
            held.follow(notice);
            assert_eq!(!held.names().is_empty(), is_held, "{notice:?}");
            let has_failed = matches!(notice, ShareNotice::Homeless { .. });
            assert!(!has_failed || !held.are_returning());
            let returns = matches!(notice, ShareNotice::Returning { .. });
            assert!(!returns || held.are_returning());
        };
        // Both parts of a file, and nothing that was never held
        for (notice, is_held) in [
            (&back, false),
            (&copied, false),
            (&homeless, true),
            (&homeless, true),
            (&copied, true),
            (&back, true),
            (&back, false),
            (&homeless, true),
            (&copied, false),
            (&back, false),
            (&returned, false),
            (&returning, true),
            (&returning, true),
            (&returned, true),
            (&homeless, true),
            (&back, false),
            (&homeless, true),
        ] {
            check(notice, is_held);
        }
        for number in 0..1000 {
            let file = number.to_string();
            held.follow(&ShareNotice::Homeless {
                file,
                is_full: true,
            });
        }
        assert!(held.names().len() <= Held::MAX + 1);
    }

    #[test]
    fn some_names_are_enough() {
        let names = ["a”", "b", "c", "d", "e"].map(String::from);
        assert_eq!(in_words(&names[..1]), "“a\"”");
        assert_eq!(in_words(&names[..3]), "“a\"”, “b” and “c”");
        assert_eq!(in_words(&names), "“a\"”, “b”, “c” and 2 more");
    }
}
