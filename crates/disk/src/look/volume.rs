//! Volumes in the formats HFS and HFS Plus

use super::{
    Halt, Look, Volume, VolumeState,
    bytes::{Bits, half, long, word},
    finding::{FindingKind, Tree},
    partitions::{Partition, text},
    space::{Extent, Fork, Owned, Space},
    tree::{Kind, Record, Walk},
};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    ops::Range,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    HfsPlus,
    Hfs,
    Other,
}

/// The bits for more blocks would take much memory, and an image can say that it
/// has them without having them. These are 2 TB in the usual blocks of 4 KB.
const MAX_BLOCKS: u32 = 1 << 29;

// Numbers of files and folders that are not in the catalog
const ROOT_PARENT: u32 = 1;
const ROOT: u32 = 2;
const EXTENTS: u32 = 3;
const CATALOG: u32 = 4;
const BAD_BLOCKS: u32 = 5;
const ALLOCATION: u32 = 6;
const STARTUP: u32 = 7;
const ATTRIBUTES: u32 = 8;

const DATA: u8 = 0;
const RESOURCES: u8 = 0xff;

/// The start of a volume
struct Header {
    is_plus: bool,
    /// The variant HFSX, whose names can be compared letter by letter
    is_x: bool,
    space: Space,
    free: u32,
    files: u32,
    folders: u32,
    /// The number of the next new file. None if old ones are used again.
    next: Option<u32>,
    is_closed: bool,
    /// None: only the header itself, for HFS
    bitmap_at: Option<u64>,
    allocation: First,
    extents: First,
    catalog: First,
    attributes: First,
    startup: First,
    name: String,
}

/// What the entry of a file says about one of its forks
#[derive(Default)]
struct First {
    size: u64,
    blocks: u32,
    extents: Vec<Extent>,
    /// Something comes after the first empty extent.
    has_rest: bool,
}

impl First {
    /// The 80 bytes that HFS Plus has for a fork
    fn plus(bytes: &[u8]) -> Self {
        Self {
            size: long(bytes, 0),
            blocks: word(bytes, 12),
            extents: extents_of(&bytes[16..80], true),
            has_rest: has_rest(&bytes[16..80], true),
        }
    }

    /// HFS has the parts of it in different places.
    fn old(size: u32, physical: u32, block_bytes: u64, extents: &[u8]) -> Self {
        Self {
            size: size.into(),
            blocks: u64::from(physical).div_ceil(block_bytes) as u32,
            extents: extents_of(extents, false),
            has_rest: has_rest(extents, false),
        }
    }
}

/// Reads extents until the first empty one.
fn extents_of(bytes: &[u8], is_plus: bool) -> Vec<Extent> {
    let extents = bytes.chunks_exact(if is_plus { 8 } else { 4 });
    let extents = extents.map(|extent| {
        if is_plus {
            (word(extent, 0), word(extent, 4))
        } else {
            (half(extent, 0).into(), half(extent, 2).into())
        }
    });
    extents.take_while(|(_, count)| *count != 0).collect()
}

fn has_rest(bytes: &[u8], is_plus: bool) -> bool {
    let used = extents_of(bytes, is_plus).len() * if is_plus { 8 } else { 4 };
    bytes[used..].iter().any(|byte| *byte != 0)
}

