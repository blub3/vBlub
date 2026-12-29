//! The keys that vBlub keeps for itself while a machine has the keyboard.
//! Everything that names them or looks for them asks here.
//!
//! One combination can contain the other, as the usual ones do. The shorter one
//! then counts when its keys are let go, or when a key comes that belongs to
//! neither. So nobody can press something that takes the way back away.

use crate::model::Model;
use std::{collections::BTreeSet, fmt};
use vblub_manager::Shortcuts as Written;
use winit::keyboard::{KeyCode, ModifiersState};

/// Keys that write nothing, or always the same: their place, the name in files,
/// and the one for people. Enter comes twice.
#[rustfmt::skip]
const NAMED: [(KeyCode, &str, &str); 54] = [
    (KeyCode::Enter, "return", "Return"),
    (KeyCode::NumpadEnter, "return", "Return"),
    (KeyCode::Escape, "escape", "Escape"),
    (KeyCode::Tab, "tab", "Tab"),
    (KeyCode::Space, "space", "Space"),
    (KeyCode::Backspace, "backspace", "Backspace"),
    (KeyCode::Delete, "delete", "Forward Delete"),
    (KeyCode::Insert, "insert", "Insert"),
    (KeyCode::Home, "home", "Home"),
    (KeyCode::End, "end", "End"),
    (KeyCode::PageUp, "page-up", "Page Up"),
    (KeyCode::PageDown, "page-down", "Page Down"),
    (KeyCode::ArrowLeft, "left", "Left Arrow"),
    (KeyCode::ArrowRight, "right", "Right Arrow"),
    (KeyCode::ArrowUp, "up", "Up Arrow"),
    (KeyCode::ArrowDown, "down", "Down Arrow"),
    (KeyCode::F1, "f1", "F1"), (KeyCode::F2, "f2", "F2"), (KeyCode::F3, "f3", "F3"),
    (KeyCode::F4, "f4", "F4"), (KeyCode::F5, "f5", "F5"), (KeyCode::F6, "f6", "F6"),
    (KeyCode::F7, "f7", "F7"), (KeyCode::F8, "f8", "F8"), (KeyCode::F9, "f9", "F9"),
    (KeyCode::F10, "f10", "F10"), (KeyCode::F11, "f11", "F11"), (KeyCode::F12, "f12", "F12"),
    (KeyCode::F13, "f13", "F13"), (KeyCode::F14, "f14", "F14"), (KeyCode::F15, "f15", "F15"),
    (KeyCode::F16, "f16", "F16"), (KeyCode::F17, "f17", "F17"), (KeyCode::F18, "f18", "F18"),
    (KeyCode::F19, "f19", "F19"),
    (KeyCode::PrintScreen, "print-screen", "Print Screen"),
    (KeyCode::Pause, "pause", "Pause"),
    (KeyCode::ContextMenu, "menu", "Menu"),
    (KeyCode::Numpad0, "numpad-0", "Numpad 0"), (KeyCode::Numpad1, "numpad-1", "Numpad 1"),
    (KeyCode::Numpad2, "numpad-2", "Numpad 2"), (KeyCode::Numpad3, "numpad-3", "Numpad 3"),
    (KeyCode::Numpad4, "numpad-4", "Numpad 4"), (KeyCode::Numpad5, "numpad-5", "Numpad 5"),
    (KeyCode::Numpad6, "numpad-6", "Numpad 6"), (KeyCode::Numpad7, "numpad-7", "Numpad 7"),
    (KeyCode::Numpad8, "numpad-8", "Numpad 8"), (KeyCode::Numpad9, "numpad-9", "Numpad 9"),
    (KeyCode::NumpadAdd, "numpad-plus", "Numpad +"),
    (KeyCode::NumpadSubtract, "numpad-minus", "Numpad -"),
    (KeyCode::NumpadMultiply, "numpad-times", "Numpad *"),
    (KeyCode::NumpadDivide, "numpad-divide", "Numpad /"),
    (KeyCode::NumpadDecimal, "numpad-point", "Numpad ."),
    (KeyCode::NumpadEqual, "numpad-equal", "Numpad ="),
];

