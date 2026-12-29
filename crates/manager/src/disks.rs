//! Looks at the disks of machines that are off, and gives this computer the space
//! back that their systems do not use.

use crate::{
    Entry,
    images::{self, unusable},
    import, layers,
    library::{Library, cannot, refuse_state, text},
    settings::Disk,
    steps::step,
    trash::size,
};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use vblub_control::files;
use vblub_disk::{
    Access, Base, BaseFormat, Contents, GiveBack, Qcow2, Raw, Report, VolumeState, Weight, look,
};

/// Gets how much is done and how much there is, and returns false to cancel.
pub type GoOn<'a> = &'a mut dyn FnMut(u64, u64) -> bool;

/// So many findings are told one by one.
const TOLD: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskCondition {
    /// Which is no promise: nobody compared what is in the files.
    NothingFound,
    /// The system did not finish its work, as after switching the machine off.
    NotClosed,
    /// A part is in a format that is not known here, or empty.
    Unknown,
    /// In so many places. A system or Disk Utility may repair it.
    Damaged(u64),
    /// The file on this computer itself, which no system sees
    FileDamaged(u64),
}

/// What a look at a disk found
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskCheck {
    /// What the system sees, in bytes
    pub size: u64,
    /// What the files of the disk take on this computer, with those that snapshots and clones
    /// need, too
    pub files: u64,
    /// None if nobody can say it
    pub used: Option<u64>,
    pub condition: DiskCondition,
    /// The first places, one line each
    pub findings: Vec<String>,
    /// What [`Library::shrink_disk`] can give back
    pub can_give_back: u64,
    /// Other files are below this one, which stay as they are.
    pub has_layers: bool,
    pub is_fixed: bool,
}

impl DiskCondition {
    /// In a few words
    pub fn title(self) -> String {
        let places = |count| match count {
            1 => "1 place".into(),
            _ => format!("{count} places"),
        };
        match self {
            Self::NothingFound => "Nothing wrong found".into(),
            Self::NotClosed => "The system did not finish with this disk".into(),
            Self::Unknown => "Cannot say whether anything is wrong".into(),
            Self::Damaged(count) => format!("Damage found in {}", places(count)),
            Self::FileDamaged(count) => {
                format!("The file of the disk is damaged in {}", places(count))
            }
        }
    }

    /// What it means, and what to do
    pub fn advice(self) -> &'static str {
        match self {
            Self::NothingFound => {
                "The lists of files and of free space fit together. Whether the contents of the \
                 files are right, nobody can see from here."
            }
            Self::NotClosed => {
                "That is usual after the machine was switched off without shutting down. Start \
                 it, shut it down in its system, and check again."
            }
            Self::Unknown => {
                "Part of the disk is empty or in a format that vBlub does not know. The check \
                 understands Mac OS Standard and Mac OS Extended."
            }
            Self::Damaged(_) => {
                "Some files may be lost or wrong, and it can get worse while the machine is used. \
                 Nothing was changed. Take a snapshot first, so that you can come back. Then start \
                 the machine once, because the system repairs some of it, or start it from its \
                 install disc and use Disk Utility there. Then check again."
            }
            Self::FileDamaged(_) => {
                "Parts of the disk may be lost, and no system can repair that, because it does \
                 not see this file. Nothing was changed. Copy what you need out of the machine \
                 now, or go back to a snapshot from before."
            }
        }
    }
}

/// How giving back ended
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shrunk {
    /// The size of the file before and now, which can be the same
    Done {
        old: u64,
        new: u64,
    },
    /// It is not certain what is empty.
    Refused(DiskCondition),
    Cancelled,
}

/// The disk of a machine that nobody else uses
struct Place {
    path: PathBuf,
    is_growing: bool,
}

fn place(folder: &Path, disk: Disk, is_second: bool) -> Result<Place, String> {
    let file = disk.file_at(is_second);
    let file = file.ok_or("the machine does not have this disk")?;
    Ok(Place {
        path: folder.join(file),
        is_growing: disk == Disk::Growing,
    })
}

/// The first findings that matter, with the names of their volumes
fn tell(report: &Report, contents: Option<&Contents>) -> impl Iterator<Item = String> {
    let damage = report.findings.iter();
    let damage = damage.filter(|finding| finding.weight() == Weight::Damage);
    damage.map(move |finding| {
        let volume = finding.volume.zip(contents);
        let volume = volume.and_then(|(at, contents)| contents.volumes.get(at));
        match volume.filter(|volume| !volume.name.is_empty()) {
            // The name comes from the guest.
            Some(volume) => format!("{:?}: {finding}", volume.name),
            None => finding.to_string(),
        }
    })
}