/// The start of a volume that is at `place`. None if nothing makes sense there.
fn header(look: &mut Look, place: &Range<u64>) -> Result<Option<Header>, Halt> {
    let mut start = [0; 512];
    look.read(place.start + 1024, &mut start)?;
    let bytes = &start;
    match &bytes[..2] {
        b"H+" | b"HX" => {
            let attributes = word(bytes, 4);
            let block_bytes = word(bytes, 40);
            if !block_bytes.is_power_of_two() || block_bytes < 512 {
                return Ok(None);
            }
            let journal = attributes & 1 << 13 != 0;
            let journal_at = u64::from(word(bytes, 12)) * u64::from(block_bytes);
            let is_empty = !journal || journal_is_empty(look, place, journal_at)?;
            Ok(Some(Header {
                is_plus: true,
                is_x: bytes[1] == b'X',
                space: Space {
                    start: place.start,
                    block_bytes: block_bytes.into(),
                    blocks: word(bytes, 44),
                },
                free: word(bytes, 48),
                files: word(bytes, 32),
                folders: word(bytes, 36),
                next: (attributes & 1 << 12 == 0).then(|| word(bytes, 64)),
                is_closed: attributes & 1 << 8 != 0 && attributes & 1 << 11 == 0 && is_empty,
                bitmap_at: None,
                allocation: First::plus(&bytes[112..]),
                extents: First::plus(&bytes[192..]),
                catalog: First::plus(&bytes[272..]),
                attributes: First::plus(&bytes[352..]),
                startup: First::plus(&bytes[432..]),
                name: String::new(),
            }))
        }
        b"BD" => {
            let block_bytes = u64::from(word(bytes, 20));
            if block_bytes == 0 || !block_bytes.is_multiple_of(512) {
                return Ok(None);
            }
            let special = |size: usize| {
                let physical = word(bytes, size);
                First::old(physical, physical, block_bytes, &bytes[size + 4..size + 16])
            };
            let name = usize::from(bytes[36]).min(27);
            Ok(Some(Header {
                is_plus: false,
                is_x: false,
                space: Space {
                    start: place.start + u64::from(half(bytes, 28)) * 512,
                    block_bytes,
                    blocks: half(bytes, 18).into(),
                },
                free: half(bytes, 34).into(),
                files: word(bytes, 84),
                folders: word(bytes, 88),
                next: Some(word(bytes, 30)),
                is_closed: half(bytes, 10) & 1 << 8 != 0,
                bitmap_at: Some(place.start + u64::from(half(bytes, 14)) * 512),
                allocation: First::default(),
                extents: special(130),
                catalog: special(146),
                attributes: First::default(),
                startup: First::default(),
                name: text(&bytes[37..37 + name]),
            }))
        }
        _ => Ok(None),
    }
}

/// Whether the journal has nothing that must still be written to its places
fn journal_is_empty(look: &mut Look, place: &Range<u64>, info_at: u64) -> Result<bool, Halt> {
    let mut info = [0; 52];
    look.read(place.start + info_at, &mut info)?;
    let flags = word(&info, 0);
    if flags & 4 != 0 {
        // It was never used.
        return Ok(true);
    }
    if flags & 1 == 0 {
        // It is on another disk.
        return Ok(false);
    }
    let mut journal = [0; 24];
    let at = place.start.checked_add(long(&info, 36));
    let Some(at) = at.filter(|at| *at < place.end) else {
        return Ok(false);
    };
    look.read(at, &mut journal)?;
    // The computer that made it chose the order of the bytes.
    let is_one = matches!(&journal[..4], b"JNLx" | b"xLNJ");
    Ok(is_one && journal[8..16] == journal[16..24])
}

