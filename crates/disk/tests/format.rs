//! Images as other programs make them, put together here byte by byte.

mod support;

use std::io;
use support::{Random, assert_clean, open, read, read_all, write};
use vblub_disk::{
    Access, BaseFormat, BaseName, CLUSTER_BITS, Error, FindingKind, Findings, Memory, Qcow2,
    Report, Storage,
};

const CLUSTER: usize = 4096;
const OWNED: u64 = 1 << 63;
const COMPRESSED: u64 = 1 << 62;

/// Places of clusters in the file
const REFCOUNT_TABLE: usize = 1;
const REFCOUNTS: usize = 2;
const L1: usize = 3;
const L2: usize = 4;
const DATA: usize = 5;
/// Two compressed clusters are in this one, and a third one also needs the next.
const PACKED: usize = 6;
const SPARE: usize = 8;
const CLUSTERS: usize = 9;

fn put(image: &mut [u8], at: usize, bytes: &[u8]) {
    image[at..at + bytes.len()].copy_from_slice(bytes);
}

fn put_long(image: &mut [u8], at: usize, value: u64) {
    put(image, at, &value.to_be_bytes());
}

/// Something that can be compressed, but not to nothing
fn contents(seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    (0..CLUSTER).map(|_| b'a' + random.below(4) as u8).collect()
}

/// A disk of six clusters: plain, three compressed, zero, never written
fn image(version: u32, refcount_order: u32) -> Vec<u8> {
    let mut image = vec![0; CLUSTERS * CLUSTER];
    put(&mut image, 0, b"QFI\xfb");
    put(&mut image, 4, &version.to_be_bytes());
    put(&mut image, 20, &12u32.to_be_bytes());
    put_long(&mut image, 24, 6 * CLUSTER as u64);
    put(&mut image, 36, &1u32.to_be_bytes());
    put_long(&mut image, 40, (L1 * CLUSTER) as u64);
    put_long(&mut image, 48, (REFCOUNT_TABLE * CLUSTER) as u64);
    put(&mut image, 56, &1u32.to_be_bytes());
    if version == 3 {
        put(&mut image, 96, &refcount_order.to_be_bytes());
        put(&mut image, 100, &104u32.to_be_bytes());
    }
    put_long(
        &mut image,
        REFCOUNT_TABLE * CLUSTER,
        (REFCOUNTS * CLUSTER) as u64,
    );
    put_long(&mut image, L1 * CLUSTER, OWNED | (L2 * CLUSTER) as u64);

    let l2 = L2 * CLUSTER;
    put_long(&mut image, l2, OWNED | (DATA * CLUSTER) as u64);
    put(&mut image, DATA * CLUSTER, &contents(0));
    let mut at = PACKED * CLUSTER + 100;
    for n in 1..=3 {
        let packed = miniz_oxide::deflate::compress_to_vec(&contents(n as u64), 6);
        if n == 3 {
            // Across the border of the clusters
            at = (PACKED + 1) * CLUSTER - 700;
        }
        put(&mut image, at, &packed);
        let sectors = (at + packed.len() - 1) / 512 - at / 512;
        // With clusters of 4 KB, the number of sectors starts at bit 58.
        let entry = COMPRESSED | (sectors as u64) << 58 | at as u64;
        put_long(&mut image, l2 + 8 * n, entry);
        at += packed.len();
        assert!(at <= SPARE * CLUSTER && (n != 2 || at < (PACKED + 1) * CLUSTER - 700));
    }
    if version == 3 {
        put_long(&mut image, l2 + 8 * 4, 1);
    }

    let mut counts = [1; CLUSTERS];
    counts[PACKED] = 3;
    counts[SPARE] = 0;
    for (n, count) in counts.into_iter().enumerate() {
        put_refcount(&mut image, refcount_order, n, count);
    }
    image
}

fn put_refcount(image: &mut [u8], order: u32, n: usize, count: u64) {
    let block = REFCOUNTS * CLUSTER;
    let bits = 1 << order;
    if bits < 8 {
        let at = block + n * bits / 8;
        let shift = n * bits % 8;
        let mask = (1u8 << bits) - 1;
        image[at] = image[at] & !(mask << shift) | (count as u8 & mask) << shift;
    } else {
        let bytes = bits / 8;
        put(image, block + n * bytes, &count.to_be_bytes()[8 - bytes..]);
    }
}

