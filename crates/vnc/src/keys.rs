//! Finds the keys for what a viewer types. VNC says which character a key makes for
//! the viewer; a guest wants to know the place of a key, and makes characters with
//! its own layout. So this looks for the place that makes the same character there.

use crate::Input;

/// A key that makes a character, with those that are held meanwhile. This crate
/// knows no layouts; whoever uses it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    /// A number from the keyboard page of the USB usage tables
    pub usage: u8,
    pub shift: bool,
    pub option: bool,
}

/// The strokes that make a character in the guest: usually one, two for a letter
/// with an accent, none if there is no way
pub type Layout = Box<dyn Fn(char) -> Vec<Stroke> + Send>;

const CONTROL: [u8; 2] = [0xe0, 0xe4];
const SHIFT: [u8; 2] = [0xe1, 0xe5];
const OPTION: [u8; 2] = [0xe2, 0xe6];
const COMMAND: [u8; 2] = [0xe3, 0xe7];

const MODE_SWITCH: u32 = 0xff7e;
/// "AltGr"
const LEVEL_3: u32 = 0xfe03;

/// Keys that make no character (RFC 6143, section 7.5.4, and "X Window System
/// Protocol", appendix A). Caps Lock is left out: what a viewer sends has its effect
/// already. So is the power key.
#[rustfmt::skip]
const PLACES: &[(u32, u8)] = &[
    (0xff08, 0x2a), (0xff09, 0x2b), (0xff0d, 0x28), (0xff1b, 0x29), (0xffff, 0x4c),
    // Tab with Shift, for some
    (0xfe20, 0x2b),
    // Home, the arrows from the left one clockwise, the pages, End
    (0xff50, 0x4a), (0xff51, 0x50), (0xff52, 0x52), (0xff53, 0x4f), (0xff54, 0x51),
    (0xff55, 0x4b), (0xff56, 0x4e), (0xff57, 0x4d),
    // Insert and Help are one key on a Mac.
    (0xff63, 0x49), (0xff6a, 0x49),
    // The same on the number pad, without Num Lock
    (0xff95, 0x4a), (0xff96, 0x50), (0xff97, 0x52), (0xff98, 0x4f), (0xff99, 0x51),
    (0xff9a, 0x4b), (0xff9b, 0x4e), (0xff9c, 0x4d), (0xff9e, 0x49), (0xff9f, 0x4c),
    // Num Lock is Clear on a Mac.
    (0xff7f, 0x53), (0xff0b, 0x53), (0xff8d, 0x58), (0xffbd, 0x67), (0xffaa, 0x55),
    (0xffab, 0x57), (0xffac, 0x63), (0xffad, 0x56), (0xffae, 0x63), (0xffaf, 0x54),
    (0xffb0, 0x62),
    (0xffe1, SHIFT[0]), (0xffe2, SHIFT[1]), (0xffe3, CONTROL[0]), (0xffe4, CONTROL[1]),
    // Viewers on a Mac send Command as Alt.
    (0xffe9, COMMAND[0]), (0xffea, COMMAND[1]),
    (0xffe7, OPTION[0]), (0xffe8, OPTION[1]), (0xffeb, OPTION[0]), (0xffec, OPTION[1]),
    (MODE_SWITCH, OPTION[1]), (LEVEL_3, OPTION[1]),
];

/// Characters with numbers from before Unicode that our layouts can have
#[rustfmt::skip]
const OLD_NUMBERS: &[(u32, char)] = &[
    (0x20ac, '€'), (0x0aa9, '—'), (0x0aaa, '–'), (0x0aae, '…'), (0x0ae6, '•'),
    (0x0ad0, '‘'), (0x0ad1, '’'), (0x0ad2, '“'), (0x0ad3, '”'),
];

fn place(keysym: u32) -> Option<u8> {
    match keysym {
        // Number pad and function keys
        0xffb1..=0xffb9 => Some((keysym - 0xffb1) as u8 + 0x59),
        0xffbe..=0xffc9 => Some((keysym - 0xffbe) as u8 + 0x3a),
        0xffca..=0xffcc => Some((keysym - 0xffca) as u8 + 0x68),
        _ => {
            let found = PLACES.iter().find(|(own, _)| *own == keysym);
            found.map(|(_, usage)| *usage)
        }
    }
}