/// Also collects the parts of the disk that the volume does not use.
pub fn look(look: &mut Look, partition: Partition) -> Result<Volume, Halt> {
    let mut volume = Volume {
        name: partition.name,
        kind: VolumeKind::Other,
        start: partition.place.start,
        size: partition.place.end - partition.place.start,
        used: None,
        state: VolumeState::Unknown,
    };
    if !partition.is_apple {
        return Ok(volume);
    }
    let mut place = partition.place;
    let mut start = [0; 512];
    look.read(place.start + 1024, &mut start)?;
    // An HFS volume whose only file is a volume of HFS Plus
    let is_wrapper = start.starts_with(b"BD") && start[124..126] == *b"H+";
    let block_bytes = u64::from(word(&start, 20));
    if is_wrapper {
        let first = place.start + u64::from(half(&start, 28)) * 512;
        let first = first + u64::from(half(&start, 126)) * block_bytes;
        let end = first + u64::from(half(&start, 128)) * block_bytes;
        if end > place.end {
            look.found(FindingKind::VolumeTooLarge, place.start + 1024);
            return Ok(volume);
        }
        place = first..end;
        volume.start = place.start;
        volume.size = place.end - place.start;
    }
    let at = place.start + 1024;
    let Some(header) = header(look, &place)? else {
        // Without any mark, nobody made a volume there yet, or another system did.
        let is_one = matches!(&start[..2], b"BD" | b"H+" | b"HX");
        if is_one {
            look.found(FindingKind::VolumeHeader, at);
        }
        return Ok(volume);
    };
    volume.kind = if header.is_plus {
        VolumeKind::HfsPlus
    } else {
        VolumeKind::Hfs
    };
    if !header.name.is_empty() {
        volume.name.clone_from(&header.name);
    }
    let space = &header.space;
    if space.at(space.blocks) > place.end || space.blocks == 0 {
        look.found(FindingKind::VolumeTooLarge, at);
        return Ok(volume);
    }
    if space.blocks > MAX_BLOCKS {
        volume.kind = VolumeKind::Other;
        return Ok(volume);
    }
    let mut check = Check::new(&header, at);
    let bitmap = check.bitmap(look)?;
    if let Some(bitmap) = &bitmap {
        volume.used = Some(bitmap.count() * space.block_bytes);
    }
    if !header.is_closed {
        volume.state = VolumeState::NotClosed;
        return Ok(volume);
    }
    let Some(bitmap) = bitmap else {
        look.found(FindingKind::VolumeHeader, at);
        return Ok(volume);
    };
    volume.state = VolumeState::Clean;
    compare_copy(look, &header, &place)?;
    check.run(look)?;
    if let Some(name) = check.name.take() {
        volume.name = name;
    }
    if bitmap.count() + u64::from(header.free) != u64::from(space.blocks) {
        look.found(FindingKind::FreeCount, at);
    }
    let owned = &check.owned.bits;
    if check.is_complete {
        owned.runs(
            &bitmap,
            |owned, marked| owned & !marked,
            |first, _| {
                look.found(FindingKind::BlockUnprotected, space.at(first as u32));
            },
        );
        owned.runs(
            &bitmap,
            |owned, marked| marked & !owned,
            |first, _| {
                look.found(FindingKind::BlockWasted, space.at(first as u32));
            },
        );
    }
    owned.runs(
        &bitmap,
        |owned, marked| !(owned | marked),
        |first, count| {
            let first = first as u32;
            look.empty
                .add(space.at(first)..space.at(first + count as u32));
        },
    );
    Ok(volume)
}

/// See [`Walk::run`].
fn walk(
    look: &mut Look,
    header: &Header,
    fork: &Fork,
    kind: Kind,
    action: &mut dyn FnMut(&mut Look, Record),
) -> Result<bool, Halt> {
    let space = &header.space;
    Walk { space, fork, kind }.run(look, action)
}

/// The second header is near the end, for repairs. It keeps what never changes.
fn compare_copy(look: &mut Look, header: &Header, place: &Range<u64>) -> Result<(), Halt> {
    let mut first = [0; 512];
    look.read(place.start + 1024, &mut first)?;
    // The end can be that of the partition or that of the last block.
    let ends = [place.end, header.space.at(header.space.blocks)];
    let same: &[Range<usize>] = if header.is_plus {
        &[0..2, 16..20, 40..48]
    } else {
        &[0..6, 14..16, 18..24, 28..30]
    };
    let mut is_there = false;
    for end in ends {
        let mut copy = [0; 512];
        look.read((end / 512 * 512).saturating_sub(1024), &mut copy)?;
        is_there |= same
            .iter()
            .all(|part| first[part.clone()] == copy[part.clone()]);
    }
    if !is_there {
        let at = (place.end / 512 * 512).saturating_sub(1024);
        look.found(FindingKind::VolumeHeaderCopy, at);
    }
    Ok(())
}

struct Folder {
    parent: u32,
    says: u32,
    at: u64,
}

struct File {
    parent: u32,
    at: u64,
    has_thread: bool,
}

struct Check<'a> {
    header: &'a Header,
    /// Where the header is
    at: u64,
    owned: Owned,
    /// More places of files: by number, fork and the first block in the fork
    more: BTreeMap<(u32, u8, u32), (Vec<Extent>, u64)>,
    folders: HashMap<u32, Folder>,
    files: HashMap<u32, File>,
    /// How many things each folder has
    things: HashMap<u32, (u32, u64)>,
    /// The parent for the number of a file or folder
    threads: HashMap<u32, u32>,
    name: Option<String>,
    /// Whether everything that uses blocks was found
    is_complete: bool,
}