const CONTROL: &str = "control";
const ALT: &str = "alt";
const SHIFT: &str = "shift";
const COMMAND: &str = "command";
/// In files, because the sign itself is between the keys
const PLUS: &str = "plus";

/// In the order in which people name them. Left and right are the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Control,
    /// Option on a Mac
    Alt,
    Shift,
    /// The Windows key on other keyboards
    Command,
    /// By its name in files
    Named(&'static str),
    /// What it writes without other keys
    Sign(char),
}

impl Key {
    /// `sign` is what the key writes without others on this keyboard. None if
    /// vBlub does not know the key.
    pub fn new(place: KeyCode, sign: Option<&str>) -> Option<Self> {
        if let Some((_, name, _)) = NAMED.iter().find(|(own, ..)| *own == place) {
            return Some(Self::Named(name));
        }
        let mut signs = sign?.chars().flat_map(char::to_lowercase);
        let sign = signs.next()?;
        let is_one = signs.next().is_none() && !sign.is_control() && !sign.is_whitespace();
        is_one.then_some(Self::Sign(sign))
    }

    pub fn is_modifier(self) -> bool {
        self <= Self::Command
    }

    /// Whether it writes something
    fn is_typed(self) -> bool {
        match self {
            Self::Sign(_) => true,
            Self::Named(name) => name == "space" || name.starts_with("numpad-"),
            _ => false,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            CONTROL => Self::Control,
            ALT => Self::Alt,
            SHIFT => Self::Shift,
            COMMAND => Self::Command,
            PLUS => Self::Sign('+'),
            _ => {
                if let Some((_, name, _)) = NAMED.iter().find(|(_, name, _)| *name == text) {
                    return Some(Self::Named(name));
                }
                // No place that could have it
                return Self::new(KeyCode::Fn, Some(text)).filter(|_| text.chars().count() == 1);
            }
        })
    }

    fn write(self) -> String {
        match self {
            Self::Control => CONTROL.into(),
            Self::Alt => ALT.into(),
            Self::Shift => SHIFT.into(),
            Self::Command => COMMAND.into(),
            Self::Named(name) => name.into(),
            Self::Sign('+') => PLUS.into(),
            Self::Sign(sign) => sign.into(),
        }
    }
}

/// As people of this system know them
impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let is_mac = cfg!(target_os = "macos");
        f.write_str(match self {
            Self::Control => "Control",
            Self::Alt if is_mac => "Option",
            Self::Alt => "Alt",
            Self::Shift => "Shift",
            Self::Command if is_mac => "Command",
            // Also on Linux, where only desktops call it Super
            Self::Command => "Windows",
            Self::Named("backspace") if is_mac => "Delete",
            Self::Named("delete") if !is_mac => "Delete",
            Self::Named(own) => {
                let known = NAMED.iter().find(|(_, name, _)| name == own);
                known.map_or(*own, |(_, _, label)| *label)
            }
            Self::Sign(sign) => return write!(f, "{}", sign.to_uppercase()),
        })
    }
}

fn join(keys: &BTreeSet<Key>, name: impl Fn(&Key) -> String) -> String {
    keys.iter().map(name).collect::<Vec<_>>().join("+")
}

/// Keys that are pressed together
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut(BTreeSet<Key>);

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&join(&self.0, Key::to_string))
    }
}

