//! What AI assistants may do: the switches of the person. They are in two kinds of
//! files, both called `assistants.json`:
//!
//! ```text
//! beside vblub.json          for all machines, and what belongs to no machine
//! in a machine's folder      for this machine alone
//! ```
//!
//! They are not in the other settings: those are copied into clones and snapshots,
//! and nobody would expect that a copy can be used by an assistant. So everything new
//! is off, and going back to a snapshot changes no switch. A file that is missing or
//! damaged allows nothing.
//!
//! No request of other programs changes these files or tells what is in them. But an
//! assistant that can also run commands on this computer can write them itself, or
//! say that it is a person. Nothing here can prevent that, so nobody may promise it.

mod gate;
mod link;
mod log;
mod screen;
mod server;
mod tools;

pub use gate::Heard;
pub(crate) use gate::{Extras, Gate, Look, Permitted, Visitor};
pub(crate) use log::Ticket;
use log::What;
pub use log::{AssistantDeed, Deed};
pub use server::serve_assistant;

use crate::{
    Entry, Library, Network, PreferencesFile, Settings, Want,
    import::free,
    lasting_path,
    library::{LOCKED, cannot, read_settings, refuse_link, text},
    shell_line,
    trash::size,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use vblub_control::files;

const FILE: &str = "assistants.json";
/// Raised with every new field and value: an older program must not guess what they
/// allow.
const VERSION: u32 = 1;
/// More than a file needs
const MAX_FILE: u64 = 1 << 17;

/// Machines that assistants made, at a time
const MAX_MADE: usize = 20;
/// Bytes that have to be free before they make one more
const MIN_FREE: u64 = 10_000_000_000;

/// What an assistant can do with a machine, each with a switch of its own
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ability {
    See,
    /// The mouse and the keyboard
    Use,
    /// Also reset and power off, which lose what the guest has not saved
    Power,
    Snapshots,
    /// Also the disc in the drive
    Settings,
    /// Into the trash
    Delete,
}

pub type Abilities = BTreeSet<Ability>;

impl Ability {
    pub const ALL: [Self; 6] = [
        Self::See,
        Self::Use,
        Self::Power,
        Self::Snapshots,
        Self::Settings,
        Self::Delete,
    ];

    /// As `vblub-manager` writes it
    pub fn name(self) -> &'static str {
        match self {
            Self::See => "see",
            Self::Use => "use",
            Self::Power => "power",
            Self::Snapshots => "snapshots",
            Self::Settings => "settings",
            Self::Delete => "delete",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::See => "See the screen",
            Self::Use => "Mouse and keyboard",
            Self::Power => "Start and stop",
            Self::Snapshots => "Snapshots",
            Self::Settings => "Settings and discs",
            Self::Delete => "Delete",
        }
    }
}

/// What a person copies so that an assistant can start `vblub-manager assistant`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistantSetup {
    /// For Claude Code: a command for a terminal
    pub claude_code: String,
    /// For the settings file of the Claude app
    pub claude_app: String,
    /// The program that every other assistant has to start, for a shell
    pub program: String,
}

impl AssistantSetup {
    /// `manager` is the whole path of `vblub-manager`. None if it is no text.
    pub fn new(manager: &Path) -> Option<Self> {
        let path = lasting_path(manager);
        let path = path.to_str()?;
        let start = [path, "assistant"];
        let add = ["claude", "mcp", "add", "--scope", "user", "vblub", "--"];
        let settings = json!({
            "mcpServers": {"vblub": {"command": path, "args": ["assistant"]}},
        });
        Some(Self {
            claude_code: shell_line(add.into_iter().chain(start)),
            claude_app: format!("{settings:#}"),
            program: shell_line(start),
        })
    }
}

/// The switches for vBlub as a whole. All of them are off at first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AssistantSettings {
    /// Without this, nothing else counts.
    #[serde(rename = "on")]
    pub is_on: bool,
    /// What they may do with machines at all. The machine has to allow it, too.
    pub abilities: Abilities,
    /// New machines, and copies of those that they may use
    pub creates: bool,
    /// Everything of [`AssistantSettings::abilities`] with machines that they made, if
    /// the person chose nothing else for the machine
    pub uses_own: bool,
    /// To the network at home. [`crate::Allowed::home_network`] has to allow it, too.
    pub opens_machines: bool,
    pub empties_trash: bool,
}

