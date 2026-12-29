//! Apple's images, made by the tests themselves

mod support;

use miniz_oxide::deflate::compress_to_vec_zlib;
use std::io::{self, ErrorKind, Seek, SeekFrom, Write};
use support::{
    Random,
    dmg::{entry, finish, small, table},
    read, read_all,
};
use vblub_disk::{Dmg, Error, Memory, Storage};

const SECTOR: usize = 512;
const ZERO: u32 = 0;
const RAW: u32 = 1;
const IGNORED: u32 = 2;
const ADC: u32 = 0x8000_0004;
const ZLIB: u32 = 0x8000_0005;
const BZIP2: u32 = 0x8000_0006;
const COMMENT: u32 = 0x7fff_fffe;
const END: u32 = 0xffff_ffff;

/// 1024 times "z", packed by Python's module `bz2`
const PACKED_Z: &str = "\
    425a6831314159265359566520bf0000044080c00000100008200030cc05536a62283c5dc914e14241599482\
    fc";

fn bzip2_of_z() -> Vec<u8> {
    let digits = PACKED_Z.as_bytes().chunks(2);
    let bytes = digits.map(|two| str::from_utf8(two).unwrap());
    bytes
        .map(|two| u8::from_str_radix(two, 16).unwrap())
        .collect()
}

fn adc(data: &[u8]) -> Vec<u8> {
    let pieces = data.chunks(128);
    pieces
        .flat_map(|piece| [&[0x7f + piece.len() as u8], piece].concat())
        .collect()
}

/// A file that grows part by part
#[derive(Clone, Default)]
struct Builder {
    file: Vec<u8>,
    tables: Vec<Vec<u8>>,
    model: Vec<u8>,
}

impl Builder {
    /// A partition at the end of the disk, from blocks and their contents
    fn table(&mut self, blocks: &[(u32, &[u8])]) {
        let first = self.model.len() / SECTOR;
        let mut entries = vec![];
        for (kind, data) in blocks {
            let packed = match *kind {
                RAW => data.to_vec(),
                ADC => adc(data),
                ZLIB => compress_to_vec_zlib(data, 6),
                BZIP2 => bzip2_of_z(),
                _ => vec![],
            };
            let sector = self.model.len() / SECTOR - first;
            let place = [sector, data.len() / SECTOR, self.file.len(), packed.len()];
            entries.push(entry(*kind, place));
            self.file.extend(packed);
            self.model.extend(*data);
        }
        // Apple's program leaves out what it did not copy.
        let mut hasher = crc32fast::Hasher::new();
        for (_, data) in blocks.iter().filter(|(kind, _)| *kind != IGNORED) {
            hasher.update(data);
        }
        let sectors = self.model.len() / SECTOR - first;
        let table = table(first, sectors, &entries, hasher.finalize());
        self.tables.push(table);
    }

    /// Nothing says what is here.
    fn gap(&mut self, sectors: usize) {
        self.model.resize(self.model.len() + sectors * SECTOR, 0);
    }

    fn finish(&self) -> Vec<u8> {
        finish(&self.file, &self.tables, self.model.len() / SECTOR)
    }
}

/// Every kind of block, in three partitions with a gap
fn example() -> Builder {
    let mut random = Random::new(7);
    let mut bytes = |sectors: usize| random.bytes(sectors * SECTOR);
    let (a, b, c, d) = (bytes(3), bytes(40), bytes(9), bytes(1));
    let mut builder = Builder::default();
    builder.table(&[(RAW, &a), (ZERO, &[0; 5 * SECTOR]), (END, &[])]);
    builder.table(&[
        (ZLIB, &b),
        (COMMENT, &[]),
        (BZIP2, &[b'z'; 1024]),
        (IGNORED, &[0; 2 * SECTOR]),
        (ADC, &c),
        (END, &[]),
    ]);
    builder.gap(4);
    builder.table(&[(ZLIB, &d), (END, &[])]);
    builder.gap(1);
    builder
}

fn open(file: Vec<u8>) -> Result<Dmg, Error> {
    Dmg::open(Memory::new(file))
}

