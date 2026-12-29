//! Translates the host's keys to those of a USB keyboard ("HID Usage Tables",
//! keyboard page). Keys count by their place, so the guest's layout applies.

use vblub_control::CommandKey;
use winit::keyboard::KeyCode::{self, *};

/// The numbers from 0x04 up, without gaps
#[rustfmt::skip]
const FROM_A: [KeyCode; 97] = [
    KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM,
    KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9, Digit0,
    Enter, Escape, Backspace, Tab, Space, Minus, Equal, BracketLeft, BracketRight,
    Backslash, /* 0x32, the same key on other keyboards */ Fn, Semicolon, Quote, Backquote,
    Comma, Period, Slash, CapsLock,
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    PrintScreen, ScrollLock, Pause, Insert, Home, PageUp, Delete, End, PageDown,
    ArrowRight, ArrowLeft, ArrowDown, ArrowUp,
    NumLock, NumpadDivide, NumpadMultiply, NumpadSubtract, NumpadAdd, NumpadEnter,
    Numpad1, Numpad2, Numpad3, Numpad4, Numpad5, Numpad6, Numpad7, Numpad8, Numpad9, Numpad0,
    NumpadDecimal, IntlBackslash,
];
/// From 0xe0 up. "Super" is the Windows key, or Command on a Mac.
const MODIFIERS: [KeyCode; 8] = [
    ControlLeft,
    ShiftLeft,
    AltLeft,
    SuperLeft,
    ControlRight,
    ShiftRight,
    AltRight,
    SuperRight,
];

/// The key of a Mac's keyboard that this one is
fn stand_in(key: KeyCode, command: CommandKey) -> KeyCode {
    match (command, key) {
        // The left one, because the right one is rare on old Macs.
        (CommandKey::RightControl, ControlRight) => SuperLeft,
        (CommandKey::Alt, AltLeft) => SuperLeft,
        (CommandKey::Alt, SuperLeft) => AltLeft,
        (CommandKey::Alt, SuperRight) => AltRight,
        _ => key,
    }
}

/// What a guest is told if somebody uses this key. None if there is no such key on a Mac.
pub fn usage(key: KeyCode, command: CommandKey) -> Option<u8> {
    let key = stand_in(key, command);
    let find = |keys: &[KeyCode], first| {
        let position = keys.iter().position(|known| *known == key)?;
        Some(first + position as u8)
    };
    match key {
        Fn => None,
        NumpadEqual => Some(0x67),
        F13 => Some(0x68),
        F14 => Some(0x69),
        F15 => Some(0x6a),
        _ => find(&FROM_A, 0x04).or_else(|| find(&MODIFIERS, 0xe0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_the_numbers_of_the_usage_tables() {
        for (key, number) in [
            (KeyA, 0x04),
            (KeyZ, 0x1d),
            (Digit1, 0x1e),
            (Digit0, 0x27),
            (Enter, 0x28),
            (Space, 0x2c),
            (Backslash, 0x31),
            (Semicolon, 0x33),
            (CapsLock, 0x39),
            (F1, 0x3a),
            (F12, 0x45),
            (PrintScreen, 0x46),
            (Delete, 0x4c),
            (ArrowUp, 0x52),
            (NumLock, 0x53),
            (Numpad1, 0x59),
            (Numpad0, 0x62),
            (IntlBackslash, 0x64),
            (ControlLeft, 0xe0),
            (SuperRight, 0xe7),
        ] {
            assert_eq!(usage(key, CommandKey::Windows), Some(number), "{key:?}");
        }
        assert_eq!(usage(Fn, CommandKey::Windows), None);
        assert_eq!(usage(Convert, CommandKey::Windows), None);
    }

    const CONTROL: u8 = 0xe0;
    const OPTION: u8 = 0xe2;
    const COMMAND: u8 = 0xe3;
    const RIGHT_CONTROL: u8 = 0xe4;
    const RIGHT_OPTION: u8 = 0xe6;
    const RIGHT_COMMAND: u8 = 0xe7;

    #[test]
    fn each_choice_has_a_command_key_and_all_others_of_a_mac() {
        let keys = [ControlLeft, SuperLeft, AltLeft, SuperRight, ControlRight];
        for (command, expected) in [
            (
                CommandKey::Windows,
                [CONTROL, COMMAND, OPTION, RIGHT_COMMAND, RIGHT_CONTROL],
            ),
            (
                CommandKey::RightControl,
                [CONTROL, COMMAND, OPTION, RIGHT_COMMAND, COMMAND],
            ),
            // From the left as on a Mac: Control, Option, Command
            (
                CommandKey::Alt,
                [CONTROL, OPTION, COMMAND, RIGHT_OPTION, RIGHT_CONTROL],
            ),
        ] {
            let own = keys.map(|key| usage(key, command).unwrap());
            assert_eq!(own, expected, "{command:?}");
            // Nothing else changes.
            for key in FROM_A.into_iter().chain([ShiftLeft, ShiftRight]) {
                assert_eq!(usage(key, command), usage(key, CommandKey::Windows));
            }
        }
    }

    /// On a German Mac, Option writes these with the keys in these places: "@" with L, and the
    /// brackets with 5 to 9. On other keyboards, Alt Gr is Option.
    #[test]
    fn alt_gr_writes_signs_with_every_choice() {
        for command in CommandKey::ALL {
            assert_eq!(usage(AltRight, command), Some(RIGHT_OPTION), "{command:?}");
            for (key, number) in [
                (KeyL, 0x0f),
                (Digit5, 0x22),
                (Digit6, 0x23),
                (Digit7, 0x24),
                (Digit8, 0x25),
                (Digit9, 0x26),
            ] {
                assert_eq!(usage(key, command), Some(number), "{command:?}, {key:?}");
            }
        }
    }
}