/// Combinations that programs do not get, or that mean something to everybody.
/// Those that people change in the settings of their system cannot be known.
#[cfg(target_os = "macos")]
const KEPT: &[&str] = &[
    "command+q",
    "shift+command+q",
    "control+command+q",
    "alt+shift+command+q",
    "command+tab",
    "shift+command+tab",
    "command+space",
    "alt+command+space",
    "control+command+space",
    "control+space",
    "alt+command+escape",
    "shift+command+3",
    "shift+command+4",
    "shift+command+5",
    "control+up",
    "control+down",
    "control+left",
    "control+right",
    "command+f5",
];
#[cfg(windows)]
const KEPT: &[&str] = &[
    "control+alt+delete",
    "control+alt+tab",
    "alt+tab",
    "alt+shift+tab",
    "alt+escape",
    "alt+space",
    "alt+f4",
    "control+escape",
    "control+shift+escape",
    "command+tab",
    "command+space",
    "command+l",
    "command+d",
    "command+e",
    "command+r",
    "command+i",
    "command+s",
    "command+x",
    "command+a",
    "command+v",
    "command+m",
    "command+p",
    "command+up",
    "command+down",
    "command+left",
    "command+right",
    "shift+command+s",
];
/// Most of them are those of Cinnamon as it is delivered, from the lists of its settings.
#[cfg(not(any(target_os = "macos", windows)))]
const KEPT: &[&str] = &[
    "control+alt+delete",
    "control+alt+backspace",
    "control+alt+end",
    "control+alt+escape",
    "control+alt+l",
    "control+alt+t",
    "control+alt+tab",
    "control+alt+up",
    "control+alt+down",
    "control+alt+left",
    "control+alt+right",
    "control+alt+f1",
    "control+alt+f2",
    "control+alt+f3",
    "control+alt+f4",
    "control+alt+f5",
    "control+alt+f6",
    "control+alt+f7",
    "control+alt+f8",
    "control+alt+f9",
    "control+alt+f10",
    "control+alt+f11",
    "control+alt+f12",
    "control+print-screen",
    "control+shift+print-screen",
    "control+alt+print-screen",
    "alt+print-screen",
    "alt+tab",
    "alt+shift+tab",
    "alt+`",
    "alt+shift+`",
    "alt+space",
    "alt+f1",
    "alt+f2",
    "alt+f4",
    "alt+f5",
    "alt+f7",
    "alt+f8",
    "alt+f10",
    "command+d",
    "command+e",
    "command+l",
    "command+o",
    "command+p",
    "command+s",
    "command+space",
    "command+tab",
    "command+escape",
    "command+up",
    "command+down",
    "command+left",
    "command+right",
    "shift+command+space",
    "shift+command+up",
    "shift+command+down",
    "shift+command+left",
    "shift+command+right",
    "alt+command+s",
    "alt+command+0",
    "alt+command+-",
    "alt+command+=",
];

impl Shortcut {
    fn parse(text: &str) -> Option<Self> {
        let keys: Option<BTreeSet<_>> = text.split('+').map(Key::parse).collect();
        keys.map(Self)
    }

    fn write(&self) -> String {
        join(&self.0, |key| key.write())
    }

    /// Whether the system acts on it, so that vBlub never gets it
    pub fn is_kept(&self) -> bool {
        let modifiers = |keys: &BTreeSet<Key>| -> Vec<Key> {
            keys.iter()
                .copied()
                .filter(|key| key.is_modifier())
                .collect()
        };
        // A further key does not help, because the system acts before it.
        KEPT.iter().any(|kept| {
            let kept = Self::parse(kept).expect("known names").0;
            modifiers(&kept) == modifiers(&self.0) && kept.is_subset(&self.0)
        })
    }

    /// Why nobody can choose it
    fn check(&self) -> Result<(), String> {
        self.check_keys()?;
        if self.is_kept() {
            return Err(if cfg!(target_os = "macos") {
                format!("{self} belongs to macOS.")
            } else if cfg!(windows) {
                format!("{self} belongs to Windows.")
            } else {
                format!("Your desktop keeps {self} for itself.")
            });
        }
        Ok(())
    }

    /// Why these keys can be no shortcut on any system
    fn check_keys(&self) -> Result<(), String> {
        let keys = &self.0;
        if keys.len() < 2 {
            return Err("One key alone is not enough. Press two or three together.".into());
        }
        if keys.len() > 3 {
            return Err("These are more than three keys.".into());
        }
        if !keys.iter().any(|key| key.is_modifier()) {
            return Err(format!(
                "One of the keys must be Control, {}, Shift or {}.",
                Key::Alt,
                Key::Command
            ));
        }
        let mut others = keys.iter().filter(|key| **key != Key::Shift);
        if others.all(|key| key.is_typed()) {
            return Err(format!("{self} is needed for typing."));
        }
        Ok(())
    }
}