/// Everything except the messages of errors would do for this.
fn message(result: Result<Dmg, Error>) -> String {
    result.map(|_| ()).unwrap_err().to_string()
}

#[test]
fn all_blocks_are_read() {
    let builder = example();
    let mut image = open(builder.finish()).unwrap();
    assert_eq!(image.size(), builder.model.len() as u64);
    assert!(read_all(&mut image) == builder.model);
    let mut random = Random::new(1);
    for _ in 0..500 {
        let position = random.below(builder.model.len());
        let count = random.below(builder.model.len() - position + 1);
        let expected = &builder.model[position..position + count];
        assert!(read(&mut image, position, count) == expected);
    }
    image.seek(SeekFrom::Start(0)).unwrap();
    let error = image.write(&[1]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
}

#[test]
fn space_is_known_before() {
    // The empty parts do not count, whatever kind they are.
    let image = open(example().finish()).unwrap();
    let sectors = 3 + 40 + 2 + 9 + 1;
    assert_eq!(image.used(), (sectors * SECTOR) as u64);
    let data = [5; 4 * SECTOR];
    let file = small(&data, 100, crc32fast::hash(&data));
    let mut image = open(file).unwrap();
    assert_eq!(image.used(), data.len() as u64);
    let all = [&data[..], &[0; 100 * SECTOR]].concat();
    assert!(read_all(&mut image) == all);
}

#[test]
fn raw_images_are_made() {
    let builder = example();
    let mut image = open(builder.finish()).unwrap();
    let target = Memory::default();
    let mut steps = vec![];
    let result = image.convert(&target, &mut |done, size| {
        steps.push((done, size));
        true
    });
    assert!(result.unwrap());
    assert!(*target.bytes() == builder.model);
    let size = builder.model.len() as u64;
    assert_eq!(steps, [(0, size), (size, size)]);
    // Never over something else
    let result = image.convert(&target, &mut |_, _| true);
    assert!(matches!(result, Err(Error::NotEmpty)));
    let result = image.convert(&Memory::default(), &mut |_, _| false);
    assert!(!result.unwrap());
}

/// Several steps, with tables that end in the middle of one
#[test]
fn checksums_are_compared() {
    let mut random = Random::new(3);
    let mut builder = Builder::default();
    for sectors in [1000, 3000, 1, 2500] {
        let data = random.bytes(sectors * SECTOR);
        builder.table(&[(RAW, &data), (END, &[])]);
        builder.gap(sectors / 9);
    }
    let convert = |builder: &Builder| {
        let target = Memory::default();
        let result = open(builder.finish())
            .unwrap()
            .convert(&target, &mut |_, _| true);
        result.map(|_| target.bytes().clone())
    };
    assert!(convert(&builder).unwrap() == builder.model);
    for table in 0..4 {
        let mut damaged = builder.clone();
        damaged.tables[table][75] ^= 1;
        let error = convert(&damaged).unwrap_err();
        assert_eq!(error.to_string(), "the image is damaged: wrong checksum");
        // Another kind of checksum is not compared.
        damaged.tables[table][67] = 4;
        assert!(convert(&damaged).unwrap() == builder.model);
    }
    let mut damaged = builder.clone();
    damaged.file[SECTOR * 2000] ^= 1;
    assert!(convert(&damaged).is_err());
}

#[test]
fn unknown_images_are_refused() {
    let good = example().finish();
    let trailer = good.len() - 512;
    let is_one = |file: &[u8]| Dmg::is_one(&Memory::new(file.to_vec())).unwrap();
    assert!(is_one(&good));

    for file in [&[][..], &[0; 100], &[0; 4096]] {
        assert!(!is_one(file));
        let error = message(open(file.to_vec()));
        assert_eq!(error, "not an image in Apple's format");
    }
    let mut old = vec![0; 1024];
    old[1016..].copy_from_slice(b"cdsaencr");
    let start = |name: &str| [name.as_bytes(), &[0; 1000]].concat();
    for (file, reason) in [
        (start("encrcdsa"), "encryption"),
        (old, "encryption"),
        (start("sprs"), "growing images"),
        (start("koly"), "old order"),
    ] {
        assert!(is_one(&file));
        let error = message(open(file));
        assert!(error.contains(reason), "{error}");
        assert!(error.contains("not supported"), "{error}");
    }
    let change = |at: usize, value: u8| {
        let mut file = good.clone();
        file[trailer + at] = value;
        message(open(file))
    };
    assert!(change(63, 2).contains("several files"));
    assert!(change(7, 5).contains("unknown version"));
    assert!(change(492, 1).contains("too large"));
    assert!(change(219, 1).contains("list of blocks"));

    for (kind, reason) in [
        (0x8000_0007u32, "LZFSE"),
        (0x8000_0008, "LZMA"),
        (0x8000_0009, "unknown compression"),
    ] {
        let mut builder = Builder::default();
        builder.table(&[(kind, &[0; SECTOR]), (END, &[])]);
        let error = message(open(builder.finish()));
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn impossible_blocks_are_refused() {
    // Fields of the first block: position, size, offset, packed size
    let check = |change: &dyn Fn(&mut Vec<u8>), reason: &str| {
        let mut builder = example();
        change(&mut builder.tables[1]);
        let error = message(open(builder.finish()));
        assert!(error.contains(reason), "{error}");
    };
    let put = |at: usize, value: u64| {
        move |table: &mut Vec<u8>| table[at..at + 8].copy_from_slice(&value.to_be_bytes())
    };
    let block = 204;
    for value in [1 << 40, u64::MAX] {
        check(&put(block + 8, value), "behind the end");
        check(&put(block + 16, value), "behind the end");
        check(&put(block + 24, value), "too short");
        check(&put(block + 32, value), "too short");
        check(&put(24, value), "too short");
        check(&put(8, value), "table of blocks");
        check(&put(16, value), "table of blocks");
    }
    check(&put(block + 8, 1), "overlapping");
    check(&put(8, 1), "overlapping");
    check(&|table| table[200] = 1, "table of blocks");
    check(&|table| table.truncate(300), "table of blocks");
    check(&|table| table[0] = 0, "table of blocks");
    check(&|table| table[7] = 2, "unknown kind of table");

    // Larger than any real block, with a small file
    let mut builder = Builder::default();
    builder.table(&[(ZLIB, &vec![0; 17 << 20]), (END, &[])]);
    assert!(message(open(builder.finish())).contains("size of a block"));
}

/// Takes everything and keeps nothing. A damaged image can be very large.
struct Nowhere;

impl Storage for Nowhere {
    fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<()> {
        Ok(())
    }
    fn write_at(&self, _: u64, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
    fn size(&self) -> io::Result<u64> {
        Ok(0)
    }
    fn set_size(&self, _: u64) -> io::Result<()> {
        Ok(())
    }
    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

/// Nothing may panic or reserve much memory, whatever the file says.
#[test]
fn damage_does_no_harm() {
    let try_all = |file: Vec<u8>| {
        if let Ok(mut image) = open(file) {
            let mut steps = 0;
            _ = image.convert(&Nowhere, &mut |_, _| {
                steps += 1;
                steps < 4
            });
        }
    };
    let builder = example();
    let good = builder.finish();
    for length in (0..good.len()).step_by(13) {
        try_all(good[..length].to_vec());
        // Cut in the middle, so that the trailer is still there
        try_all([&good[..length], &good[good.len() - 512..]].concat());
        try_all(good[length..].to_vec());
    }
    // Each byte of the trailer and of the tables, before they are coded
    for value in [0, 1, 0x7f, 0x80, 0xff] {
        for at in good.len() - 512..good.len() {
            let mut file = good.clone();
            file[at] = value;
            try_all(file);
        }
        for table in 0..builder.tables.len() {
            for at in 0..builder.tables[table].len() {
                let mut damaged = builder.clone();
                damaged.tables[table][at] = value;
                try_all(damaged.finish());
            }
        }
    }
    let mut random = Random::new(5);
    for _ in 0..3000 {
        let mut file = good.clone();
        for _ in 0..=random.below(4) {
            let at = random.below(file.len());
            file[at] = random.next() as u8;
        }
        try_all(file);
    }
}
