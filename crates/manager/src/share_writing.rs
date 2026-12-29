//! Which machines may write into their shared folder: the yes of the person for one
//! machine and one folder together.
//!
//! It is in the settings of vBlub, not in the folder of the machine, so a machine from
//! somebody else never brings one along. Both folders are known by their path and by
//! what the disk says of them. So neither a copy, nor another machine or folder that
//! came to the same place later, has the yes of the first one.

use crate::{
    Ability, AssistantsFile, Preferences, PreferencesFile, assistants,
    library::{cannot, text},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// A folder that can be told from every other one
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Known {
    /// Without links
    path: String,
    /// Its number on the disk. Those of disks themselves can change with each start of
    /// the computer.
    number: u64,
    /// When it was made, in nanoseconds, because numbers come again
    created: u64,
}

impl Known {
    fn new(folder: &Path) -> Result<Self, String> {
        let path = fs::canonicalize(folder).map_err(cannot("read", folder))?;
        let metadata = fs::symlink_metadata(&path).map_err(cannot("read", &path))?;
        if !metadata.is_dir() {
            return Err(format!("{} is not a folder", path.display()));
        }
        let created = metadata.created().ok();
        let created = created.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        let created = created.and_then(|time| u64::try_from(time.as_nanos()).ok());
        // Some disks answer with nothing instead of an error.
        let created = created.filter(|time| *time != 0);
        #[cfg(unix)]
        let number = Some(std::os::unix::fs::MetadataExt::ino(&metadata));
        #[cfg(not(unix))]
        let number = None;
        let (Some(created), Some(number)) = (created, number) else {
            return Err(format!(
                "this disk or system does not say enough about {} to know it again",
                path.display()
            ));
        };
        Ok(Self {
            path: text(&path)?,
            number,
            created,
        })
    }

    fn is(&self, folder: &Path) -> bool {
        Self::new(folder).is_ok_and(|now| now == *self)
    }

    /// Whether it is gone for good. If what it was in is gone, too, that can be a disk
    /// that is not connected.
    fn is_gone(&self) -> bool {
        let path = Path::new(&self.path);
        let is_there = |path: &Path| path.try_exists().unwrap_or(true);
        !is_there(path) && path.parent().is_some_and(is_there)
    }
}

/// One yes
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ShareWriter {
    machine: Known,
    folder: Known,
    /// The person said yes to the two together: this, and an assistant with mouse and
    /// keyboard.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    with_assistant: bool,
}

/// Whether a machine may write into its shared folder
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareWriting {
    /// Nobody said yes, or nobody can tell.
    Off,
    /// The yes was for another folder, or for one that was in its place before.
    OtherFolder,
    /// An assistant can control the machine, and the yes was not for both together.
    /// The folder stays read-only until then.
    AssistantToo,
    On,
}

impl ShareWriting {
    /// Why the folder is read-only although somebody said yes once
    pub fn problem(self) -> Option<&'static str> {
        match self {
            Self::Off | Self::On => None,
            Self::OtherFolder => {
                Some("you allowed it for another folder, or for one that was in this place before")
            }
            Self::AssistantToo => Some(
                "an assistant can control this machine, and you have not allowed both together",
            ),
        }
    }
}

impl Preferences {
    /// Whether there is a yes for the machine in this folder, for whatever shared folder
    pub(crate) fn has_share_writer(&self, machine: &Path) -> bool {
        let real = fs::canonicalize(machine).unwrap_or_else(|_| PathBuf::from(machine));
        let mut all = self.share_writers.iter();
        all.any(|one| Path::new(&one.machine.path) == real)
    }
}

impl PreferencesFile {
    /// Whether an assistant can control this machine now: with mouse and keyboard, or with
    /// settings and discs of its own choice. The person can be the one who starts it then,
    /// and a forwarded port can lead to a service in the guest.
    pub fn has_assistant(&self, machine: &Path) -> bool {
        // Files that cannot be used allow assistants nothing.
        let all = AssistantsFile::beside(self).read().unwrap_or_default();
        let may = |ability| assistants::may(&all, machine, ability);
        may(Ability::Use) || may(Ability::Settings)
    }

    /// Says for a machine, by its folder, whether it may write into `folder`, which is
    /// the shared one of its settings.
    pub fn share_writing(&self, machine: &Path, folder: &Path) -> ShareWriting {
        let all = self.read().unwrap_or_default().share_writers;
        let Some(own) = all.iter().find(|one| one.machine.is(machine)) else {
            return ShareWriting::Off;
        };
        if !own.folder.is(folder) {
            return ShareWriting::OtherFolder;
        }
        if !own.with_assistant && self.has_assistant(machine) {
            return ShareWriting::AssistantToo;
        }
        ShareWriting::On
    }