impl<'a> Check<'a> {
    fn new(header: &'a Header, at: u64) -> Self {
        Self {
            header,
            at,
            owned: Owned::new(&header.space),
            more: BTreeMap::new(),
            folders: HashMap::new(),
            files: HashMap::new(),
            things: HashMap::new(),
            threads: HashMap::new(),
            name: None,
            is_complete: true,
        }
    }

    /// Which blocks are marked as used
    fn bitmap(&self, look: &mut Look) -> Result<Option<Bits>, Halt> {
        let space = &self.header.space;
        let mut bytes = vec![0; space.blocks.div_ceil(8) as usize];
        if let Some(at) = self.header.bitmap_at {
            look.read(at, &mut bytes)?;
        } else {
            // It would have extents in the tree only if it had more than eight.
            let first = &self.header.allocation;
            let fork = Fork {
                extents: first.extents.clone(),
                size: first.size,
            };
            if fork.size < bytes.len() as u64 || !space.read(look, &fork, 0, &mut bytes)? {
                return Ok(None);
            }
        }
        Ok(Some(Bits::from_disk(&bytes, space.blocks.into())))
    }

    fn run(&mut self, look: &mut Look) -> Result<(), Halt> {
        let header = self.header;
        let is_plus = header.is_plus;
        let trees = [&header.extents, &header.catalog, &header.attributes];
        let room = u64::from(header.space.blocks) * header.space.block_bytes;
        let to_read = trees.iter().map(|tree| tree.size.min(room)).sum();
        look.begin(look.part.clone(), to_read)?;
        if is_plus {
            self.reserve(look);
        }

        // The places of all others may be in this tree.
        let fork = self.fork(look, (EXTENTS, DATA), &header.extents, self.at);
        let kind = Kind {
            tree: Tree::Extents,
            is_plus,
            variable: false,
            compare: if is_plus {
                extent_order
            } else {
                old_extent_order
            },
        };
        let mut more = BTreeMap::new();
        self.is_complete &= walk(look, header, &fork, kind, &mut |look, record| {
            let key = record.key;
            let wanted = if is_plus { (12, 64) } else { (8, 12) };
            if key.len() != wanted.0 || record.data.len() < wanted.1 {
                look.found(FindingKind::TreeNode(Tree::Extents), record.at);
                return;
            }
            let (fork, file, first) = if is_plus {
                (key[2], word(key, 4), word(key, 8))
            } else {
                (key[1], word(key, 2), half(key, 6).into())
            };
            if has_rest(&record.data[..wanted.1], is_plus) {
                look.found(FindingKind::FileLength, record.at);
            }
            let extents = extents_of(&record.data[..wanted.1], is_plus);
            more.insert((file, fork, first), (extents, record.at));
        })?;
        let bad = more.extract_if(.., |(file, ..), _| *file == BAD_BLOCKS);
        let bad: Vec<_> = bad.collect();
        self.more = more;
        for (_, (extents, at)) in bad {
            self.take(look, &extents, at);
        }

        for (number, first) in [(ALLOCATION, &header.allocation), (STARTUP, &header.startup)] {
            self.fork(look, (number, DATA), first, self.at);
        }
        self.catalog(look)?;
        self.attributes(look)?;
        let rest = std::mem::take(&mut self.more);
        for ((file, ..), (extents, at)) in rest {
            // Those of a file that was found are a part of it that is too much.
            let kind = if self.files.contains_key(&file) {
                FindingKind::FileLength
            } else {
                FindingKind::ExtentsWithoutFile
            };
            if self.is_complete {
                look.found(kind, at);
            }
            self.take(look, &extents, at);
        }
        Ok(())
    }

    /// Blocks for the start and the end of an HFS Plus volume
    fn reserve(&mut self, look: &mut Look) {
        let space = &self.header.space;
        let start = 1536u64.div_ceil(space.block_bytes) as u32;
        let end = if space.block_bytes == 512 { 2 } else { 1 };
        let start = start.min(space.blocks);
        self.owned.take(look, space, (0, start), self.at);
        let end = end.min(space.blocks - start);
        let end = (space.blocks - end, end);
        self.owned.take(look, space, end, self.at);
    }

