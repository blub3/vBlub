//! Settings of vBlub as a whole. They are in a file of their own, always in the
//! usual folder of the user, because they say where the machines are:
//!
//! ```text
//! vblub.json            the settings, as people can read them
//! vblub.json.lock       held while somebody changes them
//! vblub.json.old        one that could not be used, if somebody started again
//! ```
//!
//! A file that is damaged or from a newer version never stops anybody, and is
//! never replaced by itself.

use crate::{
    Library, ShareWriter,
    library::{cannot, free_place, rename, text},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use vblub_control::{CommandKey, files};

/// Raised with every new field and value, because an older program could not use
/// the file any more. Files of older versions can still be read.
const VERSION: u32 = 7;
/// More than these settings need
const MAX_FILE: u64 = 1 << 16;
const FILE: &str = "vblub.json";

fn yes() -> bool {
    true
}

fn is_yes(value: &bool) -> bool {
    *value
}

fn is_usual<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// What machines may do at all, whatever their own settings say. The manager
/// enforces it and rereads it while machines run, so a change counts at once.
/// Everything here is off until somebody allows it, and also if nobody can tell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Allowed {
    /// To open forwarded ports to the network at home
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub home_network: bool,
    /// To run without the sandbox, from the next start of each on. For finding
    /// faults, and if a new version of a system needs more than vBlub knows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_sandbox: bool,
}

/// The keys that the window keeps for itself, for example "control+alt+return".
/// None are the usual ones. Only the window knows which ones are possible.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Shortcuts {
    /// Gives keyboard and mouse back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_screen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_machine: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Preferences {
    /// The folder of the library, if it is not the usual one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machines: Option<String>,
    /// Where somebody keeps discs and ROMs. Only read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
    /// Whether to ask before the window closes and all machines are suspended
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_before_closing: bool,
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub shows_speed: bool,
    #[serde(default, skip_serializing_if = "is_usual")]
    pub allowed: Allowed,
    #[serde(default, skip_serializing_if = "is_usual")]
    pub shortcuts: Shortcuts,
    /// Which key of this computer is Command in the machines. Only the window needs it.
    #[serde(default, skip_serializing_if = "is_usual")]
    pub command_key: CommandKey,
    /// Whether machines also get the keys that the desktop keeps otherwise, as long as
    /// somebody uses them. Only on X11
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_whole_keyboard: bool,
    /// Whether the bar of the full screen is without its graphs
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub folds_graphs: bool,
    /// The machines that may write into their shared folder. Only the functions of
    /// [`PreferencesFile`] for that know what it means.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub share_writers: Vec<ShareWriter>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            machines: None,
            files: None,
            asks_before_closing: false,
            shows_speed: true,
            allowed: Allowed::default(),
            shortcuts: Shortcuts::default(),
            command_key: CommandKey::default(),
            takes_whole_keyboard: false,
            folds_graphs: false,
            share_writers: vec![],
        }
    }
}

#[derive(Serialize)]
struct Written<'a> {
    version: u32,
    #[serde(flatten)]
    preferences: &'a Preferences,
}

impl Preferences {
    fn check(&self) -> Result<(), String> {
        for path in [&self.machines, &self.files].into_iter().flatten() {
            if !Path::new(path).is_absolute() {
                return Err(format!("{path:?} is not a complete path"));
            }
        }
        Ok(())
    }

    fn to_json(&self) -> Vec<u8> {
        let written = Written {
            version: VERSION,
            preferences: self,
        };
        let mut json = serde_json::to_vec_pretty(&written).expect("texts and numbers");
        json.push(b'\n');
        json
    }

    fn from_json(json: &[u8]) -> Result<Self, String> {
        let damaged = |error| format!("is damaged: {error}");
        // The version comes first: the rest may look different in others.
        let mut fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(json).map_err(damaged)?;
        let version = fields.remove("version");
        match version.as_ref().and_then(serde_json::Value::as_u64) {
            Some(version) if (1..=u64::from(VERSION)).contains(&version) => {}
            Some(version) => {
                return Err(format!(
                    "belongs to another version of vBlub (format {version})"
                ));
            }
            None => return Err("is damaged: it has no version".into()),
        }
        let preferences: Self = serde_json::from_value(fields.into()).map_err(damaged)?;
        preferences
            .check()
            .map_err(|problem| format!("is damaged: {problem}"))?;
        Ok(preferences)
    }