/// What a combination is for
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Gives keyboard and mouse back, and shows or hides the bar of the full
    /// screen.
    Release,
    /// Into full screen and out of it
    FullScreen,
    /// To the next machine that runs
    NextMachine,
}

impl Purpose {
    pub const ALL: [Self; 3] = [Self::Release, Self::FullScreen, Self::NextMachine];

    pub fn label(self) -> &'static str {
        match self {
            Self::Release => "Give back keyboard and mouse",
            Self::FullScreen => "Full screen",
            Self::NextMachine => "Next running machine",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcuts {
    pub release: Shortcut,
    pub full_screen: Shortcut,
    pub next_machine: Shortcut,
}

impl Default for Shortcuts {
    fn default() -> Self {
        let [control, alt] = [Key::Control, Key::Alt];
        Self {
            release: Shortcut([control, alt].into()),
            full_screen: Shortcut([control, alt, Key::Named("return")].into()),
            next_machine: Shortcut([control, alt, Key::Sign('n')].into()),
        }
    }
}

impl Shortcuts {
    /// None if somebody has written something that cannot be used. One that the system
    /// keeps stays, because the list of those grows, and people can change their system.
    pub fn read(written: &Written) -> Option<Self> {
        let mut own = Self::default();
        for (text, place) in [
            (&written.release, &mut own.release),
            (&written.full_screen, &mut own.full_screen),
            (&written.next_machine, &mut own.next_machine),
        ] {
            if let Some(text) = text {
                *place = Shortcut::parse(text).filter(|new| new.check_keys().is_ok())?;
            }
        }
        let all: BTreeSet<_> = Purpose::ALL.iter().map(|it| &own.get(*it).0).collect();
        let are_different = all.len() == Purpose::ALL.len();
        are_different.then_some(own)
    }

    /// Without the usual ones
    pub fn write(&self) -> Written {
        let usual = Self::default();
        let write = |own: &Shortcut, usual: &Shortcut| (own != usual).then(|| own.write());
        Written {
            release: write(&self.release, &usual.release),
            full_screen: write(&self.full_screen, &usual.full_screen),
            next_machine: write(&self.next_machine, &usual.next_machine),
        }
    }

    pub fn get(&self, purpose: Purpose) -> &Shortcut {
        match purpose {
            Purpose::Release => &self.release,
            Purpose::FullScreen => &self.full_screen,
            Purpose::NextMachine => &self.next_machine,
        }
    }

    fn change(&self, purpose: Purpose, new: Shortcut) -> Result<Self, String> {
        new.check()?;
        for other in Purpose::ALL {
            if other != purpose && *self.get(other) == new {
                return Err(format!("{new} is already for “{}”.", other.label()));
            }
        }
        let mut all = self.clone();
        match purpose {
            Purpose::Release => all.release = new,
            Purpose::FullScreen => all.full_screen = new,
            Purpose::NextMachine => all.next_machine = new,
        }
        Ok(all)
    }

    /// The longest one that these keys are, if the last key belongs to it
    fn find(&self, held: &BTreeSet<Key>, last: &BTreeSet<Key>) -> Option<Purpose> {
        let is_it = |purpose: &Purpose| {
            let keys = &self.get(*purpose).0;
            keys.is_subset(held) && !keys.is_disjoint(last)
        };
        let found = Purpose::ALL.into_iter().filter(is_it);
        found.max_by_key(|purpose| self.get(*purpose).0.len())
    }

    /// Whether another one begins with it
    fn is_part(&self, purpose: Purpose) -> bool {
        let keys = &self.get(purpose).0;
        let mut others = Purpose::ALL.into_iter().filter(|other| *other != purpose);
        others.any(|other| keys.is_subset(&self.get(other).0))
    }
}

/// Somebody presses the keys that they want from now on.
#[derive(Clone, Debug)]
pub struct Listening {
    pub purpose: Purpose,
    /// Those of the last combination, also while they are let go
    pressed: BTreeSet<Key>,
    has_unknown: bool,
    /// Why vBlub cannot use the last ones
    pub problem: Option<String>,
}

impl Listening {
    pub fn new(purpose: Purpose) -> Self {
        Self {
            purpose,
            pressed: BTreeSet::new(),
            has_unknown: false,
            problem: None,
        }
    }

    /// What is held now, for people
    pub fn keys(&self) -> Option<String> {
        (!self.pressed.is_empty()).then(|| join(&self.pressed, Key::to_string))
    }
}

/// The keys of this computer that are down
#[derive(Debug, Default)]
pub struct Keys {
    modifiers: ModifiersState,
    /// None if vBlub does not know the key
    others: Vec<(KeyCode, Option<Key>)>,
    /// One that counts when its keys are let go
    waiting: Option<Purpose>,
}

/// What follows from a key
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// Somebody chooses new keys, so nobody else gets this one.
    Heard,
    /// They are chosen.
    Chosen(Shortcuts),
    Pressed(Purpose),
}

pub fn is_modifier(place: KeyCode) -> bool {
    use KeyCode::*;
    matches!(
        place,
        ControlLeft
            | ControlRight
            | AltLeft
            | AltRight
            | ShiftLeft
            | ShiftRight
            | SuperLeft
            | SuperRight
    )
}

impl Keys {
    fn held(&self) -> BTreeSet<Key> {
        let modifiers = [
            (ModifiersState::CONTROL, Key::Control),
            (ModifiersState::ALT, Key::Alt),
            (ModifiersState::SHIFT, Key::Shift),
            (ModifiersState::SUPER, Key::Command),
        ];
        let modifiers = modifiers.into_iter();
        let modifiers = modifiers.filter(|(one, _)| self.modifiers.contains(*one));
        let others = self.others.iter().filter_map(|(_, key)| *key);
        modifiers.map(|(_, key)| key).chain(others).collect()
    }

