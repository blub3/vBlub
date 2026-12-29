//! The commands of AFP 2.2, as far as our guests need them: Apple's protocol for
//! shared folders. A session is what one guest has open between login and end.

use crate::{
    folder::{ABOVE_ROOT, Change, Entry, Error, Folder, Id, Info, Kind, OpenPart, Part, ROOT},
    names::{self, MAX_NAME},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    time::{Duration, SystemTime},
};

pub const VERSION: &str = "AFP2.2";
/// Login of a guest, without a name and a password
pub const GUEST_LOGIN: &str = "No User Authent";
pub const SERVER_NAME: &str = "vBlub";

/// There is only one volume.
const VOLUME: u16 = 1;
/// Its attribute: nobody can write.
const READ_ONLY: u16 = 1;
/// Folders keep their numbers.
const FIXED_NUMBERS: u16 = 2;
/// The database for icons and comments, which has none
const DESKTOP: u16 = 1;

const MAX_FORKS: usize = 64;
const MAX_LOCKS: usize = 64;
/// More than this is not read for one request; the guest asks again.
const MAX_READ: usize = 256 << 10;
/// Old Macs have signed numbers for places in a file.
const MAX_FILE: u64 = i32::MAX as u64;

/// Seconds from 1970 to 2000, where AFP begins to count
const YEAR_2000: u64 = 946_684_800;
/// Instead of a date: there was no backup.
const NEVER: i32 = i32::MIN;

/// What the guest may do with a folder: look for files and read. One byte each
/// for this user, everybody, the group and the owner
const RIGHTS: u32 = 0x0303_0303;
/// The same with writing. The highest bit: this user can do what an owner can.
const RIGHTS_TO_WRITE: u32 = 0x8707_0707;

/// Ways to open a fork
const FOR_READING: u16 = 1 << 0;
const FOR_WRITING: u16 = 1 << 1;
/// From here on the same two again: what others must not do meanwhile
const NOT_FOR_OTHERS: u16 = 4;

/// The errors of AFP
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Code {
    AccessDenied = -5000,
    BadLogin = -5002,
    BadVersion = -5003,
    Bitmap = -5004,
    CannotMove = -5005,
    DenyConflict = -5006,
    FolderNotEmpty = -5007,
    DiskFull = -5008,
    EndOfFile = -5009,
    FileBusy = -5010,
    ItemNotFound = -5012,
    Fault = -5014,
    TooManyLocks = -5015,
    ObjectExists = -5017,
    ObjectNotFound = -5018,
    Parameter = -5019,
    RangeNotLocked = -5020,
    RangeOverlaps = -5021,
    NoLogin = -5023,
    NotSupported = -5024,
    WrongKind = -5025,
    TooManyFiles = -5026,
    CannotRename = -5028,
    FolderNotFound = -5029,
    VolumeLocked = -5031,
    SameObject = -5038,
}

/// An error can have data, too.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: Code,
    pub data: Vec<u8>,
}

impl From<Code> for Failure {
    fn from(code: Code) -> Self {
        Self { code, data: vec![] }
    }
}

impl From<Error> for Code {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self::ObjectNotFound,
            Error::WrongKind => Self::WrongKind,
            Error::Denied => Self::AccessDenied,
            Error::ReadOnly => Self::VolumeLocked,
            Error::Exists => Self::ObjectExists,
            Error::NotEmpty => Self::FolderNotEmpty,
            Error::Nested => Self::CannotMove,
            Error::Full => Self::DiskFull,
            Error::Broken => Self::Fault,
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Code::from(error).into()
    }
}

pub type Answer = Result<Vec<u8>, Failure>;

/// The rest of a request. The guests fill some requests up with zeros and others
/// not, so what is left at the end is no error.
struct Input<'a>(&'a [u8], IsOdd);

/// Whether the rest begins at an odd place of the request
type IsOdd = bool;

impl<'a> Input<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8], Code> {
        let (bytes, rest) = self.0.split_at_checked(count).ok_or(Code::Parameter)?;
        self.0 = rest;
        self.1 ^= count % 2 == 1;
        Ok(bytes)
    }

    /// Numbers after a name begin at an even place.
    fn align(&mut self) -> Result<(), Code> {
        self.bytes(self.1.into()).map(|_| ())
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Code> {
        Ok(self.bytes(N)?.try_into().expect("it has this length"))
    }

    fn u8(&mut self) -> Result<u8, Code> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, Code> {
        self.array().map(u16::from_be_bytes)
    }

    fn u32(&mut self) -> Result<u32, Code> {
        self.array().map(u32::from_be_bytes)
    }

    /// With its length in front
    fn string(&mut self) -> Result<&'a [u8], Code> {
        let length = self.u8()?;
        self.bytes(length.into())
    }
}

