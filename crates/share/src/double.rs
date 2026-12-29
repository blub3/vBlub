//! Files in the format AppleDouble (RFC 1740). Where a disk cannot store the second
//! part of a Mac's file, the Mac puts a file beside it that has the resources and what
//! the Finder knows. Anybody can have written it, so everything in it is checked, and
//! only its beginning is read here. A new one gets the resources at its end, where
//! they can grow.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

const MAGIC: u32 = 0x0005_1607;
const VERSIONS: [u32; 2] = [0x0001_0000, 0x0002_0000];
const HEADER: usize = 26;
const ENTRY: usize = 12;
/// Files of the Mac have two; the format knows about 15 kinds.
const MAX_ENTRIES: usize = 64;

const RESOURCES: u32 = 2;
const FINDER: u32 = 9;
/// The least that holds the type, the creator and the flags
const MIN_FINDER: u64 = 16;

/// What the Finder knows about a file: the type and the creator, then flags and places
pub type Finder = [u8; 32];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Double {
    pub finder: Option<Finder>,
    /// Where the resources begin, and how long they are
    pub resources: Option<(u64, u64)>,
}

fn number(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("four bytes"))
}

/// None if it is damaged, or something else
pub fn read(file: &mut File) -> Option<Double> {
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut header = [0; HEADER];
    file.read_exact(&mut header).ok()?;
    if number(&header[..4]) != MAGIC || !VERSIONS.contains(&number(&header[4..8])) {
        return None;
    }
    let count = usize::from(u16::from_be_bytes([header[24], header[25]]));
    if count > MAX_ENTRIES {
        return None;
    }
    let mut entries = vec![0; count * ENTRY];
    file.read_exact(&mut entries).ok()?;
    let start = (HEADER + entries.len()) as u64;
    let mut double = Double::default();
    let mut finder_at = None;
    for entry in entries.as_chunks::<ENTRY>().0 {
        let (at, size) = (number(&entry[4..8]).into(), number(&entry[8..]).into());
        let place = match number(&entry[..4]) {
            RESOURCES => &mut double.resources,
            FINDER => &mut finder_at,
            _ => continue,
        };
        // Both can be missing, but not half of them.
        if at < start || at + size > length || place.replace((at, size)).is_some() {
            return None;
        }
    }
    if let Some((at, size)) = finder_at {
        if size < MIN_FINDER {
            return None;
        }
        let mut finder = Finder::default();
        // The Mac puts more behind it, which guests cannot use.
        let size = finder.len().min(size as usize);
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut finder[..size]).ok()?;
        double.finder = Some(finder);
    }
    Some(double)
}

/// More before the resources is not kept in memory.
#[cfg(unix)]
const MAX_HEAD: u64 = 1 << 20;

/// All of a file that stands before the resources. Until they have a length, there
/// are none.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub bytes: Vec<u8>,
    finder_at: usize,
    length_at: usize,
}

#[cfg(unix)]
impl Head {
    /// With what the Finder knows, and nothing else
    pub fn new(finder: &Finder) -> Self {
        Self::with(finder, &[])
    }

    fn with(finder: &Finder, others: &[(u32, Vec<u8>)]) -> Self {
        let mut bytes = [MAGIC, VERSIONS[1]].map(u32::to_be_bytes).concat();
        bytes.extend([0; 16]);
        bytes.extend((others.len() as u16 + 2).to_be_bytes());
        // The Finder's is the first one, where macOS has it, too.
        let finder_at = HEADER + (others.len() + 2) * ENTRY;
        let mut at = finder_at;
        let mut put = |kind: u32, length: usize| {
            bytes.extend(
                [kind, at as u32, length as u32]
                    .map(u32::to_be_bytes)
                    .concat(),
            );
            at += length;
        };
        put(FINDER, finder.len());
        for (kind, content) in others {
            put(*kind, content.len());
        }
        put(RESOURCES, 0);
        let length_at = bytes.len() - 4;
        bytes.extend(finder);
        bytes.extend(others.iter().flat_map(|(_, content)| content));
        Self {
            bytes,
            finder_at,
            length_at,
        }
    }

