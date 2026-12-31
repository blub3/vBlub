//! Snapshots that a machine gets by itself. `automatic.json` in its folder says how
//! often, and how many stay; without it, there are none. It is not among the
//! settings, because it can change while the machine runs.

use crate::{
    layers,
    library::{Claim, DISCARDS, LOCKED, Library, cannot, refuse_link, text},
    settings::Disk,
    snapshots::{self, MAX_SNAPSHOTS, Snapshot},
    steps::step,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::Path,
    time::{Duration, Instant, SystemTime},
};
use vblub_control::files;

const FILE: &str = "automatic.json";
/// Is there if the newest one of a start is of a start by an assistant. It is not in
/// the list, because older versions could not read that then.
const BY_ASSISTANT: &str = "started-by-assistant";
const VERSION: u32 = 1;
/// More than the file needs
const MAX_FILE: u64 = 1 << 12;
pub const MAX_KEPT: usize = 20;
const NAME: &str = "Automatic";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Often {
    /// These two only while the machine runs
    Hour,
    Day,
    /// Before the guest does anything
    Start,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Automatic {
    pub often: Often,
    /// 1 to [`MAX_KEPT`]. Older ones go for good.
    pub kept: usize,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    #[serde(flatten)]
    automatic: Automatic,
}

pub(crate) fn read(folder: &Path) -> Result<Option<Automatic>, String> {
    refuse_link(folder)?;
    let path = folder.join(FILE);
    let contents = match files::read_plain(&path, MAX_FILE) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        contents => contents.map_err(cannot("read", &path))?,
    };
    let file: File = serde_json::from_slice(&contents)
        .map_err(|error| format!("{} is damaged: {error}", path.display()))?;
    if file.version != VERSION {
        return Err(format!("{} is of a newer vBlub", path.display()));
    }
    let automatic = file.automatic;
    check(automatic).map_err(|problem| format!("{}: {problem}", path.display()))?;
    Ok(Some(automatic))
}

fn check(automatic: Automatic) -> Result<(), String> {
    if (1..=MAX_KEPT).contains(&automatic.kept) {
        Ok(())
    } else {
        Err(format!("1 to {MAX_KEPT} automatic snapshots can be kept"))
    }
}

impl Library {
    /// None if the machine gets no snapshots by itself
    pub fn automatic(&self, entry: &crate::Entry) -> Result<Option<Automatic>, String> {
        read(&entry.folder)
    }

    /// Also for a machine that runs, which follows it within a minute
    pub fn set_automatic(
        &self,
        entry: &crate::Entry,
        automatic: Option<Automatic>,
    ) -> Result<(), String> {
        let _library = self.lock()?;
        refuse_link(&entry.folder)?;
        let path = entry.folder.join(FILE);
        let Some(automatic) = automatic else {
            return layers::remove(&path);
        };
        check(automatic)?;
        let settings = self.with_id(&entry.id)?.settings?;
        if settings.locked {
            return Err(LOCKED.into());
        }
        if settings.discards_changes {
            return Err(DISCARDS.into());
        }
        let version = VERSION;
        let json = serde_json::to_vec_pretty(&File { version, automatic })
            .map_err(|error| error.to_string())?;
        files::replace(&text(&path)?, |file| file.write_all(&json))
    }
}

/// When a machine that runs gets the next one
pub(crate) struct Timer {
    times: Times,
    next_look: Instant,
    /// Not in the first minutes, in which systems start
    not_before: Instant,
}

#[derive(Clone, Copy)]
pub struct Times {
    /// Between two looks at the file
    pub look: Duration,
    /// How long a machine runs before its first one
    pub first: Duration,
    /// After one that failed
    pub again: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            look: Duration::from_secs(60),
            first: Duration::from_secs(600),
            again: Duration::from_secs(3600),
        }
    }
}

impl Timer {
    pub(crate) fn new(times: Times) -> Self {
        let now = Instant::now();
        Self {
            times,
            next_look: now + times.look,
            not_before: now + times.first,
        }
    }

    pub(crate) fn next_look(&self) -> Instant {
        self.next_look
    }

    /// What to take now. Asks for the same again until it is there or has failed.
    pub(crate) fn look(&mut self, claim: &Claim) -> Result<Option<Automatic>, String> {
        let now = Instant::now();
        if now < self.next_look {
            return Ok(None);
        }
        self.next_look = now + self.times.look;
        if now < self.not_before
            || !is_possible(claim)
            // It would need one with memory.
            || claim.settings.real_disk.is_some()
        {
            return Ok(None);
        }
        let result = read(&claim.folder).and_then(|automatic| {
            let Some(automatic) = automatic else {
                return Ok(None);
            };
            let time = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
            let last = snapshots::last_automatic(&claim.folder)?;
            Ok(is_due(automatic.often, last, time.as_secs()).then_some(automatic))
        });
        if result.is_err() {
            self.failed();
        }
        result
    }

    /// Nobody wants to read the same every minute.
    pub(crate) fn failed(&mut self) {
        self.not_before = Instant::now() + self.times.again;
    }
}