pub fn put_string(out: &mut Vec<u8>, text: &[u8]) {
    let length = u8::try_from(text.len()).expect("all our texts are short");
    out.push(length);
    out.extend(text);
}

fn date(time: SystemTime) -> i32 {
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(YEAR_2000);
    let seconds = match time.duration_since(start) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_secs()).map_or(i64::MIN, |time| -time),
    };
    seconds.clamp((NEVER + 1).into(), i32::MAX.into()) as i32
}

fn time(date: i32) -> SystemTime {
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(YEAR_2000);
    let distance = Duration::from_secs(date.unsigned_abs().into());
    if date < 0 {
        start - distance
    } else {
        start + distance
    }
}

/// Parameters in the order of their bits. Names are at the end, and stand for
/// themselves as their distance from the start.
#[derive(Default)]
struct Parameters {
    fixed: Vec<u8>,
    names: Vec<(usize, Vec<u8>)>,
}

impl Parameters {
    fn put(&mut self, bytes: &[u8]) {
        self.fixed.extend(bytes);
    }

    fn put_name(&mut self, name: &[u8]) {
        self.names.push((self.fixed.len(), name.to_vec()));
        self.put(&[0; 2]);
    }

    fn finish(self) -> Vec<u8> {
        let mut all = self.fixed;
        for (place, name) in self.names {
            let at = all.len() as u16;
            all[place..place + 2].copy_from_slice(&at.to_be_bytes());
            put_string(&mut all, &name);
        }
        all
    }
}

struct Fork {
    file: Id,
    part: Part,
    mode: u16,
    open: Box<dyn OpenPart>,
    locks: Vec<Range<u64>>,
}

/// A folder that the guest is reading piece by piece. The places in it must not
/// change until it is done.
struct Listing {
    folder: Id,
    entries: Vec<Entry>,
}

#[derive(Default)]
pub struct Session {
    is_logged_in: bool,
    is_volume_open: bool,
    forks: BTreeMap<u16, Fork>,
    last_fork: u16,
    listing: Option<Listing>,
}

impl Session {
    pub fn is_logged_in(&self) -> bool {
        self.is_logged_in
    }

    pub fn answer(&mut self, folder: &mut dyn Folder, request: &[u8]) -> Answer {
        let input = &mut Input(request, false);
        let command = input.u8()?;
        if command == 18 {
            return Ok(self.log_in(input)?);
        }
        if !self.is_logged_in {
            return Err(Code::NoLogin.into());
        }
        match command {
            1 => self.lock(input),
            2 => {
                self.volume(input)?;
                self.is_volume_open = false;
                self.listing = None;
                self.finish_all()
            }
            // A folder keeps its number.
            3 => {
                self.volume(input)?;
                Ok(vec![])
            }
            4 => {
                let number = fork_number(input)?;
                let fork = self.forks.remove(&number).ok_or(Code::Parameter)?;
                fork.open.finish()?;
                Ok(vec![])
            }
            9 => self.list(folder, input),
            10 => {
                self.volume(input)?;
                // One that fails does not stop the others.
                let mut answer = Ok(vec![]);
                for fork in self.forks.values_mut() {
                    answer = fork.open.flush().map_err(Failure::from).and(answer);
                }
                answer
            }
            11 => {
                self.fork(input)?.open.flush()?;
                Ok(vec![])
            }
            14 => self.fork_parameters(folder, input),
            16 => {
                let mut answer = date(SystemTime::now()).to_be_bytes().to_vec();
                // One volume, which has no password
                answer.extend([1, 0]);
                put_string(&mut answer, &folder.info(ROOT)?.name);
                Ok(answer)
            }
            17 => {
                self.volume(input)?;
                volume_parameters(folder, input.u16()?)
            }
            20 => {
                let answer = self.finish_all();
                *self = Self::default();
                answer
            }
            21 => name_of_user(input),
            22 => number_of_user(input),
            24 => self.open_volume(folder, input),
            25 => {
                self.volume(input)?;
                let id = self.find(folder, input)?;
                if !folder.info(id)?.is_folder() {
                    return Err(Code::WrongKind.into());
                }
                Ok(id.0.to_be_bytes().to_vec())
            }
            26 => self.open_fork(folder, input),
            27 => self.read(input),
            34 => self.file_parameters(folder, input),
            48 => {
                self.volume(input)?;
                Ok(DESKTOP.to_be_bytes().to_vec())
            }
            49 => {
                self.check_desktop(input)?;
                Ok(vec![])
            }
            // Icons, programs for a type, and comments
            51 | 52 | 55 | 58 => {
                self.check_desktop(input)?;
                Err(Code::ItemNotFound.into())
            }
            // Everything that writes
            6..=8 | 23 | 28..=31 | 33 | 35 | 42 if folder.may_write() => {
                self.write_command(command, folder, input)
            }
            // The guest copies by itself then, and does without numbers of its own
            // for files.
            5 | 32 | 39 | 40 if folder.may_write() => Err(Code::NotSupported.into()),
            // Nobody keeps comments and icons. The guest is not told: the Finder of
            // Mac OS 9 gives up the copy of a program if it cannot enter it here.
            53 | 54 | 56 | 57 | 192 if folder.may_write() => {
                self.check_desktop(input)?;
                Ok(vec![])
            }
            5..=8 | 23 | 28..=33 | 35 | 39 | 40 | 42 | 53 | 54 | 56 | 57 | 192 => {
                Err(Code::VolumeLocked.into())
            }
            _ => Err(Code::NotSupported.into()),
        }
    }

