//! Makes, changes and deletes machines that are off, for clients. It needs only the files of the library,
//! and can take long, so each change has a thread of its own. The locks in the library
//! keep two of them apart, and a change apart from a start.
//!
//! What is not possible here is only for the person: other networks than the internet,
//! what the machine sees of this computer, locks, firmware and the ROM of its card.

use super::{Asker, Done, Holder, HostNews, clients::Kind};
use crate::{
    Abilities, CloneKind, Library, Network, Settings, WentBack,
    api::{Answer, Change, New},
    assistants::Extras,
    home_networks,
    library::{MAX_DISK_SIZE, included_firmware},
    settings::Disk,
    trash::size,
};
use std::{path::Path, thread};
use vblub_control::ErrorKind;
use vblub_net::HomeNetwork;

pub(super) enum Work {
    Snapshot(String),
    GoBack(String),
    Change(Change),
    /// With its path
    Disc(Option<String>),
    /// With the path of the disc
    Create(New, Option<String>),
    /// With its name
    Copy(String),
    Delete,
    /// If there are so many things in it
    EmptyTrash(usize),
}

/// What the caller may, besides that
pub(super) struct Rights {
    is_assistant: bool,
    /// To the network at home
    opens: bool,
    /// With a machine that it makes, if it is an assistant
    made: Option<Abilities>,
}

impl Rights {
    pub fn new(is_assistant: bool, extras: Extras) -> Self {
        Self {
            is_assistant,
            opens: extras.opens,
            made: extras.made,
        }
    }
}

const OPENS: &str = "opening ports to the home network is off for AI assistants; the person can \
     change that in the settings of vBlub";

impl<T: FnMut(&str, HostNews)> Holder<T> {
    /// `id` is empty if it is about no machine that there is.
    pub(super) fn begin_work(
        &self,
        asker: Asker,
        id: &str,
        work: Work,
        rights: Rights,
    ) -> Result<Option<Answer>, (ErrorKind, String)> {
        let not_now = |reason: &str| Err((ErrorKind::NotNow, reason.to_string()));
        if self.machines.contains_key(id) {
            return not_now("this needs a machine that is off");
        }
        let library = self.library.clone().filter(|_| self.starts_for_clients);
        let Some(library) = library else {
            return not_now("this program changes no machines that are off");
        };
        let (id, program) = (id.to_string(), self.program.clone());
        let mut reply = self.reply_to(asker, Kind::Files);
        let known = self.known();
        thread::spawn(move || {
            let library = Library::open_existing(&library);
            let library = library.map(|library| library.knowing(known));
            let result = library.and_then(|it| do_work(&it, &program, &id, work, rights));
            reply.send(Some(result.map(Done::Files)));
        });
        Ok(None)
    }
}