/// Both times are in seconds since 1970.
fn is_due(often: Often, last: Option<u64>, now: u64) -> bool {
    let seconds = match often {
        Often::Hour => 3600,
        Often::Day => 86400,
        Often::Start => return false,
    };
    // Somebody may have set the clock back.
    last.is_none_or(|last| last > now || now - last >= seconds)
}

/// Otherwise nothing is due, and nobody has to hear of it.
fn is_possible(claim: &Claim) -> bool {
    let settings = &claim.settings;
    let has_disk = [settings.disk, settings.second_disk] != [Disk::None; 2];
    has_disk && !settings.locked && !settings.discards_changes
}

/// The one for a start, if the machine gets one then
///
/// Assistants can start a machine as often as they want. So after a start by the person,
/// they get only one, which keeps what the person did, and then one each day. Otherwise,
/// they would push out all others, also without the switch for snapshots.
pub(crate) fn take_at_start(claim: &mut Claim) -> Result<(), String> {
    let is_saved = claim.settings.real_disk.is_some() && files::is_there(&claim.state());
    if !is_possible(claim) || is_saved {
        return Ok(());
    }
    let automatic = match read(&claim.folder)? {
        Some(automatic) if automatic.often == Often::Start => automatic,
        _ => return Ok(()),
    };
    let mark = claim.folder.join(BY_ASSISTANT);
    if !claim.is_for_assistant {
        layers::remove(&mark)?;
        return take(claim, automatic);
    }
    if mark.symlink_metadata().is_ok() {
        let last = snapshots::last_automatic(&claim.folder)?;
        let now = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
        if !is_due(Often::Day, last, now.as_secs()) {
            return Ok(());
        }
    }
    files::replace(&text(&mark)?, |_| Ok(()))?;
    // Without a new one, the next start tries it again.
    take(claim, automatic).inspect_err(|_| _ = layers::remove(&mark))
}

/// The number in a name like those here
fn number_in(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(NAME)?.trim();
    let is_number = !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
    is_number.then_some(rest)
}

/// Names like those of automatic ones are only for them. Otherwise, somebody could take
/// the next ones away.
pub(crate) fn check_other_name(name: &str) -> Result<(), String> {
    match number_in(name) {
        Some(_) => Err(format!(
            "names such as {name:?} are for automatic snapshots; take another one"
        )),
        None => Ok(()),
    }
}

/// Whether there is room for one, without those that somebody took
pub(crate) fn check_room(claim: &Claim, automatic: Automatic) -> Result<String, String> {
    let known = snapshots::list(&claim.folder)?;
    let count = known.iter().filter(|one| one.is_automatic).count();
    let goes = (count + 1).saturating_sub(automatic.kept);
    // One place stays free, because going back needs it.
    if known.len() + 1 - goes >= MAX_SNAPSHOTS {
        return Err(format!(
            "there are {} snapshots already, so the machine gets no automatic ones until you \
             delete some",
            known.len()
        ));
    }
    // Older versions let everybody take such names, so there can be any number.
    let number = |one: &Snapshot| number_in(&one.name)?.parse::<u32>().ok();
    let last = known.iter().filter_map(number).max().unwrap_or(0);
    let is_free = |name: &String| !known.iter().any(|one| one.name == *name);
    let next = last.checked_add(1).map(|next| format!("{NAME} {next}"));
    // There are fewer than that.
    let mut others = (1..=MAX_SNAPSHOTS).map(|number| format!("{NAME} {number}"));
    let name = next.or_else(|| others.find(is_free));
    name.ok_or_else(|| "there is no name left for an automatic snapshot".into())
}

/// Takes one of a machine that is off or saved, and removes the oldest ones for good
/// that are too many then.
pub(crate) fn take(claim: &mut Claim, automatic: Automatic) -> Result<(), String> {
    let name = check_room(claim, automatic)?;
    snapshots::take(claim, &name, true)?;
    step()?;
    snapshots::remove_automatic(claim, automatic.kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_automatic_ones_are_theirs() {
        for name in [
            "Automatic 1",
            "Automatic 4294967295",
            "Automatic  007",
            "Automatic5",
        ] {
            assert!(check_other_name(name).is_err(), "{name}");
        }
        for name in [
            "Automatic",
            "Automatic one",
            "Automatic 1b",
            "My Automatic 1",
            "7",
        ] {
            assert_eq!(check_other_name(name), Ok(()));
        }
    }

    #[test]
    fn hours_and_days_pass() {
        let now = 1_798_000_000;
        assert!(is_due(Often::Hour, None, now) && is_due(Often::Day, None, now));
        assert!(!is_due(Often::Hour, Some(now - 3599), now));
        assert!(is_due(Often::Hour, Some(now - 3600), now));
        assert!(!is_due(Often::Day, Some(now - 3600), now));
        assert!(is_due(Often::Day, Some(now - 86400), now));
        assert!(is_due(Often::Day, Some(now + 100), now));
        assert!(!is_due(Often::Start, None, now));
    }
}