    fn log_in(&mut self, input: &mut Input) -> Result<Vec<u8>, Code> {
        if input.string()? != VERSION.as_bytes() {
            return Err(Code::BadVersion);
        }
        if input.string()? != GUEST_LOGIN.as_bytes() {
            return Err(Code::BadLogin);
        }
        *self = Self {
            is_logged_in: true,
            ..Self::default()
        };
        Ok(vec![])
    }

    fn check_volume(&self) -> Result<(), Code> {
        self.is_volume_open.then_some(()).ok_or(Code::Parameter)
    }

    /// Reads the number of the volume, which has to be open.
    fn volume(&self, input: &mut Input) -> Result<(), Code> {
        input.u8()?;
        if input.u16()? != VOLUME {
            return Err(Code::Parameter);
        }
        self.check_volume()
    }

    fn check_desktop(&self, input: &mut Input) -> Result<(), Code> {
        input.u8()?;
        if input.u16()? != DESKTOP {
            return Err(Code::Parameter);
        }
        self.check_volume()
    }

    fn fork(&mut self, input: &mut Input) -> Result<&mut Fork, Code> {
        let number = fork_number(input)?;
        self.forks.get_mut(&number).ok_or(Code::Parameter)
    }

    /// The guest leaves in good order. All are closed, also if one of them fails.
    fn finish_all(&mut self) -> Answer {
        let mut answer = Ok(vec![]);
        for fork in std::mem::take(&mut self.forks).into_values() {
            answer = fork.open.finish().map_err(Failure::from).and(answer);
        }
        answer
    }