fn character(keysym: u32) -> Option<char> {
    match keysym {
        // A space for most readers
        0xa0 => Some(' '),
        0x20..=0x7e | 0xa1..=0xff => char::from_u32(keysym),
        0x0100_0100..=0x0110_ffff => char::from_u32(keysym - 0x0100_0000),
        _ => {
            let found = OLD_NUMBERS.iter().find(|(own, _)| *own == keysym);
            found.map(|(_, character)| *character)
        }
    }
}

struct Held {
    keysym: u32,
    usage: u8,
}

/// The keys of one viewer
pub struct Keys {
    layout: Layout,
    /// What the viewer holds, each place once
    held: Vec<Held>,
    /// Of Shift and Option, those that are the other way round in the guest than at
    /// the viewer, for the key that was pressed last. They stay so as long as that
    /// key is held, because the guest repeats it.
    turned: Vec<u8>,
}

impl Keys {
    pub fn new(layout: Layout) -> Self {
        Self {
            layout,
            held: vec![],
            turned: vec![],
        }
    }

    fn strokes(&self, keysym: u32) -> Vec<Stroke> {
        character(keysym).map_or_else(Vec::new, &self.layout)
    }

    pub fn set(&mut self, keysym: u32, pressed: bool, input: &mut impl FnMut(Input)) {
        if pressed {
            // The guest repeats keys itself.
            if !self.held.iter().any(|held| held.keysym == keysym) {
                self.press(keysym, input);
            }
            return;
        }
        let held = self.held.iter().find(|held| held.keysym == keysym);
        let usage = held.map(|held| held.usage).or_else(|| {
            // Shift may have changed meanwhile, and made another character of it.
            let last = || Some(self.strokes(keysym).last()?.usage);
            place(keysym).or_else(last)
        });
        if let Some(usage) = usage {
            self.lift(usage, input);
            self.turn_back(input);
        }
    }

    fn press(&mut self, keysym: u32, input: &mut impl FnMut(Input)) {
        if let Some(usage) = place(keysym) {
            self.turn_back(input);
            return self.hold(keysym, usage, input);
        }
        let strokes = self.strokes(keysym);
        let Some((last, before)) = strokes.split_last() else {
            return;
        };
        self.turn_back(input);
        // With these, only the place counts. AltGr was needed for the character at
        // the viewer, so it is no such key.
        let is_shortcut = self.held.iter().any(|held| {
            let is_option = OPTION.contains(&held.usage);
            CONTROL.contains(&held.usage)
                || COMMAND.contains(&held.usage)
                || is_option && ![MODE_SWITCH, LEVEL_3].contains(&held.keysym)
        });
        if !is_shortcut {
            for stroke in before {
                self.turn(stroke, input);
                self.hold(keysym, stroke.usage, input);
                self.lift(stroke.usage, input);
            }
            self.turn(last, input);
        }
        self.hold(keysym, last.usage, input);
    }

    fn is_held(&self, usage: u8) -> bool {
        self.held.iter().any(|held| held.usage == usage)
    }

    fn hold(&mut self, keysym: u32, usage: u8, input: &mut impl FnMut(Input)) {
        // Two characters can be on one key.
        self.lift(usage, input);
        self.held.push(Held { keysym, usage });
        input(Input::Key {
            usage,
            pressed: true,
        });
    }

    fn lift(&mut self, usage: u8, input: &mut impl FnMut(Input)) {
        if self.is_held(usage) {
            self.held.retain(|held| held.usage != usage);
            input(Input::Key {
                usage,
                pressed: false,
            });
        }
    }