    /// The head of a file that is there, with everything that others have put into
    /// it. None if it is damaged, or if something would get lost.
    pub fn of(file: &mut File) -> Option<Self> {
        let double = read(file)?;
        let table = read_table(file)?;
        let table_end = (HEADER + table.len() * ENTRY) as u64;
        let others = || table.iter().filter(|entry| entry.kind != RESOURCES);
        let others_end = others().map(|entry| entry.at + entry.size).max();
        let others_end = others_end.unwrap_or(0).max(table_end);
        if others_end > MAX_HEAD {
            return None;
        }
        let place_of = |kind| table.iter().position(|entry| entry.kind == kind);
        let finder = place_of(FINDER).map(|place| &table[place]);
        let whole_finder = finder.filter(|entry| entry.size >= size_of::<Finder>() as u64);
        // macOS counts from the start of the file in what it puts behind the Finder's
        // 32 bytes. So where that is, everything has to stay in its place.
        if let (Some(finder), Some(resources)) = (whole_finder, place_of(RESOURCES))
            && (others_end..=MAX_HEAD).contains(&table[resources].at)
        {
            let mut bytes = vec![0; table[resources].at as usize];
            file.seek(SeekFrom::Start(0)).ok()?;
            file.read_exact(&mut bytes).ok()?;
            let length_at = HEADER + resources * ENTRY + 8;
            bytes[length_at..length_at + 4].fill(0);
            return Some(Self {
                bytes,
                finder_at: finder.at as usize,
                length_at,
            });
        }
        if finder.is_some_and(|entry| entry.size > size_of::<Finder>() as u64) {
            return None;
        }
        let mut kept = Vec::new();
        let mut length = 0;
        for entry in others().filter(|entry| entry.kind != FINDER) {
            // Entries can lie on top of each other, so the sum counts, too.
            length += entry.size;
            if length > MAX_HEAD {
                return None;
            }
            let mut content = vec![0; entry.size as usize];
            file.seek(SeekFrom::Start(entry.at)).ok()?;
            file.read_exact(&mut content).ok()?;
            kept.push((entry.kind, content));
        }
        Some(Self::with(&double.finder.unwrap_or_default(), &kept))
    }

    pub fn finder(&self) -> Finder {
        let bytes = self.bytes[self.finder_at..].first_chunk();
        *bytes.expect("it has room for them")
    }

    pub fn set_finder(&mut self, finder: &Finder) {
        self.bytes[self.finder_at..][..finder.len()].copy_from_slice(finder);
    }

    pub fn set_length(&mut self, length: u32) {
        self.bytes[self.length_at..][..4].copy_from_slice(&length.to_be_bytes());
    }
}

#[cfg(unix)]
struct Entry {
    kind: u32,
    at: u64,
    size: u64,
}

