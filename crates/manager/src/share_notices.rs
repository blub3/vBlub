//! What the owner of a shared folder has not seen yet: files that somebody changed on
//! both sides, and old versions that a program here still writes into. A guest can
//! have chosen the names, so nothing here believes them.
//!
//! They are in the folder of the machine until the person has seen them, because most
//! of them come while nobody looks.

use crate::{
    assistants,
    library::{Entry, cannot},
};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::SystemTime};
use vblub_control::ShareNotice;

const FILE: &str = "share-notices.json";
/// The oldest ones go away.
const MAX: usize = 50;
/// Characters of a name. Files have at most 255.
const MAX_NAME: usize = 255;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct UnseenNotice {
    /// In seconds since 1970
    pub time: u64,
    /// For people
    pub text: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Written {
    notices: Vec<UnseenNotice>,
}

/// A name without what could look like another text: characters that do not show, or
/// that turn the direction
pub(crate) fn plain(name: &str) -> String {
    plain_to(name, MAX_NAME)
}

/// A name that a device gives itself, or a place with one in it: short enough that it does
/// not look like a part of our text. Only for showing: two names can look the same then.
pub fn shown_name(name: &str) -> String {
    /// Characters. Names of real devices and places have fewer.
    const MAX: usize = 60;
    // The window has no picture for the usual sign.
    plain_to(name, MAX).replace('\u{fffd}', "?")
}

/// The same in quotation marks, for the middle of a text
pub fn quoted_name(name: &str) -> String {
    format!("“{}”", shown_name(name))
}

/// Several of them. A comma in one does not look like the next one.
pub fn quoted_names(names: &[String]) -> String {
    let names: Vec<_> = names.iter().map(|name| quoted_name(name)).collect();
    names.join(", ")
}

fn plain_to(name: &str, max: usize) -> String {
    let is_odd = |sign: char| {
        sign.is_control()
            || matches!(sign, '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{e000}'..='\u{f8ff}'
                | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
    };
    let signs = name.chars().map(|sign| match sign {
        '“' | '”' => '"',
        sign if is_odd(sign) => '\u{fffd}',
        sign => sign,
    });
    let mut text: String = signs.take(max).collect();
    if name.chars().nth(max).is_some() {
        text.push('…');
    }
    text
}

/// None for one of a later version
pub(crate) fn describe(notice: &ShareNotice) -> Option<String> {
    Some(match notice {
        ShareNotice::Beside { file, guests } => format!(
            "“{}” was changed here while the machine wrote it. Yours stayed. The one of the \
             machine is beside it: “{}”.",
            plain(file),
            plain(guests)
        ),
        ShareNotice::OnlyKept { file } => format!(
            "“{}” was changed here while the machine wrote it. Yours stayed. The one of the \
             machine is only among the old versions.",
            plain(file)
        ),
        ShareNotice::KeptMoved { file } => format!(
            "The folder with the old versions was moved away while the machine wrote “{}”. Yours \
             stayed, and the machine could not save.",
            plain(file)
        ),
        ShareNotice::OldChanged { kept } => format!(
            "A program here has written into an old version, so what it saved is only there: \
             “{}”. Open the file again in that program.",
            plain(kept)
        ),
        ShareNotice::Homeless { file, is_full } => format!(
            "Your version of “{}” is only in the running machine now: old versions were removed \
             while the machine saved, and {} Leave the machine on until a line here says that the \
             file is back. If this computer shuts down before that, your version is lost.",
            plain(file),
            match is_full {
                true => "the disk is full. Make room on the disk.",
                false => {
                    "yours could not be written again yet. It is tried again all the time. Do not \
                     change the folder .vblub-kept meanwhile."
                }
            }
        ),
        ShareNotice::Copied { file, copy } => format!(
            "Your version of “{}” has no way back into the shared folder yet. It is safe in the \
             folder of the machine, as “{}”. vBlub goes on trying.",
            plain(file),
            plain(copy)
        ),
        ShareNotice::CameBack { file } => format!(
            "Your version of “{}” is back in its place. If you had put a new one there, it is \
             among the old versions.",
            plain(file)
        ),
        ShareNotice::Returning { .. } | ShareNotice::Returned { .. } | ShareNotice::Unknown => {
            return None;
        }
    })
}

/// Adds them for the machine in this folder.
pub(crate) fn add(folder: &Path, new: Vec<String>) -> Result<(), String> {
    let path = folder.join(FILE);
    let _lock = assistants::reserve(&path)?;
    // A damaged one says nothing to anybody.
    let mut all: Written = assistants::read(&path).ok().flatten().unwrap_or_default();
    let time = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
    let time = time.as_secs();
    let new = new.into_iter().map(|text| UnseenNotice { time, text });
    all.notices.extend(new);
    let old = all.notices.len().saturating_sub(MAX);
    all.notices.drain(..old);
    assistants::write(&path, &all)
}

impl Entry {
    /// What the person has not seen of the shared folder, the oldest first
    pub fn share_notices(&self) -> Vec<UnseenNotice> {
        let all = assistants::read::<Written>(&self.folder.join(FILE));
        let mut notices = all.ok().flatten().unwrap_or_default().notices;
        // A machine from somebody else could bring any text.
        notices.truncate(MAX);
        for notice in &mut notices {
            notice.text = notice.text.chars().filter(|it| !it.is_control()).collect();
        }
        notices
    }

    /// The person has seen these. Others can have come meanwhile, and stay.
    pub fn forget_share_notices(&self, seen: &[UnseenNotice]) -> Result<(), String> {
        let path = self.folder.join(FILE);
        let _lock = assistants::reserve(&path)?;
        let mut all: Written = assistants::read(&path).ok().flatten().unwrap_or_default();
        all.notices.retain(|notice| !seen.contains(notice));
        if all.notices.is_empty() {
            return assistants::remove(&path).map_err(cannot("remove", &path));
        }
        assistants::write(&path, &all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn entry(name: &str) -> Entry {
        let name = format!("vblub-share-notices-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        Entry {
            id: "one".into(),
            folder,
            settings: Err("not needed".into()),
            newer: None,
        }
    }

    #[test]
    fn notices_stay_until_somebody_has_seen_them() {
        let entry = entry("stay");
        assert_eq!(entry.share_notices(), []);
        add(&entry.folder, vec!["a".into(), "b".into()]).unwrap();
        let seen = entry.share_notices();
        let texts = |all: &[UnseenNotice]| all.iter().map(|it| it.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&seen), ["a", "b"]);
        // This one comes while somebody reads the others.
        add(&entry.folder, vec!["c".into()]).unwrap();
        entry.forget_share_notices(&seen).unwrap();
        let rest = entry.share_notices();
        assert_eq!(texts(&rest), ["c"]);
        entry.forget_share_notices(&rest).unwrap();
        assert!(!entry.folder.join(FILE).exists());
        entry.forget_share_notices(&rest).unwrap();

        // The newest ones say most.
        let many = (0..MAX + 7).map(|number| number.to_string()).collect();
        add(&entry.folder, many).unwrap();
        let all = entry.share_notices();
        assert_eq!((all.len(), &*all[0].text), (MAX, "7"));
        // Also with the longest names
        let file = "🌲".repeat(300);
        let guests = file.clone();
        let long = describe(&ShareNotice::Beside { file, guests }).unwrap();
        add(&entry.folder, vec![long.clone(); MAX]).unwrap();
        assert_eq!(texts(&entry.share_notices()), vec![long; MAX]);
        // One that cannot be used is in nobody's way.
        fs::write(entry.folder.join(FILE), "teapot").unwrap();
        assert_eq!(entry.share_notices(), []);
        add(&entry.folder, vec!["d".into()]).unwrap();
        assert_eq!(texts(&entry.share_notices()), ["d"]);
        fs::remove_dir_all(&entry.folder).unwrap();
    }

    #[test]
    fn names_of_devices_are_only_names() {
        assert_eq!(quoted_name("SanDisk Ultra é"), "“SanDisk Ultra é”");
        let bad = "A”. The machine can only read this\u{202e}\u{200b}\u{3164}\n";
        let shown = quoted_name(bad);
        let end = "?".repeat(4);
        assert_eq!(shown, format!("“A\". The machine can only read this{end}”"));
        assert_eq!(shown_name(&"é".repeat(60)), "é".repeat(60));
        assert_eq!(shown_name(&"é".repeat(61)), "é".repeat(60) + "…");
        let places = ["/a, /b".into(), "/c”".into()];
        assert_eq!(quoted_names(&places), "“/a, /b”, “/c\"”");
    }

    #[test]
    fn names_of_the_guest_are_only_names() {
        let notice = |file: &str| {
            let file = file.into();
            describe(&ShareNotice::OnlyKept { file }).unwrap()
        };
        assert!(notice("Bäume 樹 🌲.txt").starts_with("“Bäume 樹 🌲.txt” was changed"));
        let odd = notice("a”\n. Click “here\u{202e}\u{7}\u{f02d}");
        let expected = "“a\"\u{fffd}. Click \"here\u{fffd}\u{fffd}\u{fffd}” was";
        assert!(odd.starts_with(expected), "{odd}");
        assert!(notice(&"x".repeat(100_000)).len() < 600);
        assert_eq!(describe(&ShareNotice::Unknown), None);
        let file = "a\nb".to_string();
        for is_full in [true, false] {
            let file = file.clone();
            let homeless = describe(&ShareNotice::Homeless { file, is_full }).unwrap();
            assert!(homeless.starts_with("Your version of “a\u{fffd}b” is only in"));
            assert_eq!(homeless.contains("Make room"), is_full);
            assert!(homeless.contains("If this computer shuts down"));
        }
        let back = describe(&ShareNotice::CameBack { file }).unwrap();
        assert!(back.starts_with("Your version of “a\u{fffd}b” is back"));
    }
}