fn expected() -> Vec<u8> {
    let mut all: Vec<u8> = (0..4).flat_map(contents).collect();
    all.resize(6 * CLUSTER, 0);
    all
}

/// Both versions, and reference counts of every size that can hold a 3
fn formats() -> impl Iterator<Item = (u32, u32)> {
    [(2, 4)].into_iter().chain((1..=6).map(|order| (3, order)))
}

#[test]
fn images_of_others_can_be_read_and_written() {
    for (version, order) in formats() {
        let file = Memory::new(image(version, order));
        let mut image = open(&file, Access::Write, None);
        assert_clean(&image);
        assert!(read_all(&mut image) == expected(), "{version}, {order}");
        assert_eq!(read(&mut image, CLUSTER + 5, 7), contents(1)[5..12]);

        // The rest of each cluster stays, and what is not needed is released.
        let mut model = expected();
        for n in 0..6 {
            let position = n * CLUSTER + 10;
            write(&mut image, position, &[n as u8; 20]).unwrap();
            model[position..position + 20].fill(n as u8);
            assert!(read_all(&mut image) == model, "{version}, {order}, {n}");
            assert_clean(&image);
        }
        let mut image = open(&file, Access::Read, None);
        assert!(read_all(&mut image) == model);
        assert_clean(&image);
    }
}

/// With one bit for each count, compressed clusters cannot share.
#[test]
fn reference_counts_of_one_bit() {
    let file = Memory::new(image(3, 0));
    {
        let mut bytes = file.bytes();
        (1..=3).for_each(|n| put_long(&mut bytes, L2 * CLUSTER + 8 * n, 0));
        (PACKED..SPARE).for_each(|n| put_refcount(&mut bytes, 0, n, 0));
    }
    let mut image = open(&file, Access::Write, None);
    assert_clean(&image);
    write(&mut image, CLUSTER, &[1; 3 * CLUSTER]).unwrap();
    assert_clean(&image);
}

/// A cluster that is reserved but reads as zero is used when it is written.
#[test]
fn reserved_clusters_are_used() {
    let mut bytes = image(3, 4);
    put_long(
        &mut bytes,
        L2 * CLUSTER + 32,
        OWNED | (SPARE * CLUSTER) as u64 | 1,
    );
    put_refcount(&mut bytes, 4, SPARE, 1);
    put(&mut bytes, SPARE * CLUSTER, &[0xee; CLUSTER]);
    let file = Memory::new(bytes);
    let mut image = open(&file, Access::Write, None);
    assert!(read_all(&mut image) == expected());
    write(&mut image, 4 * CLUSTER + 1, &[1, 2]).unwrap();
    let mut model = expected();
    model[4 * CLUSTER + 1..][..2].copy_from_slice(&[1, 2]);
    assert!(read_all(&mut image) == model);
    assert_eq!(file.bytes().len(), CLUSTERS * CLUSTER);
    assert_clean(&image);
}

#[test]
fn mistakes_are_found() {
    let l2 = L2 * CLUSTER;
    let data = OWNED | (DATA * CLUSTER) as u64;
    type Change = fn(&mut [u8]);
    let leaked: Change = |image| put_refcount(image, 4, SPARE, 1);
    let unprotected: Change = |image| put_refcount(image, 4, DATA, 0);
    for (change, expected) in [(leaked, (1, 0, 0, 0)), (unprotected, (0, 0, 1, 0))] {
        let mut bytes = image(3, 4);
        change(&mut bytes);
        assert_eq!(findings(bytes), expected);
    }
    for (entry, expected) in [
        // Two clusters of the disk are the same, whether counted or not.
        (data, (0, 1, 1, 0)),
        // On top of compressed data
        (OWNED | (PACKED * CLUSTER) as u64, (0, 1, 1, 0)),
        // Header, a table, not at the start of a cluster, behind the end
        (OWNED, (0, 0, 0, 1)),
        (OWNED | (L1 * CLUSTER) as u64, (0, 0, 0, 1)),
        (data + 512, (0, 0, 0, 1)),
        (OWNED | 1 << 40, (0, 0, 0, 1)),
        // Reserved bits
        (data | 2, (0, 0, 0, 1)),
        (COMPRESSED | OWNED, (0, 0, 0, 1)),
        // Its own table
        (OWNED | l2 as u64, (0, 1, 1, 0)),
    ] {
        let mut bytes = image(3, 4);
        put_long(&mut bytes, l2 + 40, entry);
        assert_eq!(findings(bytes), expected, "{entry:#x}");
    }
}

