//! Looks at volumes that the test makes, whole and damaged.

mod support;

use std::{io, ops::Range};
use support::volumes::{self, FIRST, Made, get32, put16, put32};
use vblub_disk::{
    Access, BaseFormat, BaseName, Contents, Finding, FindingKind, Memory, Qcow2, Raw, Tree,
    VolumeKind, VolumeState, Weight, look,
};

fn look_at(bytes: &[u8]) -> Contents {
    let mut disk = Raw::open(Memory::new(bytes.to_vec()), Access::Read).unwrap();
    look(&mut disk, &mut |_, _| true).unwrap().unwrap()
}

fn kinds(contents: &Contents) -> Vec<FindingKind> {
    contents.report.findings.iter().map(|f| f.kind).collect()
}

#[test]
fn whole_volumes_have_no_findings() {
    for (made, kind, name) in [
        (volumes::plus(), VolumeKind::HfsPlus, "Volume"),
        (volumes::old(), VolumeKind::Hfs, "Old"),
    ] {
        let contents = look_at(&made.bytes);
        assert_eq!(kinds(&contents), []);
        let [volume] = &contents.volumes[..] else {
            panic!("{contents:?}");
        };
        assert_eq!((volume.kind, volume.name.as_str()), (kind, name));
        assert_eq!(volume.state, VolumeState::Clean);
        assert_eq!(volume.start, made.volume as u64);

        // What is empty and what is used are the whole volume.
        let empty: u64 = contents
            .empty()
            .iter()
            .map(|part| part.end - part.start)
            .sum();
        let all = (made.blocks * made.block) as u64;
        assert_eq!(volume.used, Some(all - empty));
        assert_eq!(contents.used(), Some(all - empty + 63 * 512));
        let reserved = if kind == VolumeKind::HfsPlus { 1 } else { 0 };
        let last =
            made.start + made.free * made.block..made.start + (made.blocks - reserved) * made.block;
        let last = last.start as u64..last.end as u64;
        assert_eq!(contents.empty().last(), Some(&last));
        assert!(contents.empty().len() > 3);
    }
}

#[test]
fn a_volume_needs_no_partition_map() {
    let made = volumes::plus();
    let contents = look_at(&made.bytes[made.volume..made.copy + 1024]);
    assert_eq!(kinds(&contents), []);
    assert_eq!(contents.volumes[0].state, VolumeState::Clean);
}

#[test]
fn a_volume_within_an_old_one_is_found() {
    let made = volumes::plus();
    let inner = &made.bytes[made.volume..made.copy + 1024];
    let mut bytes = vec![0; 1024 + 512 + 7 * 512];
    bytes[1024..1026].copy_from_slice(b"BD");
    put32(&mut bytes, 1024 + 20, 1024);
    put16(&mut bytes, 1024 + 28, 5);
    bytes[1024 + 124..1024 + 126].copy_from_slice(b"H+");
    put16(&mut bytes, 1024 + 126, 2);
    put16(&mut bytes, 1024 + 128, (inner.len() / 1024) as u16);
    bytes.resize(5 * 512 + 2 * 1024, 0);
    bytes.extend(inner);
    bytes.extend([0; 1024]);
    let contents = look_at(&bytes);
    assert_eq!(kinds(&contents), []);
    let volume = &contents.volumes[0];
    assert_eq!((volume.start, volume.kind), (4608, VolumeKind::HfsPlus));
}