    fn take(&mut self, look: &mut Look, extents: &[Extent], at: u64) {
        for extent in extents {
            self.owned.take(look, &self.header.space, *extent, at);
        }
    }

    /// Collects all places of a fork. `at` is where it is written.
    fn fork(&mut self, look: &mut Look, name: (u32, u8), first: &First, at: u64) -> Fork {
        let mut fork = Fork {
            extents: first.extents.clone(),
            size: first.size,
        };
        self.take(look, &first.extents, at);
        let sum = |extents: &[Extent]| -> u64 {
            let counts = extents.iter().map(|(_, count)| u64::from(*count));
            counts.sum()
        };
        let mut blocks = sum(&fork.extents);
        while blocks < first.blocks.into() {
            let more = self.more.remove(&(name.0, name.1, blocks as u32));
            let Some((extents, at)) = more.filter(|(extents, _)| !extents.is_empty()) else {
                break;
            };
            self.take(look, &extents, at);
            blocks += sum(&extents);
            fork.extents.extend(extents);
        }
        let space = &self.header.space;
        let room = blocks.saturating_mul(space.block_bytes);
        if blocks != u64::from(first.blocks) || fork.size > room || first.has_rest {
            look.found(FindingKind::FileLength, at);
            fork.size = fork.size.min(room);
        }
        let whole = u64::from(space.blocks) * space.block_bytes;
        fork.size = fork.size.min(whole);
        fork
    }

    fn catalog(&mut self, look: &mut Look) -> Result<(), Halt> {
        let header = self.header;
        let is_plus = header.is_plus;
        let fork = self.fork(look, (CATALOG, DATA), &header.catalog, self.at);
        // The header of the tree says which order it has.
        let mut order = [0];
        header.space.read(look, &fork, 14 + 37, &mut order)?;
        let is_exact = header.is_x && order[0] == 0xbc;
        let kind = Kind {
            tree: Tree::Catalog,
            is_plus,
            variable: is_plus,
            compare: match (is_plus, is_exact) {
                (true, false) => name_order,
                (true, true) => exact_name_order,
                (false, _) => old_name_order,
            },
        };
        let mut is_right = true;
        let complete = walk(look, header, &fork, kind, &mut |look, record| {
            if !self.entry(look, &record) {
                is_right = false;
                look.found(FindingKind::FileEntry, record.at);
            }
        })?;
        self.is_complete &= complete && is_right;
        if self.is_complete {
            self.compare_entries(look);
        }
        Ok(())
    }

    /// One entry of the catalog. The result is false if it makes no sense.
    fn entry(&mut self, look: &mut Look, record: &Record) -> bool {
        let (key, data, at) = (record.key, record.data, record.at);
        let is_plus = self.header.is_plus;
        let parent = if is_plus { 2 } else { 2.min(key.len()) };
        if key.len() < parent + 4 || data.len() < if is_plus { 10 } else { 15 } {
            return false;
        }
        let parent = word(key, parent);
        let kind = if is_plus {
            half(data, 0)
        } else {
            data[0].into()
        };
        let block_bytes = self.header.space.block_bytes;
        match (kind, is_plus) {
            (1, true) if data.len() >= 88 => {
                self.folder(look, word(data, 8), parent, word(data, 4), at);
            }
            (1, false) if data.len() >= 70 => {
                self.folder(look, word(data, 6), parent, half(data, 4).into(), at);
            }
            (2, true) if data.len() >= 248 => {
                let file = word(data, 8);
                self.file(look, file, parent, true, at);
                self.fork(look, (file, DATA), &First::plus(&data[88..]), at);
                self.fork(look, (file, RESOURCES), &First::plus(&data[168..]), at);
            }
            (2, false) if data.len() >= 102 => {
                let file = word(data, 20);
                self.file(look, file, parent, data[2] & 2 != 0, at);
                let fork = |size: usize, extents: usize| {
                    let extents = &data[extents..extents + 12];
                    First::old(word(data, size), word(data, size + 4), block_bytes, extents)
                };
                self.fork(look, (file, DATA), &fork(26, 74), at);
                self.fork(look, (file, RESOURCES), &fork(36, 86), at);
            }
            (3 | 4, _) => {
                // The key of a thread is its own number.
                let of = word(data, if is_plus { 4 } else { 10 });
                self.threads.insert(parent, of);
                if parent == ROOT && is_plus {
                    let length = usize::from(half(data, 8));
                    let name = data[10..].as_chunks().0.iter().take(length);
                    let name = name.map(|letter| u16::from_be_bytes(*letter));
                    self.name = Some(char::decode_utf16(name).map(|l| l.unwrap_or('?')).collect());
                }
            }
            _ => return false,
        }
        true
    }

