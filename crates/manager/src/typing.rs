//! Finds the keys that type a text. Keys count by their place, so this needs
//! the layout that is set in the guest.

use serde::{Deserialize, Serialize};
use vblub_control::MAX_STROKES;

const FIRST: u8 = 0x04;
/// Beside the left Shift, only on some keyboards
const EXTRA: u8 = 0x64;

/// How a Mac's keyboard is set up in the guest
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    #[default]
    Us,
    German,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Self::Us => "US",
            Self::German => "German",
        }
    }
}

/// A key that is pressed and released, with those that are held meanwhile
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    /// A number from the keyboard page of the USB usage tables
    usage: u8,
    shift: bool,
    option: bool,
}

/// Which characters a layout has, and where
struct Table {
    /// From usage 0x04 up, alone and with Shift. `\0` stands for a key that types
    /// nothing or waits for the next one.
    keys: [&'static str; 2],
    extra: [char; 2],
    /// With Option: the character, its key, and whether Shift is held, too
    option: &'static [(char, u8, bool)],
    /// Keys that change the next letter
    accents: &'static [Accent],
}

struct Accent {
    stroke: Stroke,
    /// What it types if a space follows
    alone: char,
    letters: &'static str,
    /// The same letters with the accent
    results: &'static str,
}

#[rustfmt::skip]
const US: Table = Table {
    keys: [
        "abcdefghijklmnopqrstuvwxyz1234567890\n\0\0\t -=[]\\\0;'`,./",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()\0\0\0\0\0_+{}|\0:\"~<>?",
    ],
    extra: ['\0'; 2],
    option: &[
        ('–', 0x2d, false), ('—', 0x2d, true), ('…', 0x33, false), ('•', 0x25, false),
        ('“', 0x2f, false), ('”', 0x2f, true), ('‘', 0x30, false), ('’', 0x30, true),
        ('€', 0x1f, true), ('£', 0x20, false), ('§', 0x23, false), ('°', 0x25, true),
        ('ß', 0x16, false), ('©', 0x0a, false), ('®', 0x15, false), ('ç', 0x06, false),
        ('Ç', 0x06, true), ('å', 0x04, false), ('Å', 0x04, true), ('ø', 0x12, false),
        ('Ø', 0x12, true), ('æ', 0x34, false), ('Æ', 0x34, true),
    ],
    accents: &[
        accent(0x18, false, true, '¨', "aeiouAEIOU", "äëïöüÄËÏÖÜ"),
        accent(0x08, false, true, '´', "aeiouAEIOU", "áéíóúÁÉÍÓÚ"),
        accent(0x35, false, true, '\0', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
        accent(0x0c, false, true, 'ˆ', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
        accent(0x11, false, true, '\0', "anoANO", "ãñõÃÑÕ"),
    ],
};

#[rustfmt::skip]
const GERMAN: Table = Table {
    keys: [
        "abcdefghijklmnopqrstuvwxzy1234567890\n\0\0\t ß\0ü+#\0öä<,.-",
        "ABCDEFGHIJKLMNOPQRSTUVWXZY!\"§$%&/()=\0\0\0\0\0?\0Ü*'\0ÖÄ>;:_",
    ],
    extra: ['\0', '°'],
    option: &[
        ('@', 0x0f, false), ('€', 0x08, false), ('[', 0x22, false), (']', 0x23, false),
        ('|', 0x24, false), ('\\', 0x24, true), ('{', 0x25, false), ('}', 0x26, false),
        ('–', 0x38, false), ('—', 0x38, true), ('…', 0x37, false), ('©', 0x0a, false),
        ('“', 0x1f, false), ('”', 0x1f, true), ('‘', 0x31, false), ('’', 0x31, true),
    ],
    accents: &[
        accent(0x2e, false, false, '´', "aeiouAEIOU", "áéíóúÁÉÍÓÚ"),
        accent(0x2e, true, false, '`', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
        accent(EXTRA, false, false, '^', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
        accent(0x11, false, true, '~', "anoANO", "ãñõÃÑÕ"),
    ],
};

const fn accent(
    usage: u8,
    shift: bool,
    option: bool,
    alone: char,
    letters: &'static str,
    results: &'static str,
) -> Accent {
    let stroke = Stroke {
        usage,
        shift,
        option,
    };
    Accent {
        stroke,
        alone,
        letters,
        results,
    }
}

impl Table {
    fn stroke(&self, wanted: char) -> Option<Stroke> {
        if wanted == '\0' {
            return None;
        }
        for (shift, keys) in [false, true].into_iter().zip(self.keys) {
            let place = keys.chars().position(|own| own == wanted);
            let place = place.map(|place| FIRST + place as u8);
            let extra = (self.extra[usize::from(shift)] == wanted).then_some(EXTRA);
            if let Some(usage) = place.or(extra) {
                return Some(Stroke {
                    usage,
                    shift,
                    option: false,
                });
            }
        }
        let found = self.option.iter().find(|(own, ..)| *own == wanted);
        found.map(|&(_, usage, shift)| Stroke {
            usage,
            shift,
            option: true,
        })
    }

    fn add(&self, wanted: char, strokes: &mut Vec<Stroke>) -> bool {
        if let Some(stroke) = self.stroke(wanted) {
            strokes.push(stroke);
            return true;
        }
        for accent in self.accents {
            let mut pairs = accent.letters.chars().zip(accent.results.chars());
            let letter = pairs.find(|(_, result)| *result == wanted);
            let next = match letter {
                Some((letter, _)) => self.stroke(letter),
                None if wanted != '\0' && accent.alone == wanted => self.stroke(' '),
                None => None,
            };
            if let Some(next) = next {
                strokes.extend([accent.stroke, next]);
                return true;
            }
        }
        false
    }
}

/// The keys that type `text`, or the characters that the layout does not have,
/// each once.
fn find(text: &str, layout: Layout) -> Result<Vec<Stroke>, Vec<char>> {
    let table = match layout {
        Layout::Us => US,
        Layout::German => GERMAN,
    };
    let mut strokes = Vec::new();
    let mut missing = Vec::new();
    // Each system ends lines in its own way.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for character in text.chars() {
        // Looks like a space, and is one for most readers
        let wanted = if character == '\u{a0}' {
            ' '
        } else {
            character
        };
        if !table.add(wanted, &mut strokes) && !missing.contains(&character) {
            missing.push(character);
        }
    }
    if missing.is_empty() {
        Ok(strokes)
    } else {
        Err(missing)
    }
}

/// The keys for `vblub`, or for people why it is not possible
pub fn strokes(text: &str, layout: Layout) -> Result<Vec<vblub_control::Stroke>, String> {
    let strokes = find(text, layout).map_err(|missing| {
        // Some cannot be seen.
        let missing: Vec<_> = missing.iter().map(|c| format!("{c:?}")).collect();
        let name = layout.name();
        format!("the {name} keyboard has no keys for {}", missing.join(", "))
    })?;
    if strokes.len() > MAX_STROKES {
        return Err(format!("at most {MAX_STROKES} keys can be typed at once"));
    }
    let held = |stroke: &Stroke| u8::from(stroke.shift) << 1 | u8::from(stroke.option) << 2;
    let strokes = strokes.iter().map(|stroke| [held(stroke), stroke.usage]);
    Ok(strokes.collect())
}

/// The keys that make one character, for a viewer; none if there is no way
pub(crate) fn keys_for(character: char, layout: Layout) -> Vec<vblub_vnc::Stroke> {
    let strokes = find(character.encode_utf8(&mut [0; 4]), layout).unwrap_or_default();
    let strokes = strokes.into_iter().map(|stroke| vblub_vnc::Stroke {
        usage: stroke.usage,
        shift: stroke.shift,
        option: stroke.option,
    });
    strokes.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACE: u8 = 0x2c;

    const LAYOUTS: [(Layout, Table); 2] = [(Layout::Us, US), (Layout::German, GERMAN)];

    fn plain(usage: u8) -> Stroke {
        Stroke {
            usage,
            shift: false,
            option: false,
        }
    }

    #[test]
    fn tables_fit_the_keys() {
        for (_, table) in LAYOUTS {
            for keys in table.keys {
                assert_eq!(keys.chars().count(), usize::from(0x38 - FIRST + 1));
            }
            for accent in table.accents {
                let count = accent.letters.chars().count();
                assert_eq!(count, accent.results.chars().count());
            }
            assert_eq!(table.stroke(' '), Some(plain(SPACE)));
        }
    }

    #[test]
    fn every_ascii_character_can_be_typed() {
        for (layout, _) in LAYOUTS {
            let text: String = (' '..='~').chain(['\n', '\t']).collect();
            assert!(find(&text, layout).is_ok(), "{layout:?}");
        }
    }

    /// A character with two ways would mean a mistake in a table.
    #[test]
    fn no_two_characters_share_their_keys() {
        for (layout, table) in LAYOUTS {
            let option = table.option.iter().map(|(own, ..)| *own);
            let keys = table.keys.iter().flat_map(|keys| keys.chars());
            let results = table.accents.iter().flat_map(|own| own.results.chars());
            let all = keys.chain(option).chain(results).chain(table.extra);
            let mut seen = Vec::new();
            for character in all.filter(|c| *c != '\0') {
                let way = find(&character.to_string(), layout).unwrap();
                assert!(!seen.contains(&way), "{layout:?} {character}");
                seen.push(way);
            }
        }
    }

    #[test]
    fn layouts_differ() {
        let shift = |usage| Stroke {
            shift: true,
            ..plain(usage)
        };
        let option = |usage| Stroke {
            option: true,
            ..plain(usage)
        };
        let us = find("Yz@ä\r\n", Layout::Us).unwrap();
        let umlaut = [option(0x18), plain(0x04)];
        let expected = [shift(0x1c), plain(0x1d), shift(0x1f)];
        assert_eq!(us, [&expected[..], &umlaut, &[plain(0x28)]].concat());
        let german = find("Yz@ä\r", Layout::German).unwrap();
        let expected = [shift(0x1d), plain(0x1c), option(0x0f), plain(0x34)];
        assert_eq!(german, [&expected[..], &[plain(0x28)]].concat());
        // An accent alone needs a space after it.
        assert_eq!(
            find("~", Layout::German).unwrap(),
            [option(0x11), plain(SPACE)]
        );
    }

    #[test]
    fn people_and_the_machine_understand_the_result() {
        assert_eq!(
            strokes("aB@", Layout::German),
            Ok(vec![[0, 4], [2, 5], [4, 15]])
        );
        assert_eq!(
            strokes("→\u{7}", Layout::Us).unwrap_err(),
            "the US keyboard has no keys for '→', '\\u{7}'"
        );
        let long = "a".repeat(MAX_STROKES + 1);
        assert!(strokes(&long[1..], Layout::Us).is_ok());
        assert!(strokes(&long, Layout::Us).is_err());
    }

    #[test]
    fn missing_characters_are_named_once() {
        let problem = find("a→b→\u{7}", Layout::Us);
        assert_eq!(problem, Err(vec!['→', '\u{7}']));
        assert_eq!(find("\0", Layout::German), Err(vec!['\0']));
        assert_eq!(find("", Layout::Us), Ok(vec![]));
    }
}