#[test]
fn nothing_is_said_about_what_was_not_finished() {
    let not_closed = |made: &Made| {
        let contents = look_at(&made.bytes);
        assert_eq!(kinds(&contents), []);
        assert_eq!(contents.volumes[0].state, VolumeState::NotClosed);
        assert_eq!(contents.empty(), []);
        assert!(contents.used().is_some());
    };
    let mut made = volumes::plus();
    // Even with damage: the next start can repair it.
    put32(&mut made.bytes, made.header + 4, 0);
    made.bytes[made.catalog.start + 8] = 7;
    not_closed(&made);
    let mut made = volumes::old();
    put16(&mut made.bytes, made.header + 10, 0);
    not_closed(&made);
    let mut made = volumes::plus();
    put32(&mut made.bytes, made.header + 4, 1 << 8 | 1 << 11);
    not_closed(&made);

    // A journal in the order of bytes of an Intel processor
    let mut made = volumes::plus();
    let info = made.free;
    let info_at = made.volume + info * made.block;
    put32(&mut made.bytes, made.header + 4, 1 << 8 | 1 << 13);
    put32(&mut made.bytes, made.header + 12, info as u32);
    put32(&mut made.bytes, info_at, 1);
    put32(
        &mut made.bytes,
        info_at + 40,
        ((info + 1) * made.block) as u32,
    );
    let journal = info_at + made.block;
    made.bytes[journal..journal + 4].copy_from_slice(b"xLNJ");
    made.bytes[journal + 9] = 2;
    made.bytes[journal + 17] = 4;
    not_closed(&made);
    made.bytes[journal + 17] = 2;
    assert_eq!(look_at(&made.bytes).volumes[0].state, VolumeState::Clean);
}

#[test]
fn unknown_volumes_are_not_guessed() {
    let mut made = volumes::plus();
    made.bytes[1024 + 48..1024 + 57].copy_from_slice(b"Apple_UFS");
    let contents = look_at(&made.bytes);
    assert_eq!(kinds(&contents), []);
    let volume = &contents.volumes[0];
    assert_eq!((volume.state, volume.used), (VolumeState::Unknown, None));
    assert_eq!((contents.used(), contents.empty().len()), (None, 0));

    let contents = look_at(&[0; 5000]);
    assert_eq!(kinds(&contents), []);
    assert_eq!(contents.used(), None);
    assert_eq!(look_at(&[]).used(), None);
}

fn edit(made: &mut Made, at: usize, value: u8) {
    made.bytes[at] = value;
}

fn edit32(made: &mut Made, at: usize, value: u32) {
    put32(&mut made.bytes, at, value);
}

/// An image can say that it is huge. That must not take memory.
#[test]
fn volumes_of_an_impossible_size_are_unknown() {
    let made = volumes::plus();
    let size = 1 << 43;
    let mut disk = Qcow2::create(Memory::default(), size, 16).unwrap();
    let mut volume = made.bytes[made.volume..made.volume + 2048].to_vec();
    put32(&mut volume, 1024 + 44, u32::MAX);
    support::write(&mut disk, 0, &volume).unwrap();
    let contents = look(&mut disk, &mut |_, _| true).unwrap().unwrap();
    assert_eq!(contents.volumes[0].state, VolumeState::Unknown);
    assert_eq!(contents.used(), None);
    // Just possible: read, and found damaged
    put32(&mut volume, 1024 + 44, 1 << 29);
    support::write(&mut disk, 0, &volume).unwrap();
    let contents = look(&mut disk, &mut |_, _| true).unwrap().unwrap();
    assert_eq!(contents.volumes[0].state, VolumeState::Damaged);
}

/// Changes a volume and says what must be found, perhaps with other things
fn damaged(name: &str, made: Made, change: impl Fn(&mut Made), wanted: FindingKind) {
    let mut made = made;
    change(&mut made);
    let contents = look_at(&made.bytes);
    let found = kinds(&contents);
    assert!(
        found.contains(&wanted),
        "{name}: {wanted:?} not in {found:?}"
    );
    let finding = Finding {
        kind: wanted,
        at: 0,
        volume: None,
    };
    if finding.weight() == Weight::Damage {
        assert!(contents.report.damage > 0);
        assert_eq!(contents.empty(), [], "{name}");
    } else {
        assert_eq!(contents.report.damage, 0, "{name}: {found:?}");
        assert!(!contents.empty().is_empty());
    }
}

