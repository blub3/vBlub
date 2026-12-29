//! An image survives if the program dies at any point.

mod support;

use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use support::{Random, open, read_all, write};
use vblub_disk::{Access, Base, BaseFormat, BaseName, Memory, Qcow2, Raw, Storage, Target};

/// Writes only so often. The last write may be done in part.
#[derive(Clone)]
struct Failing {
    memory: Memory,
    /// Counts half writes.
    left: Arc<AtomicUsize>,
}

impl Failing {
    /// How much of the next write is done, in halves
    fn halves(&self) -> usize {
        let left = self.left.load(Ordering::Relaxed);
        let now = left.min(2);
        self.left.store(left - now, Ordering::Relaxed);
        now
    }
}

impl Storage for Failing {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.memory.read_at(position, data)
    }

    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
        let halves = self.halves();
        if halves == 2 {
            return self.memory.write_at(position, data);
        }
        // Single entries of tables are written as a whole or not at all.
        if halves == 1 && data.len() > 24 {
            self.memory.write_at(position, &data[..data.len() / 2])?;
        }
        Err(io::ErrorKind::StorageFull.into())
    }

    fn size(&self) -> io::Result<u64> {
        self.memory.size()
    }

    fn set_size(&self, size: u64) -> io::Result<()> {
        if self.halves() < 2 {
            return Err(io::ErrorKind::StorageFull.into());
        }
        self.memory.set_size(size)
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

enum Action {
    Write(usize, Vec<u8>),
    Enlarge(usize),
}

/// Interrupts the actions at every point. Afterwards the image must be sound,
/// have everything that was finished, and be usable. Returns how many points
/// there were.
fn interrupt(
    start: &Memory,
    model: &[u8],
    base: impl Fn() -> Option<Box<dyn Base>>,
    actions: &[Action],
) -> usize {
    for allowed in 0.. {
        let memory = Memory::new(start.bytes().clone());
        let failing = Failing {
            memory: memory.clone(),
            left: Arc::new(AtomicUsize::new(allowed)),
        };
        let opened = Qcow2::open(failing.clone(), Access::Write).unwrap();
        let mut image = match base() {
            Some(base) => opened.with_base(base).unwrap(),
            None => opened.without_base().unwrap(),
        };
        // What must be there, and what else may be there
        let mut old = model.to_vec();
        let mut new = old.clone();
        let mut failed = false;
        for action in actions {
            let result = match action {
                Action::Write(position, data) => {
                    new[*position..position + data.len()].copy_from_slice(data);
                    write(&mut image, *position, data).is_ok()
                }
                Action::Enlarge(size) => {
                    new.resize(*size, 0);
                    image.enlarge(*size as u64).is_ok()
                }
            };
            if !result {
                failed = true;
                break;
            }
            old.clone_from(&new);
        }
        // The program itself goes on after an error, for example if the disk
        // was full for a moment.
        for continued in [false, true] {
            let memory = Memory::new(memory.bytes().clone());
            if continued {
                failing.left.store(usize::MAX, Ordering::Relaxed);
                _ = write(&mut image, 100, &[0x55; 3000]);
            }
            let memory = if continued { &failing.memory } else { &memory };
            let mut reopened = open(memory, Access::Write, base());
            let findings = reopened.check().unwrap();
            assert!(findings.is_sound(), "{allowed}, {continued}: {findings:?}");
            let contents = read_all(&mut reopened);
            assert!(contents.len() == old.len() || contents.len() == new.len());
            for (n, byte) in contents.iter().enumerate() {
                let rewritten = continued && (100..3100).contains(&n);
                let possible = *byte == new[n] || old.get(n).is_none_or(|old| byte == old);
                assert!(possible || rewritten, "{allowed}, {continued}: byte {n}");
            }
            // It works again, and nothing gets worse. Both ends of the disk are
            // enough, as writing all of a large one takes too long.
            let mut contents = contents;
            for start in [0, contents.len().saturating_sub(10_000)] {
                let count = contents.len().min(10_000);
                let data = Random::new(99).bytes(count);
                write(&mut reopened, start, &data).unwrap();
                contents[start..start + count].copy_from_slice(&data);
            }
            assert!(read_all(&mut reopened) == contents);
            assert!(reopened.check().unwrap().is_sound());
        }
        if !failed {
            return allowed;
        }
    }
    unreachable!()
}

#[test]
fn new_clusters_and_tables() {
    let mut random = Random::new(1);
    let file = Memory::default();
    Qcow2::create(file.clone(), 100_000, 9).unwrap();
    let actions = [
        Action::Write(300, random.bytes(1000)),
        Action::Write(40_000, random.bytes(512)),
        Action::Write(400, random.bytes(200)),
        Action::Enlarge(150_000),
        Action::Write(99_900, random.bytes(30_000)),
    ];
    let points = interrupt(&file, &vec![0; 100_000], || None, &actions);
    assert!(points > 300);
}

/// More than 2 MB need a second cluster for the L1 table, which moves.
#[test]
fn growing_l1_table() {
    let mut random = Random::new(4);
    let file = Memory::default();
    Qcow2::create(file.clone(), 100_000, 9).unwrap();
    let table = file.bytes()[40..48].to_vec();
    let size = (2 << 20) + 40_000;
    let actions = [
        Action::Write(99_000, random.bytes(600)),
        Action::Enlarge(size),
        Action::Write(size - 600, random.bytes(600)),
        Action::Write(200, random.bytes(600)),
    ];
    let points = interrupt(&file, &vec![0; 100_000], || None, &actions);
    assert!(points > 40);
    open(&file, Access::Write, None)
        .enlarge(size as u64)
        .unwrap();
    assert_ne!(file.bytes()[40..48], table);
}

#[test]
fn linked_images() {
    let mut random = Random::new(2);
    let model = random.bytes(20_000);
    let contents = Memory::new(model.clone());
    let base = || -> Box<dyn Base> {
        let base = vblub_disk::Raw::open(contents.clone(), Access::Read);
        Box::new(base.unwrap())
    };
    let file = Memory::default();
    let name = BaseName::new("base", BaseFormat::Raw);
    Qcow2::create_linked(file.clone(), &name, base(), 10).unwrap();
    let actions = [
        Action::Write(300, random.bytes(3000)),
        Action::Write(19_990, random.bytes(10)),
        Action::Enlarge(25_000),
        Action::Write(20_100, random.bytes(1)),
    ];
    interrupt(&file, &model, || Some(base()), &actions);
}

/// The table of reference counts has to move when the file reaches 8 MB.
#[test]
fn growing_reference_count_table() {
    let mut random = Random::new(3);
    let file = Memory::default();
    let size = 50_000;
    Qcow2::create(file.clone(), size as u64, 9).unwrap();
    // New clusters come after the end of the file, whatever is there.
    file.set_size((8 << 20) - 3000).unwrap();
    let table = file.bytes()[48..60].to_vec();
    let data = random.bytes(10_000);
    let actions = [Action::Write(20_000, data.clone())];
    let points = interrupt(&file, &vec![0; size], || None, &actions);
    assert!(points > 60);
    write(&mut open(&file, Access::Write, None), 20_000, &data).unwrap();
    assert_ne!(file.bytes()[48..60], table);
}

fn copy(file: &Memory) -> Memory {
    Memory::new(file.bytes().clone())
}

/// A layer with everything that one can have, and the contents of both
fn layer(base: impl Fn() -> Box<dyn Base>, bits: u32) -> (Memory, Vec<u8>) {
    let mut random = Random::new(8);
    let mut model = read_all(&mut base());
    let file = Memory::default();
    let name = BaseName::new("base", BaseFormat::Raw);
    let mut image = Qcow2::create_linked(file.clone(), &name, base(), bits).unwrap();
    let old_end = model.len();
    let new_end = old_end + 7000;
    model.resize(new_end, 0);
    image.enlarge(new_end as u64).unwrap();
    for (position, data) in [
        (300, random.bytes(3000)),
        // Zeros over contents
        (9000, vec![0; 4000]),
        (old_end - 100, random.bytes(200)),
        (new_end - 10, random.bytes(10)),
    ] {
        write(&mut image, position, &data).unwrap();
        model[position..position + data.len()].copy_from_slice(&data);
    }
    (file, model)
}

fn raw(file: &Memory) -> Box<dyn Base> {
    Box::new(Raw::open(file.clone(), Access::Read).unwrap())
}

/// At every point, the layer together with the base has its contents.
#[test]
fn merging_into_the_base() {
    let contents = Random::new(9).bytes(20_000);
    for base_bits in [None, Some(9), Some(12)] {
        let base = Memory::default();
        match base_bits {
            None => base.write_at(0, &contents).unwrap(),
            Some(bits) => {
                let mut image = Qcow2::create(base.clone(), 20_000, bits).unwrap();
                write(&mut image, 0, &contents).unwrap();
            }
        }
        let below = |file: &Memory| -> Box<dyn Base> {
            match base_bits {
                None => raw(file),
                Some(_) => Box::new(open(file, Access::Read, None)),
            }
        };
        let (file, model) = layer(|| below(&base), 10);
        let merge = |storage: Failing| {
            let mut target: Box<dyn Target> = match base_bits {
                None => Box::new(Raw::open(storage, Access::Write).unwrap()),
                Some(_) => {
                    let opened = Qcow2::open(storage, Access::Write).unwrap();
                    Box::new(opened.without_base().unwrap())
                }
            };
            let layer = Qcow2::open(file.clone(), Access::Read).unwrap();
            layer.merge_into(target.as_mut()).is_ok()
        };
        let before = file.bytes().clone();
        for allowed in 0.. {
            let failing = Failing {
                memory: copy(&base),
                left: Arc::new(AtomicUsize::new(allowed)),
            };
            let is_done = merge(failing.clone());
            let linked = read_all(&mut open(&file, Access::Read, Some(below(&failing.memory))));
            assert!(linked == model, "{base_bits:?}, {allowed}");
            failing.left.store(usize::MAX, Ordering::Relaxed);
            assert!(merge(failing.clone()));
            assert!(read_all(&mut below(&failing.memory)) == model);
            if base_bits.is_some() {
                let image = open(&failing.memory, Access::Read, None);
                assert!(image.check().unwrap().is_sound());
            }
            if is_done {
                assert!(allowed > 20);
                break;
            }
        }
        assert!(*file.bytes() == before);
    }
}

#[test]
fn detaching_from_the_base() {
    let base = Memory::new(Random::new(9).bytes(20_000));
    let before = base.bytes().clone();
    for bits in [9, 12] {
        let (file, model) = layer(|| raw(&base), bits);
        for allowed in 0.. {
            let failing = Failing {
                memory: copy(&file),
                left: Arc::new(AtomicUsize::new(allowed)),
            };
            let image = Qcow2::open(failing.clone(), Access::Write).unwrap();
            let is_done = image.with_base(raw(&base)).unwrap().detach().is_ok();
            let is_linked = |file: &Memory| {
                let opened = Qcow2::open(file.clone(), Access::Read).unwrap();
                opened.base().is_some()
            };
            let memory = &failing.memory;
            let below = is_linked(memory).then(|| raw(&base));
            assert_eq!(below.is_none(), is_done);
            assert!(
                read_all(&mut open(memory, Access::Read, below)) == model,
                "{allowed}"
            );
            if !is_done {
                let mut image = open(memory, Access::Write, Some(raw(&base)));
                image.detach().unwrap();
            }
            let mut image = open(memory, Access::Read, None);
            assert!(read_all(&mut image) == model);
            assert!(image.check().unwrap().is_sound());
            if is_done {
                assert!(allowed > 5, "{allowed}");
                break;
            }
        }
    }
    assert!(*base.bytes() == before);
}

/// The old image stays as it is, whatever happens to the copy.
#[test]
fn compact_copies() {
    let base = Memory::new(Random::new(9).bytes(20_000));
    let (file, model) = layer(|| raw(&base), 9);
    let before = file.bytes().clone();
    for allowed in 0.. {
        let failing = Failing {
            memory: Memory::default(),
            left: Arc::new(AtomicUsize::new(allowed)),
        };
        let mut image = open(&file, Access::Read, Some(raw(&base)));
        let is_done = image.copy_compact(failing.clone()).is_ok();
        assert!(*file.bytes() == before);
        if is_done {
            let mut copy = open(&failing.memory, Access::Write, Some(raw(&base)));
            assert!(read_all(&mut copy) == model);
            break;
        }
    }
}

/// Counts what a power failure must not reorder.
#[derive(Clone)]
struct Logging {
    memory: Memory,
    log: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Logging {
    fn new(memory: Memory) -> Self {
        let log = Arc::default();
        Self { memory, log }
    }

    /// Without repetitions
    fn note(&self, what: &'static str) {
        let mut log = self.log.lock().unwrap();
        if log.last() != Some(&what) {
            log.push(what);
        }
    }
}

impl Storage for Logging {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.memory.read_at(position, data)
    }

    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
        self.note(if position == 8 { "unlink" } else { "write" });
        self.memory.write_at(position, data)
    }

    fn size(&self) -> io::Result<u64> {
        self.memory.size()
    }

    fn set_size(&self, size: u64) -> io::Result<()> {
        self.note("enlarge");
        self.memory.set_size(size)
    }

    fn sync(&self) -> io::Result<()> {
        self.note("sync");
        Ok(())
    }
}