    pub fn change_modifiers(&mut self, model: &mut Model, new: ModifiersState) -> Outcome {
        let before = self.held();
        self.modifiers = new;
        self.look(model, &before)
    }

    /// Not for those that are modifiers, and not for repetitions
    pub fn change(
        &mut self,
        model: &mut Model,
        place: KeyCode,
        key: Option<Key>,
        pressed: bool,
    ) -> Outcome {
        let before = self.held();
        self.others.retain(|(own, _)| *own != place);
        if pressed {
            self.others.push((place, key));
        }
        self.look(model, &before)
    }

    /// Another window is in front, and gets what happens to the keys.
    pub fn forget(&mut self, model: &mut Model) {
        self.others.clear();
        self.waiting = None;
        model.listening = None;
    }

    /// While the window becomes full or small again, the system may keep to
    /// itself that a key goes up. It must not count as held from then on.
    pub fn forget_others(&mut self) {
        self.others.clear();
    }

    fn look(&mut self, model: &mut Model, before: &BTreeSet<Key>) -> Outcome {
        let held = self.held();
        let new: BTreeSet<_> = held.difference(before).copied().collect();
        if model.listening.is_some() {
            self.waiting = None;
            return self.listen(model, held, &new);
        }
        let shortcuts = model.shortcuts();
        if !new.is_empty() {
            let waited = self.waiting.take();
            let found = shortcuts.find(&held, &new);
            if let Some(purpose) = found.filter(|purpose| shortcuts.is_part(*purpose)) {
                self.waiting = Some(purpose);
                return Outcome::Nothing;
            }
            return found.or(waited).map_or(Outcome::Nothing, Outcome::Pressed);
        }
        let is_over = |purpose: &mut Purpose| !shortcuts.get(*purpose).0.is_subset(&held);
        let over = self.waiting.take_if(is_over);
        over.map_or(Outcome::Nothing, Outcome::Pressed)
    }