/// What the person chose for one machine
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AssistantChoice {
    /// Without this, assistants do not even learn the name of the machine.
    #[serde(rename = "on")]
    pub is_on: bool,
    pub abilities: Abilities,
}

impl AssistantChoice {
    fn is_within(&self, other: &Self) -> bool {
        !self.is_on || other.is_on && self.abilities.is_subset(&other.abilities)
    }
}

/// The file of one machine
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct MachineAssistants {
    /// If an assistant made the machine: what [`AssistantSettings::uses_own`] can allow
    /// at most. A copy must not show what the original hides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    made: Option<Abilities>,
    /// None until the person chooses something
    #[serde(default, skip_serializing_if = "Option::is_none")]
    choice: Option<AssistantChoice>,
}

impl From<AssistantChoice> for MachineAssistants {
    fn from(choice: AssistantChoice) -> Self {
        let choice = Some(choice);
        Self { made: None, choice }
    }
}

impl MachineAssistants {
    pub fn is_made_by_assistant(&self) -> bool {
        self.made.is_some()
    }

    /// What any assistant could do with the machine, if vBlub allows it at all. None if
    /// that is nothing.
    pub(crate) fn is_allowed_anything(&self) -> Option<Abilities> {
        let choice = self.choice.as_ref().filter(|choice| choice.is_on);
        let made = self.made.iter().flatten();
        let all = made.chain(choice.iter().flat_map(|choice| &choice.abilities));
        (self.made.is_some() || choice.is_some()).then(|| all.copied().collect())
    }

    /// The choice that counts for the machine. What is off for all machines is off for
    /// this one as well, but that is not in here.
    pub fn choice(&self, all: &AssistantSettings) -> AssistantChoice {
        match (&self.choice, &self.made) {
            // Also for a machine that they made, so that switching it off works
            (Some(choice), _) => choice.clone(),
            (None, Some(made)) if all.uses_own => AssistantChoice {
                is_on: true,
                abilities: made.clone(),
            },
            (None, _) => AssistantChoice::default(),
        }
    }
}

fn damaged(path: &Path) -> String {
    format!(
        "{} is damaged or from another version of vBlub, so assistants may do nothing with it",
        path.display()
    )
}

fn check_free(free: u64) -> Result<(), String> {
    if free >= MIN_FREE {
        return Ok(());
    }
    Err(format!(
        "only {} are free, and assistants make no machines with less than {}",
        size(free),
        size(MIN_FREE)
    ))
}

/// None if there is no file. Never waits, so that nothing in its place can keep the
/// switches from being off.
pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let file = match files::open_plain(path, File::options().read(true)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        file => file.map_err(cannot("read", path))?,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata().map_err(cannot("read", path))?;
        if !vblub_control::local::is_own(metadata.uid()) {
            return Err(format!(
                "{} belongs to another user, so assistants may do nothing with it",
                path.display()
            ));
        }
        if metadata.mode() & 0o022 != 0 {
            return Err(format!(
                "others can change {}, so assistants may do nothing with it",
                path.display()
            ));
        }
    }
    let mut json = Vec::new();
    file.take(MAX_FILE)
        .read_to_end(&mut json)
        .map_err(cannot("read", path))?;
    let parse = || {
        let mut fields: serde_json::Map<_, _> = serde_json::from_slice(&json).ok()?;
        let version = fields.remove("version")?;
        if version != VERSION {
            return None;
        }
        serde_json::from_value(fields.into()).ok()
    };
    parse().map(Some).ok_or_else(|| damaged(path))
}

pub(crate) fn write(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let mut value = serde_json::to_value(value).expect("texts and numbers");
    value["version"] = VERSION.into();
    let json = serde_json::to_vec_pretty(&value).expect("texts and numbers");
    replace(path, &json)
}

/// Replaces the file. Until the new one is complete and on the disk, the old one
/// stays. Only the user can use it.
fn replace(path: &Path, contents: &[u8]) -> Result<(), String> {
    let new = new_file(path);
    let write = || {
        // A program that was killed can have left it.
        remove(&new)?;
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&new)?;
        file.write_all(contents)?;
        file.sync_all()?;
        // Windows does not rename open files.
        drop(file);
        files::rename(&new, path)?;
        files::sync_folder(path)
    };
    write().map_err(|error| {
        _ = remove(&new);
        cannot("write", path)(error)
    })
}

fn new_file(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".new");
    name.into()
}