/// Whatever depends on something earlier waits until that is on the disk.
#[test]
fn power_failures_find_things_in_order() {
    let base = Memory::new(Random::new(9).bytes(20_000));
    let (file, _) = layer(|| raw(&base), 9);
    let storage = Logging::new(copy(&file));
    let image = Qcow2::open(storage.clone(), Access::Write).unwrap();
    image.with_base(raw(&base)).unwrap().detach().unwrap();
    assert_eq!(
        *storage.log.lock().unwrap(),
        ["write", "sync", "unlink", "sync"]
    );

    let storage = Logging::new(copy(&base));
    let mut target = Raw::open(storage.clone(), Access::Write).unwrap();
    let layer = Qcow2::open(file.clone(), Access::Read).unwrap();
    layer.merge_into(&mut target).unwrap();
    assert_eq!(
        *storage.log.lock().unwrap(),
        ["enlarge", "sync", "write", "sync"]
    );

    let storage = Logging::new(Memory::default());
    let mut image = open(&file, Access::Read, Some(raw(&base)));
    image.copy_compact(storage.clone()).unwrap();
    assert_eq!(storage.log.lock().unwrap().last(), Some(&"sync"));
}

/// A guest that flushes its disk relies on it.
#[test]
fn flushes_reach_the_file() {
    let raw = Logging::new(Memory::new(vec![0; 10_000]));
    let qcow2 = Logging::new(Memory::default());
    let mut images: [(_, Box<dyn Write>); 2] = [
        (
            &raw,
            Box::new(Raw::open(raw.clone(), Access::Write).unwrap()),
        ),
        (
            &qcow2,
            Box::new(Qcow2::create(qcow2.clone(), 10_000, 9).unwrap()),
        ),
    ];
    for (storage, image) in &mut images {
        image.write_all(&[1; 1000]).unwrap();
        assert_ne!(storage.log.lock().unwrap().last(), Some(&"sync"));
        image.flush().unwrap();
        assert_eq!(storage.log.lock().unwrap().last(), Some(&"sync"));
    }
}