fn condition(contents: &Contents) -> DiskCondition {
    let is_any = |state| contents.volumes.iter().any(|volume| volume.state == state);
    if contents.report.damage > 0 {
        DiskCondition::Damaged(contents.report.damage)
    } else if is_any(VolumeState::NotClosed) {
        DiskCondition::NotClosed
    } else if contents.is_clean() {
        DiskCondition::NothingFound
    } else {
        DiskCondition::Unknown
    }
}

fn length(path: &Path) -> Result<u64, String> {
    Ok(path.metadata().map_err(cannot("read", path))?.len())
}

/// What a file takes on this computer. A copy of a raw image can have holes.
fn taken(path: &Path) -> Result<u64, String> {
    let length = length(path)?;
    let used = File::open(path).ok().and_then(|file| import::used(&file));
    Ok(used.map_or(length, |used| used.min(length)))
}

/// Also returns the contents, unless a file is damaged. None if cancelled.
fn check(place: &Place, go_on: GoOn) -> Result<Option<(DiskCheck, Option<Contents>)>, String> {
    let path = &place.path;
    let mut found = DiskCheck {
        size: images::size(path, place.is_growing)?,
        files: taken(path)?,
        used: None,
        condition: DiskCondition::Unknown,
        findings: vec![],
        can_give_back: 0,
        has_layers: false,
        is_fixed: !place.is_growing,
    };
    let mut disk: Box<dyn Base> = if place.is_growing {
        let mut files = images::bases(path)?;
        found.has_layers = !files.is_empty();
        for (file, _) in &files {
            found.files += taken(file)?;
        }
        files.insert(0, (path.clone(), BaseFormat::Qcow2));
        let mut damage = 0;
        // Each by itself, because what a damaged one says about the disk is nothing
        // to go by
        for (file, format) in files {
            if format != BaseFormat::Qcow2 {
                continue;
            }
            let image = Qcow2::open(images::open(&file, Access::Read)?, Access::Read);
            let layer = image.and_then(|image| image.look());
            let report = layer.map_err(unusable(&file))?.report;
            damage += report.damage;
            let left = TOLD - found.findings.len();
            found.findings.extend(tell(&report, None).take(left));
        }
        if damage > 0 {
            found.condition = DiskCondition::FileDamaged(damage);
            return Ok(Some((found, None)));
        }
        let file = images::open(path, Access::Read)?;
        Box::new(images::open_layer(path, file, Access::Read, 0)?)
    } else {
        let file = images::open(path, Access::Read)?;
        Box::new(Raw::open(file, Access::Read).map_err(unusable(path))?)
    };
    let Some(contents) = look(&mut *disk, go_on).map_err(unusable(path))? else {
        return Ok(None);
    };
    found.used = contents.used();
    found.condition = condition(&contents);
    let findings = tell(&contents.report, Some(&contents));
    found.findings = findings.take(TOLD).collect();
    if found.condition == DiskCondition::NothingFound && place.is_growing {
        let image = Qcow2::open(images::open(path, Access::Read)?, Access::Read);
        let bytes = image.and_then(|image| image.can_give_back(&contents));
        found.can_give_back = bytes.map_err(unusable(path))?;
    }
    Ok(Some((found, Some(contents))))
}

fn check_room(needed: u64, free: Option<u64>) -> Result<(), String> {
    match free.filter(|free| *free < needed) {
        Some(free) => Err(format!(
            "the new file of the disk can need up to {} until the old one is gone, and only {} \
             are free",
            size(needed),
            size(free)
        )),
        // Not every system says it.
        None => Ok(()),
    }
}

