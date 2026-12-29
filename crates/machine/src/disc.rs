//! A drive for CDs and DVDs: the packet commands of the MMC-3 and SPC-3
//! standards.

use crate::{
    ata::{Image, Problem, read_image},
    storage::{Finished, Job, Outcome, Storage},
};
use std::{
    io::{self, SeekFrom},
    mem,
    sync::Arc,
};
use vblub_state::{Reader, State, StateError, Writer};

pub const SECTOR: usize = 2048;
/// More than this many sectors in one command would need too much memory.
const MAX_SECTORS: u32 = 0xffff;
/// A larger disc must be a DVD.
const LARGEST_CD: u32 = 450_000;
/// A larger DVD must have two layers.
const LARGEST_LAYER: u32 = 2_298_496;

const PROFILE_CD: u16 = 0x08;
const PROFILE_DVD: u16 = 0x10;

/// Reason of a failure: sense key, additional code and its qualifier
type Sense = [u8; 3];
const NO_DISC: Sense = [2, 0x3a, 0];
const READ_ERROR: Sense = [3, 0x11, 0];
const UNKNOWN_COMMAND: Sense = [5, 0x20, 0];
const OUT_OF_RANGE: Sense = [5, 0x21, 0];
const INVALID_FIELD: Sense = [5, 0x24, 0];
const WRONG_DISC: Sense = [5, 0x30, 2];
const LOCKED: Sense = [5, 0x53, 2];
/// There may be another disc than before.
const CHANGED: Sense = [6, 0x28, 0];

/// What the guest does not know yet. A disc that replaces another one goes
/// through all of these, so that the guest forgets the old one first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum News {
    None,
    /// The disc was taken out. If there is a new one, it is not ready yet.
    Removed,
    Inserted,
    /// The guest asked for events and heard of the new disc, but commands still
    /// have to fail once.
    Announced,
}

pub enum Reply {
    Data(Vec<u8>),
    /// With the sense key
    Failed(u8),
    /// The disc has to be read first; `finish_read` has the reply then.
    Later(Job),
}

/// Size of the partition map that is added to a volume without one
const MAP_BYTES: usize = 0x8000;

pub struct Disc {
    /// None if the drive is empty
    image: Option<Storage>,
    /// If discs are read on threads of their own
    finished: Option<Arc<Finished>>,
    /// The part of the reply that comes before what is read now
    begun: Vec<u8>,
    /// Empty, or a partition map that comes before the image
    map: Vec<u8>,
    sectors: u32,
    locked: bool,
    news: News,
    sense: Sense,
}