/// After [`read`] has found the file good. It can change at any time, so each
/// number is only used where a wrong one does no harm.
#[cfg(unix)]
fn read_table(file: &mut File) -> Option<Vec<Entry>> {
    let mut header = [0; HEADER];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut header).ok()?;
    let count = usize::from(u16::from_be_bytes([header[24], header[25]]));
    if count > MAX_ENTRIES {
        return None;
    }
    let mut table = vec![0; count * ENTRY];
    file.read_exact(&mut table).ok()?;
    let length = file.metadata().ok()?.len();
    let start = (HEADER + table.len()) as u64;
    let entry = |entry: &[u8; ENTRY]| {
        let entry = Entry {
            kind: number(&entry[..4]),
            at: number(&entry[4..8]).into(),
            size: number(&entry[8..]).into(),
        };
        let is_inside = entry.at >= start && entry.at + entry.size <= length;
        // An empty one can say anything about its place.
        (is_inside || entry.size == 0 && entry.kind != RESOURCES).then_some(entry)
    };
    table.as_chunks::<ENTRY>().0.iter().map(entry).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::{env, fs, process};

    /// A file with these entries, one after the other
    pub fn write(entries: &[(u32, &[u8])]) -> Vec<u8> {
        let mut file = [MAGIC, VERSIONS[1]].map(u32::to_be_bytes).concat();
        file.extend([0; 16]);
        file.extend((entries.len() as u16).to_be_bytes());
        let mut at = HEADER + entries.len() * ENTRY;
        for (kind, content) in entries {
            let entry = [*kind, at as u32, content.len() as u32];
            file.extend(entry.map(u32::to_be_bytes).concat());
            at += content.len();
        }
        for (_, content) in entries {
            file.extend(*content);
        }
        file
    }

    #[test]
    fn only_whole_files_count() {
        let path = env::temp_dir().join(format!("vblub-double-{}", process::id()));
        let read = |content: &[u8]| {
            fs::write(&path, content).unwrap();
            read(&mut File::open(&path).unwrap())
        };
        let finder: Vec<u8> = (0..70).collect();
        let good = write(&[(FINDER, &finder), (3, b"name"), (RESOURCES, b"resources")]);
        let at = (HEADER + 3 * ENTRY + 74) as u64;
        let double = Double {
            finder: finder[..32].try_into().ok(),
            resources: Some((at, 9)),
        };
        assert_eq!(read(&good), Some(double));
        assert_eq!(read(&write(&[])), Some(Double::default()));
        let short = read(&write(&[(FINDER, &finder[..16])])).unwrap();
        assert_eq!(short.finder.unwrap()[14..18], [14, 15, 0, 0]);

        // Every length but the right one
        for length in 0..good.len() {
            assert_eq!(read(&good[..length]), None, "{length}");
        }
        let with = |place: usize, bytes: &[u8]| {
            let mut bad = good.clone();
            bad[place..place + bytes.len()].copy_from_slice(bytes);
            bad
        };
        let third = HEADER + 2 * ENTRY;
        for bad in [
            with(0, &[1]),
            with(4, &[1]),
            // Far more entries than there are
            with(24, &[0xff, 0xff]),
            // The resources are in the header, or go on after the end.
            with(third + 4, &4_u32.to_be_bytes()),
            with(third + 4, &u32::MAX.to_be_bytes()),
            with(third + 8, &u32::MAX.to_be_bytes()),
            // Twice the same
            with(HEADER + ENTRY, &RESOURCES.to_be_bytes()),
            write(&[(FINDER, &finder[..15])]),
        ] {
            assert_eq!(read(&bad), None);
        }
        fs::remove_file(&path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn new_heads_keep_what_others_wrote() {
        let path = env::temp_dir().join(format!("vblub-head-{}", process::id()));
        let head = |content: &[u8]| {
            fs::write(&path, content).unwrap();
            Head::of(&mut File::open(&path).unwrap())
        };
        // What a head gives as a file with these resources
        let whole = |head: &Head, resources: &[u8]| {
            let mut head = head.clone();
            head.set_length(resources.len() as u32);
            let all = [&head.bytes, resources].concat();
            fs::write(&path, &all).unwrap();
            let read = read(&mut File::open(&path).unwrap()).unwrap();
            let start = head.bytes.len() as u64;
            assert_eq!(read.resources, Some((start, resources.len() as u64)));
            assert_eq!(read.finder, Some(head.finder()));
            all
        };
        let finder: Finder = std::array::from_fn(|at| at as u8);
        let new = Head::new(&finder);
        // The same as a Mac writes
        assert_eq!(
            whole(&new, b"abc"),
            write(&[(FINDER, &finder), (RESOURCES, b"abc")])
        );
        assert_eq!(new.bytes.len(), 82);

        // Attributes of macOS behind the Finder's: all stays in its place.
        let long: Vec<u8> = (0..200).collect();
        let old = write(&[(FINDER, &long), (3, b"name"), (RESOURCES, b"old")]);
        let mut found = head(&old).unwrap();
        assert_eq!(whole(&found, b"old"), old);
        found.set_finder(&[7; 32]);
        let all = whole(&found, b"longer than before");
        let start = HEADER + 3 * ENTRY;
        assert_eq!(all[start..start + 32], [7; 32]);
        assert_eq!(all[start + 32..start + 204], old[start + 32..start + 204]);

        // Resources in the middle, or none: they come to the end.
        let middle = write(&[(FINDER, &finder), (RESOURCES, b"old"), (3, b"name")]);
        let expected = write(&[(FINDER, &finder), (3, b"name"), (RESOURCES, b"new")]);
        assert_eq!(whole(&head(&middle).unwrap(), b"new"), expected);
        let without = write(&[(3, b"name")]);
        let expected = write(&[(FINDER, &[0; 32]), (3, b"name"), (RESOURCES, b"new")]);
        assert_eq!(whole(&head(&without).unwrap(), b"new"), expected);

        // Attributes that would have to move
        assert_eq!(head(&write(&[(FINDER, &long)])), None);
        assert_eq!(
            head(&write(&[(FINDER, &long), (RESOURCES, b"a"), (3, b"b")])),
            None
        );
        assert_eq!(head(&old[..old.len() - 1]), None);
        // Too much in front
        let big = vec![0; MAX_HEAD as usize];
        assert_eq!(head(&write(&[(3, &big), (RESOURCES, b"a")])), None);
        // Bytes that anybody has changed give a head that fits, or none.
        for place in 0..old.len() {
            for byte in [0, 1, 9, 0x7f, 0xff] {
                let mut bad = old.clone();
                bad[place] = byte;
                if let Some(head) = head(&bad) {
                    whole(&head, b"new");
                }
            }
        }
        fs::remove_file(&path).unwrap();
    }
}
