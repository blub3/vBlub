//! Reads the game controllers of this computer, and says which keys they press.

use gilrs::{Axis, Button, EventType, GilrsBuilder};
use std::{collections::BTreeSet, thread};
use vblub_control::Pad;

/// In the order in which the guest counts them
const BUTTONS: [Button; Pad::BUTTONS as usize] = [
    Button::South,
    Button::East,
    Button::West,
    Button::North,
    Button::LeftTrigger,
    Button::RightTrigger,
    Button::LeftTrigger2,
    Button::RightTrigger2,
    Button::Select,
    Button::Start,
    Button::LeftThumb,
    Button::RightThumb,
];

/// The keys for the first buttons, as numbers of the USB usage tables: Space,
/// Option, Command, Shift, Tab, Control, Z, X, Escape, Return
const KEYS: [u8; 10] = [0x2c, 0xe2, 0xe3, 0xe1, 0x2b, 0xe0, 0x1d, 0x1b, 0x29, 0x28];
const UP: u8 = 0x52;
const RIGHT: u8 = 0x4f;
const DOWN: u8 = 0x51;
const LEFT: u8 = 0x50;

/// Tells `tell` whenever something changes on the controller that was used last,
/// until it returns false. If there is no way to controllers on this computer,
/// nothing happens.
pub fn watch(tell: impl Fn(Pad) -> bool + Send + 'static) {
    let watch = move || {
        // Without the thread for shaking, which nobody uses
        let builder = GilrsBuilder::new().with_force_feedback(false);
        let Ok(mut controllers) = builder.build() else {
            return;
        };
        let mut last = Pad::default();
        while let Some(event) = controllers.next_event_blocking(None) {
            let pad = match event.event {
                EventType::Disconnected => Pad::default(),
                _ => {
                    let used = controllers.gamepad(event.id);
                    pad(|axis| used.value(axis), |button| used.is_pressed(button))
                }
            };
            if pad != last {
                last = pad;
                if !tell(pad) {
                    return;
                }
            }
        }
    };
    // Without it, controllers do nothing.
    _ = thread::Builder::new()
        .name("controllers".into())
        .spawn(watch);
}

/// `value` goes from -1 to 1, to the right and up.
fn pad(value: impl Fn(Axis) -> f32, is_pressed: impl Fn(Button) -> bool) -> Pad {
    let place = |axis, sign: f32| {
        let value = (value(axis) * sign).clamp(-1.0, 1.0);
        // 0 and 255 at the ends, 128 in the middle
        (128.0 + value * if value < 0.0 { 128.0 } else { 127.0 }).round() as u8
    };
    let way = |more, less| i8::from(is_pressed(more)) - i8::from(is_pressed(less));
    let right = way(Button::DPadRight, Button::DPadLeft);
    let down = way(Button::DPadDown, Button::DPadUp);
    let bits = BUTTONS.iter().enumerate();
    Pad {
        sticks: [
            place(Axis::LeftStickX, 1.0),
            place(Axis::LeftStickY, -1.0),
            place(Axis::RightStickX, 1.0),
            place(Axis::RightStickY, -1.0),
        ],
        cross: match (right, down) {
            (0, -1) => Some(0),
            (1, -1) => Some(1),
            (1, 0) => Some(2),
            (1, 1) => Some(3),
            (0, 1) => Some(4),
            (-1, 1) => Some(5),
            (-1, 0) => Some(6),
            (-1, -1) => Some(7),
            _ => None,
        },
        buttons: bits.fold(0, |all, (bit, button)| {
            all | u16::from(is_pressed(*button)) << bit
        }),
    }
}

/// The keys that are held while the controller is like this
pub fn keys(pad: Pad) -> BTreeSet<u8> {
    let mut keys = BTreeSet::new();
    for (bit, key) in KEYS.into_iter().enumerate() {
        if pad.buttons >> bit & 1 != 0 {
            keys.insert(key);
        }
    }
    // Half of the way
    let [x, y, ..] = pad.sticks;
    for (value, less, more) in [(x, LEFT, RIGHT), (y, UP, DOWN)] {
        match value {
            0..=64 => _ = keys.insert(less),
            192.. => _ = keys.insert(more),
            _ => {}
        }
    }
    for (key, directions) in [
        (UP, [7, 0, 1]),
        (RIGHT, [1, 2, 3]),
        (DOWN, [3, 4, 5]),
        (LEFT, [5, 6, 7]),
    ] {
        if pad.cross.is_some_and(|cross| directions.contains(&cross)) {
            keys.insert(key);
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_becomes_a_pad() {
        assert_eq!(pad(|_| 0.0, |_| false), Pad::default());
        let value = |axis| match axis {
            Axis::LeftStickX => -1.0,
            Axis::LeftStickY => 1.0,
            Axis::RightStickX => 1.0,
            Axis::RightStickY => -2.0,
            _ => 0.0,
        };
        let held = [Button::South, Button::RightThumb, Button::DPadLeft];
        let all = pad(value, |button| held.contains(&button));
        // Up and left are the small numbers.
        let expected = Pad {
            sticks: [0, 0, 255, 255],
            cross: Some(6),
            buttons: 0x801,
        };
        assert_eq!(all, expected);
        // A cross that is broken or is pressed everywhere
        assert_eq!(pad(|_| 0.0, |button| button.is_dpad()).cross, None);
    }

    #[test]
    fn pad_presses_keys() {
        assert!(keys(Pad::default()).is_empty());
        let mut pad = Pad {
            sticks: [0, 128, 255, 255],
            cross: Some(1),
            buttons: 1 << 9,
        };
        // The cross and the stick can contradict each other.
        assert_eq!(keys(pad), BTreeSet::from([0x28, UP, RIGHT, LEFT]));
        pad.sticks[0] = 100;
        pad.cross = None;
        assert_eq!(keys(pad), BTreeSet::from([0x28]));
    }
}