/// Writes the disk again without what is empty, and compares both. Until the last
/// moment, the disk is the old file, and then the new one, which is complete.
fn shrink(path: &Path, contents: &Contents, go_on: GoOn) -> Result<Shrunk, String> {
    let old = length(path)?;
    let image = Qcow2::open(images::open(path, Access::Read)?, Access::Read);
    let needed = image.and_then(|image| image.room_to_give_back(contents));
    let free = path.parent().and_then(crate::import::free);
    check_room(needed.map_err(unusable(path))?, free)?;

    let new_path = PathBuf::from(files::new_file(&text(path)?));
    let mut write = || {
        let mut image =
            images::open_layer(path, images::open(path, Access::Write)?, Access::Write, 0)?;
        let new = files::create(&new_path).map_err(cannot("create", &new_path))?;
        image.give_back(new, go_on).map_err(unusable(path))
    };
    // Windows does not replace open files, so all of them are closed from here on.
    let result = write();
    step()?;
    let new = match result {
        Ok(GiveBack::Done(new)) if new < old => new,
        other => {
            layers::remove(&new_path)?;
            return Ok(match other? {
                GiveBack::Done(_) => Shrunk::Done { old, new: old },
                GiveBack::Cancelled => Shrunk::Cancelled,
                GiveBack::Refused { layer, contents } => Shrunk::Refused(match contents {
                    Some(contents) => condition(&contents),
                    None => DiskCondition::FileDamaged(layer.report.damage),
                }),
            });
        }
    };
    files::rename(&new_path, path)
        .and_then(|()| files::sync_folder(path))
        .map_err(cannot("replace", path))?;
    step()?;
    Ok(Shrunk::Done { old, new })
}

impl Library {
    /// Only reads. The machine must be off, and cannot start meanwhile. None if
    /// `go_on` cancels.
    pub fn check_disk(
        &self,
        entry: &Entry,
        is_second: bool,
        go_on: GoOn,
    ) -> Result<Option<DiskCheck>, String> {
        let claim = refuse_state(self.claim(entry)?)?;
        let place = place(&claim.folder, claim.settings.disk_at(is_second), is_second)?;
        Ok(check(&place, go_on)?.map(|(found, _)| found))
    }

