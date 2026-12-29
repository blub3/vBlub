//! Names of the host's files, as old Macs can show them: at most 31 characters
//! of the character set Mac Roman, and no two that differ in capitals only.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
};

/// The longest name of a file or folder
pub const MAX_NAME: usize = 31;
/// The longest name of a disk
pub const MAX_VOLUME_NAME: usize = 27;

/// The longest ending that is kept when a name gets shorter, without its dot
const MAX_ENDING: usize = 5;
/// Digits of the number that tells shortened names apart
const DIGITS: [usize; 3] = [4, 8, 16];
/// For characters that Mac Roman does not have
const UNKNOWN: u8 = b'_';
/// Old Macs have names with control characters, such as "Icon" and a return for the
/// picture of a folder. On the host this and the character stand for them.
const CONTROL: u32 = 0xf000;

/// Old Macs also have names that begin with these. On the host many commands would take
/// them for something else, as soon as the owner writes `*` for all files: for an option,
/// a command of the editor vi, or a list of options. So they are stored in the same way,
/// but only as the first character, or behind spaces at the start: some programs leave
/// those out.
const FIRST: [char; 3] = ['-', '+', '@'];
/// Perl starts what is in front of or behind the first one, and reads or empties what is
/// behind the others.
const ANYWHERE: [char; 3] = ['|', '<', '>'];
/// Stands for the slash of the Mac. A colon would do so in the Finder, but `rsync` and
/// `scp` take what is before it for another computer.
const SLASH: char = '\u{f02f}';

/// The characters of Mac Roman from 0x80 on
const MAC_ROMAN: &str = "\
    ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø\
    ¿¡¬√ƒ≈∆«»…\u{a0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";