    fn write_command(&mut self, command: u8, folder: &mut dyn Folder, input: &mut Input) -> Answer {
        // The flag of a new file: it may take the place of an old one.
        let flag = input.0.first().is_some_and(|flag| flag & 0x80 != 0);
        match command {
            31 => return self.set_length(input),
            33 => return self.write(input),
            _ => self.volume(input)?,
        }
        let start = Id(input.u32()?);
        match command {
            6 | 7 => {
                let (parent, name) = follow_new(folder, start, input)?;
                let is_folder = command == 6;
                let old = folder.look_up(parent, name);
                if let (Ok(old), false) = (old, is_folder) {
                    if folder.info(old)?.is_folder() {
                        return Err(Code::WrongKind.into());
                    }
                    if flag {
                        self.check_closed(old)?;
                        // One step: if it fails, the old file is still there.
                        folder.replace(old)?;
                        return Ok(vec![]);
                    }
                }
                let new = folder.create(parent, name, is_folder)?;
                Ok(match is_folder {
                    true => new.0.to_be_bytes().to_vec(),
                    false => vec![],
                })
            }
            8 => {
                let id = follow(folder, start, input)?;
                self.check_closed(id)?;
                folder.delete(id)?;
                Ok(vec![])
            }
            28 => {
                let id = follow(folder, start, input)?;
                let name = new_name(input)?.ok_or(Code::Parameter)?;
                if id == ROOT {
                    return Err(Code::CannotRename.into());
                }
                let parent = folder.info(id)?.parent;
                folder.put(id, parent, Some(name))?;
                Ok(vec![])
            }
            23 => {
                let target = Id(input.u32()?);
                let id = follow(folder, start, input)?;
                let target = follow(folder, target, input)?;
                let name = new_name(input)?;
                if id == ROOT {
                    return Err(Code::CannotMove.into());
                }
                folder.put(id, target, name)?;
                Ok(vec![])
            }
            42 => {
                let other = Id(input.u32()?);
                let one = follow(folder, start, input)?;
                let other = follow(folder, other, input)?;
                if one == other {
                    return Err(Code::SameObject.into());
                }
                folder.exchange(one, other)?;
                for fork in self.forks.values_mut() {
                    fork.file = match fork.file {
                        file if file == one => other,
                        file if file == other => one,
                        file => file,
                    };
                }
                Ok(vec![])
            }
            _ => {
                let bits = input.u16()?;
                let id = follow(folder, start, input)?;
                let is_folder = folder.info(id)?.is_folder();
                if command == 29 && !is_folder || command == 30 && is_folder {
                    return Err(Code::WrongKind.into());
                }
                input.align()?;
                let change = changes(bits, command == 29, input)?;
                if change != Change::default() {
                    folder.change(id, &change)?;
                }
                Ok(vec![])
            }
        }
    }

    fn check_closed(&self, id: Id) -> Result<(), Code> {
        let is_open = self.forks.values().any(|fork| fork.file == id);
        (!is_open).then_some(()).ok_or(Code::FileBusy)
    }

    fn fork_to_write(&mut self, input: &mut Input) -> Result<&mut Fork, Code> {
        let fork = self.fork(input)?;
        let may_write = fork.mode & FOR_WRITING != 0;
        may_write.then_some(fork).ok_or(Code::AccessDenied)
    }

    fn set_length(&mut self, input: &mut Input) -> Answer {
        let fork = self.fork_to_write(input)?;
        if input.u16()? != length_bit(fork.part) {
            return Err(Code::Bitmap.into());
        }
        let length = u64::from(input.u32()?);
        if length > MAX_FILE {
            return Err(Code::Parameter.into());
        }
        fork.open.set_len(length)?;
        Ok(vec![])
    }

    fn write(&mut self, input: &mut Input) -> Answer {
        let is_from_end = input.0.first().is_some_and(|flag| flag & 0x80 != 0);
        let fork = self.fork_to_write(input)?;
        let (offset, count) = (input.u32()? as i32, input.u32()?);
        let base = if is_from_end { fork.open.len()? } else { 0 };
        let start = base.checked_add_signed(offset.into());
        let end = start.and_then(|start| start.checked_add(count.into()));
        let end = end.filter(|end| *end <= MAX_FILE).ok_or(Code::Parameter)?;
        // Less than announced is a fault. Nothing of it is written then.
        let data = input.bytes(count as usize)?;
        fork.open.write_at(end - u64::from(count), data)?;
        Ok((end as u32).to_be_bytes().to_vec())
    }

    fn open_volume(&mut self, folder: &mut dyn Folder, input: &mut Input) -> Answer {
        input.u8()?;
        let bits = input.u16()?;
        let name = input.string()?;
        if names::key(name) != names::key(&folder.info(ROOT)?.name) {
            return Err(Code::Parameter.into());
        }
        let answer = volume_parameters(folder, bits)?;
        self.is_volume_open = true;
        Ok(answer)
    }

    /// Reads a folder's number and a path from there, and follows it.
    fn find(&self, folder: &mut dyn Folder, input: &mut Input) -> Result<Id, Code> {
        let start = Id(input.u32()?);
        follow(folder, start, input)
    }

    fn file_parameters(&mut self, folder: &mut dyn Folder, input: &mut Input) -> Answer {
        self.volume(input)?;
        let start = Id(input.u32()?);
        let (file_bits, folder_bits) = (input.u16()?, input.u16()?);
        let id = follow(folder, start, input)?;
        let info = folder.info(id)?;
        let bits = if info.is_folder() {
            folder_bits
        } else {
            file_bits
        };
        let parameters = self.parameters(&info, bits, folder.may_write())?;
        let mut answer = [file_bits, folder_bits].map(u16::to_be_bytes).concat();
        answer.extend([is_folder_flag(&info), 0]);
        answer.extend(parameters);
        Ok(answer)
    }