    fn listen(&self, model: &mut Model, held: BTreeSet<Key>, new: &BTreeSet<Key>) -> Outcome {
        let shortcuts = model.shortcuts();
        let Some(listening) = &mut model.listening else {
            return Outcome::Nothing;
        };
        if self.others.iter().any(|(_, key)| key.is_none()) {
            listening.has_unknown = true;
        }
        if !new.is_empty() {
            listening.problem = None;
            listening.pressed = held;
            return Outcome::Heard;
        }
        if !held.is_empty() || !self.others.is_empty() {
            return Outcome::Heard;
        }
        // All of them are up.
        let pressed = std::mem::take(&mut listening.pressed);
        if std::mem::take(&mut listening.has_unknown) {
            listening.problem = Some("vBlub does not know one of these keys.".into());
            return Outcome::Heard;
        }
        if pressed.is_empty() {
            return Outcome::Heard;
        }
        if pressed == [Key::Named("escape")].into() {
            model.listening = None;
            return Outcome::Heard;
        }
        match shortcuts.change(listening.purpose, Shortcut(pressed)) {
            Ok(shortcuts) => {
                model.listening = None;
                Outcome::Chosen(shortcuts)
            }
            Err(problem) => {
                listening.problem = Some(problem);
                Outcome::Heard
            }
        }
    }
}

impl Model {
    /// The usual ones if vBlub does not understand those in its file
    pub fn shortcuts(&self) -> Shortcuts {
        Shortcuts::read(&self.preferences.shortcuts).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyCode::*;

    const NONE: ModifiersState = ModifiersState::empty();
    const CONTROL: ModifiersState = ModifiersState::CONTROL;
    const ALT: ModifiersState = ModifiersState::ALT;
    const SHIFT: ModifiersState = ModifiersState::SHIFT;
    const SUPER: ModifiersState = ModifiersState::SUPER;

    /// Presses the modifiers one after the other, then the keys, and lets go.
    /// Returns what followed.
    fn press(
        keys: &mut Keys,
        model: &mut Model,
        modifiers: ModifiersState,
        others: &[KeyCode],
    ) -> Vec<Outcome> {
        let sign = |place| {
            Key::new(place, format!("{place:?}").strip_prefix("Key"))
                .or(Key::new(place, format!("{place:?}").strip_prefix("Digit")))
        };
        let mut all = vec![];
        let mut now = NONE;
        for one in modifiers.iter() {
            now |= one;
            all.push(keys.change_modifiers(model, now));
        }
        for place in others {
            all.push(keys.change(model, *place, sign(*place), true));
        }
        for place in others {
            all.push(keys.change(model, *place, sign(*place), false));
        }
        for one in modifiers.iter() {
            now -= one;
            all.push(keys.change_modifiers(model, now));
        }
        all.retain(|one| !matches!(one, Outcome::Nothing | Outcome::Heard));
        all
    }

    fn choose(
        purpose: Purpose,
        modifiers: ModifiersState,
        others: &[KeyCode],
    ) -> Result<String, String> {
        let mut model = Model {
            listening: Some(Listening::new(purpose)),
            ..Model::default()
        };
        match &press(&mut Keys::default(), &mut model, modifiers, others)[..] {
            [Outcome::Chosen(new)] => {
                assert!(model.listening.is_none());
                assert_eq!(Shortcuts::read(&new.write()).as_ref(), Some(new));
                Ok(new.get(purpose).write())
            }
            [] => Err(model.listening.unwrap().problem.unwrap()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn two_or_three_keys_can_be_chosen() {
        let release = |modifiers, others: &[_]| choose(Purpose::Release, modifiers, others);
        let full = |modifiers, others: &[_]| choose(Purpose::FullScreen, modifiers, others);
        assert_eq!(release(CONTROL | SHIFT, &[]).unwrap(), "control+shift");
        assert_eq!(release(CONTROL, &[F12]).unwrap(), "control+f12");
        assert_eq!(full(CONTROL | SHIFT, &[KeyF]).unwrap(), "control+shift+f");
        assert_eq!(full(ALT, &[KeyF, KeyB]).unwrap(), "alt+b+f");
        assert_eq!(full(SHIFT, &[F5]).unwrap(), "shift+f5");
        assert_eq!(
            full(CONTROL | ALT | SHIFT, &[]).unwrap(),
            "control+alt+shift"
        );
        assert_eq!(
            full(CONTROL | ALT, &[NumpadEnter]).unwrap(),
            "control+alt+return"
        );
    }

    #[test]
    fn refusals_say_why() {
        let own = Purpose::FullScreen;
        for (modifiers, others, problem) in [
            (NONE, &[KeyF][..], "One key alone"),
            (CONTROL, &[], "One key alone"),
            (NONE, &[Escape, KeyA], "One of the keys must be"),
            (CONTROL | ALT | SHIFT, &[KeyA], "more than three"),
            (SHIFT, &[KeyA], "typing"),
            (SHIFT, &[Digit3], "typing"),
            (SHIFT, &[Space, KeyA], "typing"),
            (
                CONTROL | ALT,
                &[],
                "already for “Give back keyboard and mouse”",
            ),
            (CONTROL, &[CapsLock], "does not know"),
        ] {
            let refused = choose(own, modifiers, others).unwrap_err();
            assert!(refused.contains(problem), "{refused}");
        }
        let taken = choose(Purpose::Release, CONTROL | ALT, &[Enter]).unwrap_err();
        assert!(taken.contains("already for “Full screen”"), "{taken}");
        let kept = if cfg!(target_os = "macos") {
            (SUPER, vec![KeyQ, KeyX])
        } else {
            (ALT, vec![Tab])
        };
        for others in [&kept.1[..1], &kept.1] {
            let refused = choose(own, kept.0, others).unwrap_err();
            let expected = match cfg!(target_os = "linux") {
                true => "Your desktop keeps Alt+Tab for itself.",
                false => "belongs to",
            };
            assert!(refused.contains(expected), "{refused}");
        }
        // Each of them has only names that vBlub knows, and none is a usual one.
        let usual = Shortcuts::default();
        for own in [usual.release, usual.full_screen, usual.next_machine] {
            assert_eq!(own.check(), Ok(()));
        }
    }

    /// So that nobody loses one when vBlub learns more of them
    #[test]
    fn one_that_the_system_keeps_stays_if_it_was_there() {
        let kept = KEPT.iter().map(|text| Shortcut::parse(text).unwrap());
        // Only those that somebody could have chosen without this rule
        let all: Vec<_> = kept.filter(|own| own.check_keys().is_ok()).collect();
        assert!(!all.is_empty());
        for own in all {
            assert!(own.check().is_err(), "{own}");
            let written = Written {
                full_screen: Some(own.write()),
                ..Shortcuts::default().write()
            };
            let read = Shortcuts::read(&written).unwrap();
            assert_eq!(read.full_screen, own);
            // Another one can be changed beside it.
            let new = Shortcut::parse("control+g").unwrap();
            assert!(read.change(Purpose::Release, new).is_ok());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cinnamon_gets_its_keys() {
        for (text, is_kept) in [
            ("command+s", true),
            ("command+o", true),
            ("command+p", true),
            ("command+up", true),
            ("control+alt+end", true),
            // The desktop acts before the third key.
            ("command+s+x", true),
            ("command+j", false),
            ("shift+command+s", false),
            ("control+s", false),
        ] {
            let own = Shortcut::parse(text).unwrap();
            assert_eq!(own.is_kept(), is_kept, "{own}");
            assert_eq!(own.check().is_err(), is_kept, "{own}");
        }
    }

    #[test]
    fn escape_ends_listening_without_a_change() {
        let mut model = Model {
            listening: Some(Listening::new(Purpose::Release)),
            ..Model::default()
        };
        let mut keys = Keys::default();
        // The key that pressed the button is still down.
        keys.others.push((Enter, Some(Key::Named("return"))));
        assert_eq!(keys.change(&mut model, Enter, None, false), Outcome::Heard);
        assert_eq!(press(&mut keys, &mut model, SHIFT, &[KeyA]), []);
        assert!(model.listening.as_ref().unwrap().problem.is_some());
        // While they are held, they are shown.
        keys.change_modifiers(&mut model, CONTROL);
        let listening = model.listening.as_ref().unwrap();
        assert_eq!(listening.keys().as_deref(), Some("Control"));
        assert_eq!(listening.problem, None);
        keys.change_modifiers(&mut model, NONE);
        assert_eq!(press(&mut keys, &mut model, NONE, &[Escape]), []);
        assert!(model.listening.is_none());
    }

    #[test]
    fn shorter_one_waits_for_the_longer_one() {
        let mut model = Model::default();
        let mut keys = Keys::default();
        let mut test = |modifiers, others: &[_]| press(&mut keys, &mut model, modifiers, others);
        let release = || vec![Outcome::Pressed(Purpose::Release)];
        let full = || vec![Outcome::Pressed(Purpose::FullScreen)];
        assert_eq!(test(CONTROL | ALT, &[]), release());
        assert_eq!(test(CONTROL | ALT, &[Enter]), full());
        assert_eq!(test(CONTROL, &[Enter]), []);
        // Something else, which must not take the way back away
        assert_eq!(test(CONTROL | ALT, &[KeyX]), release());
        assert_eq!(test(CONTROL | ALT | SHIFT, &[]), release());

        // Return first: it completes nothing any more.
        let mut now = |modifiers| keys.change_modifiers(&mut model, modifiers);
        assert_eq!(now(CONTROL), Outcome::Nothing);
        assert_eq!(now(CONTROL | ALT), Outcome::Nothing);
        assert_eq!(now(CONTROL), Outcome::Pressed(Purpose::Release));
        assert_eq!(now(NONE), Outcome::Nothing);
    }

    #[test]
    fn own_ones_count_at_once_if_none_contains_the_other() {
        let mut model = Model::default();
        model.preferences.shortcuts = Written {
            release: Some("control+g".into()),
            full_screen: Some("shift+f5".into()),
            next_machine: None,
        };
        let mut keys = Keys::default();
        let release = Outcome::Pressed(Purpose::Release);
        assert_eq!(press(&mut keys, &mut model, CONTROL | ALT, &[]), []);
        keys.change_modifiers(&mut model, CONTROL);
        let key = Some(Key::Sign('g'));
        assert_eq!(keys.change(&mut model, KeyG, key, true), release);
        assert_eq!(keys.change(&mut model, KeyG, key, false), Outcome::Nothing);
        // A key whose end nobody heard of does not matter.
        keys.others.push((KeyL, Some(Key::Sign('l'))));
        assert_eq!(keys.change(&mut model, KeyG, key, true), release);
    }

    #[test]
    fn what_nobody_understands_is_not_used() {
        let read = |release: Option<&str>, full_screen: Option<&str>| {
            Shortcuts::read(&Written {
                release: release.map(String::from),
                full_screen: full_screen.map(String::from),
                next_machine: None,
            })
        };
        assert_eq!(read(None, None), Some(Shortcuts::default()));
        let own = read(Some("control+plus"), Some("alt+shift+ü")).unwrap();
        assert_eq!(own.release.0, [Key::Control, Key::Sign('+')].into());
        assert_eq!(own.write().full_screen.as_deref(), Some("alt+shift+ü"));
        for damaged in [
            "",
            "+",
            "control",
            "control+",
            "Control+Alt",
            "control+teapot",
            "shift+a",
            "a+b",
            "control+alt+shift+a",
            "control+alt+return",
            "control+alt+n",
        ] {
            assert_eq!(read(Some(damaged), None), None, "{damaged}");
        }
    }

    #[test]
    fn names_are_those_of_the_system() {
        let all = Shortcut::parse("command+alt+page-up").unwrap().to_string();
        let expected = if cfg!(target_os = "macos") {
            "Option+Command+Page Up"
        } else {
            "Alt+Windows+Page Up"
        };
        assert_eq!(all, expected);
        for kept in KEPT {
            assert!(Shortcut::parse(kept).unwrap().is_kept(), "{kept}");
        }
    }
}
