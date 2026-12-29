//! A small image must not make a look take all memory. Alone in this file, because it
//! measures its whole process.
#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
};
use vblub_disk::{VolumeState, look};

/// Of a block, and of a node of the trees
const SIZE: usize = 32768;
/// So many records with a short key and the number of a node fit into one node.
const RECORDS: usize = 3270;
/// The node of the catalog that is there again and again
const AGAIN: u32 = 6;

/// A disk whose first blocks are there. The rest is empty, as in an image that has
/// only what was written.
struct Disk {
    bytes: Vec<u8>,
    size: u64,
    at: u64,
}

impl Read for Disk {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let count = data.len().min((self.size - self.at) as usize);
        for (byte, at) in data[..count].iter_mut().zip(self.at as usize..) {
            *byte = self.bytes.get(at).copied().unwrap_or(0);
        }
        self.at += count as u64;
        Ok(count)
    }
}

impl Seek for Disk {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::End(more) => self.size.checked_add_signed(more).unwrap(),
            SeekFrom::Current(more) => self.at.checked_add_signed(more).unwrap(),
        };
        Ok(self.at)
    }
}

fn put16(bytes: &mut [u8], at: usize, value: usize) {
    bytes[at..at + 2].copy_from_slice(&u16::try_from(value).unwrap().to_be_bytes());
}

fn put32(bytes: &mut [u8], at: usize, value: usize) {
    bytes[at..at + 4].copy_from_slice(&u32::try_from(value).unwrap().to_be_bytes());
}

/// A node of a tree
fn node(kind: u8, height: u8, records: &[Vec<u8>]) -> Vec<u8> {
    let mut node = vec![0; SIZE];
    (node[8], node[9]) = (kind, height);
    put16(&mut node, 10, records.len());
    let mut at = 14;
    for (n, record) in records.iter().enumerate() {
        put16(&mut node, SIZE - 2 * (n + 1), at);
        node[at..at + record.len()].copy_from_slice(record);
        at += record.len();
    }
    put16(&mut node, SIZE - 2 * (records.len() + 1), at);
    node
}

/// The first node of a tree, whose root is node 1
fn first(depth: usize, nodes: usize) -> Vec<u8> {
    let mut header = vec![0; 106];
    put16(&mut header, 0, depth);
    put32(&mut header, 2, 1);
    put16(&mut header, 18, SIZE);
    put16(&mut header, 20, 516);
    put32(&mut header, 22, nodes);
    node(1, 0, &[header, vec![0; 128], vec![0; 64]])
}

fn index(height: u8, numbers: impl Iterator<Item = usize>) -> Vec<u8> {
    let record = |number: usize| {
        let mut record = vec![0, 2, 0, 0, 0, 0, 0, 0];
        put32(&mut record, 4, number);
        record
    };
    node(0, height, &numbers.map(record).collect::<Vec<_>>())
}

/// A volume in seven blocks. Its list of files says that it has thousands of nodes, and
/// all but two of them are in the same place.
fn disk() -> Disk {
    let nodes = RECORDS + 2;
    let blocks = nodes + 8;
    let mut start = vec![0; SIZE];
    let header = &mut start[1024..];
    header[..2].copy_from_slice(b"H+");
    put32(header, 4, 1 << 8);
    put32(header, 40, SIZE);
    put32(header, 44, blocks);
    let mut fork = |at: usize, blocks: usize, extents: &[(u32, u32)]| {
        put32(header, at + 4, blocks * SIZE);
        put32(header, at + 12, blocks);
        for (n, (first, count)) in extents.iter().enumerate() {
            put32(header, at + 16 + 8 * n, *first as usize);
            put32(header, at + 20 + 8 * n, *count as usize);
        }
    };
    fork(112, 1, &[(1, 1)]);
    fork(192, 2, &[(2, 2)]);
    let same = (AGAIN, 1);
    fork(
        272,
        nodes,
        &[(4, 2), same, same, same, same, same, same, same],
    );

    let more = (9..nodes).step_by(8).map(|first| {
        let mut record = vec![0; 76];
        put16(&mut record, 0, 10);
        put32(&mut record, 4, 4);
        put32(&mut record, 8, first);
        for n in 0..8.min(nodes - first) {
            put32(&mut record, 12 + 8 * n, AGAIN as usize);
            put32(&mut record, 16 + 8 * n, 1);
        }
        record
    });
    let parts = [
        start,
        vec![0; SIZE],
        first(1, 2),
        node(0xff, 1, &more.collect::<Vec<_>>()),
        first(3, nodes),
        index(3, 2..nodes),
        index(2, 0..RECORDS),
    ];
    Disk {
        bytes: parts.concat(),
        size: (blocks * SIZE) as u64,
        at: 0,
    }
}

/// The most memory that this process ever had, in MB
fn most() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let words = line.unwrap().split_whitespace().nth(1);
    words.unwrap().parse::<u64>().unwrap() / 1024
}

#[test]
fn a_small_image_takes_little_memory() {
    let mut disk = disk();
    let written = disk.bytes.len() / 1024;
    let before = most();
    let contents = look(&mut disk, &mut |_, _| true).unwrap().unwrap();
    assert_eq!(contents.volumes[0].state, VolumeState::Damaged);
    let more = most() - before;
    assert!(
        more < 64,
        "{written} KB of an image took {more} MB of memory"
    );
}