fn short(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

fn long(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Minute, second and frame of a sector
fn time(sector: u32) -> [u8; 4] {
    let frames = sector + 150;
    let [minute, second, frame] = [frames / 4500, frames / 75 % 60, frames % 75];
    [0, minute.min(255) as u8, second as u8, frame as u8]
}

/// Puts the length of `body` before it, in two bytes.
fn with_length(body: &[u8]) -> Vec<u8> {
    let mut data = (body.len() as u16).to_be_bytes().to_vec();
    data.extend(body);
    data
}

/// First sector and number of sectors, if the packet reads the disc
fn wanted_sectors(packet: &[u8]) -> Option<(u32, u32)> {
    let count = match packet[0] {
        0x28 => short(&packet[7..]).into(),
        0xa8 => long(&packet[6..]),
        // Only the 2048 bytes that belong to the user
        0xbe if packet[9] & 0xf8 == 0x10 => long(&[0, packet[6], packet[7], packet[8]]),
        _ => return None,
    };
    Some((long(&packet[2..]), count))
}

/// Whether the image is a single Mac volume without a partition map. Images of
/// installation DVDs often are, but Macs only start from discs with a map.
fn is_bare_volume(image: &mut dyn Image) -> io::Result<bool> {
    // The volume's header is 1024 bytes after its start.
    let start = read_image(image, 0, 1026)?;
    let is_volume = matches!(&start[1024..], b"H+" | b"HX" | b"BD");
    Ok(is_volume && !start.starts_with(b"ER"))
}

/// An Apple partition map in the form that Apple's own tools write to discs
fn partition_map(volume_bytes: u64) -> Vec<u8> {
    const BLOCK: usize = 512;
    let first = (MAP_BYTES / BLOCK) as u32;
    let blocks = u32::try_from(volume_bytes / BLOCK as u64).unwrap_or(u32::MAX);
    let mut map = vec![0; MAP_BYTES];
    let mut put = |at: usize, bytes: &[u8]| map[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"ER");
    put(2, &(SECTOR as u16).to_be_bytes());
    let sectors = (first + blocks.min(u32::MAX - first)) / (SECTOR / BLOCK) as u32;
    put(4, &sectors.to_be_bytes());
    for (n, name, kind, start, count) in [
        (1, "Apple", "Apple_partition_map", 1, first - 1),
        (2, "Volume", "Apple_HFS", first, blocks),
    ] {
        let entry = n * BLOCK;
        put(entry, b"PM");
        put(entry + 4, &2u32.to_be_bytes()); // number of entries
        put(entry + 8, &start.to_be_bytes());
        put(entry + 12, &count.to_be_bytes());
        put(entry + 16, name.as_bytes());
        put(entry + 48, kind.as_bytes());
        put(entry + 84, &count.to_be_bytes());
        put(entry + 88, &0x33u32.to_be_bytes()); // valid, in use, readable
    }
    map
}

impl Disc {
    pub fn new(image: Option<Box<dyn Image>>) -> io::Result<Self> {
        let mut drive = Self {
            image: None,
            finished: None,
            begun: vec![],
            map: vec![],
            sectors: 0,
            locked: false,
            news: News::None,
            sense: [0; 3],
        };
        if let Some(image) = image {
            drive.insert(image)?;
        }
        Ok(drive)
    }

    fn insert(&mut self, mut image: Box<dyn Image>) -> io::Result<()> {
        let length = image.seek(SeekFrom::End(0))?;
        let map = if length > 1026 && is_bare_volume(image.as_mut())? {
            partition_map(length)
        } else {
            vec![]
        };
        let sectors = (map.len() as u64 + length) / SECTOR as u64;
        let mut image = Storage::Direct(image);
        if let Some(finished) = &self.finished {
            image.use_thread(finished.clone())?;
        }
        self.image = Some(image);
        self.map = map;
        self.sectors = sectors.try_into().unwrap_or(u32::MAX);
        Ok(())
    }

    /// Reads this disc and those that follow on threads of their own.
    pub fn use_threads(&mut self, finished: &Arc<Finished>) -> io::Result<()> {
        self.finished = Some(finished.clone());
        self.image
            .as_mut()
            .map_or(Ok(()), |image| image.use_thread(finished.clone()))
    }

    pub fn storage(&mut self) -> Option<&mut Storage> {
        self.image.as_mut()
    }

    fn remove(&mut self) {
        self.image = None;
        self.map = vec![];
        self.sectors = 0;
    }

    /// Changes the disc by hand, or takes it out. Returns false if the guest
    /// has locked the tray. The old disc stays if the new one cannot be read.
    pub fn change(&mut self, image: Option<Box<dyn Image>>) -> io::Result<bool> {
        if self.locked && self.image.is_some() {
            return Ok(false);
        }
        let knew_disc = match self.news {
            News::None => self.image.is_some(),
            News::Removed | News::Announced => true,
            News::Inserted => false,
        };
        let is_new = image.is_some();
        match image {
            Some(image) => self.insert(image)?,
            None => self.remove(),
        }
        self.news = if knew_disc {
            News::Removed
        } else if is_new {
            News::Inserted
        } else {
            News::None
        };
        Ok(true)
    }

    /// Forgets what was between the drive and a guest that is gone.
    pub fn restart(&mut self) {
        self.locked = false;
        self.news = News::None;
    }

    pub fn is_empty(&self) -> bool {
        self.image.is_none()
    }

    /// Whether there is a disc as far as the guest can tell
    fn is_ready(&self) -> bool {
        self.image.is_some() && self.news != News::Removed
    }

    /// What follows after the guest noticed that the disc is gone
    fn after_removal(&self) -> News {
        if self.image.is_some() {
            News::Inserted
        } else {
            News::None
        }
    }

    /// `packet` has 12 bytes.
    pub fn execute(&mut self, packet: &[u8], problem: &mut Option<Problem>) -> Reply {
        // How many bytes the host accepts
        let limit = match packet[0] {
            0x03 | 0x12 | 0x1a => packet[4].into(),
            0x42 | 0x43 | 0x46 | 0x4a | 0x51 | 0x52 | 0x5a => short(&packet[7..]).into(),
            0xad | 0xbd => short(&packet[8..]).into(),
            _ => usize::MAX,
        };
        let result = if let Some((start, count)) = wanted_sectors(packet) {
            self.check_disc().and_then(|()| self.read(start, count))
        } else {
            self.dispatch(packet, problem).map(|mut data| {
                data.truncate(limit);
                Reply::Data(data)
            })
        };
        result.unwrap_or_else(|sense| self.fail(sense))
    }

    fn fail(&mut self, sense: Sense) -> Reply {
        self.sense = sense;
        Reply::Failed(sense[0])
    }

    /// The disc must be there, and the guest must know it.
    fn check_disc(&mut self) -> Result<(), Sense> {
        match self.news {
            News::None => {}
            News::Removed => {
                self.news = self.after_removal();
                return Err(NO_DISC);
            }
            News::Inserted | News::Announced => {
                self.news = News::None;
                return Err(CHANGED);
            }
        }
        if self.image.is_none() {
            return Err(NO_DISC);
        }
        Ok(())
    }

    fn dispatch(&mut self, packet: &[u8], problem: &mut Option<Problem>) -> Result<Vec<u8>, Sense> {
        // These work without a disc.
        match packet[0] {
            0x03 => return Ok(self.request_sense()),
            0x12 => return self.inquiry(packet),
            0x1a => return self.mode_sense(packet, 4),
            0x5a => return self.mode_sense(packet, 8),
            0x1b => return self.start_stop(packet),
            0x1e => {
                self.locked = packet[4] & 1 != 0;
                return Ok(vec![]);
            }
            0x46 => return Ok(self.configuration(packet)),
            0x4a => return self.event_status(packet),
            0xbb => return Ok(vec![]),     // speed
            0xbd => return Ok(vec![0; 8]), // no changer
            _ => {}
        }
        self.check_disc()?;
        match packet[0] {
            // Test unit ready, seek, verify, flush
            0x00 | 0x2b | 0x2f | 0x35 => Ok(vec![]),
            0x25 => {
                let mut data = self.sectors.saturating_sub(1).to_be_bytes().to_vec();
                data.extend((SECTOR as u32).to_be_bytes());
                Ok(data)
            }
            // Reads nothing of the sectors, or more than the user's bytes
            0xbe if packet[9] & 0xf8 == 0 => Ok(vec![]),
            0xbe => Err(INVALID_FIELD),
            0x42 => Ok(vec![0, 0x15, 0, 0]), // no music is playing
            0x43 => self.contents(packet),
            0x51 => Ok(self.disc_information()),
            0x52 => Ok(self.track_information()),
            0xad => self.dvd_structure(packet),
            command => {
                *problem = Some(Problem::UnknownPacket(command));
                Err(UNKNOWN_COMMAND)
            }
        }
    }

    fn read(&mut self, start: u32, count: u32) -> Result<Reply, Sense> {
        if u64::from(start) + u64::from(count) > u64::from(self.sectors) {
            return Err(OUT_OF_RANGE);
        }
        if count > MAX_SECTORS {
            return Err(INVALID_FIELD);
        }
        let position = u64::from(start) * SECTOR as u64;
        let end = position + u64::from(count) * SECTOR as u64;
        let map = self.map.len() as u64;
        let data = self.map[position.min(map) as usize..end.min(map) as usize].to_vec();
        if end <= map || count == 0 {
            return Ok(Reply::Data(data));
        }
        self.begun = data;
        let from = position.saturating_sub(map);
        Ok(Reply::Later(Job::Read {
            position: from,
            length: (end - map - from) as usize,
        }))
    }

    /// The reply to a packet when the disc has been read
    pub fn finish_read(&mut self, outcome: Outcome, problem: &mut Option<Problem>) -> Reply {
        let mut data = mem::take(&mut self.begun);
        match outcome {
            Ok(rest) if data.is_empty() => Reply::Data(rest),
            Ok(rest) => {
                data.extend(rest);
                Reply::Data(data)
            }
            Err(_) => {
                *problem = Some(Problem::Image);
                self.fail(READ_ERROR)
            }
        }
    }

    fn request_sense(&mut self) -> Vec<u8> {
        let [key, code, qualifier] = mem::take(&mut self.sense);
        let mut data = vec![0; 18];
        (data[0], data[2], data[7]) = (0x70, key, 10);
        (data[12], data[13]) = (code, qualifier);
        data
    }

    fn inquiry(&self, packet: &[u8]) -> Result<Vec<u8>, Sense> {
        if packet[1] & 1 != 0 {
            return Err(INVALID_FIELD); // no further pages
        }
        // Disc drive with removable discs, 31 more bytes
        let mut data = vec![5, 0x80, 0, 0x21, 31, 0, 0, 0];
        data.extend(b"VBLUB   DVD-ROM         1.0 ");
        Ok(data)
    }

    fn start_stop(&mut self, packet: &[u8]) -> Result<Vec<u8>, Sense> {
        // Eject. Only somebody at the drive can insert a disc.
        if packet[4] & 3 == 2 {
            if self.locked {
                return Err(LOCKED);
            }
            self.remove();
            self.news = News::None;
        }
        Ok(vec![])
    }

    fn mode_sense(&self, packet: &[u8], header: usize) -> Result<Vec<u8>, Sense> {
        let page = packet[2] & 0x3f;
        let mut data = vec![0; header];
        if matches!(page, 0x01 | 0x3f) {
            data.extend([0x01, 6, 0, 5, 0, 0, 0, 0]); // five attempts to read
        }
        if matches!(page, 0x2a | 0x3f) {
            // Reads all kinds of CD and DVD, has a tray with a lock, runs at
            // 11,080 KB/s and has a buffer of 512 KB.
            data.extend([0x2a, 18, 0x3f, 0, 0x70, 0, 0x29, 0]);
            data.extend([0x2b, 0x48, 0, 0, 2, 0, 0x2b, 0x48, 0, 0, 0, 0]);
        }
        if data.len() == header {
            return Err(INVALID_FIELD);
        }
        if header == 4 {
            data[0] = (data.len() - 1) as u8;
        } else {
            let length = (data.len() - 2) as u16;
            data[..2].copy_from_slice(&length.to_be_bytes());
        }
        Ok(data)
    }

    fn profile(&self) -> u16 {
        if !self.is_ready() {
            0
        } else if self.sectors > LARGEST_CD {
            PROFILE_DVD
        } else {
            PROFILE_CD
        }
    }

    /// What the drive can do, and which kind of disc is inside
    fn configuration(&self, packet: &[u8]) -> Vec<u8> {
        let profile = self.profile();
        let (cd, dvd) = (profile == PROFILE_CD, profile == PROFILE_DVD);
        let is_current = |current: bool| u8::from(current);
        let profiles = [0, 0x10, is_current(dvd), 0, 0, 0x08, is_current(cd), 0];
        // Number, version, whether always there, whether usable now, details
        let features: [(u16, u8, bool, bool, &[u8]); 7] = [
            (0x00, 0, true, true, &profiles),
            (0x01, 0, true, true, &[0, 0, 0, 2]), // ATAPI
            (0x02, 0, true, true, &[0; 4]),
            (0x03, 0, true, true, &[0x29, 0, 0, 0]), // tray with a lock
            (0x10, 0, false, cd || dvd, &[0, 0, 8, 0, 0, 1, 0, 0]),
            (0x1e, 0, false, cd, &[]),
            (0x1f, 0, false, dvd, &[]),
        ];
        let first = short(&packet[2..]);
        let mut data = vec![0, 0];
        data.extend(profile.to_be_bytes());
        for (number, version, persistent, current, details) in features {
            let wanted = match packet[1] & 3 {
                0 => number >= first,
                1 => number >= first && current,
                _ => number == first,
            };
            if wanted {
                data.extend(number.to_be_bytes());
                let flags = u8::from(persistent) << 1 | is_current(current);
                data.push(version << 2 | flags);
                data.push(details.len() as u8);
                data.extend(details);
            }
        }
        let mut reply = (data.len() as u32).to_be_bytes().to_vec();
        reply.extend(data);
        reply
    }

    fn event_status(&mut self, packet: &[u8]) -> Result<Vec<u8>, Sense> {
        const DISCS: u8 = 1 << 4;
        if packet[1] & 1 == 0 {
            return Err(INVALID_FIELD); // it must not wait for an event
        }
        Ok(if packet[4] & DISCS != 0 {
            let present = u8::from(self.is_ready()) << 1;
            let (event, next) = match self.news {
                News::Removed => (3, self.after_removal()),
                News::Inserted => (2, News::Announced),
                news => (0, news),
            };
            self.news = next;
            with_length(&[4, DISCS, event, present, 0, 0])
        } else {
            with_length(&[0x80, DISCS])
        })
    }

    /// The table of contents, with a single track
    fn contents(&self, packet: &[u8]) -> Result<Vec<u8>, Sense> {
        const DATA_TRACK: u8 = 0x14;
        const LEAD_OUT: u8 = 0xaa;
        let address = |sector: u32| {
            if packet[1] & 2 != 0 {
                time(sector)
            } else {
                sector.to_be_bytes()
            }
        };
        // Older drivers put the format into the last byte.
        let format = match packet[2] & 15 {
            0 => packet[9] >> 6,
            format => format,
        };
        let mut data = vec![1, 1];
        match format {
            0 => {
                for (track, sector) in [(1, 0), (LEAD_OUT, self.sectors)] {
                    if packet[6] <= track {
                        data.extend([0, DATA_TRACK, track, 0]);
                        data.extend(address(sector));
                    }
                }
            }
            1 => {
                data.extend([0, DATA_TRACK, 1, 0]);
                data.extend(address(0));
            }
            2 => {
                let [_, minute, second, frame] = time(self.sectors);
                for (point, position) in [
                    (0xa0, [1, 0, 0]),
                    (0xa1, [1, 0, 0]),
                    (0xa2, [minute, second, frame]),
                    (1, [0, 2, 0]),
                ] {
                    data.extend([1, DATA_TRACK, 0, point, 0, 0, 0, 0]);
                    data.extend(position);
                }
            }
            _ => return Err(INVALID_FIELD),
        }
        Ok(with_length(&data))
    }

    fn disc_information(&self) -> Vec<u8> {
        // A finished disc; one session with one track
        let mut data = vec![0x0e, 1, 1, 1, 1];
        data.resize(14, 0);
        data.extend([0xff; 8]); // positions for writing more
        data.resize(32, 0);
        with_length(&data)
    }

    fn track_information(&self) -> Vec<u8> {
        // Track 1 of session 1 with data
        let mut data = vec![1, 1, 0, 4, 1, 0];
        data.resize(22, 0);
        data.extend(self.sectors.to_be_bytes());
        data.resize(34, 0);
        with_length(&data)
    }

    fn dvd_structure(&self, packet: &[u8]) -> Result<Vec<u8>, Sense> {
        const FIRST_SECTOR: u32 = 0x3_0000;
        if self.profile() != PROFILE_DVD {
            return Err(WRONG_DISC);
        }
        let mut data = vec![0, 0];
        match packet[7] {
            0 => {
                let layers = u8::from(self.sectors > LARGEST_LAYER);
                data.extend([0x01, 0x02, layers << 5 | 1, 0]);
                data.extend(FIRST_SECTOR.to_be_bytes());
                data.extend((FIRST_SECTOR + self.sectors - 1).to_be_bytes());
                data.resize(2 + 2048, 0);
            }
            1 => data.extend([0; 4]), // no copy protection
            4 => data.resize(2 + 2048, 0),
            _ => return Err(INVALID_FIELD),
        }
        Ok(with_length(&data))
    }
}

/// The contents of the disc are not part of this, only its size.
impl State for Disc {
    fn save(&self, to: &mut Writer) {
        let Self {
            image,
            finished: _,
            // No command is under way.
            begun: _,
            map,
            sectors,
            locked,
            news,
            sense,
        } = self;
        to.section("disc", 2, |to| {
            to.u32(*sectors);
            to.count(map.len());
            to.bool(image.is_some());
            to.bool(*locked);
            to.u8s(sense);
            to.u8(match news {
                News::None => 0,
                News::Removed => 1,
                News::Inserted => 2,
                News::Announced => 3,
            });
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("disc", 2, |from, version| {
            let size = (from.u32()?, from.count(usize::MAX)?);
            if from.bool()? {
                from.check_same(self.image.is_some(), "disc in the drive")?;
                let same = size == (self.sectors, self.map.len());
                from.check_same(same, "size of a disc")?;
            } else {
                // It was ejected.
                self.remove();
            }
            self.locked = from.bool()?;
            self.sense = from.u8s()?;
            self.news = match if version < 2 { 0 } else { from.u8()? } {
                0 => News::None,
                1 => News::Removed,
                2 | 3 if self.image.is_none() => return Err(from.invalid("news of a disc")),
                2 => News::Inserted,
                3 => News::Announced,
                _ => return Err(from.invalid("news of a disc")),
            };
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use vblub_state::{Problem as Refusal, testing};

    fn disc(sectors: usize) -> Disc {
        Disc::new(Some(image(7, sectors))).unwrap()
    }

    fn image(contents: u8, sectors: usize) -> Box<dyn Image> {
        Box::new(Cursor::new(vec![contents; sectors * SECTOR]))
    }

    fn execute(disc: &mut Disc, start: &[u8]) -> Result<Vec<u8>, u8> {
        let mut packet = start.to_vec();
        packet.resize(12, 0);
        let mut reply = disc.execute(&packet, &mut None);
        if let Reply::Later(job) = reply {
            let outcome = disc.storage().unwrap().start(job).unwrap();
            reply = disc.finish_read(outcome, &mut None);
        }
        match reply {
            Reply::Data(data) => Ok(data),
            Reply::Failed(key) => Err(key),
            Reply::Later(_) => unreachable!(),
        }
    }

    const LOCK: &[u8] = &[0x1e, 0, 0, 0, 1];
    const EJECT: &[u8] = &[0x1b, 0, 0, 0, 2];
    const READY: &[u8] = &[0];
    const EVENTS: &[u8] = &[0x4a, 1, 0, 0, 0x10, 0, 0, 0, 8];
    const REQUEST_SENSE: &[u8] = &[3, 0, 0, 0, 18];
    const READ_FIRST: &[u8] = &[0x28, 0, 0, 0, 0, 0, 0, 0, 1];

    /// Locked, with a failure that the host did not ask about yet
    fn example() -> Disc {
        let mut disc = disc(3);
        execute(&mut disc, LOCK).unwrap();
        assert_eq!(execute(&mut disc, EJECT), Err(LOCKED[0]));
        disc
    }

    #[test]
    fn restored_drive_keeps_lock_and_failure() {
        let mut copy = disc(3);
        testing::transfer(&example(), &mut copy);
        let sense = execute(&mut copy, REQUEST_SENSE).unwrap();
        assert_eq!([sense[2], sense[12], sense[13]], LOCKED);
        assert_eq!(execute(&mut copy, EJECT), Err(LOCKED[0]));
        assert_eq!(execute(&mut copy, READ_FIRST), Ok(vec![7; SECTOR]));
    }

    #[test]
    fn ejected_disc_stays_out() {
        let mut empty = disc(3);
        execute(&mut empty, EJECT).unwrap();
        let mut copy = disc(3);
        testing::transfer(&empty, &mut copy);
        assert_eq!(execute(&mut copy, READ_FIRST), Err(NO_DISC[0]));
        // A drive without a disc cannot take over one that has it.
        let error = vblub_state::restore(&mut copy, &vblub_state::save(&disc(3)));
        let refusal = error.unwrap_err().problem;
        assert_eq!(refusal, Refusal::Mismatch("disc in the drive"));
    }

    /// A copy of the drive that was saved and restored, with a disc in it
    fn moved(drive: &Disc, image: Option<Box<dyn Image>>) -> Disc {
        let mut copy = Disc::new(image).unwrap();
        testing::transfer(drive, &mut copy);
        copy
    }

    #[test]
    fn guest_notices_another_disc() {
        let failure = |drive: &mut Disc| {
            let key = execute(drive, READY).unwrap_err();
            let sense = execute(drive, REQUEST_SENSE).unwrap();
            assert_eq!(key, sense[2]);
            [key, sense[12], sense[13]]
        };
        let mut drive = disc(3);
        assert!(drive.change(Some(image(8, 4))).unwrap());
        // Saved at every point in between
        drive = moved(&drive, Some(image(8, 4)));
        assert_eq!(
            execute(&mut drive, &[0x46, 0, 0, 0, 0, 0, 0, 0, 8]).unwrap()[6..],
            [0, 0]
        );
        assert_eq!(failure(&mut drive), NO_DISC);
        drive = moved(&drive, Some(image(8, 4)));
        assert_eq!(failure(&mut drive), CHANGED);
        drive = moved(&drive, Some(image(8, 4)));
        assert_eq!(execute(&mut drive, READ_FIRST), Ok(vec![8; SECTOR]));
        assert_eq!(execute(&mut drive, &[0x25]).unwrap()[3], 3);

        // Taken out, and later another one
        assert!(drive.change(None).unwrap());
        for _ in 0..3 {
            assert_eq!(failure(&mut drive), NO_DISC);
        }
        drive = moved(&drive, None);
        assert!(drive.change(Some(image(9, 1))).unwrap());
        assert_eq!(failure(&mut drive), CHANGED);
        assert_eq!(execute(&mut drive, READ_FIRST), Ok(vec![9; SECTOR]));
    }

    #[test]
    fn guest_hears_of_another_disc() {
        let event = |drive: &mut Disc| {
            let reply = execute(drive, EVENTS).unwrap();
            assert_eq!(reply[..4], [0, 6, 4, 0x10]);
            (reply[4], reply[5])
        };
        let mut drive = disc(3);
        assert_eq!(event(&mut drive), (0, 2));
        assert!(drive.change(Some(image(8, 3))).unwrap());
        assert_eq!(event(&mut drive), (3, 0));
        assert_eq!(event(&mut drive), (2, 2));
        drive = moved(&drive, Some(image(8, 3)));
        assert_eq!(event(&mut drive), (0, 2));
        assert_eq!(execute(&mut drive, READ_FIRST), Err(CHANGED[0]));
        assert_eq!(execute(&mut drive, READ_FIRST), Ok(vec![8; SECTOR]));
        assert!(drive.change(None).unwrap());
        assert_eq!(event(&mut drive), (3, 0));
        assert_eq!(event(&mut drive), (0, 0));
    }

    #[test]
    fn next_disc_is_read_on_a_thread_too() {
        let mut drive = Disc::new(None).unwrap();
        drive.use_threads(&Arc::default()).unwrap();
        assert!(drive.change(Some(image(8, 4))).unwrap());
        assert!(matches!(drive.storage(), Some(Storage::Threaded(_))));
    }

    /// The map comes from the memory, the volume behind it from the image.
    #[test]
    fn reads_across_the_end_of_an_added_map() {
        let mut volume = vec![6; 3 * SECTOR];
        volume[1024..1026].copy_from_slice(b"H+");
        let mut drive = Disc::new(Some(Box::new(Cursor::new(volume.clone())))).unwrap();
        let last = (MAP_BYTES / SECTOR - 1) as u8;
        let data = execute(&mut drive, &[0x28, 0, 0, 0, 0, last, 0, 0, 3]).unwrap();
        assert_eq!(data[..SECTOR], drive.map[MAP_BYTES - SECTOR..]);
        assert_eq!(data[SECTOR..], volume[..2 * SECTOR]);
    }

    #[test]
    fn locked_disc_stays() {
        let mut drive = example();
        assert!(!drive.change(None).unwrap());
        assert!(!drive.change(Some(image(8, 3))).unwrap());
        assert_eq!(execute(&mut drive, READ_FIRST), Ok(vec![7; SECTOR]));
        drive.restart();
        assert!(drive.change(None).unwrap());
        // An empty drive can be locked, but takes a disc.
        execute(&mut drive, LOCK).unwrap();
        assert!(drive.change(Some(image(8, 3))).unwrap());
    }

    #[test]
    fn older_states_are_understood() {
        struct Older;
        impl State for Older {
            fn save(&self, to: &mut Writer) {
                to.section("disc", 1, |to| {
                    to.u32(3);
                    to.count(0);
                    to.bool(true);
                    to.bool(true);
                    to.u8s(&LOCKED);
                });
            }

            fn restore(&mut self, _: &mut Reader) -> Result<(), StateError> {
                Ok(())
            }
        }
        let mut drive = disc(3);
        vblub_state::restore(&mut drive, &vblub_state::save(&Older)).unwrap();
        assert!(vblub_state::save(&drive) == vblub_state::save(&example()));
    }

    #[test]
    fn other_discs_are_refused() {
        let saved = vblub_state::save(&example());
        // As large as the other, but part of it is an added partition map
        let mut volume = vec![0; 19 * SECTOR];
        volume[1024..1026].copy_from_slice(b"H+");
        let volume = Disc::new(Some(Box::new(Cursor::new(volume)))).unwrap();
        let of_volume = vblub_state::save(&volume);
        for (mut other, saved) in [
            (disc(4), &saved),
            (disc(volume.sectors as usize), &of_volume),
        ] {
            let error = vblub_state::restore(&mut other, saved).unwrap_err();
            assert_eq!(error.problem, Refusal::Mismatch("size of a disc"));
        }
    }

    #[test]
    fn damaged_state_is_harmless() {
        testing::damage(
            &example(),
            || disc(3),
            |disc| {
                for packet in [EVENTS, READ_FIRST, REQUEST_SENSE, EJECT, LOCK] {
                    _ = execute(disc, packet);
                }
            },
        );
    }
}