    /// Makes Shift and Option in the guest what a stroke needs.
    fn turn(&mut self, stroke: &Stroke, input: &mut impl FnMut(Input)) {
        for (keys, wanted) in [(SHIFT, stroke.shift), (OPTION, stroke.option)] {
            let is_down = |usage: &u8| self.is_held(*usage) != self.turned.contains(usage);
            let mut to_turn: Vec<_> = keys.into_iter().filter(is_down).collect();
            if wanted {
                to_turn = if to_turn.is_empty() {
                    vec![keys[0]]
                } else {
                    vec![]
                };
            }
            for usage in to_turn {
                if self.turned.contains(&usage) {
                    self.turned.retain(|turned| *turned != usage);
                } else {
                    self.turned.push(usage);
                }
                input(Input::Key {
                    usage,
                    pressed: wanted,
                });
            }
        }
    }

    fn turn_back(&mut self, input: &mut impl FnMut(Input)) {
        for usage in std::mem::take(&mut self.turned) {
            let pressed = self.is_held(usage);
            input(Input::Key { usage, pressed });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const SHIFT_L: u32 = 0xffe1;
    const ALT_L: u32 = 0xffe9;
    const META_L: u32 = 0xffe7;

    /// A part of the German one
    fn layout() -> Layout {
        let stroke = |usage, shift, option| Stroke {
            usage,
            shift,
            option,
        };
        Box::new(move |character| match character {
            'a' => vec![stroke(0x04, false, false)],
            'A' => vec![stroke(0x04, true, false)],
            'z' => vec![stroke(0x1c, false, false)],
            '7' => vec![stroke(0x24, false, false)],
            '/' => vec![stroke(0x24, true, false)],
            '|' => vec![stroke(0x24, false, true)],
            '\\' => vec![stroke(0x24, true, true)],
            '@' => vec![stroke(0x0f, false, true)],
            '€' => vec![stroke(0x08, false, true)],
            'á' => vec![stroke(0x2e, false, false), stroke(0x04, false, false)],
            'à' => vec![stroke(0x2e, true, false), stroke(0x04, false, false)],
            _ => vec![],
        })
    }

    /// A guest, and what was typed there: Shift, Option, Control and Command as
    /// letters, and the key
    struct Guest {
        keys: Keys,
        down: BTreeSet<u8>,
        typed: Vec<String>,
    }

    impl Guest {
        fn new() -> Self {
            Self {
                keys: Keys::new(layout()),
                down: BTreeSet::new(),
                typed: vec![],
            }
        }

        fn set(&mut self, keysym: u32, pressed: bool) {
            let Self { keys, down, typed } = self;
            keys.set(keysym, pressed, &mut |input| {
                let Input::Key { usage, pressed } = input else {
                    panic!("only keys");
                };
                if !pressed {
                    down.remove(&usage);
                    return;
                }
                assert!(down.insert(usage), "{usage:#x} is pressed already");
                if usage < 0xe0 {
                    let mut text = String::new();
                    for (keys, name) in
                        [(SHIFT, 's'), (OPTION, 'o'), (CONTROL, 'c'), (COMMAND, 'm')]
                    {
                        text.extend(keys.iter().any(|key| down.contains(key)).then_some(name));
                    }
                    typed.push(format!("{text}{usage:02x}"));
                }
            });
        }

        fn press(&mut self, keysym: impl Into<u32>) {
            self.set(keysym.into(), true);
        }

        fn release(&mut self, keysym: impl Into<u32>) {
            self.set(keysym.into(), false);
        }

        fn tap(&mut self, keysym: impl Into<u32>) {
            let keysym = keysym.into();
            self.press(keysym);
            self.release(keysym);
        }

        fn take(&mut self) -> String {
            std::mem::take(&mut self.typed).join(" ")
        }
    }

    #[test]
    fn numbers_become_characters_and_places() {
        for (keysym, expected) in [
            (0x61, Some('a')),
            (0xe4, Some('ä')),
            (0xa0, Some(' ')),
            (0x20ac, Some('€')),
            (0x0100_20ac, Some('€')),
            (0x0aaa, Some('–')),
            (0x0100_0061, None),
            (0x0100_d800, None),
            (0x0110_ffff, Some('\u{10ffff}')),
            (0x7f, None),
            (0, None),
            (u32::MAX, None),
        ] {
            assert_eq!(character(keysym), expected, "{keysym:#x}");
        }
        for (keysym, expected) in [
            (0xff0d, Some(0x28)),
            (0xffb0, Some(0x62)),
            (0xffb9, Some(0x61)),
            (0xffbe, Some(0x3a)),
            (0xffc9, Some(0x45)),
            (0xffcc, Some(0x6a)),
            (0xffcd, None),
            // Caps Lock and the power key
            (0xffe5, None),
            (0x1008_ff2a, None),
        ] {
            assert_eq!(place(keysym), expected, "{keysym:#x}");
        }
        assert!(PLACES.iter().all(|(_, usage)| *usage != 0x66));
    }

    #[test]
    fn characters_get_what_they_need() {
        let mut guest = Guest::new();
        "aA7/|\\á".chars().for_each(|own| guest.tap(own));
        assert_eq!(guest.take(), "04 s04 24 s24 o24 so24 2e 04");
        assert!(guest.down.is_empty());
        // On a US keyboard, '/' needs no Shift and '@' does.
        guest.press(SHIFT_L);
        guest.tap('@');
        assert_eq!(guest.down, [0xe1].into());
        guest.tap('A');
        guest.tap('á');
        guest.tap('à');
        guest.release(SHIFT_L);
        assert_eq!(guest.take(), "o0f s04 2e 04 s2e 04");
        // AltGr belongs to the character of the viewer.
        guest.press(LEVEL_3);
        guest.tap('@');
        guest.tap('/');
        guest.release(LEVEL_3);
        assert_eq!(guest.take(), "o0f s24");
        guest.tap('→');
        assert_eq!(guest.take(), "");
        assert!(guest.down.is_empty());
    }

    #[test]
    fn shortcuts_keep_their_keys() {
        let mut guest = Guest::new();
        guest.press(ALT_L);
        guest.tap('z');
        guest.tap('/');
        guest.press(SHIFT_L);
        guest.tap('a');
        guest.tap(0xff52_u32);
        guest.release(SHIFT_L);
        guest.release(ALT_L);
        assert_eq!(guest.take(), "m1c m24 sm04 sm52");
        // Option with a letter means that key, too.
        guest.press(META_L);
        guest.tap('a');
        guest.release(META_L);
        assert_eq!(guest.take(), "o04");
        assert!(guest.down.is_empty());
    }

    #[test]
    fn whatever_was_pressed_is_released() {
        let mut guest = Guest::new();
        // Shift changes in the middle of a key, and so does its character.
        guest.press('a');
        guest.press(SHIFT_L);
        guest.release('A');
        assert_eq!(guest.down, [0xe1].into());
        guest.press('A');
        guest.release(SHIFT_L);
        guest.release('a');
        assert!(guest.down.is_empty());
        // The same key again, as two characters
        guest.press('7');
        guest.press('/');
        assert_eq!(guest.down, [0x24, 0xe1].into());
        guest.release('7');
        guest.release('/');
        assert!(guest.down.is_empty());
        assert_eq!(guest.take(), "04 s04 24 s24");
        // Viewers repeat; the guest does it itself. Shift stays for it.
        for _ in 0..3 {
            guest.press('/');
        }
        assert_eq!(guest.down, [0x24, 0xe1].into());
        // The next key does not get it.
        guest.press('a');
        guest.release('/');
        guest.release('a');
        assert_eq!(guest.take(), "s24 04");
        // Nobody pressed these.
        guest.release('z');
        guest.release(SHIFT_L);
        assert!(guest.down.is_empty());
    }

    #[test]
    fn nothing_stays_pressed_after_a_mess() {
        let all: Vec<u32> = "aA7/|\\@áàz→"
            .chars()
            .map(u32::from)
            .chain([SHIFT_L, 0xffe2, ALT_L, META_L, LEVEL_3, 0xffe3, 0xff0d])
            .collect();
        let mut number = 0x9e37_79b9_u32;
        for _ in 0..500 {
            let mut guest = Guest::new();
            for _ in 0..40 {
                number ^= number << 13;
                number ^= number >> 17;
                number ^= number << 5;
                let keysym = all[number as usize / 2 % all.len()];
                guest.set(keysym, number & 1 != 0);
            }
            all.iter().for_each(|keysym| guest.release(*keysym));
            assert!(guest.down.is_empty(), "{:x?}", guest.down);
        }
    }
}