    fn folder(&mut self, look: &mut Look, number: u32, parent: u32, says: u32, at: u64) {
        let folder = Folder { parent, says, at };
        if self.folders.insert(number, folder).is_some() {
            look.found(FindingKind::FileEntry, at);
        }
        self.things.entry(parent).or_insert((0, at)).0 += 1;
    }

    fn file(&mut self, look: &mut Look, number: u32, parent: u32, has_thread: bool, at: u64) {
        let file = File {
            parent,
            at,
            has_thread,
        };
        if self.files.insert(number, file).is_some() {
            look.found(FindingKind::FileEntry, at);
        }
        self.things.entry(parent).or_insert((0, at)).0 += 1;
    }

    fn compare_entries(&mut self, look: &mut Look) {
        let folders = self.folders.iter().map(|(n, f)| (n, f.parent, f.at));
        let files = self.files.iter().filter(|(_, file)| file.has_thread);
        let files = files.map(|(n, file)| (n, file.parent, file.at));
        let mut found = vec![];
        for (number, parent, at) in folders.chain(files) {
            if self.threads.get(number) != Some(&parent) {
                found.push((at, FindingKind::Thread));
            }
        }
        for number in self.threads.keys() {
            if !self.folders.contains_key(number) && !self.files.contains_key(number) {
                found.push((self.at, FindingKind::Thread));
            }
        }
        for (number, folder) in &self.folders {
            let things = self.things.get(number).map_or(0, |(count, _)| *count);
            if things != folder.says {
                found.push((folder.at, FindingKind::FolderCount));
            }
        }
        for (number, (_, at)) in &self.things {
            if *number != ROOT_PARENT && !self.folders.contains_key(number) {
                found.push((*at, FindingKind::ParentMissing));
            }
        }
        // The root is not counted.
        let folders = self.folders.len() as u64 == u64::from(self.header.folders) + 1;
        if !folders || self.files.len() as u64 != u64::from(self.header.files) {
            found.push((self.at, FindingKind::FileCount));
        }
        let last = self.folders.keys().chain(self.files.keys()).max();
        if self.header.next.is_some_and(|next| last >= Some(&next)) {
            found.push((self.at, FindingKind::NextNumber));
        }
        // The maps have no order, but the report should have one.
        found.sort_by_key(|(at, _)| *at);
        for (at, kind) in found {
            look.found(kind, at);
        }
    }

    fn attributes(&mut self, look: &mut Look) -> Result<(), Halt> {
        let header = self.header;
        if header.attributes.size == 0 {
            return Ok(());
        }
        let fork = self.fork(look, (ATTRIBUTES, DATA), &header.attributes, self.at);
        let kind = Kind {
            tree: Tree::Attributes,
            is_plus: true,
            variable: true,
            compare: attribute_order,
        };
        let complete = walk(look, header, &fork, kind, &mut |look, record| {
            let data = record.data;
            let extents = match (data.len() >= 4).then(|| word(data, 0)) {
                Some(0x10) => return,
                Some(0x20) if data.len() >= 88 => extents_of(&data[24..88], true),
                Some(0x30) if data.len() >= 72 => extents_of(&data[8..72], true),
                _ => {
                    look.found(FindingKind::TreeNode(Tree::Attributes), record.at);
                    return;
                }
            };
            self.take(look, &extents, record.at);
        })?;
        self.is_complete &= complete;
        Ok(())
    }
}