    fn list(&mut self, folder: &mut dyn Folder, input: &mut Input) -> Answer {
        self.volume(input)?;
        let start = Id(input.u32()?);
        let (file_bits, folder_bits) = (input.u16()?, input.u16()?);
        let most = input.u16()?;
        let first = usize::from(input.u16()?).checked_sub(1);
        let first = first.ok_or(Code::Parameter)?;
        let room = usize::from(input.u16()?);
        if file_bits == 0 && folder_bits == 0 {
            return Err(Code::Bitmap.into());
        }
        let id = follow(folder, start, input).map_err(|code| match code {
            Code::ObjectNotFound => Code::FolderNotFound,
            code => code,
        })?;
        let old = self.listing.take();
        let mut listing = match old.filter(|old| old.folder == id && first > 0) {
            Some(old) => old,
            None => Listing {
                folder: id,
                entries: folder.list(id).map_err(|error| match error {
                    Error::NotFound => Code::FolderNotFound,
                    error => error.into(),
                })?,
            },
        };
        let mut answer = [file_bits, folder_bits, 0].map(u16::to_be_bytes).concat();
        let mut count = 0_u16;
        // Files that are gone since then are taken out, so the place stays.
        let bits_of = |entry: &Entry| {
            if entry.is_folder {
                folder_bits
            } else {
                file_bits
            }
        };
        let mut gone = BTreeSet::new();
        let places = listing.entries.iter().filter(|entry| bits_of(entry) != 0);
        for entry in places.skip(first) {
            if count == most {
                break;
            }
            let info = match folder.info(entry.id) {
                Ok(info) if info.is_folder() == entry.is_folder => info,
                _ => {
                    gone.insert(entry.id);
                    continue;
                }
            };
            let parameters = self.parameters(&info, bits_of(entry), folder.may_write())?;
            // With its length and the flag, and an even number of bytes
            let length = (2 + parameters.len()).next_multiple_of(2);
            if answer.len() + length > room {
                if count == 0 {
                    return Err(Code::Parameter.into());
                }
                break;
            }
            let end = answer.len() + length;
            let length = u8::try_from(length).expect("names are short");
            answer.extend([length, is_folder_flag(&info)]);
            answer.extend(parameters);
            answer.resize(end, 0);
            count += 1;
        }
        listing.entries.retain(|entry| !gone.contains(&entry.id));
        self.listing = Some(listing);
        if count == 0 {
            return Err(Code::ObjectNotFound.into());
        }
        answer[4..6].copy_from_slice(&count.to_be_bytes());
        Ok(answer)
    }

    fn open_fork(&mut self, folder: &mut dyn Folder, input: &mut Input) -> Answer {
        let part = match input.0.first() {
            Some(0x80..) => Part::Resources,
            _ => Part::Data,
        };
        self.volume(input)?;
        let start = Id(input.u32()?);
        let (bits, mode) = (input.u16()?, input.u16()?);
        let file = follow(folder, start, input)?;
        let info = folder.info(file)?;
        let (data, resources) = match info.kind {
            Kind::File {
                data, resources, ..
            } => (data, resources),
            Kind::Folder { .. } => return Err(Code::WrongKind.into()),
        };
        self.parameters(&info, bits, folder.may_write())?;
        let is_to_write = mode & FOR_WRITING != 0;
        if is_to_write && !folder.may_write() {
            return Err(Code::VolumeLocked.into());
        }
        if data.max(resources.unwrap_or(0)) > MAX_FILE {
            return Err(Code::AccessDenied.into());
        }
        // Whoever has it open can forbid others to read or write, also itself.
        let mut others = self.forks.values();
        let is_forbidden = others.any(|other| {
            let forbids =
                |one: u16, two: u16| one >> NOT_FOR_OTHERS & two & (FOR_READING | FOR_WRITING) != 0;
            (other.file, other.part) == (file, part)
                && (forbids(other.mode, mode) || forbids(mode, other.mode))
        });
        let answer = |number: u16, parameters: Vec<u8>| {
            let mut answer = [bits, number].map(u16::to_be_bytes).concat();
            answer.extend(parameters);
            answer
        };
        if is_forbidden {
            return Err(Failure {
                code: Code::DenyConflict,
                data: answer(0, self.parameters(&info, bits, folder.may_write())?),
            });
        }
        if self.forks.len() == MAX_FORKS {
            return Err(Code::TooManyFiles.into());
        }
        let fork = Fork {
            file,
            part,
            mode,
            open: match is_to_write {
                true => folder.open_to_write(file, part)?,
                false => folder.open(file, part)?,
            },
            locks: vec![],
        };
        // Not one that was just closed, so that a mistake of the guest shows
        let mut number = self.last_fork;
        loop {
            number = number.checked_add(1).unwrap_or(1);
            if !self.forks.contains_key(&number) {
                break;
            }
        }
        self.last_fork = number;
        self.forks.insert(number, fork);
        Ok(answer(
            number,
            self.parameters(&info, bits, folder.may_write())?,
        ))
    }