    /// The yes of the person, from the next start of the machine on. It replaces an
    /// older one of this machine. `with_assistant` only if they were asked about that.
    pub fn allow_share_writing(
        &self,
        machine: &Path,
        folder: &Path,
        with_assistant: bool,
    ) -> Result<(), String> {
        let new = ShareWriter {
            machine: Known::new(machine)?,
            folder: Known::new(folder)?,
            with_assistant,
        };
        self.change(|all| {
            let path = new.machine.path.clone();
            all.share_writers
                .retain(|one| one.machine.path != path && !one.machine.is_gone());
            all.share_writers.push(new);
        })?;
        Ok(())
    }

    /// Takes it back. Running machines notice it within seconds. It needs no more than
    /// the path, so it also works when the machine is gone.
    pub fn forbid_share_writing(&self, machine: &Path) -> Result<(), String> {
        let real = fs::canonicalize(machine).unwrap_or_else(|_| PathBuf::from(machine));
        self.change(|all| {
            all.share_writers
                .retain(|one| Path::new(&one.machine.path) != real);
        })?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::assistants::{AssistantChoice, MachineAssistants};

    struct Place(PathBuf);

    impl Place {
        /// With two machines and two folders
        fn new(name: &str) -> (Self, PreferencesFile) {
            let name = format!("vblub-share-writing-{name}-{}", std::process::id());
            let top = std::env::temp_dir().join(name);
            for folder in ["machines/one", "machines/two", "shared", "other"] {
                fs::create_dir_all(top.join(folder)).unwrap();
            }
            let file = PreferencesFile::in_folder(&top);
            (Self(top), file)
        }

        fn at(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn let_assistants_use(&self, file: &PreferencesFile, abilities: &[Ability]) {
            let abilities = abilities.iter().copied().collect();
            let choice = AssistantChoice {
                is_on: true,
                abilities,
            };
            let own = MachineAssistants::from(choice);
            assistants::write_for_tests(&self.at("machines/one"), &own);
            let all = |all: &mut crate::AssistantSettings| {
                all.is_on = true;
                all.abilities = Ability::ALL.into();
            };
            AssistantsFile::beside(file).change(all).unwrap();
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_yes_is_for_one_machine_and_one_folder() {
        let (place, file) = Place::new("one");
        let [one, two] = ["machines/one", "machines/two"].map(|name| place.at(name));
        let [shared, other] = ["shared", "other"].map(|name| place.at(name));
        assert_eq!(file.share_writing(&one, &shared), ShareWriting::Off);
        file.allow_share_writing(&one, &shared, false).unwrap();
        assert_eq!(file.share_writing(&one, &shared), ShareWriting::On);
        assert_eq!(file.share_writing(&two, &shared), ShareWriting::Off);
        assert_eq!(file.share_writing(&one, &other), ShareWriting::OtherFolder);
        // A link leads to the same folder.
        std::os::unix::fs::symlink(&shared, place.at("link")).unwrap();
        assert_eq!(
            file.share_writing(&one, &place.at("link")),
            ShareWriting::On
        );

        // A machine has one yes, and others keep theirs.
        file.allow_share_writing(&two, &shared, false).unwrap();
        file.allow_share_writing(&one, &other, false).unwrap();
        assert_eq!(file.read().unwrap().share_writers.len(), 2);
        assert_eq!(file.share_writing(&one, &shared), ShareWriting::OtherFolder);
        assert_eq!(file.share_writing(&one, &other), ShareWriting::On);
        file.forbid_share_writing(&one).unwrap();
        assert_eq!(file.share_writing(&one, &other), ShareWriting::Off);
        assert_eq!(file.share_writing(&two, &shared), ShareWriting::On);
        assert!(
            file.allow_share_writing(&one, &place.at("no"), false)
                .is_err()
        );
        assert!(
            file.allow_share_writing(&place.at("no"), &other, false)
                .is_err()
        );
    }

    #[test]
    fn what_comes_to_the_same_place_later_has_no_yes() {
        let (place, file) = Place::new("later");
        let (machine, shared) = (place.at("machines/one"), place.at("shared"));
        let again = || {
            file.allow_share_writing(&machine, &shared, false).unwrap();
            assert_eq!(file.share_writing(&machine, &shared), ShareWriting::On);
        };
        again();
        // Another folder. The old one still exists, so its number cannot come again.
        fs::rename(&shared, place.at("shared before")).unwrap();
        fs::create_dir(&shared).unwrap();
        let writing = file.share_writing(&machine, &shared);
        assert_eq!(writing, ShareWriting::OtherFolder);
        // The first one is back.
        fs::remove_dir(&shared).unwrap();
        fs::rename(place.at("shared before"), &shared).unwrap();
        assert_eq!(file.share_writing(&machine, &shared), ShareWriting::On);
        // Removed and made again, which can bring the same number
        for _ in 0..5 {
            again();
            fs::remove_dir(&shared).unwrap();
            fs::create_dir(&shared).unwrap();
            let writing = file.share_writing(&machine, &shared);
            assert_eq!(writing, ShareWriting::OtherFolder);
            again();
            fs::remove_dir(&machine).unwrap();
            fs::create_dir(&machine).unwrap();
            assert_eq!(file.share_writing(&machine, &shared), ShareWriting::Off);
        }
        // Moved away, as a copy would be somewhere else
        again();
        let moved = place.at("machines/moved");
        fs::rename(&machine, &moved).unwrap();
        assert_eq!(file.share_writing(&moved, &shared), ShareWriting::Off);
    }

    #[test]
    fn an_assistant_needs_a_yes_of_its_own() {
        let (place, file) = Place::new("assistant");
        let (machine, shared) = (place.at("machines/one"), place.at("shared"));
        file.allow_share_writing(&machine, &shared, false).unwrap();
        // One that only looks is no reason to ask.
        place.let_assistants_use(&file, &[Ability::See, Ability::Power]);
        assert_eq!(file.share_writing(&machine, &shared), ShareWriting::On);
        // It could forward a port, or put in a disc of its choice.
        place.let_assistants_use(&file, &[Ability::Settings]);
        let writing = file.share_writing(&machine, &shared);
        assert_eq!(writing, ShareWriting::AssistantToo);
        place.let_assistants_use(&file, &[Ability::Use]);
        let writing = file.share_writing(&machine, &shared);
        assert_eq!(writing, ShareWriting::AssistantToo);
        file.allow_share_writing(&machine, &shared, true).unwrap();
        assert_eq!(file.share_writing(&machine, &shared), ShareWriting::On);
        // A new yes without the question does not keep it.
        file.allow_share_writing(&machine, &shared, false).unwrap();
        let writing = file.share_writing(&machine, &shared);
        assert_eq!(writing, ShareWriting::AssistantToo);
        // Off for all machines
        AssistantsFile::beside(&file).switch_off().unwrap();
        assert_eq!(file.share_writing(&machine, &shared), ShareWriting::On);
    }

    #[test]
    fn nothing_counts_if_nobody_can_tell() {
        let (place, file) = Place::new("damaged");
        let (machine, shared) = (place.at("machines/one"), place.at("shared"));
        file.allow_share_writing(&machine, &shared, false).unwrap();
        let path = place.at("vblub.json");
        let json = fs::read_to_string(&path).unwrap();
        for (from, to) in [
            ("\"version\": 7", "\"version\": 8"),
            ("\"share-writers\"", "\"share-writer\""),
            ("\"number\"", "\"new\": 1, \"number\""),
            ("\"created\": ", "\"created\": 1"),
        ] {
            assert!(json.contains(from), "{json}");
            fs::write(&path, json.replace(from, to)).unwrap();
            assert_eq!(file.share_writing(&machine, &shared), ShareWriting::Off);
        }
        fs::write(&path, &json).unwrap();
        assert_eq!(file.share_writing(&machine, &shared), ShareWriting::On);
        // Nothing of the machine says it.
        assert_eq!(fs::read_dir(&machine).unwrap().count(), 0);
    }

    #[test]
    fn machines_that_are_gone_are_forgotten() {
        let (place, file) = Place::new("gone");
        let shared = place.at("shared");
        for name in ["machines/one", "machines/two", "disk/three"] {
            fs::create_dir_all(place.at(name)).unwrap();
            let writing = file.allow_share_writing(&place.at(name), &shared, false);
            writing.unwrap();
        }
        fs::remove_dir(place.at("machines/one")).unwrap();
        // Its whole disk is not connected.
        fs::rename(place.at("disk"), place.at("disk away")).unwrap();
        let two = place.at("machines/two");
        file.allow_share_writing(&two, &shared, false).unwrap();
        assert_eq!(file.read().unwrap().share_writers.len(), 2);
        fs::rename(place.at("disk away"), place.at("disk")).unwrap();
        let writing = file.share_writing(&place.at("disk/three"), &shared);
        assert_eq!(writing, ShareWriting::On);
        // Taking it back needs no machine.
        fs::rename(place.at("disk"), place.at("disk away")).unwrap();
        let gone = fs::canonicalize(&place.0).unwrap().join("disk/three");
        file.forbid_share_writing(&gone).unwrap();
        assert_eq!(file.read().unwrap().share_writers.len(), 1);
    }
}
