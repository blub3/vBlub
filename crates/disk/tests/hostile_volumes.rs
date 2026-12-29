//! What a guest writes onto its disk to harm the manager, which looks at disks outside
//! of any sandbox. Only for Linux, which says how much memory a process needed.
#![cfg(target_os = "linux")]

use std::{
    env,
    fs::{self, File},
    os::unix::fs::FileExt,
    process,
    sync::{Mutex, PoisonError},
};
use vblub_disk::{Access, Raw, look};

const HEADER: u64 = 1024;
const MB: u64 = 1 << 20;

/// The most memory that this process had since [`forget_most_memory`], in MB
fn most_memory() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let number = line.unwrap().split_whitespace().nth(1).unwrap();
    number.parse::<u64>().unwrap() / 1024
}

fn forget_most_memory() {
    fs::write("/proc/self/clear_refs", "5").unwrap();
}

fn word(file: &File, at: u64, value: u32) {
    file.write_all_at(&value.to_be_bytes(), at).unwrap();
}

/// A volume that was closed, without a journal
fn volume(file: &File, at: u64, block_bytes: u32, blocks: u32) {
    let at = at + HEADER;
    file.write_all_at(b"H+", at).unwrap();
    word(file, at + 4, 1 << 8);
    word(file, at + 40, block_bytes);
    word(file, at + 44, blocks);
}

/// The first 8 places of a fork
fn fork(file: &File, at: u64, bytes: u64, extents: &[(u32, u32)]) {
    file.write_all_at(&bytes.to_be_bytes(), at).unwrap();
    word(file, at + 12, extents.iter().map(|(_, count)| count).sum());
    for (n, (first, count)) in (0..).zip(extents) {
        word(file, at + 16 + 8 * n, *first);
        word(file, at + 20 + 8 * n, *count);
    }
}

/// Lets the program look at the disk, and returns how many MB it needed for that.
fn memory_for(name: &str, size: u64, fill: impl FnOnce(&File)) -> u64 {
    // The number is for the whole process.
    static ALONE: Mutex<()> = Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let path = env::temp_dir().join(format!("vblub-{name}-{}", process::id()));
    let mut options = File::options();
    let file = options.read(true).write(true).create_new(true).open(&path);
    let file = file.unwrap();
    // It is gone when the test ends, however that happens.
    fs::remove_file(&path).unwrap();
    file.set_len(size).unwrap();
    fill(&file);
    forget_most_memory();
    let before = most_memory();
    let mut disk = Raw::open(file, Access::Read).unwrap();
    let contents = look(&mut disk, &mut |_, _| true).unwrap().unwrap();
    assert!(!contents.is_clean());
    most_memory() - before
}

/// Every second block is free, and many partitions have the same volume.
#[test]
fn free_space_is_not_listed_without_limit() {
    const BLOCKS: u32 = 1 << 21;
    const START: u64 = MB;
    let size = START + u64::from(BLOCKS) * 512;
    let mut needed = vec![];
    for partitions in [1, 32] {
        needed.push(memory_for("free-space", size, |file| {
            for n in 1..=partitions {
                let at = u64::from(n) * 512;
                file.write_all_at(b"PM", at).unwrap();
                word(file, at + 4, partitions);
                word(file, at + 8, (START / 512) as u32);
                word(file, at + 12, BLOCKS);
                file.write_all_at(b"Apple_HFS", at + 48).unwrap();
            }
            volume(file, START, 512, BLOCKS);
            let bitmap = (1000, BLOCKS / 8 / 512);
            let bytes = u64::from(BLOCKS / 8);
            fork(file, START + HEADER + 112, bytes, &[bitmap]);
            let place = START + 1000 * 512;
            file.write_all_at(&vec![0x55; bytes as usize], place)
                .unwrap();
        }));
    }
    eprintln!("a volume of 1 GB in 1 and in 32 partitions: {needed:?} MB");
    assert!(needed[1] < 200);
}

/// Different parts of a tree are at the same place of the disk.
#[test]
fn trees_do_not_grow_in_memory() {
    const NODE: u64 = 1 << 15;
    const SAME: u64 = 146;
    const NODES: u64 = 2 + 7 * SAME;
    let node = |kind: u8, height: u8, records: &[Vec<u8>]| {
        let mut node = vec![0; NODE as usize];
        (node[8], node[9]) = (kind, height);
        node[10..12].copy_from_slice(&(records.len() as u16).to_be_bytes());
        let mut at = 14;
        for n in 0..=records.len() {
            let place = node.len() - 2 * (n + 1);
            node[place..place + 2].copy_from_slice(&(at as u16).to_be_bytes());
            if let Some(record) = records.get(n) {
                node[at..at + record.len()].copy_from_slice(record);
                at += record.len();
            }
        }
        node
    };
    // A key of one byte, and the number of a node
    let entry = |number: u64| [&[0, 1, 0, 0][..], &(number as u32).to_be_bytes()].concat();
    let needed = memory_for("tree", 64 * MB, |file| {
        volume(file, 0, 4096, 16 << 10);
        let bitmap = (100, 1);
        fork(file, HEADER + 112, 4096, &[bitmap]);
        let mut extents = vec![(1000, 16)];
        extents.extend([(2000, 8 * SAME as u32); 7]);
        fork(file, HEADER + 192, NODES * NODE, &extents);

        let mut header = vec![0; 106];
        header[..2].copy_from_slice(&3u16.to_be_bytes());
        header[2..6].copy_from_slice(&1u32.to_be_bytes());
        header[18..20].copy_from_slice(&(NODE as u16).to_be_bytes());
        header[20..22].copy_from_slice(&1u16.to_be_bytes());
        header[22..26].copy_from_slice(&(NODES as u32).to_be_bytes());
        let first = node(1, 0, &[header, vec![0; 128], vec![0; 256]]);
        file.write_all_at(&first, 1000 * 4096).unwrap();
        let below: Vec<_> = (2..NODES).map(entry).collect();
        let root = node(0, 3, &below);
        file.write_all_at(&root, 1008 * 4096).unwrap();
        let same = node(0, 2, &vec![entry(0); 3270]);
        for n in 0..SAME {
            file.write_all_at(&same, 2000 * 4096 + n * NODE).unwrap();
        }
    });
    eprintln!("5 MB of a tree on a disk of 64 MB: {needed} MB");
    assert!(needed < 64);
}
