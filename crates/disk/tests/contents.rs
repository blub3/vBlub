//! Images behave like plain bytes in memory.

mod support;

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
};
use support::{Folder, Random, assert_clean, open, read, read_all, write};
use vblub_disk::{
    Access, Base, BaseFormat, BaseName, CLUSTER_BITS, Discard, Error, Memory, Qcow2, Raw, Storage,
};

fn new_file(folder: &Folder, name: &str) -> File {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    options.open(folder.path().join(name)).unwrap()
}

/// Does random things with the image in `file` and with `model`.
fn use_randomly(
    file: &Memory,
    model: &mut Vec<u8>,
    base: impl Fn() -> Option<Box<dyn Base>>,
    cluster: usize,
    random: &mut Random,
) {
    let mut image = open(file, Access::Write, base());
    for step in 0..600 {
        let position = random.below(model.len());
        // Often sectors, sometimes any place, sometimes many clusters
        let (position, length) = match random.below(4) {
            0 => (position, random.below(4 * cluster)),
            1 => (position & !(cluster - 1), cluster),
            _ => (position & !511, 512 << random.below(4)),
        };
        let length = length.min(model.len() - position);
        let part = position..position + length;
        match random.below(100) {
            0..40 => {
                let data = random.bytes(length);
                write(&mut image, position, &data).unwrap();
                model[part].copy_from_slice(&data);
            }
            40..95 => assert_eq!(read(&mut image, position, length), model[part], "{step}"),
            95..97 => {
                let size = model.len() + random.below(5 * cluster);
                image.enlarge(size as u64).unwrap();
                model.resize(size, 0);
            }
            _ => {
                assert_clean(&image);
                drop(image);
                image = open(file, Access::Write, base());
            }
        }
        assert_eq!(image.size(), model.len() as u64);
    }
    assert!(read_all(&mut image) == *model);
    assert_clean(&image);
}

#[test]
fn growing_images_agree_with_memory() {
    for (seed, bits, size) in [
        (1, 9, 300_000),
        (2, 9, 70_001),
        (3, 12, 1 << 20),
        (4, 16, 3 << 20),
        (5, 21, 5 << 20),
    ] {
        let file = Memory::default();
        Qcow2::create(file.clone(), size, bits).unwrap();
        let mut model = vec![0; size as usize];
        let mut random = Random::new(seed);
        use_randomly(&file, &mut model, || None, 1 << bits, &mut random);
    }
}

#[test]
fn space_is_known_before_copying() {
    let file = Memory::default();
    let size = 100 << 20;
    let mut image = Qcow2::create(file.clone(), size, 16).unwrap();
    assert_eq!(image.used().unwrap(), 0);
    for position in [10, 70_000, 90 << 20] {
        write(&mut image, position, &[1; 3]).unwrap();
    }
    write(&mut image, 10, &[2; 3]).unwrap();
    assert_eq!(image.used().unwrap(), 3 << 16);
    let copy = Memory::default();
    image.copy_compact(copy.clone()).unwrap();
    let copy = open(&copy, Access::Read, None);
    assert_eq!(copy.used().unwrap(), 3 << 16);
    // Never more than the disk has
    let mut small = Qcow2::create(Memory::default(), 1000, 16).unwrap();
    write(&mut small, 0, &[1]).unwrap();
    assert_eq!(small.used().unwrap(), 1000);
}

fn name() -> BaseName {
    BaseName::new("base", BaseFormat::Qcow2)
}

/// A plain image, and two linked ones on top of it with different clusters
#[test]
fn chains_agree_with_memory() {
    let mut random = Random::new(7);
    let mut model = random.bytes(200_123);
    let files = [
        Memory::new(model.clone()),
        Memory::default(),
        Memory::default(),
    ];
    let raw = |files: &[Memory; 3]| -> Box<dyn Base> {
        Box::new(Raw::open(files[0].clone(), Access::Read).unwrap())
    };
    let middle = |files: &[Memory; 3]| -> Box<dyn Base> {
        Box::new(open(&files[1], Access::Read, Some(raw(files))))
    };
    let raw_name = BaseName::new("base", BaseFormat::Raw);
    Qcow2::create_linked(files[1].clone(), &raw_name, raw(&files), 12).unwrap();
    use_randomly(
        &files[1],
        &mut model,
        || Some(raw(&files)),
        4096,
        &mut random,
    );

    let below = [0, 1].map(|n| files[n].bytes().clone());
    let model_below = model.clone();
    Qcow2::create_linked(files[2].clone(), &name(), middle(&files), 9).unwrap();
    use_randomly(
        &files[2],
        &mut model,
        || Some(middle(&files)),
        512,
        &mut random,
    );

    assert!(below == [0, 1].map(|n| files[n].bytes().clone()));
    assert!(read_all(&mut middle(&files)) == model_below);
}