#[test]
fn mistakes_have_places() {
    let look = |change: fn(&mut [u8])| {
        let mut bytes = image(3, 4);
        change(&mut bytes);
        let opened = Qcow2::open(Memory::new(bytes), Access::Read).unwrap();
        let layer = opened.look().unwrap();
        assert_eq!(layer.file, (CLUSTERS * CLUSTER) as u64);
        let found = layer.report.findings.iter();
        let found = found.map(|finding| (finding.kind, finding.at as usize));
        (found.collect::<Vec<_>>(), layer.wasted as usize)
    };
    assert_eq!(look(|_| {}), (vec![], 0));
    let spare = (FindingKind::ClusterWasted, SPARE * CLUSTER);
    let leaked = look(|image| put_refcount(image, 4, SPARE, 1));
    assert_eq!(leaked, (vec![spare], CLUSTER));
    // Three in a row are one finding.
    let leaked = look(|image| (0..3).for_each(|n| put_refcount(image, 4, SPARE + n, 1)));
    assert_eq!(leaked, (vec![spare], 3 * CLUSTER));
    let unprotected = look(|image| {
        put_refcount(image, 4, DATA, 0);
        put_refcount(image, 4, SPARE, 1);
    });
    let data = (FindingKind::ClusterUnprotected, DATA * CLUSTER);
    assert_eq!(unprotected, (vec![data, spare], CLUSTER));
    let twice = look(|image| {
        put_refcount(image, 4, DATA, 2);
        put_long(image, L2 * CLUSTER + 40, OWNED | (DATA * CLUSTER) as u64);
    });
    let data = (FindingKind::ClusterTwice, DATA * CLUSTER);
    assert_eq!(twice, (vec![data], 0));
    for at in [
        L2 * CLUSTER + 40,
        L1 * CLUSTER,
        REFCOUNT_TABLE * CLUSTER + 8,
    ] {
        let mut bytes = image(3, 4);
        put_long(&mut bytes, at, OWNED | 1 << 40);
        let opened = Qcow2::open(Memory::new(bytes), Access::Read).unwrap();
        let report = opened.look().unwrap().report;
        let entry = |finding: &&vblub_disk::Finding| finding.kind == FindingKind::Entry;
        let found = report.findings.iter().find(entry).unwrap();
        assert_eq!(found.at, at as u64);
    }
}

/// Says that it is longer than it is.
struct Long(Memory, u64);

impl Storage for Long {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.0.read_at(position, data)
    }
    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
        self.0.write_at(position, data)
    }
    fn size(&self) -> io::Result<u64> {
        Ok(self.1)
    }
    fn set_size(&self, size: u64) -> io::Result<()> {
        self.0.set_size(size)
    }
    fn sync(&self) -> io::Result<()> {
        self.0.sync()
    }
}

/// Files that somebody made to fill the memory of whoever checks them
#[test]
fn checks_have_limits() {
    let look = |bytes: &[u8], clusters: u64| {
        let file = Long(Memory::new(bytes.to_vec()), clusters * CLUSTER as u64);
        Qcow2::open(file, Access::Read).unwrap().look()
    };
    let bytes = image(3, 4);
    // Most of a file may be empty, and take no space.
    assert_eq!(look(&bytes, 1 << 20).unwrap().report.findings, []);
    let problem = look(&bytes, (1 << 27) + 1).unwrap_err().to_string();
    assert!(
        problem.contains("more parts than can be checked"),
        "{problem}"
    );

    // Every other cluster is marked, and nothing uses them.
    let mut bytes = image(3, 0);
    bytes[REFCOUNTS * CLUSTER + 2..][..CLUSTER - 2].fill(0x55);
    let report = look(&bytes, 1 << 20).unwrap().report;
    assert_eq!(report.waste, 4 * (CLUSTER as u64 - 2));
    let wasted = report.findings.iter();
    let wasted = wasted.filter(|finding| finding.kind == FindingKind::ClusterWasted);
    let places: Vec<_> = wasted.map(|finding| finding.at / CLUSTER as u64).collect();
    let expected: Vec<_> = (0..Report::LIMIT).map(|n| 16 + 2 * n).collect();
    assert_eq!(places, expected);
}