// The order of keys. The length in front of a key does not matter for it. Keys
// can be too short in a damaged tree.

fn number(key: &[u8], at: usize, bytes: usize) -> Option<u32> {
    let bytes = key.get(at..at + bytes)?;
    Some(
        bytes
            .iter()
            .fold(0, |sum, byte| sum << 8 | u32::from(*byte)),
    )
}

fn extent_order(a: &[u8], b: &[u8]) -> Option<Ordering> {
    let parts = |key| Some((number(key, 4, 4)?, number(key, 2, 1)?, number(key, 8, 4)?));
    Some(parts(a)?.cmp(&parts(b)?))
}

fn old_extent_order(a: &[u8], b: &[u8]) -> Option<Ordering> {
    let parts = |key| Some((number(key, 2, 4)?, number(key, 1, 1)?, number(key, 6, 2)?));
    Some(parts(a)?.cmp(&parts(b)?))
}

/// The letters of a name whose length is at `at`
fn letters(key: &[u8], at: usize) -> Option<impl Iterator<Item = u16> + Clone> {
    let length = number(key, at, 2)? as usize;
    let bytes = key.get(at + 2..at + 2 + 2 * length)?;
    let (letters, _) = bytes.as_chunks();
    Some(letters.iter().map(|letter| u16::from_be_bytes(*letter)))
}

fn exact_name_order(a: &[u8], b: &[u8]) -> Option<Ordering> {
    let parents = number(a, 2, 4)?.cmp(&number(b, 2, 4)?);
    Some(parents.then(letters(a, 6)?.cmp(letters(b, 6)?)))
}

fn name_order(a: &[u8], b: &[u8]) -> Option<Ordering> {
    let parents = number(a, 2, 4)?.cmp(&number(b, 2, 4)?);
    if parents.is_ne() {
        return Some(parents);
    }
    // Zero is ignored or comes last, and others need Apple's table.
    let fold = |letter| match letter {
        1..=0x7f => Some((letter as u8).to_ascii_lowercase()),
        _ => None,
    };
    certain_order(letters(a, 6)?, letters(b, 6)?, fold)
}

fn old_name_order(a: &[u8], b: &[u8]) -> Option<Ordering> {
    let parents = number(a, 2, 4)?.cmp(&number(b, 2, 4)?);
    if parents.is_ne() {
        return Some(parents);
    }
    let name = |key: &'_ [u8]| -> Option<Vec<u16>> {
        let length = usize::from(*key.get(6)?);
        let name = key.get(7..7 + length)?;
        Some(name.iter().map(|letter| u16::from(*letter)).collect())
    };
    let fold = |letter: u16| {
        let letter = u8::try_from(letter).ok()?;
        let is_certain = letter.is_ascii_alphanumeric() || b" -.".contains(&letter);
        is_certain.then_some(letter.to_ascii_uppercase())
    };
    certain_order(name(a)?.into_iter(), name(b)?.into_iter(), fold)
}

/// Compares names up to the first letters that differ. `fold` returns None for
/// a letter whose place in the order is not certain.
fn certain_order(
    mut a: impl Iterator<Item = u16>,
    mut b: impl Iterator<Item = u16>,
    fold: impl Fn(u16) -> Option<u8>,
) -> Option<Ordering> {
    loop {
        let order = match (a.next(), b.next()) {
            (None, None) => Ordering::Equal,
            (None, Some(more)) => fold(more).map(|_| Ordering::Less)?,
            (Some(more), None) => fold(more).map(|_| Ordering::Greater)?,
            (Some(a), Some(b)) if a == b => continue,
            (Some(a), Some(b)) => match fold(a)?.cmp(&fold(b)?) {
                Ordering::Equal => continue,
                order => order,
            },
        };
        return Some(order);
    }
}

fn attribute_order(a: &[u8], b: &[u8]) -> Option<Ordering> {
    let files = number(a, 4, 4)?.cmp(&number(b, 4, 4)?);
    let names = files.then(letters(a, 12)?.cmp(letters(b, 12)?));
    Some(names.then(number(a, 8, 4)?.cmp(&number(b, 8, 4)?)))
}