    fn fork_parameters(&mut self, folder: &mut dyn Folder, input: &mut Input) -> Answer {
        let fork = self.fork(input)?;
        let (file, part) = (fork.file, fork.part);
        let bits = input.u16()?;
        let parameters = if bits == length_bit(part) {
            // Also when the file is gone from its folder
            let length = fork.open.len()?.min(MAX_FILE) as u32;
            length.to_be_bytes().to_vec()
        } else if bits == 0 {
            return Err(Code::Bitmap.into());
        } else {
            self.parameters(&folder.info(file)?, bits, folder.may_write())?
        };
        Ok([&bits.to_be_bytes()[..], &parameters].concat())
    }

    fn read(&mut self, input: &mut Input) -> Answer {
        let fork = self.fork(input)?;
        let (offset, count) = (input.u32()?, input.u32()?);
        let (mask, end) = (input.u8()?, input.u8()?);
        if offset.max(count) > i32::MAX as u32 {
            return Err(Code::Parameter.into());
        }
        if fork.mode & FOR_READING == 0 {
            return Err(Code::AccessDenied.into());
        }
        // The room follows the file, so that a request alone costs nothing.
        let rest = fork.open.len()?.saturating_sub(offset.into());
        let count = count as usize;
        let room = count.min(MAX_READ).min(rest.try_into().unwrap_or(MAX_READ));
        let mut data = vec![0; room];
        let mut filled = 0;
        while filled < room {
            match fork
                .open
                .read_at(u64::from(offset) + filled as u64, &mut data[filled..])?
            {
                0 => break,
                read => filled += read,
            }
        }
        data.truncate(filled);
        // The guest can ask for a line only.
        let last = data.iter().position(|byte| byte & mask == end);
        if let Some(last) = last.filter(|_| mask != 0) {
            data.truncate(last + 1);
        } else if filled < count.min(MAX_READ) {
            let code = Code::EndOfFile;
            return Err(Failure { code, data });
        }
        Ok(data)
    }

    /// Nobody else is there from whom a range has to be kept. But a program can
    /// see from the errors that it was there before.
    fn lock(&mut self, input: &mut Input) -> Answer {
        let flags = input.0.first().copied().unwrap_or(0);
        let fork = self.fork(input)?;
        let (offset, length) = (input.u32()? as i32, input.u32()?);
        let is_from_end = flags & 0x80 != 0;
        let base = if is_from_end { fork.open.len()? } else { 0 };
        let start = base.checked_add_signed(offset.into());
        let start = start.ok_or(Code::Parameter)?;
        let end = match length {
            u32::MAX => u64::MAX,
            0 | 0x8000_0000.. => return Err(Code::Parameter.into()),
            length => start.saturating_add(length.into()),
        };
        let range = start..end;
        if flags & 1 != 0 {
            let place = fork.locks.iter().position(|lock| *lock == range);
            fork.locks.remove(place.ok_or(Code::RangeNotLocked)?);
        } else {
            let mut locks = fork.locks.iter();
            if locks.any(|lock| lock.start < range.end && range.start < lock.end) {
                return Err(Code::RangeOverlaps.into());
            }
            if fork.locks.len() == MAX_LOCKS {
                return Err(Code::TooManyLocks.into());
            }
            fork.locks.push(range);
        }
        Ok((start as u32).to_be_bytes().to_vec())
    }