    /// Where the machines are
    pub fn library(&self) -> Option<PathBuf> {
        let own = self.machines.as_ref().map(PathBuf::from);
        own.or_else(Library::usual_folder)
    }
}

/// The file with the [`Preferences`]
#[derive(Clone, Debug)]
pub struct PreferencesFile {
    path: PathBuf,
}

impl PreferencesFile {
    /// The one of this user
    pub fn usual() -> Option<Self> {
        Library::usual_folder().map(|folder| Self::in_folder(&folder))
    }

    pub fn in_folder(folder: &Path) -> Self {
        Self {
            path: folder.join(FILE),
        }
    }

    /// Where the programs of this user find each other; see [`crate::Host::listen`]
    pub fn api_folder(&self) -> PathBuf {
        self.path.with_file_name("api")
    }

    /// The usual ones if there is no file yet
    pub fn read(&self) -> Result<Preferences, String> {
        let mut json = Vec::new();
        let file = match File::open(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Preferences::default());
            }
            file => file.map_err(cannot("read", &self.path))?,
        };
        file.take(MAX_FILE + 1)
            .read_to_end(&mut json)
            .map_err(cannot("read", &self.path))?;
        let path = self.path.display();
        if json.len() as u64 > MAX_FILE {
            return Err(format!("{path} is damaged: it is too long"));
        }
        Preferences::from_json(&json).map_err(|problem| format!("{path} {problem}"))
    }

    /// Nothing if the file cannot be used
    pub fn allowed(&self) -> Allowed {
        self.read().map(|all| all.allowed).unwrap_or_default()
    }

    /// Nobody else changes the file until the end of this.
    fn reserve(&self) -> Result<File, String> {
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder).map_err(cannot("create", folder))?;
        }
        let path = PathBuf::from(files::lock_file(&text(&self.path)?));
        let mut options = File::options();
        let file = options.create(true).truncate(false).write(true).open(&path);
        let file = file.map_err(cannot("create", &path))?;
        // Nobody holds it for long.
        match file.lock() {
            Err(error) if error.kind() != io::ErrorKind::Unsupported => {
                Err(cannot("lock", &path)(error))
            }
            _ => Ok(file),
        }
    }

    /// Changes only what `change` does, also if somebody else changed something
    /// meanwhile. Fails if the file cannot be used, instead of replacing it.
    pub fn change(&self, change: impl FnOnce(&mut Preferences)) -> Result<Preferences, String> {
        let _lock = self.reserve()?;
        let mut preferences = self.read()?;
        change(&mut preferences);
        preferences.check()?;
        let json = preferences.to_json();
        if json.len() as u64 > MAX_FILE {
            return Err("the settings of vBlub would get too long".into());
        }
        files::replace(&text(&self.path)?, |file| file.write_all(&json))?;
        Ok(preferences)
    }

    /// Starts again with the usual ones. A file that cannot be used gets another
    /// name, which this returns.
    pub fn start_again(&self) -> Result<PathBuf, String> {
        let _lock = self.reserve()?;
        let folder = self.path.parent().ok_or("the file is in no folder")?;
        let old = free_place(folder, format!("{FILE}.old"));
        rename(&self.path, &old)?;
        Ok(old)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("vblub-preferences-{name}-{}", std::process::id());
            Self(std::env::temp_dir().join(name))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn changes_stay() {
        // It does not exist yet.
        let folder = Folder::new("stay");
        let file = PreferencesFile::in_folder(&folder.0);
        assert_eq!(file.read(), Ok(Preferences::default()));
        assert!(!folder.0.exists());
        let own = text(&folder.0).unwrap();
        file.change(|own| own.shows_speed = false).unwrap();
        // Another window, which knows nothing of that
        let other = PreferencesFile::in_folder(&folder.0);
        other.change(|all| all.files = Some(own.clone())).unwrap();
        let expected = Preferences {
            files: Some(own),
            shows_speed: false,
            ..Preferences::default()
        };
        assert_eq!(file.read(), Ok(expected));
        let refused = file.change(|own| own.machines = Some("here".into()));
        assert!(refused.unwrap_err().contains("not a complete path"));
        assert_eq!(file.read().unwrap().machines, None);
        // It could not be read afterwards.
        let long = format!("{}{}", text(&folder.0).unwrap(), "/long".repeat(20_000));
        let refused = file.change(|own| own.machines = Some(long));
        assert!(refused.unwrap_err().contains("too long"));
        assert_eq!(file.read().unwrap().machines, None);
        // Nothing is allowed until somebody says so.
        assert!(!file.allowed().home_network);
        file.change(|own| own.allowed.home_network = true).unwrap();
        assert!(file.allowed().home_network);
        let json = fs::read_to_string(folder.0.join(FILE)).unwrap();
        assert!(json.contains("\"home-network\": true"), "{json}");
        // The usual shortcuts are left out.
        assert!(!json.contains("shortcuts"), "{json}");
        let own = Shortcuts {
            release: None,
            full_screen: Some("control+f12".into()),
            next_machine: None,
        };
        file.change(|all| all.shortcuts = own.clone()).unwrap();
        assert_eq!(file.read().unwrap().shortcuts, own);
        let json = fs::read_to_string(folder.0.join(FILE)).unwrap();
        assert!(json.contains("\"full-screen\": \"control+f12\""), "{json}");
        assert!(!json.contains("release"), "{json}");
        // So is the usual Command key.
        assert!(!json.contains("command-key"), "{json}");
        assert!(!json.contains("whole-keyboard"), "{json}");
        let key = CommandKey::RightControl;
        file.change(|all| all.command_key = key).unwrap();
        assert_eq!(file.read().unwrap().command_key, key);
        assert_eq!(file.read().unwrap().shortcuts, own);
        let json = fs::read_to_string(folder.0.join(FILE)).unwrap();
        assert!(
            json.contains("\"command-key\": \"right-control\""),
            "{json}"
        );
    }

    #[test]
    fn changes_wait_for_each_other() {
        let folder = Folder::new("wait");
        let file = PreferencesFile::in_folder(&folder.0);
        let name = |number| text(&folder.0.join(format!("{number}"))).unwrap();
        std::thread::scope(|scope| {
            for number in 0..8 {
                let (file, name) = (&file, name(number));
                scope.spawn(move || {
                    let add = |own: &mut Preferences| {
                        let all = own.files.take().unwrap_or_default();
                        own.files = Some(format!("{name}{all}"));
                    };
                    file.change(add).unwrap();
                });
            }
        });
        let all = file.read().unwrap().files.unwrap();
        assert!((0..8).all(|number| all.contains(&name(number))), "{all}");
    }

    #[test]
    fn unusable_files_stay() {
        let folder = Folder::new("unusable");
        fs::create_dir(&folder.0).unwrap();
        let file = PreferencesFile::in_folder(&folder.0);
        let long = " ".repeat(1 << 17);
        for (contents, problem) in [
            ("{\"version\": 8, \"new\": 1}", "another version"),
            ("{\"version\": 1, \"new\": 1}", "damaged"),
            ("{\"version\": 1, \"files\": \"here\"}", "damaged"),
            (
                "{\"version\": 8, \"allowed\": {\"home-network\": true}}",
                "another version",
            ),
            (
                "{\"version\": 1, \"allowed\": {\"home-network\": true, \"new\": 1}}",
                "damaged",
            ),
            ("{\"version\": 6, \"command-key\": \"teapot\"}", "damaged"),
            ("{}", "no version"),
            ("teapot", "damaged"),
            (&long, "too long"),
        ] {
            let path = folder.0.join(FILE);
            fs::write(&path, contents).unwrap();
            assert!(file.read().unwrap_err().contains(problem), "{contents}");
            assert_eq!(file.allowed(), Allowed::default(), "{contents}");
            assert!(file.change(|own| own.shows_speed = false).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
            let old = file.start_again().unwrap();
            assert_eq!(fs::read_to_string(old).unwrap(), contents);
            assert_eq!(file.read(), Ok(Preferences::default()));
        }
        assert!(folder.0.join("vblub.json.old-8").exists());
    }
}