#[test]
fn damage_of_the_map_is_found() {
    let change = |name, change: fn(&mut Made), wanted| {
        damaged(name, volumes::plus(), change, wanted);
    };
    change("mark", |m| m.bytes[1024] = 0, FindingKind::MapEntry);
    change(
        "count",
        |m| put32(&mut m.bytes, 516, 0),
        FindingKind::MapEntry,
    );
    change("no map", |m| m.bytes[512] = 0, FindingKind::MapEntry);
    let beyond = FindingKind::PartitionBeyondEnd;
    change("end", |m| put32(&mut m.bytes, 1024 + 12, 5000), beyond);
    let overlap = FindingKind::PartitionsOverlap;
    change("overlap", |m| put32(&mut m.bytes, 512 + 12, 64), overlap);
}

#[test]
fn damage_of_volumes_is_found() {
    use FindingKind::*;
    for make in [volumes::plus as fn() -> Made, volumes::old] {
        let is_plus = make().node > 512;
        let change = |name: &str, change: &dyn Fn(&mut Made), wanted| {
            damaged(name, make(), change, wanted);
        };
        // The fields that differ between the formats
        let (block, count, free, files, next) = if is_plus {
            (40, 44, 50, 32, 64)
        } else {
            (20, 18, 34, 84, 30)
        };
        change(
            "block",
            &|m| put32(&mut m.bytes, m.header + block, 3),
            VolumeHeader,
        );
        change(
            "large",
            &|m| m.bytes[m.header + count] = 0x7f,
            VolumeTooLarge,
        );
        change("copy", &|m| m.bytes[m.copy] = 0, VolumeHeaderCopy);
        change(
            "free",
            &|m| put16(&mut m.bytes, m.header + free, 7),
            FreeCount,
        );
        change(
            "files",
            &|m| put32(&mut m.bytes, m.header + files, 7),
            FileCount,
        );
        change(
            "folders",
            &|m| put32(&mut m.bytes, m.header + files + 4, 7),
            FileCount,
        );

        change(
            "next",
            &|m| put32(&mut m.bytes, m.header + next, FIRST + 4),
            NextNumber,
        );

        let bit = |m: &mut Made, block: usize| m.bytes[m.bitmap + block / 8] ^= 0x80 >> (block % 8);
        change("marked free", &|m| bit(m, m.free - 1), BlockUnprotected);
        // With a right count this is only lost space.
        change(
            "wasted",
            &|m| {
                bit(m, m.free + 70);
                let at = m.header + free;
                let old = u16::from_be_bytes([m.bytes[at], m.bytes[at + 1]]);
                put16(&mut m.bytes, at, old - 1);
            },
            BlockWasted,
        );

        // Places of files. The second one has the blocks behind the pieces.
        let place = if is_plus { 88 + 16 } else { 74 };
        let set = |m: &mut Made, at: usize, number: u32| {
            if is_plus {
                put32(&mut m.bytes, at, number);
            } else {
                put16(&mut m.bytes, at, number as u16);
            }
        };
        let one = if is_plus { 4 } else { 2 };
        let at = |m: &Made| m.file(FIRST + 1) + place;
        change("twice", &|m| set(m, at(m), m.free as u32 - 2), BlockTwice);
        change(
            "beyond",
            &|m| set(m, at(m), m.blocks as u32 - 1),
            BlockBeyondEnd,
        );
        change(
            "far beyond",
            &|m| set(m, at(m), 0xffff_ffff),
            BlockBeyondEnd,
        );
        change("short", &|m| set(m, at(m) + one, 1), FileLength);
        change(
            "behind the last",
            &|m| set(m, at(m) + 2 * one, 9),
            FileLength,
        );
        change("no extents", &|m| set(m, at(m) + one, 0), FileLength);

        // Folders and the ways back
        let number = if is_plus { 8 } else { 20 };
        let at = |m: &Made| m.file(FIRST + 3) + number;
        change("number", &|m| edit32(m, at(m), 999), Thread);
        change("same number", &|m| edit32(m, at(m), FIRST), FileEntry);
        change(
            "kind",
            &|m| edit(m, at(m) - number + usize::from(is_plus), 9),
            FileEntry,
        );
        change(
            "parent",
            &|m| {
                // The last thing in the tree that is no thread of a file
                let at = m.record(&m.catalog.clone(), 1, 3);
                put32(&mut m.bytes, at + 2, 15);
            },
            Thread,
        );
        change(
            "things",
            &|m| {
                let at = m.record(&m.catalog.clone(), 1, 0);
                let key = if is_plus { 8 + 12 } else { 10 };
                let says = at + key + 4;
                m.bytes[says + if is_plus { 3 } else { 1 }] = 9;
            },
            FolderCount,
        );

        // The trees
        for tree in [Tree::Catalog, Tree::Extents, Tree::Attributes] {
            let start = |m: &Made| match tree {
                Tree::Catalog => m.catalog.start,
                Tree::Extents => m.extents.start,
                Tree::Attributes => m.attributes.start,
            };
            if tree == Tree::Attributes && !is_plus {
                continue;
            }
            let node = make().node;
            let header = |at: usize, value: u32| {
                move |m: &mut Made| {
                    let at = start(m) + 14 + at;
                    put32(&mut m.bytes, at, value);
                }
            };
            change("depth", &header(0, 0xffff_0000), TreeHeader(tree));
            change("root", &header(2, 0x7fff_ffff), TreeLinks(tree));
            change("root in the header", &header(2, 0), TreeHeader(tree));
            change("count", &header(6, 12345), TreeCount(tree));
            change("first", &header(10, 12345), TreeHeader(tree));
            change("last", &header(14, 12345), TreeHeader(tree));
            change("size", &header(18, 0x0300_0000), TreeHeader(tree));
            change("nodes", &header(22, 0xffff_ffff), TreeHeader(tree));
            change("free nodes", &header(26, 5), TreeHeader(tree));
            let leaf = |at: usize, value: u8| {
                move |m: &mut Made| {
                    let at = start(m) + node + at;
                    m.bytes[at] = value;
                }
            };
            change("next", &leaf(3, 77), TreeLinks(tree));
            change("previous", &leaf(7, 77), TreeLinks(tree));
            change("kind", &leaf(8, 3), TreeNode(tree));
            change("height", &leaf(9, 3), TreeNode(tree));
            change("records", &leaf(10, 0xff), TreeNode(tree));
            change("offset", &leaf(node - 1, 15), TreeNode(tree));
            change("key", &leaf(14, 0xff), TreeNode(tree));
            let map = 14 + 106 + 128;
            change("map", &|m| edit(m, start(m) + map, 0), TreeMap(tree));
            let beyond = map + 5;
            change("beyond", &|m| edit(m, start(m) + beyond, 1), TreeMap(tree));
        }
        change(
            "order",
            &|m| {
                // The first letter of the third entry: "a folder"
                let at = m.record(&m.catalog.clone(), 1, 1);
                put32(&mut m.bytes, at + 2, 900);
            },
            TreeOrder(Tree::Catalog),
        );
        change(
            "circle",
            &|m| {
                // An index leads to itself.
                let root = get32(&m.bytes, m.catalog.start + 16) as usize;
                let at = m.record(&m.catalog.clone(), root, 1);
                put32(&mut m.bytes, at - 4, root as u32);
            },
            TreeLinks(Tree::Catalog),
        );
        change(
            "file of the extents",
            &|m| {
                let at = m.record(&m.extents.clone(), 1, 0);
                put32(&mut m.bytes, at + if is_plus { 4 } else { 2 }, 5000);
            },
            ExtentsWithoutFile,
        );
    }
    damaged(
        "block of an attribute",
        volumes::plus(),
        |m| {
            let at = m.record(&m.attributes.clone(), 1, 1);
            put32(&mut m.bytes, at + 20 + 24, 3);
        },
        BlockTwice,
    );
}

