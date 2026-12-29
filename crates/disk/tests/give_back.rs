//! Gives back the empty space of layers.

mod support;

use std::{
    io::{self, Cursor},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use support::{
    Random, assert_clean, open, read_all,
    volumes::{self, FIRST, Made, put32},
    write,
};
use vblub_disk::{
    Access, Base, BaseFormat, BaseName, Contents, Error, GiveBack, Memory, Qcow2, Storage,
    VolumeState, look,
};

const CLUSTER: usize = 4096;

/// A disk of two layers: the lower one, the upper one, what a guest sees, and
/// what it should see afterwards
struct Disk {
    lower: Vec<u8>,
    upper: Memory,
    model: Vec<u8>,
    expected: Vec<u8>,
}

fn base(bytes: &[u8]) -> Box<dyn Base> {
    Box::new(Cursor::new(bytes.to_vec()))
}

fn contents(image: &mut dyn Base) -> Contents {
    look(image, &mut |_, _| true).unwrap().unwrap()
}

/// The guest deleted files in the empty parts: some were there before the upper
/// layer was made, some came later.
fn disk(made: &Made) -> Disk {
    let mut random = Random::new(3);
    let empty = contents(&mut Cursor::new(made.bytes.clone()));
    let empty = empty.empty().iter();
    let empty: Vec<Range<usize>> = empty.map(|e| e.start as usize..e.end as usize).collect();
    let mut lower = made.bytes.clone();
    for part in &empty {
        lower[part.clone()].copy_from_slice(&random.bytes(part.len()));
    }
    let mut model = lower.clone();
    let mut own = vec![false; lower.len().div_ceil(CLUSTER)];
    let upper = Memory::default();
    let name = BaseName::new("lower", BaseFormat::Raw);
    let mut image = Qcow2::create_linked(upper.clone(), &name, base(&lower), 12).unwrap();
    let last = empty.last().unwrap().start;
    let mut change = |at: usize, data: &[u8]| {
        model[at..at + data.len()].copy_from_slice(data);
        own[at / CLUSTER..(at + data.len()).div_ceil(CLUSTER)].fill(true);
        write(&mut image, at, data).unwrap();
    };
    // Deleted files, one of them of zeros
    change(last, &random.bytes(9 * CLUSTER));
    change(last + 20 * CLUSTER, &random.bytes(100));
    change(last + 30 * CLUSTER, &[0; 2 * CLUSTER]);
    // The contents of files, one of them unchanged, one now zeros
    change(made.start + 24 * made.block, &random.bytes(7000));
    let same = made.catalog.start..made.catalog.start + 5000;
    change(same.start, &made.bytes[same.clone()]);
    change(made.start + 60 * made.block, &[0; 2 * CLUSTER]);
    let mut expected = model.clone();
    for (n, _) in own.iter().enumerate().filter(|(_, own)| **own) {
        let part = n * CLUSTER..((n + 1) * CLUSTER).min(expected.len());
        if empty
            .iter()
            .any(|e| e.start <= part.start && part.end <= e.end)
        {
            expected[part].fill(0);
        }
    }
    assert!(expected != model);
    Disk {
        lower,
        upper,
        model,
        expected,
    }
}

impl Disk {
    fn open(&self) -> Qcow2 {
        open(&self.upper, Access::Read, Some(base(&self.lower)))
    }

    fn give_back(&self, new: impl Storage + 'static) -> Result<GiveBack, Error> {
        self.open().give_back(new, &mut |_, _| true)
    }
}

#[test]
fn only_empty_space_is_given_back() {
    for made in [volumes::plus(), volumes::old()] {
        let disk = disk(&made);
        let before = disk.upper.bytes().clone();
        let there = contents(&mut disk.open());
        let old = Qcow2::open(disk.upper.clone(), Access::Read).unwrap();
        let can = old.can_give_back(&there).unwrap();
        let room = old.room_to_give_back(&there).unwrap();
        assert!(can >= 10 * CLUSTER as u64, "{can}");

        let new = Memory::default();
        let result = disk.give_back(new.clone()).unwrap();
        let size = new.bytes().len() as u64;
        assert_eq!(result, GiveBack::Done(size));
        assert!(size <= before.len() as u64 - can, "{size}");
        assert!(size <= room && room < 3 * size, "{size} {room}");
        assert!(*disk.upper.bytes() == before);

        let mut image = open(&new, Access::Read, Some(base(&disk.lower)));
        assert!(read_all(&mut image) == disk.expected);
        assert_clean(&image);
        assert_eq!(contents(&mut image), there);
        let new = Qcow2::open(new, Access::Read).unwrap();
        assert_eq!(new.base().unwrap().name, "lower");
        assert_eq!(new.can_give_back(&there).unwrap(), 0);
    }
}

#[test]
fn a_disk_of_one_layer_becomes_smaller() {
    let made = volumes::plus();
    let disk = disk(&made);
    let old = Memory::default();
    let mut image = Qcow2::create(old.clone(), disk.model.len() as u64, 12).unwrap();
    write(&mut image, 0, &disk.model).unwrap();
    let there = contents(&mut image);
    let new = Memory::default();
    let result = image.give_back(new.clone(), &mut |_, _| true).unwrap();
    let size = new.bytes().len();
    assert_eq!(result, GiveBack::Done(size as u64));
    assert!(size < old.bytes().len() / 2);
    let mut copy = open(&new, Access::Read, None);
    let bytes = read_all(&mut copy);
    for part in there.empty() {
        // Whole clusters within it
        let start = (part.start as usize).next_multiple_of(CLUSTER);
        let end = part.end as usize / CLUSTER * CLUSTER;
        if start < end {
            assert!(bytes[start..end].iter().all(|byte| *byte == 0));
        }
    }
    let mut last = 0;
    for part in there.empty() {
        let used = last..part.start as usize;
        assert!(bytes[used.clone()] == disk.model[used]);
        last = part.end as usize;
    }
    assert!(bytes[last..] == disk.model[last..]);
}

#[test]
fn nothing_is_written_if_something_is_uncertain() {
    let refused = |disk: &Disk| {
        let new = Memory::default();
        let result = disk.give_back(new.clone()).unwrap();
        assert!(new.bytes().is_empty());
        match result {
            GiveBack::Refused { layer, contents } => (layer, contents),
            other => panic!("{other:?}"),
        }
    };
    type Change = fn(&mut Made);
    let states: [(Change, VolumeState); 3] = [
        (
            |m| put32(&mut m.bytes, m.header + 4, 0),
            VolumeState::NotClosed,
        ),
        (|m| m.bytes[m.header] = 0, VolumeState::Unknown),
        (|m| m.bytes[m.copy] = 0, VolumeState::Damaged),
    ];
    for (change, state) in states {
        let mut made = volumes::plus();
        let mut disk = disk(&made);
        change(&mut made);
        disk.lower[..made.start + 2048].copy_from_slice(&made.bytes[..made.start + 2048]);
        disk.lower[made.copy] = made.bytes[made.copy];
        let (layer, contents) = refused(&disk);
        assert_eq!(layer.report.damage, 0);
        assert_eq!(contents.unwrap().volumes[0].state, state);
    }

    // One of two volumes is enough, and so is the file itself.
    let made = volumes::plus();
    let mut two = disk(&made);
    let entry = two.lower[512..1024].to_vec();
    two.lower[2048..2560].copy_from_slice(&entry);
    two.lower[2048 + 48..2048 + 57].copy_from_slice(b"Apple_UFS");
    put32(&mut two.lower, 2048 + 8, (made.copy as u32 + 1024) / 512);
    put32(&mut two.lower, 2048 + 12, 8);
    for entry in 1..=4 {
        put32(&mut two.lower, 512 * entry + 4, 4);
    }
    let (_, contents) = refused(&two);
    assert_eq!(contents.unwrap().volumes.len(), 2);

    let file = disk(&made);
    file.upper.bytes()[2 * CLUSTER..2 * CLUSTER + 2].fill(0);
    let (layer, contents) = refused(&file);
    assert!(layer.report.damage > 0);
    assert_eq!(contents, None);
}

#[test]
fn the_new_file_must_be_empty() {
    let disk = disk(&volumes::plus());
    let new = Memory::new(vec![1]);
    let error = disk.give_back(new.clone()).unwrap_err();
    assert!(matches!(error, Error::NotEmpty));
    assert_eq!(*new.bytes(), [1]);
}

#[test]
fn it_can_be_cancelled_at_any_time() {
    let disk = disk(&volumes::plus());
    let mut calls = vec![];
    let result = disk.open().give_back(Memory::default(), &mut |done, all| {
        calls.push(done);
        assert_eq!(all, 3 * disk.model.len() as u64);
        true
    });
    assert!(matches!(result.unwrap(), GiveBack::Done(_)));
    assert!(calls.is_sorted());
    assert_eq!(calls.last(), Some(&(3 * disk.model.len() as u64)));
    for stop in 0..calls.len() {
        let mut left = stop;
        let result = disk.open().give_back(Memory::default(), &mut |_, _| {
            left = left.wrapping_sub(1);
            left != usize::MAX
        });
        assert_eq!(result.unwrap(), GiveBack::Cancelled);
    }
}

/// Spoils one of the writes, or does not do it at all.
struct Bad {
    memory: Memory,
    left: AtomicUsize,
    kind: usize,
    synced: Arc<AtomicUsize>,
}

impl Storage for Bad {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.memory.read_at(position, data)
    }

    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
        self.synced.store(0, Ordering::Relaxed);
        if self.left.fetch_sub(1, Ordering::Relaxed) != 0 {
            return self.memory.write_at(position, data);
        }
        let mut data = data.to_vec();
        match self.kind {
            0 => return Ok(()),
            1 => data[0] ^= 1,
            2 => *data.last_mut().unwrap() ^= 0x80,
            _ => return Err(io::ErrorKind::StorageFull.into()),
        }
        self.memory.write_at(position, &data)
    }

    fn size(&self) -> io::Result<u64> {
        self.memory.size()
    }

    fn set_size(&self, size: u64) -> io::Result<()> {
        self.memory.set_size(size)
    }

    fn sync(&self) -> io::Result<()> {
        self.synced.store(1, Ordering::Relaxed);
        Ok(())
    }
}