fn do_work(
    library: &Library,
    program: &Path,
    id: &str,
    work: Work,
    rights: Rights,
) -> Result<Answer, String> {
    let work = match work {
        Work::Create(new, dvd) => return create(library, program, new, dvd, rights.made.as_ref()),
        Work::EmptyTrash(count) => return empty_trash(library, count),
        work => work,
    };
    let entry = library.with_id(id)?;
    match work {
        Work::Create(..) | Work::EmptyTrash(_) => {}
        Work::Copy(name) => {
            // It takes almost no space, and a new address is the usual way, too.
            let (kind, made) = (CloneKind::Linked, rights.made.as_ref());
            let copy = library.clone_for(&entry, &name, kind, false, made)?;
            return Ok(Answer::Created { machine: copy.id });
        }
        Work::Delete => {
            library.delete(&entry)?;
        }
        Work::Snapshot(name) => {
            library.take_snapshot(&entry, &name)?;
        }
        Work::GoBack(name) => {
            // Automatic ones go when there are too many. An assistant that goes back often
            // would push out those of the person.
            let is_automatic = !rights.is_assistant;
            let went = library.go_back_for(&entry, &name, program, is_automatic)?;
            return Ok(match went {
                WentBack::NothingDifferent => Answer::WentBack {
                    changed: false,
                    kept: None,
                    only_disks: false,
                },
                WentBack::Done { kept, only_disks } => Answer::WentBack {
                    changed: true,
                    kept,
                    only_disks: only_disks.is_some(),
                },
            });
        }
        Work::Disc(dvd) => {
            let old = entry.settings.clone()?;
            let new = Settings { dvd, ..old.clone() };
            library.change_from(&entry, Some(&old), &new)?;
        }
        Work::Change(change) => {
            let old = entry.settings.clone()?;
            let new = settings_after(&change, &old, rights.opens, near)?;
            let sizes = [change.disk, change.second_disk];
            let has = [false, true].map(|is_second| old.disk_at(is_second) != Disk::None);
            let known = library.disk_sizes(&entry);
            check_sizes(sizes, has, known)?;
            library.change_from(&entry, Some(&old), &new)?;
            let mut has_changed = new != old;
            for (is_second, size) in [false, true].into_iter().zip(sizes) {
                let Some(size) = size.map(bytes) else {
                    continue;
                };
                let result = if has[usize::from(is_second)] {
                    library.enlarge_disk(&entry, is_second, size)
                } else {
                    // It becomes the first one that the machine does not have.
                    library.add_disk(&entry, Disk::Growing, size)
                };
                result.map_err(|problem| match has_changed {
                    true => format!("only a part was changed: {problem}"),
                    false => problem,
                })?;
                has_changed = true;
            }
        }
    }
    Ok(Answer::Done)
}

/// Everything that nobody chose is as the window proposes it.
fn create(
    library: &Library,
    program: &Path,
    new: New,
    dvd: Option<String>,
    made: Option<&Abilities>,
) -> Result<Answer, String> {
    let disk = new.disk.unwrap_or(new.system.suggested_disk());
    check_sizes([Some(disk), None], [false; 2], [None; 2])?;
    let firmware = match included_firmware(program) {
        Some(included) => library.keep_firmware(&included)?,
        // Without a package, most people have one file for all machines.
        None => {
            let entries = library.list()?.into_iter().rev();
            // One from elsewhere can name any file.
            let mut known = entries
                .filter(|entry| library.is_theirs(&entry.folder))
                .filter_map(|entry| Some(entry.settings.ok()?.firmware));
            let none =
                "there is no firmware for a new machine; the person has to make the first one";
            known.next().ok_or(none)?
        }
    };
    let old = Settings::new(new.name, new.system, firmware);
    let settings = Settings {
        memory: new.memory.unwrap_or(old.memory),
        processor: new.processor.unwrap_or(old.processor),
        network: match new.internet {
            true => Network::Nat,
            false => Network::Isolated,
        },
        dvd,
        ..old
    };
    let entry = library.create_empty(&settings, bytes(disk), made)?;
    Ok(Answer::Created { machine: entry.id })
}

/// Only if somebody knows how much it is. Nobody gets the names, which can be those of
/// machines that an assistant may not know of.
fn empty_trash(library: &Library, count: usize) -> Result<Answer, String> {
    let all = library.trash()?;
    if all.len() != count {
        let things = match all.len() {
            0 => return Err("the trash is empty".into()),
            1 => "is 1 thing".to_string(),
            count => format!("are {count} things"),
        };
        let space = library.space_in_trash(&all)?;
        return Err(format!(
            "nothing was destroyed: there {things} in the trash and not {count}; {} would become \
             free",
            size(space)
        ));
    }
    library.empty_trash(&all)?;
    Ok(Answer::Done)
}

fn bytes(gigabytes: u32) -> u64 {
    u64::from(gigabytes) << 30
}

/// The network at home, as the window proposes it
fn near() -> Result<HomeNetwork, String> {
    let networks = home_networks().map_err(|error| error.to_string())?;
    let near = networks
        .first()
        .ok_or("this computer is in no home network now")?;
    Ok(near.network)
}

