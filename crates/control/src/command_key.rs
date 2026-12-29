//! Which key of this computer is Command in a guest that somebody uses in a window.

use serde::{Deserialize, Serialize};

/// Only Macs have a Command key, so on other keyboards one of theirs is it. The desktop
/// takes some combinations for itself, and which ones depends on this key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CommandKey {
    /// Where winit and the tables of USB have it. On a Mac, this is Command itself.
    #[default]
    Windows,
    RightControl,
    /// Only the left one: the right one is Alt Gr on many keyboards, which writes "@" and
    /// brackets. The Windows keys are Option then, so the keys lie as on a Mac.
    Alt,
}

impl CommandKey {
    pub const ALL: [Self; 3] = [Self::Windows, Self::RightControl, Self::Alt];

    /// The name in files and on the command line
    pub fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::RightControl => "right-control",
            Self::Alt => "alt",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_the_same_in_files_and_on_the_command_line() {
        for key in CommandKey::ALL {
            assert_eq!(CommandKey::parse(key.name()), Some(key));
            let json = serde_json::to_string(&key).unwrap();
            assert_eq!(json, format!("\"{}\"", key.name()));
        }
        assert_eq!(CommandKey::parse("teapot"), None);
        assert_eq!(CommandKey::default(), CommandKey::Windows);
    }
}