    /// Makes the file of a growing disk smaller by what its system does not use.
    /// The old file is gone for good then: every byte that the system uses was
    /// compared. What snapshots and clones need stays as it is.
    pub fn shrink_disk(
        &self,
        entry: &Entry,
        is_second: bool,
        go_on: GoOn,
    ) -> Result<Shrunk, String> {
        // Nobody uses the machine from the first look to the new file.
        let claim = self.claim_disks(entry)?;
        let place = place(&claim.folder, claim.settings.disk_at(is_second), is_second)?;
        if !place.is_growing {
            return Err("a disk of fixed size always takes all of its space".into());
        }
        images::refuse_saved(&place.path)?;
        // Looking takes one part of four, and then comes the same again with
        // writing and comparing.
        let found = check(&place, &mut |done, all| go_on(done, all.saturating_mul(4)))?;
        let Some((found, contents)) = found else {
            return Ok(Shrunk::Cancelled);
        };
        let clean = found.condition == DiskCondition::NothingFound;
        let Some(contents) = contents.filter(|_| clean) else {
            return Ok(Shrunk::Refused(found.condition));
        };
        let size = contents.size;
        shrink(&place.path, &contents, &mut |done, _| {
            go_on(size.saturating_add(done), size.saturating_mul(4))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layers::tests::Folder,
        settings::Settings,
        steps::kill_after,
        volumes::{self, FIRST, put32},
    };
    use std::{
        fs,
        io::{Read, Seek, SeekFrom, Write},
    };
    use vblub_disk::Opened;

    #[cfg(target_os = "linux")]
    #[test]
    fn holes_in_a_file_take_no_space() {
        let folder = Folder::new("holes-take-nothing");
        fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join("disk.img");
        let mut file = File::create(&path).unwrap();
        file.write_all(&[7; 10_000]).unwrap();
        file.set_len(50_000_000).unwrap();
        file.sync_all().unwrap();
        assert_eq!(length(&path), Ok(50_000_000));
        let taken = taken(&path).unwrap();
        assert!((10_000..1_000_000).contains(&taken), "{taken}");
    }

    fn all(_: u64, _: u64) -> bool {
        true
    }

    fn open(path: &Path, access: Access) -> Qcow2 {
        images::open_layer(path, images::open(path, access).unwrap(), access, 0).unwrap()
    }

    fn read(path: &Path) -> Vec<u8> {
        let mut bytes = vec![];
        open(path, Access::Read).read_to_end(&mut bytes).unwrap();
        bytes
    }

    /// A machine whose disk has a volume, and deleted files behind it
    fn example(folder: &Folder, fixed: bool) -> (Library, Entry, volumes::Made) {
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let disk = if fixed { Disk::Fixed } else { Disk::Growing };
        let settings = Settings::for_tests(firmware, disk);
        let mut made = volumes::plus();
        let place =
            made.start + made.free * made.block..made.start + (made.blocks - 2) * made.block;
        for (n, byte) in made.bytes[place].iter_mut().enumerate() {
            *byte = (n * n % 251) as u8;
        }
        let entry = library.create(&settings, made.bytes.len() as u64).unwrap();
        let path = entry.folder.join(settings.disk.file().unwrap());
        if fixed {
            fs::write(&path, &made.bytes).unwrap();
        } else {
            let mut disk = open(&path, Access::Write);
            disk.write_all(&made.bytes).unwrap();
            disk.flush().unwrap();
        }
        (library, entry, made)
    }

    #[test]
    fn looks_say_what_to_do() {
        let folder = Folder::new("disk-looks");
        let (library, entry, made) = example(&folder, false);
        let path = entry.folder.join("disk.qcow2");
        let check = || {
            library
                .check_disk(&entry, false, &mut all)
                .unwrap()
                .unwrap()
        };
        let write = |at: usize, data: &[u8]| {
            let mut disk = open(&path, Access::Write);
            disk.seek(SeekFrom::Start(at as u64)).unwrap();
            disk.write_all(data).unwrap();
            disk.flush().unwrap();
        };
        let found = check();
        assert_eq!(found.condition, DiskCondition::NothingFound);
        assert_eq!(found.size, made.bytes.len() as u64);
        assert_eq!(found.files, taken(&path).unwrap());
        assert!(found.used.unwrap() < found.size && found.findings.is_empty());
        assert!(found.can_give_back > 0 && !found.has_layers && !found.is_fixed);

        // A file that claims blocks of another one, as in the tests of `vblub_disk`
        let mut bytes = made.bytes.clone();
        let file = made.file(FIRST);
        put32(&mut bytes, file + 88 + 16, 0xffff);
        write(0, &bytes);
        let found = check();
        assert!(matches!(found.condition, DiskCondition::Damaged(1..)));
        assert!(!found.findings.is_empty() && found.can_give_back == 0);
        let result = library.shrink_disk(&entry, false, &mut all).unwrap();
        assert_eq!(result, Shrunk::Refused(found.condition));
        assert!(read(&path) == bytes);

        // Bit 8 of the attributes: it was closed. The copy says the same.
        let mut bytes = made.bytes.clone();
        for header in [made.header, made.copy] {
            put32(&mut bytes, header + 4, 0);
        }
        write(0, &bytes);
        assert_eq!(check().condition, DiskCondition::NotClosed);

        write(0, &vec![0; bytes.len()]);
        assert_eq!(check().condition, DiskCondition::Unknown);

        // Now the file itself: the first entry of its table leads nowhere.
        write(0, &made.bytes);
        let mut file = File::options().read(true).write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(40)).unwrap();
        let mut table = [0; 8];
        file.read_exact(&mut table).unwrap();
        file.seek(SeekFrom::Start(u64::from_be_bytes(table)))
            .unwrap();
        file.read_exact(&mut table).unwrap();
        file.seek(SeekFrom::Start(
            u64::from_be_bytes(table) & 0xff_ffff_ffff_fe00,
        ))
        .unwrap();
        file.write_all(&(1u64 << 63 | 1 << 40).to_be_bytes())
            .unwrap();
        drop(file);
        let found = check();
        assert!(
            matches!(found.condition, DiskCondition::FileDamaged(1..)),
            "{found:?}"
        );
        assert_eq!((found.used, found.can_give_back), (None, 0));
    }

    #[test]
    fn fixed_disks_are_only_looked_at() {
        let folder = Folder::new("disk-fixed");
        let (library, entry, _) = example(&folder, true);
        let found = library
            .check_disk(&entry, false, &mut all)
            .unwrap()
            .unwrap();
        assert_eq!(found.condition, DiskCondition::NothingFound);
        assert!(found.is_fixed && found.can_give_back == 0);
        let result = library.shrink_disk(&entry, false, &mut all);
        assert!(result.unwrap_err().contains("fixed size"));
        let result = library.check_disk(&entry, true, &mut all);
        assert!(result.unwrap_err().contains("does not have"));
        // Somebody cancels at once.
        let result = library.check_disk(&entry, false, &mut |_, _| false);
        assert_eq!(result, Ok(None));
    }

    /// What the system uses is the same, and all of it is there after each step.
    #[test]
    fn space_is_given_back() {
        for with_snapshot in [false, true] {
            for steps in 0.. {
                let folder = Folder::new(&format!("shrink-{with_snapshot}-{steps}"));
                let (library, entry, made) = example(&folder, false);
                let path = entry.folder.join("disk.qcow2");
                let mut expected = made.bytes.clone();
                let deleted = made.start + made.free * made.block;
                let empty = (made.blocks - 2 - made.free) * made.block;
                if with_snapshot {
                    library.take_snapshot(&entry, "One").unwrap();
                    // Only this comes after the snapshot.
                    let mut disk = open(&path, Access::Write);
                    disk.seek(SeekFrom::Start(deleted as u64)).unwrap();
                    disk.write_all(&vec![9; empty]).unwrap();
                    disk.flush().unwrap();
                    expected[deleted..][..empty].fill(9);
                }
                let below: Vec<_> = layers::below(&entry.folder, "disk.qcow2").unwrap();
                let below = below
                    .first()
                    .map(|layer| fs::read(entry.folder.join(layer)).unwrap());
                let found = library
                    .check_disk(&entry, false, &mut all)
                    .unwrap()
                    .unwrap();
                assert_eq!(found.has_layers, with_snapshot);
                let result = kill_after(steps, || library.shrink_disk(&entry, false, &mut all));
                // The next one who uses the machine finds one whole disk.
                drop(library.claim(&entry).unwrap());
                let now = read(&path);
                assert_eq!(now.len(), expected.len());
                assert!(now[..deleted] == expected[..deleted], "{steps}");
                assert!(!entry.folder.join("disk.qcow2.new").exists());
                let layers = layers::below(&entry.folder, "disk.qcow2").unwrap();
                let layer = layers
                    .first()
                    .map(|layer| fs::read(entry.folder.join(layer)).unwrap());
                assert!(layer == below);
                let after = library
                    .check_disk(&entry, false, &mut all)
                    .unwrap()
                    .unwrap();
                assert_eq!((after.condition, after.used), (found.condition, found.used));
                let Ok(result) = result else {
                    continue;
                };
                assert_eq!(steps, 2, "{with_snapshot} {result:?} {found:?}");
                let Shrunk::Done { old, new } = result else {
                    panic!("{result:?}");
                };
                assert!(new < old, "{old} {new}");
                assert_eq!(new, path.metadata().unwrap().len());
                assert!(after.can_give_back < found.can_give_back);
                if with_snapshot {
                    // It still has everything, also what was deleted.
                    library.go_back_unchecked(&entry, "One", true).unwrap();
                    assert!(read(&path) == made.bytes);
                }
                break;
            }
        }
    }

    #[test]
    fn giving_back_can_be_cancelled_and_refused() {
        let folder = Folder::new("shrink-refused");
        let (library, entry, made) = example(&folder, false);
        let path = entry.folder.join("disk.qcow2");
        let before = fs::read(&path).unwrap();
        // In each of its parts, and the count never goes back.
        for part in 0..4 {
            let mut last = 0;
            let mut go_on = |done: u64, all: u64| {
                assert!(done >= last && done <= all && all == 4 * made.bytes.len() as u64);
                last = done;
                done * 4 < all * part
            };
            let result = library.shrink_disk(&entry, false, &mut go_on);
            assert_eq!(result, Ok(Shrunk::Cancelled), "{part}");
            assert!(!entry.folder.join("disk.qcow2.new").exists());
        }
        let is_whole = |image: &Opened| image.look().unwrap().report.damage == 0;
        assert!(is_whole(
            &Qcow2::open(File::open(&path).unwrap(), Access::Read).unwrap()
        ));
        fs::write(entry.folder.join("run/state"), "saved").unwrap();
        for result in [
            library.shrink_disk(&entry, false, &mut all).map(|_| ()),
            library.check_disk(&entry, false, &mut all).map(|_| ()),
        ] {
            assert!(result.unwrap_err().contains("saved"));
        }
        assert!(fs::read(&path).unwrap() == before);
        assert!(check_room(5_000_000_000, Some(4_000_000_000)).is_err());
        assert_eq!(check_room(5, Some(5)).and(check_room(5, None)), Ok(()));
    }
}