fn findings(bytes: Vec<u8>) -> (u64, u64, u64, u64) {
    let file = Memory::new(bytes.clone());
    let opened = Qcow2::open(file.clone(), Access::Read).unwrap();
    let found = opened.check().unwrap();
    assert!(*file.bytes() == bytes);
    let Findings {
        leaked,
        doubly_used,
        unprotected,
        invalid,
    } = found;
    assert_eq!(found.is_sound(), doubly_used + unprotected + invalid == 0);
    (leaked, doubly_used, unprotected, invalid)
}

fn error(access: Access, change: impl FnOnce(&mut Vec<u8>)) -> String {
    let mut bytes = image(3, 4);
    change(&mut bytes);
    let error = Qcow2::open(Memory::new(bytes), access).err();
    error.map_or(String::new(), |error| error.to_string())
}

#[test]
fn unsupported_images_are_refused() {
    for (at, value, expected) in [
        (3, 0, "not a QCOW2 image"),
        (7, 1, "unknown QCOW2 version 1"),
        (7, 4, "unknown QCOW2 version 4"),
        (35, 1, "uses encryption"),
        (35, 2, "uses encryption"),
        (79, 1 << 2, "uses an external data file"),
        (79, 1 << 3, "uses another kind of compression"),
        (79, 1 << 4, "uses extended L2 entries"),
        (79, 1 << 5, "unknown features (0x20)"),
        (72, 1 << 7, "unknown features (0x8000000000000000)"),
        (23, 8, "damaged: size of the clusters"),
        (23, 22, "damaged: size of the clusters"),
        (99, 7, "damaged: size of the reference counts"),
        (103, 96, "damaged: length of the header"),
        (24, 1, "damaged: the L1 table is too short"),
        (36, 1, "damaged: size of the L1 table"),
        (40, 1, "damaged: place of the L1 table"),
        (48, 1, "damaged: place of the reference count table"),
        (56, 1, "damaged: size of the reference count table"),
    ] {
        for access in [Access::Read, Access::Write] {
            let error = error(access, |bytes| bytes[at] = value);
            assert!(error.contains(expected), "{at}, {value}: {error}");
        }
    }
    // These images can still be read.
    for (at, value, expected) in [
        (79, 1, "was not closed properly"),
        (79, 2, "damaged: another program marked it so"),
        (63, 1, "uses snapshots within the image"),
    ] {
        let change = |bytes: &mut Vec<u8>| bytes[at] = value;
        assert!(error(Access::Write, change).contains(expected));
        assert_eq!(error(Access::Read, change), "");
    }
}

/// Unknown extensions and features that may be ignored
#[test]
fn additional_data_are_ignored() {
    let mut bytes = image(3, 4);
    bytes[87] = 1 << 5; // compatible
    bytes[95] = 1 << 6; // cleared when the image is written
    put(&mut bytes, 104, b"\x12\x34\x56\x78\0\0\0\x03abc\0\0\0\0\0");
    let file = Memory::new(bytes);
    let mut image = open(&file, Access::Write, None);
    assert_eq!(read(&mut image, 0, 3), contents(0)[..3]);
    assert_eq!(file.bytes()[95], 1 << 6);
    write(&mut image, 0, &[1]).unwrap();
    let bytes = file.bytes();
    assert_eq!((bytes[87], bytes[95]), (1 << 5, 0));
}

/// Another program has to understand this.
#[test]
fn new_images_follow_the_specification() {
    let file = Memory::default();
    let name = BaseName::new("Disk ä.img", BaseFormat::Raw);
    let base = Box::new(std::io::Cursor::new(vec![0; 5 << 20]));
    let mut image = Qcow2::create_linked(file.clone(), &name, base, CLUSTER_BITS).unwrap();
    write(&mut image, 3 << 16, &[7; 1 << 16]).unwrap();
    let mut header = b"QFI\xfb\0\0\0\x03".to_vec();
    header.extend(128u64.to_be_bytes()); // name of the base
    header.extend([0, 0, 0, 11, 0, 0, 0, 16]);
    header.extend((5u64 << 20).to_be_bytes());
    header.extend([0, 0, 0, 0, 0, 0, 0, 1]); // no encryption; one L1 entry
    header.extend((3u64 << 16).to_be_bytes());
    header.extend((1u64 << 16).to_be_bytes());
    header.extend([0, 0, 0, 1]);
    header.extend([0; 12 + 24]); // snapshots, features
    header.extend([0, 0, 0, 4, 0, 0, 0, 104]);
    header.extend(b"\xe2\x79\x2a\xca\0\0\0\x03raw\0\0\0\0\0");
    header.extend([0; 8]);
    header.extend("Disk ä.img".bytes());
    let bytes = file.bytes().clone();
    assert_eq!(bytes[..header.len()], header);
    let long = |at: usize| u64::from_be_bytes(*bytes[at..].first_chunk().unwrap());
    // Reference counts, L1 table, L2 table, data
    assert_eq!(long(1 << 16), 2 << 16);
    assert_eq!(
        bytes[2 << 16..][..14],
        [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 0]
    );
    let l2 = long(3 << 16) & !OWNED;
    let data = long(l2 as usize + 24);
    assert_eq!(data >> 63, 1);
    assert_eq!(bytes[(data & !OWNED) as usize..][..3], [7; 3]);
}