#[test]
fn bad_blocks_are_used() {
    let mut made = volumes::plus();
    // The pieces of the first file become bad blocks, and it ends before them.
    let at = made.record(&made.extents.clone(), 1, 0);
    put32(&mut made.bytes, at + 4, 5);
    put32(&mut made.bytes, at + 8, 0);
    let file = made.file(FIRST);
    put32(&mut made.bytes, file + 88 + 4, 8 * 1024);
    put32(&mut made.bytes, file + 88 + 12, 8);
    assert_eq!(kinds(&look_at(&made.bytes)), []);
}

#[test]
fn a_look_can_be_cancelled() {
    let made = volumes::plus();
    let size = made.bytes.len() as u64;
    let mut disk = Raw::open(Memory::new(made.bytes), Access::Read).unwrap();
    let mut calls = vec![];
    let all = look(&mut disk, &mut |done, all| {
        assert_eq!(all, size);
        calls.push(done);
        true
    });
    assert!(all.unwrap().is_some());
    assert!(calls.is_sorted());
    assert_eq!(calls.last(), Some(&size));
    for stop in 0..calls.len() {
        let mut n = 0;
        let result = look(&mut disk, &mut |_, _| {
            n += 1;
            n <= stop
        });
        assert!(result.unwrap().is_none());
        assert_eq!(n, stop + 1);
    }
}