    /// What is asked about a file or folder
    fn parameters(&self, info: &Info, bits: u16, may_write: bool) -> Result<Vec<u8>, Code> {
        let mut all = Parameters::default();
        for bit in (0..16).filter(|bit| bits & 1 << bit != 0) {
            match (bit, &info.kind) {
                (0, Kind::Folder { .. }) => all.put(&[0; 2]),
                (0, Kind::File { .. }) => {
                    let is_open = |part| {
                        let mut forks = self.forks.values();
                        forks.any(|fork| (fork.file, fork.part) == (info.id, part))
                    };
                    let data = u16::from(is_open(Part::Data)) << 3;
                    let resources = u16::from(is_open(Part::Resources)) << 4;
                    all.put(&(data | resources).to_be_bytes());
                }
                (1, _) => all.put(&info.parent.0.to_be_bytes()),
                (2, _) => all.put(&date(info.created).to_be_bytes()),
                (3, _) => all.put(&date(info.modified).to_be_bytes()),
                (4, _) => all.put(&NEVER.to_be_bytes()),
                // For the Finder: the type and the creator, then flags and places
                (5, kind) => {
                    all.put(match kind {
                        Kind::File { finder, .. } | Kind::Folder { finder, .. } => finder,
                    });
                }
                (6, _) => all.put_name(&info.name),
                // For MS-DOS. Nothing can be found by it.
                (7, _) => all.put_name(format!("{:08X}", info.id.0).as_bytes()),
                (8, _) => all.put(&info.id.0.to_be_bytes()),
                (9, Kind::File { data, .. }) => all.put(&length(*data)),
                // A guest does not even open an empty part, and would copy the file
                // without it. So it finds something there, and hears why it fails.
                (10, Kind::File { resources, .. }) => all.put(&length(resources.unwrap_or(1))),
                (9, Kind::Folder { children, .. }) => {
                    let children = u16::try_from(children.unwrap_or(0)).unwrap_or(u16::MAX);
                    all.put(&children.to_be_bytes());
                }
                // It belongs to nobody.
                (10 | 11, Kind::Folder { .. }) => all.put(&[0; 4]),
                (12, Kind::Folder { children, .. }) => {
                    let rights = match (children, may_write) {
                        (None, _) => 0,
                        (_, false) => RIGHTS,
                        (_, true) => RIGHTS_TO_WRITE,
                    };
                    all.put(&rights.to_be_bytes());
                }
                _ => return Err(Code::Bitmap),
            }
        }
        Ok(all.finish())
    }
}

fn length_bit(part: Part) -> u16 {
    match part {
        Part::Data => 1 << 9,
        Part::Resources => 1 << 10,
    }
}

/// What the guest wants to change, in the order of the bits
fn changes(bits: u16, is_for_folders: bool, input: &mut Input) -> Result<Change, Code> {
    let mut change = Change::default();
    for bit in (0..16).filter(|bit| bits & 1 << bit != 0) {
        match bit {
            // Marks, such as "locked", are not kept. A copy must not fail for them.
            0 => _ = input.u16()?,
            2 => change.created = Some(time(input.u32()? as i32)),
            3 => change.modified = Some(time(input.u32()? as i32)),
            // Nobody asks when it was saved elsewhere.
            4 => _ = input.u32()?,
            5 => change.finder = Some(input.array()?),
            // Owners and rights stay what they are.
            10..=12 if is_for_folders => _ = input.u32()?,
            _ => return Err(Code::Bitmap),
        }
    }
    Ok(change)
}

fn length(bytes: u64) -> [u8; 4] {
    (bytes.min(MAX_FILE) as u32).to_be_bytes()
}

fn is_folder_flag(info: &Info) -> u8 {
    if info.is_folder() { 0x80 } else { 0 }
}

fn fork_number(input: &mut Input) -> Result<u16, Code> {
    input.u8()?;
    input.u16()
}