/// With small clusters, the reference count table has to grow at 8 MB, and
/// again at 16 MB.
#[test]
fn tables_of_large_images_grow() {
    let file = Memory::default();
    let size = 20 << 20;
    let mut image = Qcow2::create(file.clone(), 1000, 9).unwrap();
    image.enlarge(size as u64).unwrap();
    let data = Random::new(1).bytes(size);
    for (n, part) in data.chunks(100_000).enumerate() {
        write(&mut image, n * 100_000, part).unwrap();
    }
    assert_clean(&image);
    let mut image = open(&file, Access::Read, None);
    assert!(read_all(&mut image) == data);
    // Data, tables for it and for the tables, and little that is lost
    assert!(file.bytes().len() < size + size / 40);
}

/// What was behind the end of a disk does not appear when it grows. We never
/// make such images, but others do.
#[test]
fn enlarging_hides_old_data() {
    let base = || -> Box<dyn Base> { Box::new(std::io::Cursor::new(vec![7; 5000])) };
    let raw = BaseName::new("base", BaseFormat::Raw);
    for touched in [false, true] {
        let file = Memory::default();
        Qcow2::create_linked(file.clone(), &raw, base(), 9).unwrap();
        // Makes the disk smaller than the base.
        file.write_at(24, &700u64.to_be_bytes()).unwrap();
        let mut image = open(&file, Access::Write, Some(base()));
        let mut expected = vec![7; 700];
        if touched {
            write(&mut image, 650, &[9]).unwrap();
            expected[650] = 9;
        }
        expected.resize(6000, 0);
        image.enlarge(6000).unwrap();
        assert_eq!(read_all(&mut image), expected);
        assert_clean(&image);
    }
}

#[test]
fn disks_have_an_end() {
    let folder = Folder::new("end");
    let qcow2 = Qcow2::create(Memory::default(), 1000, 9).unwrap();
    let raw = Raw::create(Memory::default(), 1000).unwrap();
    let base = Raw::create(Memory::default(), 1000).unwrap();
    let discard = Discard::new(Box::new(base), folder.path()).unwrap();
    trait Image: Read + Write + Seek + Send {}
    impl<T: Read + Write + Seek + Send> Image for T {}
    let images: [Box<dyn Image>; 3] = [Box::new(qcow2), Box::new(raw), Box::new(discard)];
    for mut image in images {
        assert_eq!(image.seek(SeekFrom::End(-10)).unwrap(), 990);
        assert_eq!(image.write(&[5; 20]).unwrap(), 10);
        assert_eq!(image.write(&[5; 20]).unwrap(), 0);
        assert_eq!(image.read(&mut [0; 20]).unwrap(), 0);
        assert_eq!(image.seek(SeekFrom::Current(-11)).unwrap(), 989);
        let mut data = [1; 20];
        assert_eq!(image.read(&mut data).unwrap(), 11);
        assert_eq!(data[..12], [0, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 1]);
        assert!(image.seek(SeekFrom::Current(-2000)).is_err());
        assert_eq!(image.seek(SeekFrom::Start(u64::MAX)).unwrap(), u64::MAX);
        assert_eq!(image.read(&mut data).unwrap(), 0);
        assert_eq!(image.write(&data).unwrap(), 0);
        image.flush().unwrap();
    }
}