/// Letters of Mac Roman with a mark. macOS often stores the letter and the mark
/// one after the other, other systems both as one character.
const MARKED: [(char, &str, &str); 7] = [
    ('\u{300}', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
    ('\u{301}', "aeiouAEIOU", "áéíóúÁÉÍÓÚ"),
    ('\u{302}', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
    ('\u{303}', "anoANO", "ãñõÃÑÕ"),
    ('\u{308}', "aeiouyAEIOUY", "äëïöüÿÄËÏÖÜŸ"),
    ('\u{30a}', "aA", "åÅ"),
    ('\u{327}', "cC", "çÇ"),
];

/// Files that a system keeps for itself, besides those with a dot in front.
/// Capitals make no difference.
const HIDDEN: [&str; 4] = [
    "$recycle.bin",
    "desktop.ini",
    "system volume information",
    "thumbs.db",
];

/// Whether the name alone says that a person does not see the file on the host
pub fn is_hidden(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_lowercase();
    name.starts_with('.') || HIDDEN.contains(&name.as_str())
}

/// Folders that Mac OS 9 makes on each volume: for its settings and for its trash. On
/// the host they get a dot in front, so that the owner does not see them.
const FOR_GUESTS: [&str; 2] = ["TheVolumeSettingsFolder", "Network Trash Folder"];

/// Whether a file of the host is one of these
pub fn is_for_guests(host: &OsStr) -> bool {
    let name = host.to_str().and_then(|name| name.strip_prefix('.'));
    name.is_some_and(|name| FOR_GUESTS.contains(&name))
}

/// The name of such a folder as the guest knows it
pub fn without_dot(host: &OsStr) -> OsString {
    let name = host.to_string_lossy();
    name.strip_prefix('.').unwrap_or(&name).into()
}

/// The host's name if the guest means one of these
#[cfg(unix)]
pub fn with_dot(name: &[u8]) -> Option<OsString> {
    let mut all = FOR_GUESTS.iter();
    let same = all.find(|one| key(one.as_bytes()) == key(name))?;
    Some(format!(".{same}").into())
}

fn to_mac_roman(character: char) -> Option<u8> {
    match character {
        // On the host a colon stands for the slash of the Mac, because each
        // system parts folders by the other one.
        // What a guest names on Linux has another one, see `SLASH`.
        ':' | SLASH => Some(b'/'),
        ' '..='~' => Some(character as u8),
        '\u{f001}'..='\u{f01f}' | '\u{f03c}' | '\u{f03e}' | '\u{f07c}' => {
            Some((character as u32 - CONTROL) as u8)
        }
        _ => {
            let at = MAC_ROMAN.chars().position(|other| other == character)?;
            Some(0x80 + at as u8)
        }
    }
}

/// The character that stands for one on the host
fn stored(one: char) -> char {
    char::from_u32(CONTROL + u32::from(one)).unwrap_or(one)
}

fn from_mac_roman(byte: u8) -> char {
    let other = byte.checked_sub(0x80);
    other.map_or(char::from(byte), |at| {
        let mut all = MAC_ROMAN.chars();
        all.nth(at.into()).expect("there are 128 of them")
    })
}

/// The name on the host for something that the guest makes or renames. None: such a
/// name is refused, because nobody would see the file, or because it leads
/// somewhere else.
pub fn for_host(name: &[u8]) -> Option<OsString> {
    let convert = |byte: &u8| match byte {
        0 | b':' | 0x7f => None,
        b'/' if cfg!(target_os = "macos") => Some(':'),
        b'/' => Some(SLASH),
        1..=0x1f => char::from_u32(CONTROL + u32::from(*byte)),
        byte => Some(from_mac_roman(*byte)),
    };
    let host: String = name.iter().map(convert).collect::<Option<_>>()?;
    let start = host.len() - host.trim_start_matches(' ').len();
    let host: OsString = host
        .char_indices()
        .map(|(at, one)| match one {
            one if ANYWHERE.contains(&one) => stored(one),
            one if at == start && FIRST.contains(&one) => stored(one),
            one => one,
        })
        .collect::<String>()
        .into();
    let is_good = (1..=MAX_NAME).contains(&name.len()) && !is_hidden(&host);
    is_good.then_some(host)
}

/// Puts letters and the marks after them together, as far as Mac Roman has them.
fn compose(name: &str) -> String {
    let mut composed = String::new();
    for character in name.chars() {
        let marks = MARKED.iter().find(|(mark, ..)| *mark == character);
        let together = marks.and_then(|(_, letters, together)| {
            let last = composed.chars().next_back()?;
            let at = letters.chars().position(|letter| letter == last)?;
            together.chars().nth(at)
        });
        if together.is_some() {
            composed.pop();
        }
        composed.push(together.unwrap_or(character));
    }
    composed
}

/// What two names have in common that an old Mac takes for the same one.
/// Capitals make no difference, marks do.
pub fn key(name: &[u8]) -> Vec<u8> {
    let upper = |byte: &u8| {
        if byte.is_ascii() {
            return byte.to_ascii_uppercase();
        }
        let mut upper = from_mac_roman(*byte).to_uppercase();
        let (first, second) = (upper.next(), upper.next());
        let upper = first.filter(|first| second.is_none() && !first.is_ascii());
        upper.and_then(to_mac_roman).unwrap_or(*byte)
    };
    name.iter().map(upper).collect()
}

/// A name of the host in Mac Roman, and whether that is all of it
fn convert(name: &OsStr) -> (Vec<u8>, bool) {
    let mut is_whole = name.to_str().is_some();
    let convert = |character| {
        to_mac_roman(character).unwrap_or_else(|| {
            is_whole = false;
            UNKNOWN
        })
    };
    let mut text = compose(&name.to_string_lossy());
    let start = text.len() - text.trim_start_matches(' ').len();
    let sign = FIRST
        .iter()
        .find(|one| text[start..].starts_with(stored(**one)));
    if let Some(first) = sign {
        let length = stored(*first).len_utf8();
        text.replace_range(start..start + length, first.encode_utf8(&mut [0; 4]));
    }
    let converted = text.chars().map(convert).collect();
    (converted, is_whole)
}

/// The name of a disk for a folder of the host
pub fn volume_name(folder: &OsStr) -> Vec<u8> {
    let (mut name, _) = convert(folder);
    name.truncate(MAX_VOLUME_NAME);
    if name.is_empty() {
        name = b"Shared".to_vec();
    }
    name
}

/// The same for the same bytes, on every computer and in every version (FNV-1a).
/// Somebody can find two names with the same number, so nothing may rely on it.
fn number(name: &OsStr) -> u64 {
    let bytes = name.as_encoded_bytes().iter();
    bytes.fold(0xcbf2_9ce4_8422_2325, |number, byte| {
        (number ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
    })
}

/// `converted` with a number instead of its last characters, but with its ending
fn shorten(converted: &[u8], number: u64, digits: usize) -> Vec<u8> {
    let dot = converted.iter().rposition(|byte| *byte == b'.');
    let is_ending =
        |dot: &usize| *dot > 0 && (2..=MAX_ENDING + 1).contains(&(converted.len() - dot));
    let (start, ending) = converted.split_at(dot.filter(is_ending).unwrap_or(converted.len()));
    let number = format!("{number:016X}");
    let end = [b"#", &number.as_bytes()[..digits], ending].concat();
    let start = &start[..start.len().min(MAX_NAME - end.len())];
    [start, &end].concat()
}

/// Names the files of one folder for the guest. The result has the key of each
/// new name, the name, and the host's name for it.
///
/// The names do not depend on the order of the files. Those that fit stay as
/// they are; the others get a number that comes from the whole name. A file for
/// which nothing helps is missing: then somebody made up its name for that.
pub fn for_guest(
    names: impl IntoIterator<Item = OsString>,
) -> BTreeMap<Vec<u8>, (Vec<u8>, OsString)> {
    let mut named = BTreeMap::new();
    let mut others = Vec::new();
    let names: BTreeSet<OsString> = names.into_iter().collect();
    let mut wishes: BTreeMap<Vec<u8>, Vec<_>> = BTreeMap::new();
    for host in names {
        let (converted, is_whole) = convert(&host);
        if is_whole && (1..=MAX_NAME).contains(&converted.len()) {
            let wish = wishes.entry(key(&converted)).or_default();
            wish.push((converted, host));
        } else {
            others.push((converted, host));
        }
    }
    for (key, mut wish) in wishes {
        if wish.len() == 1 {
            named.extend(wish.pop().map(|one| (key, one)));
        } else {
            others.append(&mut wish);
        }
    }
    for digits in DIGITS {
        let mut wishes: BTreeMap<Vec<u8>, Vec<_>> = BTreeMap::new();
        for (converted, host) in std::mem::take(&mut others) {
            let short = shorten(&converted, number(&host), digits);
            let wish = wishes.entry(key(&short)).or_default();
            wish.push((converted, short, host));
        }
        for (key, mut wish) in wishes {
            if wish.len() == 1 && !named.contains_key(&key) {
                named.extend(wish.pop().map(|(_, short, host)| (key, (short, host))));
            } else {
                others.extend(
                    wish.into_iter()
                        .map(|(converted, _, host)| (converted, host)),
                );
            }
        }
    }
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &[&str]) -> Vec<(Vec<u8>, String)> {
        let all = for_guest(names.iter().map(OsString::from));
        let mut keys = BTreeSet::new();
        for (key, (name, _)) in &all {
            assert!((1..=MAX_NAME).contains(&name.len()));
            assert!(!name.contains(&b':') && name.iter().all(|byte| *byte >= b' '));
            assert_eq!(super::key(name), *key);
            assert!(keys.insert(key));
        }
        let name = |(name, host): (Vec<u8>, OsString)| (name, host.into_string().unwrap());
        all.into_values().map(name).collect()
    }

    /// The name that the guest sees for a file that is alone
    fn name(host: &str) -> String {
        let all = named(&[host]);
        assert_eq!((all.len(), all[0].1.as_str()), (1, host));
        all[0].0.iter().map(|byte| from_mac_roman(*byte)).collect()
    }

    #[test]
    fn mac_roman_has_its_characters() {
        assert_eq!(MAC_ROMAN.chars().count(), 128);
        for byte in (b' '..=b'~').chain(0x80..=0xff) {
            let expected = if byte == b':' { b'/' } else { byte };
            assert_eq!(to_mac_roman(from_mac_roman(byte)), Some(expected));
        }
        // From Apple's table
        for (character, byte) in [
            ('Ä', 0x80),
            ('ü', 0x9f),
            ('™', 0xaa),
            ('€', 0xdb),
            ('ˇ', 0xff),
        ] {
            assert_eq!(to_mac_roman(character), Some(byte));
        }
        assert_eq!(to_mac_roman('\n'), None);
        assert_eq!(to_mac_roman('\x7f'), None);
        for (_, letters, together) in MARKED {
            assert_eq!(letters.chars().count(), together.chars().count());
            assert!(together.chars().all(|one| to_mac_roman(one).is_some()));
        }
    }

    #[test]
    fn names_that_fit_stay() {
        for host in [
            "Read Me",
            "Größe.txt",
            "a",
            "exactly thirty-one characters.x",
            ".x",
        ] {
            assert_eq!(name(host), host);
        }
        assert_eq!(name("either:or"), "either/or");
        // The same with marks of their own, as macOS writes them
        assert_eq!(name("Gro\u{308}ße"), "Größe");
        // Nothing to put it on
        assert_eq!(name("\u{308}"), "_#0ACC");
    }

    fn digits(host: &str) -> String {
        format!("{:016X}", number(OsStr::new(host)))[..4].to_owned()
    }

    #[test]
    fn new_names_come_back() {
        for byte in 1..=255 {
            let name = [b'a', byte, b'b'];
            match for_host(&name) {
                Some(host) => assert_eq!(convert(&host), (name.to_vec(), true)),
                None => assert!(matches!(byte, b':' | 0x7f)),
            }
        }
        // Each one also at the start and at the end
        for byte in 1..=255 {
            for name in [vec![byte, b'x'], vec![b'x', byte], vec![byte]] {
                if let Some(host) = for_host(&name) {
                    assert_eq!(convert(&host), (name, true));
                }
            }
        }
        let is_mac = cfg!(target_os = "macos");
        let slash = if is_mac {
            "either:or"
        } else {
            "either\u{f02f}or"
        };
        assert_eq!(for_host(b"either/or"), Some(slash.into()));
        // The owner's own ones look as before.
        assert_eq!(
            convert(OsStr::new("either:or")),
            (b"either/or".to_vec(), true)
        );
        for (name, host) in [
            ("-x-", "\u{f02d}x-"),
            ("+x+", "\u{f02b}x+"),
            ("@x@", "\u{f040}x@"),
            (">x>", "\u{f03e}x\u{f03e}"),
            ("<x<", "\u{f03c}x\u{f03c}"),
            (" >x", " \u{f03e}x"),
            ("  -x -y", "  \u{f02d}x -y"),
            (" @", " \u{f040}"),
            ("|x|y|", "\u{f07c}x\u{f07c}y\u{f07c}"),
            ("--x", "\u{f02d}-x"),
        ] {
            assert_eq!(for_host(name.as_bytes()), Some(host.into()));
        }
        // Only as the first one: elsewhere nobody makes it.
        assert!(!convert(OsStr::new("x\u{f02d}")).1);
        // Files of the owner keep their names, and two that look the same are two.
        assert_eq!(convert(OsStr::new("-x")), (b"-x".to_vec(), true));
        assert_eq!(named(&["-x", "\u{f02d}x"]).len(), 2);
        assert_eq!(for_host(b"Icon\r"), Some("Icon\u{f00d}".into()));
        for bad in [
            &b""[..],
            b".",
            b"..",
            b".DS_Store",
            b"thumbs.DB",
            b"a\0b",
            &[b'x'; 32],
        ] {
            assert_eq!(for_host(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn names_that_do_not_fit_get_a_number() {
        let long = "Holiday pictures of the year 2004.sit";
        // Written out: it must never change, or aliases in a guest get lost.
        assert_eq!(name(long), "Holiday pictures of th#5204.sit");
        assert_eq!(name("日本.txt"), format!("__#{}.txt", digits("日本.txt")));
        assert_eq!(name("a\nb"), format!("a_b#{}", digits("a\nb")));
        // An ending that is none
        let dots = "version 1.2 of something that is long";
        assert_eq!(
            name(dots),
            format!("version 1.2 of something t#{}", digits(dots))
        );
        assert_eq!(number(OsStr::new("a")), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(name(&"x".repeat(255)).len(), MAX_NAME);
    }

    #[test]
    fn names_differ_in_more_than_capitals() {
        let all = named(&["readme", "README", "other", "Ärger", "ärger", "arger"]);
        assert_eq!(all.len(), 6);
        let kept: Vec<_> = all
            .iter()
            .filter(|(name, _)| !name.contains(&b'#'))
            .collect();
        assert_eq!(kept.len(), 2);
        // The order plays no role.
        let turned = named(&["arger", "ärger", "Ärger", "other", "README", "readme"]);
        assert_eq!(all, turned);
        // One character or two, which look the same
        assert_eq!(named(&["é", "e\u{301}"]).len(), 2);
    }

    #[test]
    fn made_up_numbers_do_no_harm() {
        let long = "A name that is certainly longer than allowed";
        let taken = name(long);
        let all = named(&[long, &taken]);
        // The one that fits keeps its name, the other gets a longer number.
        assert!(all.contains(&(taken.clone().into_bytes(), taken)));
        assert_eq!(all.len(), 2);
        // All numbers are taken: it is missing, but nothing else is wrong.
        let number = number(OsStr::new(long));
        let (converted, _) = convert(OsStr::new(long));
        let taken = DIGITS.map(|digits| shorten(&converted, number, digits));
        let taken = taken.map(|name| String::from_utf8(name).unwrap());
        let all = named(&[long, &taken[0], &taken[1], &taken[2]]);
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|(_, host)| host != long));
    }

    #[test]
    fn capitals_have_their_small_letters() {
        assert_eq!(
            key(&convert(OsStr::new("straße ÿé")).0),
            key(&convert(OsStr::new("STRAßE ŸÉ")).0)
        );
        assert_ne!(key(b"e"), key(&convert(OsStr::new("é")).0));
        // Not a small letter of the plain I
        assert_ne!(key(&convert(OsStr::new("ı")).0), key(b"I"));
        for byte in 0..=255 {
            let once = key(&[byte]);
            assert_eq!(key(&once), once);
        }
    }

    #[test]
    fn files_of_the_system_are_hidden() {
        for name in [".DS_Store", ".git", "..", "Desktop.ini", "THUMBS.DB"] {
            assert!(is_hidden(OsStr::new(name)), "{name}");
        }
        for name in ["a.b", "desktop", "Icon", "…"] {
            assert!(!is_hidden(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn disks_have_short_names() {
        assert_eq!(volume_name(OsStr::new("vBlub Shared")), b"vBlub Shared");
        assert_eq!(
            volume_name(OsStr::new(&"x".repeat(40))).len(),
            MAX_VOLUME_NAME
        );
        assert_eq!(volume_name(OsStr::new("")), b"Shared");
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_no_text_can_be_shown() {
        use std::os::unix::ffi::OsStringExt;
        let broken = [vec![b'a', 0xff], vec![b'a', 0xfe]].map(OsString::from_vec);
        let all = for_guest(broken.clone());
        let hosts: BTreeSet<_> = all.values().map(|(_, host)| host.clone()).collect();
        assert_eq!(hosts, BTreeSet::from(broken));
    }
}