/// If a write is lost or wrong, either that is noticed or it did not matter.
#[test]
fn bad_writes_are_noticed() {
    let mut made = volumes::plus();
    // Another file has something, so that there is more than zeros.
    let place = made.file(FIRST + 5) + 88 + 16;
    let block = volumes::get32(&made.bytes, place) as usize;
    let at = made.start + block * made.block;
    made.bytes[at..at + 1000].fill(7);
    let disk = disk(&made);
    for kind in 0..4 {
        let mut noticed = 0;
        for write in 0.. {
            let memory = Memory::default();
            let synced = Arc::new(AtomicUsize::new(0));
            let bad = Bad {
                memory: memory.clone(),
                left: AtomicUsize::new(write),
                kind,
                synced: synced.clone(),
            };
            let result = disk.give_back(bad);
            let is_done = matches!(result, Ok(GiveBack::Done(_)));
            if is_done {
                let mut image = open(&memory, Access::Read, Some(base(&disk.lower)));
                assert!(read_all(&mut image) == disk.expected);
                assert_eq!(synced.load(Ordering::Relaxed), 1);
            } else {
                assert!(result.is_err());
                noticed += 1;
            }
            if write > 200 {
                break;
            }
        }
        assert!(noticed > 10, "{kind}: {noticed}");
    }
}