#[test]
fn read_only_images_stay_the_same() {
    let file = Memory::default();
    let mut image = Qcow2::create(file.clone(), 10_000, 9).unwrap();
    write(&mut image, 0, &[1; 3000]).unwrap();
    let before = file.bytes().clone();
    let mut image = open(&file, Access::Read, None);
    assert_eq!(read(&mut image, 2999, 2), [1, 0]);
    for position in [0, 5000] {
        let error = write(&mut image, position, &[2]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
    assert!(matches!(image.enlarge(20_000), Err(Error::ReadOnly)));
    let mut raw = Raw::open(file.clone(), Access::Read).unwrap();
    assert!(write(&mut raw, 0, &[2]).is_err());
    assert!(matches!(raw.enlarge(1 << 20), Err(Error::ReadOnly)));
    assert!(*file.bytes() == before);
}

#[test]
fn files_work_like_memory() {
    let folder = Folder::new("files");
    let size = 100 << 20;
    let path = folder.path().join("image");
    let mut image = Qcow2::create(new_file(&folder, "image"), size, CLUSTER_BITS).unwrap();
    write(&mut image, 99 << 20, b"far away").unwrap();
    image.flush().unwrap();
    drop(image);
    assert!(fs::metadata(&path).unwrap().len() < 1 << 20);
    let opened = Qcow2::open(File::open(&path).unwrap(), Access::Read).unwrap();
    let mut image = opened.without_base().unwrap();
    assert_eq!(read(&mut image, 99 << 20, 9), b"far away\0");
    assert_clean(&image);

    let mut raw = Raw::create(new_file(&folder, "raw"), size).unwrap();
    write(&mut raw, 5, b"text").unwrap();
    raw.enlarge(size + 5).unwrap();
    assert_eq!(read(&mut raw, 4, 6), b"\0text\0");
    assert_eq!(raw.size(), size + 5);
    assert!(matches!(raw.enlarge(size), Err(Error::Smaller)));
    let raw = Raw::create_reserved(new_file(&folder, "reserved"), 3_000_001).unwrap();
    assert_eq!(raw.size(), 3_000_001);
}

#[cfg(unix)]
#[test]
fn reserved_images_have_their_space() {
    use std::os::unix::fs::MetadataExt;
    let folder = Folder::new("reserved");
    Raw::create_reserved(new_file(&folder, "image"), 3 << 20).unwrap();
    let blocks = fs::metadata(folder.path().join("image")).unwrap().blocks();
    assert!(blocks * 512 >= 3 << 20);
}

#[test]
fn existing_files_are_not_overwritten() {
    let file = Memory::new(vec![1]);
    let results = [
        Raw::create(file.clone(), 5).err(),
        Raw::create_reserved(file.clone(), 5).err(),
        Qcow2::create(file.clone(), 5, 9).err(),
    ];
    for error in results {
        assert!(matches!(error, Some(Error::NotEmpty)));
    }
    assert_eq!(*file.bytes(), [1]);
}

#[test]
fn discarded_changes_leave_nothing() {
    let folder = Folder::new("discard");
    let file = Memory::new(vec![3; 200_000]);
    let base = Raw::open(file.clone(), Access::Write).unwrap();
    let mut image = Discard::new(Box::new(base), folder.path()).unwrap();
    assert_eq!(image.size(), 200_000);
    write(&mut image, 100_000, &[4; 10]).unwrap();
    image.flush().unwrap();
    assert_eq!(
        read(&mut image, 99_999, 12),
        [3, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 3]
    );
    drop(image);
    assert!(*file.bytes() == [3; 200_000]);
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
}

/// Merging, detaching and compacting do not change what a guest sees.
#[test]
fn layers_can_go_away() {
    let mut random = Random::new(11);
    for (base_bits, bits) in [(9, 9), (9, 12), (12, 9), (16, 12)] {
        // Partly empty
        let mut below = vec![0; 200_123];
        let base = Memory::default();
        let mut image = Qcow2::create(base.clone(), 200_123, base_bits).unwrap();
        for _ in 0..20 {
            let position = random.below(190_000);
            let data = random.bytes(5000);
            write(&mut image, position, &data).unwrap();
            below[position..position + 5000].copy_from_slice(&data);
        }
        drop(image);
        let linked = |file: &Memory| -> Option<Box<dyn Base>> {
            Some(Box::new(open(file, Access::Read, None)))
        };
        let file = Memory::default();
        let mut model = below.clone();
        Qcow2::create_linked(file.clone(), &name(), linked(&base).unwrap(), bits).unwrap();
        use_randomly(&file, &mut model, || linked(&base), 1 << bits, &mut random);
        let mut image = open(&file, Access::Write, linked(&base));
        // Zeros over contents, and contents that the base has, too
        write(&mut image, 50_000, &[0; 20_000]).unwrap();
        model[50_000..70_000].fill(0);
        write(&mut image, 100_000, &below[100_000..120_000]).unwrap();
        model[100_000..120_000].copy_from_slice(&below[100_000..120_000]);

        let compact = Memory::default();
        image.copy_compact(compact.clone()).unwrap();
        assert!(compact.size().unwrap() < file.size().unwrap());
        for file in [&file, &compact] {
            let mut image = open(file, Access::Read, linked(&base));
            assert!(read_all(&mut image) == model);
            assert_clean(&image);

            let alone = Memory::new(file.bytes().clone());
            open(&alone, Access::Write, linked(&base)).detach().unwrap();
            let mut image = open(&alone, Access::Read, None);
            assert!(read_all(&mut image) == model);
            assert_clean(&image);

            let merged = Memory::new(base.bytes().clone());
            let layer = Qcow2::open(file.clone(), Access::Read).unwrap();
            layer
                .merge_into(&mut open(&merged, Access::Write, None))
                .unwrap();
            let mut image = open(&merged, Access::Read, None);
            assert!(read_all(&mut image) == model);
            assert_clean(&image);
        }
        assert!(read_all(&mut open(&base, Access::Read, None)) == below);
    }
}

/// Two layers become one, above another one or none, also if disks grew or have
/// clusters of different sizes.
#[test]
fn layers_between_can_go_away() {
    let mut random = Random::new(6);
    for round in 0..60 {
        let has_base = round % 3 != 0;
        let mut size = 40_000 + random.below(60_000);
        let files = [(); 3].map(|()| Memory::default());
        let open_chain = |count: usize| {
            let mut image = None;
            for file in &files[usize::from(!has_base)..count] {
                let base = image
                    .take()
                    .map(|image: Qcow2| Box::new(image) as Box<dyn Base>);
                image = Some(open(file, Access::Read, base));
            }
            image
        };
        for (n, file) in files.iter().enumerate().skip(usize::from(!has_base)) {
            let bits = if random.below(4) == 0 { 9 } else { 12 };
            let mut image = match open_chain(n) {
                None => Qcow2::create(file.clone(), size as u64, bits).unwrap(),
                Some(base) => {
                    let base = Box::new(base);
                    Qcow2::create_linked(file.clone(), &name(), base, bits).unwrap()
                }
            };
            if random.below(2) == 0 {
                size += random.below(20_000);
                image.enlarge(size as u64).unwrap();
            }
            for _ in 0..random.below(8) {
                let count = 1 + random.below(9000);
                let position = random.below(size - count);
                let data = if random.below(3) == 0 {
                    vec![0; count]
                } else {
                    random.bytes(count)
                };
                write(&mut image, position, &data).unwrap();
            }
        }
        let mut top = open_chain(3).unwrap();
        let expected = read_all(&mut top);
        let copy = Memory::default();
        let base = || open_chain(1).map(|image| Box::new(image) as Box<dyn Base>);
        let link = base().map(|image| (name(), image));
        let mut lower = open_chain(2).unwrap();
        top.copy_without(&mut lower, link, copy.clone()).unwrap();
        let mut copy = open(&copy, Access::Write, base());
        support::assert_clean(&copy);
        assert_eq!(copy.size(), size as u64);
        assert!(read_all(&mut copy) == expected, "round {round}");
    }
}

#[test]
fn space_of_zeros_is_given_back() {
    let file = Memory::default();
    let mut image = Qcow2::create(file.clone(), 1 << 20, 12).unwrap();
    write(&mut image, 0, &[7; 1 << 20]).unwrap();
    write(&mut image, 4096, &[0; (1 << 20) - 4096]).unwrap();
    let compact = Memory::default();
    image.copy_compact(compact.clone()).unwrap();
    // The header, four tables for places and counts, and one with contents
    assert_eq!(compact.size().unwrap(), 6 * 4096);
}

#[test]
fn unsuitable_images_are_not_merged() {
    let base = Memory::new(vec![1; 10_000]);
    let raw = |file: &Memory| Raw::open(file.clone(), Access::Write).unwrap();
    let file = Memory::default();
    let mut alone = Qcow2::create(file.clone(), 10_000, 9).unwrap();
    assert!(matches!(alone.detach(), Err(Error::BaseUnexpected)));
    let opened = Qcow2::open(file, Access::Read).unwrap();
    let result = opened.merge_into(&mut raw(&base));
    assert!(matches!(result, Err(Error::BaseUnexpected)));

    // The base got larger after it was linked, against the rules.
    let file = Memory::default();
    let raw_name = BaseName::new("base", BaseFormat::Raw);
    Qcow2::create_linked(file.clone(), &raw_name, Box::new(raw(&base)), 9).unwrap();
    base.set_size(20_000).unwrap();
    let opened = Qcow2::open(file.clone(), Access::Read).unwrap();
    let result = opened.merge_into(&mut raw(&base));
    assert!(matches!(result, Err(Error::Smaller)));
    let mut image = open(&file, Access::Read, Some(Box::new(raw(&base))));
    assert!(matches!(image.detach(), Err(Error::ReadOnly)));
}