#[test]
fn the_report_is_never_endless() {
    let mut made = volumes::plus();
    // Every second free block is marked as used.
    let first = made.bitmap + made.free / 8 + 1;
    let last = made.bitmap + made.blocks / 8 - 1;
    made.bytes[first..last].fill(0x55);
    let report = look_at(&made.bytes).report;
    let waste = report
        .findings
        .iter()
        .filter(|f| f.weight() == Weight::Waste);
    assert_eq!(waste.count(), 100);
    assert!(report.waste > 100);
    // Damage has its own place in the list.
    assert_eq!(report.damage, 1);
    assert_eq!(report.findings.len(), 101);
}

/// The parts of a disk that a look reads, first the partition map
fn parts(made: &Made) -> Vec<Range<usize>> {
    let mut parts = vec![
        0..2048,
        made.header..made.header + 512,
        made.bitmap..made.bitmap + made.blocks / 8,
        made.extents.start..made.extents.start + 2 * made.node,
        made.catalog.clone(),
    ];
    if !made.attributes.is_empty() {
        parts.push(made.attributes.start..made.attributes.start + 2 * made.node);
    }
    parts
}

/// Whatever is on the disk, a look ends, soon and without a panic.
#[test]
fn random_damage_does_no_harm() {
    let mut random = support::Random::new(40);
    let mut damaged = 0;
    for made in [volumes::plus(), volumes::old()] {
        let parts = parts(&made);
        let memory = Memory::new(made.bytes.clone());
        for _ in 0..3000 {
            for _ in 0..=random.below(4) {
                let part = &parts[random.below(parts.len())];
                let at = part.start + random.below(part.len());
                let byte = match random.below(4) {
                    0 => 0,
                    1 => 0xff,
                    2 => memory.bytes()[at] ^ 1 << random.below(8),
                    _ => random.next() as u8,
                };
                // Numbers have some bytes.
                let count = [1, 2, 4][random.below(3)].min(part.end - at);
                memory.bytes()[at..at + count].fill(byte);
            }
            let mut disk = Raw::open(memory.clone(), Access::Read).unwrap();
            let mut steps = 0;
            let contents = look(&mut disk, &mut |_, _| {
                steps += 1;
                true
            });
            let contents = contents.unwrap().unwrap();
            assert!(steps < 2000, "{steps}");
            damaged += u32::from(contents.report.damage > 0);
            let all = made.bytes.len() as u64;
            assert!(contents.empty().iter().all(|part| part.end <= all));
            memory.bytes().copy_from_slice(&made.bytes);
        }
    }
    assert!(damaged > 2000, "{damaged}");
}