/// Nobody else changes the file until the end of this.
pub(crate) fn reserve(path: &Path) -> Result<File, String> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(cannot("create", folder))?;
    }
    let path = PathBuf::from(files::lock_file(&text(path)?));
    let mut options = File::options();
    let options = options.create(true).truncate(false).write(true);
    let file = files::open_plain(&path, options).map_err(cannot("create", &path))?;
    // Nobody holds it for long.
    match file.lock() {
        Err(error) if error.kind() != ErrorKind::Unsupported => Err(cannot("lock", &path)(error)),
        _ => Ok(file),
    }
}

pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match files::remove(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Whether assistants can do this with the machine now. `all` are the switches for all
/// machines.
pub(crate) fn may(all: &AssistantSettings, folder: &Path, ability: Ability) -> bool {
    // Also for a machine that nobody has said is theirs: that can happen at any time.
    gate::abilities(all, None, folder).is_some_and(|abilities| abilities.contains(&ability))
}

#[cfg(all(test, unix))]
pub(crate) fn write_for_tests(folder: &Path, own: &MachineAssistants) {
    write(&folder.join(FILE), own).unwrap();
}

/// Says that an assistant made the machine, and what it may do with it at most.
pub(crate) fn mark(folder: &Path, most: &Abilities) -> Result<(), String> {
    let made = Some(most.clone());
    let own = MachineAssistants { made, choice: None };
    write(&folder.join(FILE), &own)
}

/// Nothing is allowed for the machine any more. For good, and not into the trash
pub(crate) fn forget(folder: &Path) -> Result<(), String> {
    let path = folder.join(FILE);
    remove(&path).map_err(cannot("remove", &path))?;
    // Nobody reads this one, so it cannot be in the way of switching off.
    _ = remove(&new_file(&path));
    Ok(())
}

/// The file with the [`AssistantSettings`]
#[derive(Clone, Debug)]
pub struct AssistantsFile {
    path: PathBuf,
}

impl AssistantsFile {
    /// The one that belongs to these preferences
    pub fn beside(preferences: &PreferencesFile) -> Self {
        Self {
            path: preferences.api_folder().with_file_name(FILE),
        }
    }

    /// Everything is off if there is no file yet.
    pub fn read(&self) -> Result<AssistantSettings, String> {
        Ok(read(&self.path)?.unwrap_or_default())
    }

    /// Changes only what `change` does, also if somebody else changed something
    /// meanwhile. It counts at once. Fails if the file cannot be used.
    pub fn change(
        &self,
        change: impl FnOnce(&mut AssistantSettings),
    ) -> Result<AssistantSettings, String> {
        let _lock = reserve(&self.path)?;
        let mut settings = self.read()?;
        change(&mut settings);
        write(&self.path, &settings)?;
        Ok(settings)
    }

    /// Always works if anything can be changed there. The other switches stay as they
    /// are, unless nobody can read or write them.
    pub fn switch_off(&self) -> Result<(), String> {
        if self.change(|all| all.is_on = false).is_ok() {
            return Ok(());
        }
        // Without the file, everything is off. That also works on a full disk.
        remove(&self.path).map_err(cannot("remove", &self.path))
    }
}

impl Library {
    /// Whether assistants may make one more machine. This is against accidents, such as
    /// one that does not find out that it has made the machine already.
    pub(crate) fn check_room_for_assistant(&self) -> Result<(), String> {
        let is_made = |entry: &Entry| {
            let own = self.assistants(entry);
            // Nobody can tell whose a damaged one is.
            own.is_ok_and(|own| own.is_made_by_assistant())
        };
        if self.list()?.iter().filter(|entry| is_made(entry)).count() >= MAX_MADE {
            return Err(format!(
                "there are {MAX_MADE} machines that assistants made, and they cannot have more at \
                 a time"
            ));
        }
        // Not every system says it.
        match free(&self.folder) {
            Some(free) => check_free(free),
            None => Ok(()),
        }
    }

    pub fn assistants(&self, entry: &Entry) -> Result<MachineAssistants, String> {
        refuse_link(&entry.folder)?;
        Ok(read(&entry.folder.join(FILE))?.unwrap_or_default())
    }

    /// Also while the machine runs. It counts at once. Allowing less always works, but
    /// less than what counts for a machine of an assistant is only known to
    /// [`Library::change_assistants`].
    pub fn set_assistants(&self, entry: &Entry, new: &AssistantChoice) -> Result<(), String> {
        self.change_assistants(entry, new, &AssistantSettings::default())
    }

    /// The same. `all` are the switches for all machines.
    pub fn change_assistants(
        &self,
        entry: &Entry,
        new: &AssistantChoice,
        all: &AssistantSettings,
    ) -> Result<(), String> {
        let new_ones = new.is_on.then(|| Want::Assistants(new.abilities.clone()));
        let adds = new_ones.into_iter().collect();
        self.keep(entry, adds, || self.change_assistants_now(entry, new, all))
    }

    fn change_assistants_now(
        &self,
        entry: &Entry,
        new: &AssistantChoice,
        all: &AssistantSettings,
    ) -> Result<(), String> {
        let _library = self.lock()?;
        refuse_link(&entry.folder)?;
        let path = entry.folder.join(FILE);
        let old = self.assistants(entry);
        if !new.is_on && old.is_err() {
            // Nothing of it can be used, and without it, everything is off.
            return forget(&entry.folder);
        }
        let mut file = old?;
        if file.choice.as_ref() == Some(new) {
            return Ok(());
        }
        let old = file.choice(all);
        file.choice = Some(new.clone());
        if !new.is_within(&old) && read_settings(&entry.folder)?.locked {
            return Err(LOCKED.into());
        }
        write(&path, &file).or_else(|problem| match new.is_on {
            true => Err(problem),
            // Such as on a full disk
            false => forget(&entry.folder).map_err(|_| problem),
        })
    }
}

/// What else an assistant reaches through a machine, for the person who decides about
/// [`Ability::Use`]
pub fn assistant_warnings(settings: &Settings) -> Vec<&'static str> {
    let mut warnings = vec![];
    if settings.shared_folder.is_some() {
        warnings.push(
            "This machine has a shared folder. With \"Mouse and keyboard\", an assistant can use \
             everything in it as you can in the machine, and send it to others if the machine \
             reaches the internet.",
        );
    }
    if settings.real_disk.is_some() {
        warnings.push(
            "This machine reads a real disk of this computer. With \"Mouse and keyboard\", an \
             assistant can read everything on it, and send it to others if the machine reaches \
             the internet.",
        );
    }
    if settings.network == Network::Host && !settings.reach.is_empty() {
        warnings.push(
            "This machine reaches programs on this computer, which often ask for no password. \
             With \"Mouse and keyboard\", an assistant can use them, too.",
        );
    }
    if settings.network == Network::Between {
        warnings.push(
            "This machine is in a network with others. With \"Mouse and keyboard\", an assistant \
             can reach those as well, also if they are off for assistants.",
        );
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setups_have_the_whole_path() {
        let read = |path: &str| {
            let setup = AssistantSetup::new(Path::new(path)).unwrap();
            let settings: serde_json::Value = serde_json::from_str(&setup.claude_app).unwrap();
            let own = &settings["mcpServers"]["vblub"];
            assert_eq!(own["command"], path);
            assert_eq!(own["args"], json!(["assistant"]));
            let start = "claude mcp add --scope user vblub -- ";
            assert_eq!(setup.claude_code, format!("{start}{}", setup.program));
            setup.program
        };
        if cfg!(windows) {
            let path = r"C:\Users\me\vBlub\vblub-manager.exe";
            assert_eq!(read(path), format!("{path} assistant"));
            let path = r"C:\Users\My Name\vBlub\vblub-manager.exe";
            assert_eq!(read(path), format!("\"{path}\" assistant"));
        } else {
            let path = "/home/me/vBlub/vblub-manager";
            assert_eq!(read(path), format!("{path} assistant"));
            let path = "/home/My Name/vBlub/vblub-manager";
            assert_eq!(read(path), format!("'{path}' assistant"));
            let path = "/home/it's \"$HOME\"/vblub-manager";
            let quoted = r#"'/home/it'\''s "$HOME"/vblub-manager'"#;
            assert_eq!(read(path), format!("{quoted} assistant"));
        }
    }

    #[test]
    fn some_space_stays_free() {
        assert!(check_free(MIN_FREE).is_ok());
        let problem = check_free(MIN_FREE - 1_000_000_000).unwrap_err();
        assert!(problem.starts_with("only 9.0 GB are free"), "{problem}");
    }

    #[cfg(unix)]
    #[test]
    fn files_of_others_allow_nothing() {
        // Of the administrator, on every computer
        if vblub_control::local::is_own(0) {
            return;
        }
        let problem = read::<AssistantSettings>(Path::new("/etc/passwd")).unwrap_err();
        assert!(problem.contains("belongs to another user"), "{problem}");
    }
}