#[test]
fn the_caller_decides_about_the_base() {
    let base = || Box::new(std::io::Cursor::new(vec![5; 1000]));
    let name = BaseName::new("../../secret", BaseFormat::Raw);
    let file = Memory::default();
    Qcow2::create_linked(file.clone(), &name, base(), 9).unwrap();
    let open = || Qcow2::open(file.clone(), Access::Read).unwrap();
    assert_eq!(open().base(), Some(&name));
    assert!(matches!(open().without_base(), Err(Error::BaseMissing)));
    assert_eq!(open().check().unwrap(), Findings::default());
    assert_eq!(read(&mut open().with_base(base()).unwrap(), 999, 1), [5]);

    // Without its format, which is a mark for the caller not to guess
    file.write_at(104, &[0; 8]).unwrap();
    assert_eq!(open().base().unwrap().format, BaseFormat::Missing);

    let alone = Memory::default();
    Qcow2::create(alone.clone(), 1000, 9).unwrap();
    let opened = Qcow2::open(alone, Access::Read).unwrap();
    assert!(matches!(
        opened.with_base(base()),
        Err(Error::BaseUnexpected)
    ));

    for name in [String::new(), "x".repeat(400), "x".repeat(1024)] {
        let name = BaseName::new(name, BaseFormat::Raw);
        let result = Qcow2::create_linked(Memory::default(), &name, base(), 9);
        assert!(matches!(result, Err(Error::BadBaseName)));
    }
}

/// Damages every byte of the header and the tables, and cuts the file off
/// everywhere. Nothing may panic, take long or need much memory.
#[test]
fn damaged_images_are_harmless() {
    let try_out = |bytes: Vec<u8>| {
        for access in [Access::Read, Access::Write] {
            let Ok(opened) = Qcow2::open(Memory::new(bytes.clone()), access) else {
                continue;
            };
            _ = opened.look();
            let base = || Box::new(std::io::Cursor::new(vec![0; 100]));
            let image = if opened.base().is_some() {
                opened.with_base(base())
            } else {
                opened.without_base()
            };
            let mut image = image.unwrap();
            use std::io::{Read, Seek, SeekFrom};
            for n in 0..8 {
                let position = n * CLUSTER;
                _ = write(&mut image, position + 1, &[1; 3]);
                _ = image.seek(SeekFrom::Start(position as u64));
                _ = image.read(&mut [0; 100]);
            }
            _ = image.seek(SeekFrom::End(-1));
            _ = image.read(&mut [0; 1]);
            _ = image.enlarge(image.size().saturating_add(1 << 20));
            _ = image.check();
        }
    };
    let original = image(3, 4);
    let areas = [
        0..120,
        REFCOUNT_TABLE * CLUSTER..REFCOUNT_TABLE * CLUSTER + 16,
        REFCOUNTS * CLUSTER..REFCOUNTS * CLUSTER + 20,
        REFCOUNTS * CLUSTER + CLUSTER - 2..REFCOUNTS * CLUSTER + CLUSTER,
        L1 * CLUSTER..L1 * CLUSTER + 16,
        L2 * CLUSTER..L2 * CLUSTER + 48,
        PACKED * CLUSTER + 100..PACKED * CLUSTER + 300,
    ];
    for at in areas.into_iter().flatten() {
        for change in (0..8).map(|bit| 1 << bit).chain([0xff, 0x7f]) {
            let mut bytes = original.clone();
            bytes[at] ^= change;
            try_out(bytes);
        }
    }
    for length in (0..original.len()).step_by(41) {
        try_out(original[..length].to_vec());
    }
}