/// A disk whose reads fail from some place on
struct Failing(Raw, u64);

impl io::Read for Failing {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        if io::Seek::stream_position(&mut self.0)? >= self.1 {
            return Err(io::Error::other("no such place"));
        }
        self.0.read(data)
    }
}

impl io::Seek for Failing {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

#[test]
fn errors_of_the_image_are_passed_on() {
    let made = volumes::plus();
    let raw = Raw::open(Memory::new(made.bytes), Access::Read).unwrap();
    let mut disk = Failing(raw, made.catalog.start as u64);
    let error = look(&mut disk, &mut |_, _| true).unwrap_err();
    assert_eq!(error.to_string(), "no such place");
}

/// What a layer could give back are its own clusters in empty parts.
#[test]
fn layers_know_what_they_could_give_back() {
    const CLUSTER: usize = 4096;
    let made = volumes::plus();
    let size = made.bytes.len();
    let file = Memory::default();
    let mut lower = Qcow2::create(file.clone(), size as u64, 12).unwrap();
    support::write(&mut lower, 0, &made.bytes).unwrap();
    let old = Memory::default();
    let name = BaseName::new("lower", BaseFormat::Qcow2);
    let mut upper = Qcow2::create_linked(old.clone(), &name, Box::new(lower), 12).unwrap();
    // The last three are at the end of the empty part, which is not aligned.
    let end = made.start + (made.blocks - 1) * made.block;
    for at in [made.catalog.start, end - 2 * CLUSTER, end - CLUSTER, end] {
        let place = at / CLUSTER * CLUSTER;
        let data = made.bytes[place..place + 1].to_vec();
        support::write(&mut upper, place, &data).unwrap();
    }
    let contents = look(&mut upper, &mut |_, _| true).unwrap().unwrap();
    assert_eq!(kinds(&contents), []);

    let can = |file: &Memory| {
        let image = Qcow2::open(file.clone(), Access::Read).unwrap();
        image.can_give_back(&contents).unwrap() as usize
    };
    let whole = |at: usize| {
        let part = at as u64..(at + CLUSTER).min(size) as u64;
        let mut parts = contents.empty().iter();
        parts.any(|empty| empty.start <= part.start && part.end <= empty.end)
    };
    let all = (0..size).step_by(CLUSTER).filter(|at| whole(*at)).count();
    assert!(all > 50, "{all}");
    assert_eq!(can(&file), all * CLUSTER);
    let few = [end - 2 * CLUSTER, end - CLUSTER, end];
    let few = few.map(|at| at / CLUSTER * CLUSTER);
    let few = few.into_iter().filter(|at| whole(*at)).count();
    assert!((1..3).contains(&few), "{few}");
    assert_eq!(can(&old), few * CLUSTER);
}

/// Writes whole volumes and damaged ones into the folder that is named in
/// `VBLUB_VOLUMES`, for a comparison with other programs. The names say what a
/// look found.
#[test]
#[ignore = "writes files"]
fn write_volumes() {
    let folder = std::env::var("VBLUB_VOLUMES").unwrap();
    let mut random = support::Random::new(7);
    for (name, made) in [("plus", volumes::plus()), ("old", volumes::old())] {
        let parts = parts(&made);
        for n in 0..200 {
            let mut bytes = made.bytes.clone();
            let mut at = 0;
            if n > 0 {
                let part = &parts[1 + random.below(parts.len() - 1)];
                at = part.start + random.below(part.len());
                bytes[at] ^= 1 << random.below(8);
            }
            let bytes = &bytes[made.volume..made.copy + 1024];
            let contents = look_at(bytes);
            let state = contents.volumes[0].state;
            let kind = contents.report.findings.first().map(|f| f.kind);
            let at = at.saturating_sub(made.volume);
            let name = format!("{folder}/{name}-{n}-{at:x}-{state:?}-{kind:?}.img");
            std::fs::write(name, bytes).unwrap();
        }
    }
}