/// Before anything changes
fn check_sizes(
    sizes: [Option<u32>; 2],
    has: [bool; 2],
    known: [Option<u64>; 2],
) -> Result<(), String> {
    for (size, known) in sizes.into_iter().zip(known) {
        let Some(size) = size else {
            continue;
        };
        if !(1..=MAX_DISK_SIZE).contains(&size.into()) {
            return Err(format!(
                "the size of a disk must be 1 to {MAX_DISK_SIZE} GB"
            ));
        }
        if let Some(known) = known.filter(|known| bytes(size) <= *known) {
            return Err(format!(
                "a disk can only become larger; this one has {:.1} GB",
                known as f64 / f64::from(1 << 30)
            ));
        }
    }
    if sizes[1].is_some() && !has[0] && sizes[0].is_none() {
        return Err("the machine needs a first hard disk before a second one".into());
    }
    Ok(())
}

/// Without the disks. `near` finds the network at home.
fn settings_after(
    change: &Change,
    old: &Settings,
    opens: bool,
    near: impl FnOnce() -> Result<HomeNetwork, String>,
) -> Result<Settings, String> {
    let mut new = old.clone();
    if let Some(name) = &change.name {
        new.name.clone_from(name);
    }
    new.memory = change.memory.unwrap_or(old.memory);
    new.processor = change.processor.unwrap_or(old.processor);
    if let Some(internet) = change.internet {
        if !matches!(old.network, Network::Isolated | Network::Nat) {
            return Err(format!(
                "the person chose the network \"{}\" for this machine, and only they change that",
                old.network.name()
            ));
        }
        new.network = if internet {
            Network::Nat
        } else {
            Network::Isolated
        };
        // Whoever connected these did not think of the internet.
        let sees_files = old.shared_folder.is_some() || old.real_disk.is_some();
        if sees_files && new.network != old.network && internet {
            return Err(
                "the machine reads files of this computer, so only the person connects it with \
                 the internet"
                    .into(),
            );
        }
    }
    if let Some(forwards) = &change.forwards {
        new.forwards.clone_from(forwards);
    }
    match change.open {
        Some(true) if !opens => return Err(OPENS.into()),
        Some(true) if old.open_to.is_none() => new.open_to = Some(near()?),
        Some(false) => new.open_to = None,
        Some(true) | None => {}
    }
    if new.forwards.is_empty() && change.open.is_none() {
        new.open_to = None;
    }
    // Any port of an open machine is open, too.
    if new.open_to.is_some() && new.forwards != old.forwards && !opens {
        return Err(OPENS.into());
    }
    new.check()?;
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChosenDisk, Forward, Processor};

    fn old() -> Settings {
        let rom = if cfg!(windows) { "C:\\rom" } else { "/rom" };
        Settings::for_tests(rom.into(), Disk::Growing)
    }

    fn port(here: u16) -> Forward {
        Forward { here, machine: 80 }
    }

    fn home() -> HomeNetwork {
        "192.168.1.0/24".parse().unwrap()
    }

    #[track_caller]
    fn after(change: &Change, old: &Settings, opens: bool) -> Settings {
        settings_after(change, old, opens, || Ok(home())).unwrap()
    }

    #[track_caller]
    fn refused(change: &Change, old: &Settings, opens: bool, part: &str) {
        let result = settings_after(change, old, opens, || Ok(home()));
        let problem = result.unwrap_err();
        assert!(problem.contains(part), "{problem}");
    }

    #[test]
    fn only_what_is_named_changes() {
        let change = Change {
            name: Some("New".into()),
            memory: Some(512),
            processor: Some(Processor::Ppc7400),
            internet: Some(true),
            forwards: Some(vec![port(8080)]),
            ..Change::default()
        };
        let old = old();
        let expected = Settings {
            name: "New".into(),
            memory: 512,
            processor: Processor::Ppc7400,
            network: Network::Nat,
            forwards: vec![port(8080)],
            ..old.clone()
        };
        assert_eq!(after(&change, &old, false), expected);
        assert_eq!(after(&Change::default(), &expected, false), expected);
        let too_much = Change {
            memory: Some(4096),
            ..Change::default()
        };
        refused(&too_much, &old, false, "the memory must be");
    }

    #[test]
    fn only_the_internet_goes_on_and_off() {
        let [on, off] = [true, false].map(|on| Change {
            internet: Some(on),
            ..Change::default()
        });
        for network in [Network::None, Network::Host] {
            let old = Settings { network, ..old() };
            for change in [&on, &off] {
                refused(change, &old, true, "only they change that");
            }
        }
        // It reads a folder or a disk of this computer.
        let shares = Settings {
            shared_folder: Some(
                if cfg!(windows) {
                    "C:\\shared"
                } else {
                    "/shared"
                }
                .into(),
            ),
            ..old()
        };
        let disk = ChosenDisk {
            model: "Old Disk".into(),
            serial: None,
            size: 1 << 30,
        };
        let reads = Settings {
            real_disk: Some(disk),
            ..old()
        };
        for old in [shares, reads] {
            refused(&on, &old, true, "reads files of this computer");
            let connected = Settings {
                network: Network::Nat,
                ..old.clone()
            };
            assert_eq!(after(&on, &connected, true), connected);
            assert_eq!(after(&off, &connected, true), old);
        }
    }

    #[test]
    fn ports_open_only_with_their_switch() {
        let closed = Settings {
            network: Network::Nat,
            forwards: vec![port(8080)],
            ..old()
        };
        let open = Settings {
            open_to: Some("10.0.0.0/24".parse().unwrap()),
            ..closed.clone()
        };
        let change = |forwards: Option<Vec<Forward>>, open| Change {
            forwards,
            open,
            ..Change::default()
        };
        let opens = change(None, Some(true));
        refused(&opens, &closed, false, OPENS);
        assert_eq!(after(&opens, &closed, true).open_to, Some(home()));
        assert_eq!(after(&opens, &open, true), open);
        // One more port of an open machine
        let more = change(Some(vec![port(8080), port(9090)]), None);
        refused(&more, &open, false, OPENS);
        assert_eq!(after(&more, &open, true).open_to, open.open_to);
        assert_eq!(after(&more, &closed, false).forwards.len(), 2);
        // Less is always possible.
        assert_eq!(after(&change(None, Some(false)), &open, false), closed);
        let none = after(&change(Some(vec![]), None), &open, false);
        assert_eq!((none.forwards, none.open_to), (vec![], None));
        let both = change(Some(vec![port(9090)]), Some(false));
        assert_eq!(after(&both, &open, false).open_to, None);
        let empty = change(Some(vec![]), Some(true));
        refused(&empty, &open, true, "without a forwarded port");
        let isolated = Change {
            internet: Some(false),
            ..Change::default()
        };
        refused(&isolated, &closed, true, "need the network nat");
    }

    #[test]
    fn sizes_are_checked_first() {
        let gb = |size: u32| Some(bytes(size));
        let check = |sizes, has, known| check_sizes(sizes, has, known).is_ok();
        assert!(check([Some(21), Some(1)], [true, false], [gb(20), None]));
        assert!(check([Some(1), Some(2048)], [false; 2], [None; 2]));
        assert!(!check([Some(20), None], [true, false], [gb(20), None]));
        assert!(!check([None, Some(5)], [false; 2], [None; 2]));
        assert!(!check([Some(0), None], [false; 2], [None; 2]));
        assert!(!check([Some(2049), None], [false; 2], [None; 2]));
        assert!(!check([None, Some(3)], [true; 2], [gb(20), gb(4)]));
    }
}