fn volume_parameters(folder: &mut dyn Folder, bits: u16) -> Answer {
    if bits == 0 || bits >= 1 << 12 {
        return Err(Code::Bitmap.into());
    }
    let info = folder.info(ROOT)?;
    let space = folder.space()?;
    let short = |bytes: u64| u32::try_from(bytes).unwrap_or(u32::MAX).to_be_bytes();
    let mut all = Parameters::default();
    for bit in (0..12).filter(|bit| bits & 1 << bit != 0) {
        match bit {
            0 => {
                let is_locked = !folder.may_write();
                all.put(&(READ_ONLY * u16::from(is_locked)).to_be_bytes());
            }
            1 => all.put(&FIXED_NUMBERS.to_be_bytes()),
            2 => all.put(&date(info.created).to_be_bytes()),
            3 => all.put(&date(info.modified).to_be_bytes()),
            4 => all.put(&NEVER.to_be_bytes()),
            5 => all.put(&VOLUME.to_be_bytes()),
            6 => all.put(&short(space.free)),
            7 => all.put(&short(space.total)),
            8 => all.put_name(&info.name),
            9 => all.put(&space.free.to_be_bytes()),
            10 => all.put(&space.total.to_be_bytes()),
            _ => all.put(&4096_u32.to_be_bytes()),
        }
    }
    Ok([&bits.to_be_bytes()[..], &all.finish()].concat())
}

/// Only nobody has a number, and it is zero.
fn name_of_user(input: &mut Input) -> Answer {
    if !matches!(input.u8()?, 1 | 2) {
        return Err(Code::Parameter.into());
    }
    match input.u32()? {
        0 => Ok(vec![0]),
        _ => Err(Code::ItemNotFound.into()),
    }
}

fn number_of_user(input: &mut Input) -> Answer {
    if !matches!(input.u8()?, 3 | 4) {
        return Err(Code::Parameter.into());
    }
    match input.string()? {
        [] => Ok(vec![0; 4]),
        _ => Err(Code::ItemNotFound.into()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step<'a> {
    Up,
    Down(&'a [u8]),
}

/// Reads a path of the guest. Zeros part the names in it, and each further zero
/// goes up by one folder.
fn steps<'a>(input: &mut Input<'a>) -> Result<Vec<Step<'a>>, Code> {
    let path = path(input)?;
    let mut steps = Vec::new();
    let mut is_after_zero = false;
    for name in path.split_inclusive(|byte| *byte == 0) {
        let (name, ends) = match name {
            [name @ .., 0] => (name, true),
            name => (name, false),
        };
        if !name.is_empty() {
            check_name(name)?;
            steps.push(Step::Down(name));
        } else if is_after_zero {
            steps.push(Step::Up);
        }
        is_after_zero = ends;
    }
    Ok(steps)
}

fn path<'a>(input: &mut Input<'a>) -> Result<&'a [u8], Code> {
    // The short names of MS-DOS, or the long ones. We take both for long ones.
    if !matches!(input.u8()?, 1 | 2) {
        return Err(Code::Parameter);
    }
    input.string()
}

fn check_name(name: &[u8]) -> Result<(), Code> {
    let is_good = name.len() <= MAX_NAME && !name.contains(&b':');
    is_good.then_some(()).ok_or(Code::Parameter)
}

fn follow(folder: &mut dyn Folder, start: Id, input: &mut Input) -> Result<Id, Code> {
    walk(folder, start, &steps(input)?)
}

/// The same for something that is not there yet: its folder, and its name
fn follow_new<'a>(
    folder: &mut dyn Folder,
    start: Id,
    input: &mut Input<'a>,
) -> Result<(Id, &'a [u8]), Code> {
    let steps = steps(input)?;
    let Some((Step::Down(name), before)) = steps.split_last() else {
        return Err(Code::Parameter);
    };
    Ok((walk(folder, start, before)?, name))
}

/// A new name alone, or none: then the old one stays.
fn new_name<'a>(input: &mut Input<'a>) -> Result<Option<&'a [u8]>, Code> {
    let name = path(input)?;
    check_name(name)?;
    Ok(Some(name).filter(|name| !name.is_empty()))
}

fn walk(folder: &mut dyn Folder, start: Id, steps: &[Step]) -> Result<Id, Code> {
    let mut place = start;
    for step in steps {
        place = match step {
            Step::Down(name) if place == ABOVE_ROOT => {
                let is_root = names::key(name) == names::key(&folder.info(ROOT)?.name);
                is_root.then_some(ROOT).ok_or(Code::ObjectNotFound)?
            }
            Step::Down(name) => folder.look_up(place, name)?,
            Step::Up if place == ABOVE_ROOT => return Err(Code::ObjectNotFound),
            Step::Up => folder.info(place)?.parent,
        };
    }
    // Nothing can be asked about what is above.
    if place == ABOVE_ROOT {
        return Err(Code::ObjectNotFound);
    }
    Ok(place)
}

#[cfg(test)]
mod tests;
