//! Makes small volumes in the formats HFS Plus and HFS, with some files.

use std::ops::Range;

/// 40 files in a folder, enough for several nodes and an index
pub const FILES: usize = 40;
/// The number of the first file; the folder has the one before.
pub const FIRST: u32 = 17;
const FOLDER: u32 = 16;

/// A disk with a partition map and one volume. The places are on the disk.
pub struct Made {
    pub bytes: Vec<u8>,
    pub volume: usize,
    pub header: usize,
    pub copy: usize,
    pub bitmap: usize,
    pub extents: Range<usize>,
    pub catalog: Range<usize>,
    pub attributes: Range<usize>,
    /// Where the first block is, the size of a block and their number
    pub start: usize,
    pub block: usize,
    pub blocks: usize,
    /// The first block that no file uses, up to the last ones
    pub free: usize,
    pub node: usize,
}

fn put(bytes: &mut [u8], at: usize, data: &[u8]) {
    bytes[at..at + data.len()].copy_from_slice(data);
}

pub fn put32(bytes: &mut [u8], at: usize, number: u32) {
    put(bytes, at, &number.to_be_bytes());
}

pub fn put16(bytes: &mut [u8], at: usize, number: u16) {
    put(bytes, at, &number.to_be_bytes());
}

pub fn get32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

struct Shape {
    node: usize,
    max_key: u16,
    variable: bool,
    is_plus: bool,
}

fn node(kind: i8, height: u8, links: [u32; 2], records: &[Vec<u8>], bytes: usize) -> Vec<u8> {
    let mut node = vec![0; bytes];
    put32(&mut node, 0, links[0]);
    put32(&mut node, 4, links[1]);
    node[8] = kind as u8;
    node[9] = height;
    put16(&mut node, 10, records.len() as u16);
    let mut at = 14;
    for (n, record) in records.iter().enumerate() {
        put16(&mut node, bytes - 2 * (n + 1), at as u16);
        put(&mut node, at, record);
        at += record.len();
    }
    put16(&mut node, bytes - 2 * (records.len() + 1), at as u16);
    node
}

/// A tree with one or two free nodes at its end, so that their number is even. The leaves are the nodes from 1 on,
/// and then come the levels above them.
fn tree(shape: &Shape, records: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let join = |key: &[u8], data: &[u8]| {
        let mut record = key.to_vec();
        record.resize(record.len().next_multiple_of(2), 0);
        record.extend(data);
        record.resize(record.len().next_multiple_of(2), 0);
        record
    };
    let mut nodes: Vec<Vec<u8>> = vec![vec![]];
    let mut level: Vec<(Vec<u8>, Vec<u8>)> = records.to_vec();
    let (mut depth, mut root) = (0, 0);
    let mut ends = (0, 0);
    while !level.is_empty() {
        depth += 1;
        let mut groups: Vec<Vec<Vec<u8>>> = vec![vec![]];
        let mut keys = vec![];
        let mut room = 0;
        for (key, data) in &level {
            let mut key = key.clone();
            if depth > 1 && !shape.variable {
                key.resize(
                    usize::from(shape.max_key) + if shape.is_plus { 2 } else { 1 },
                    0,
                );
                if !shape.is_plus {
                    key[0] = shape.max_key as u8;
                }
            }
            let record = join(&key, data);
            if room < record.len() + 2 {
                room = shape.node - 14 - 2;
                if !groups[0].is_empty() {
                    groups.push(vec![]);
                }
                keys.push(key);
            }
            room -= record.len() + 2;
            groups.last_mut().unwrap().push(record);
        }
        let first = nodes.len();
        let last = first + groups.len() - 1;
        if depth == 1 {
            ends = (first as u32, last as u32);
        }
        level = vec![];
        for (n, (group, key)) in groups.iter().zip(keys).enumerate() {
            let number = first + n;
            let next = if number < last { number + 1 } else { 0 };
            let previous = if n > 0 { number - 1 } else { 0 };
            let kind = if depth == 1 { -1 } else { 0 };
            let links = [next as u32, previous as u32];
            nodes.push(node(kind, depth, links, group, shape.node));
            level.push((key, (number as u32).to_be_bytes().to_vec()));
        }
        if groups.len() == 1 {
            root = first as u32;
            break;
        }
    }
    let used = nodes.len();
    let all = (used + 1).next_multiple_of(2);
    let mut header = vec![0; 106];
    put16(&mut header, 0, depth.into());
    put32(&mut header, 2, root);
    put32(&mut header, 6, records.len() as u32);
    put32(&mut header, 10, ends.0);
    put32(&mut header, 14, ends.1);
    put16(&mut header, 18, shape.node as u16);
    put16(&mut header, 20, shape.max_key);
    put32(&mut header, 22, all as u32);
    put32(&mut header, 26, (all - used) as u32);
    let mut map = vec![0; shape.node - 14 - 106 - 128 - 8];
    for n in 0..used {
        map[n / 8] |= 0x80 >> (n % 8);
    }
    nodes[0] = node(1, 0, [0, 0], &[header, vec![0; 128], map], shape.node);
    nodes.resize(all, vec![0; shape.node]);
    nodes.concat()
}

fn key(is_plus: bool, parent: u32, name: &str) -> Vec<u8> {
    let mut key = vec![];
    if is_plus {
        key.extend((6 + 2 * name.len() as u16).to_be_bytes());
        key.extend(parent.to_be_bytes());
        key.extend((name.len() as u16).to_be_bytes());
        key.extend(name.bytes().flat_map(|letter| [0, letter]));
    } else {
        key.extend([6 + name.len() as u8, 0]);
        key.extend(parent.to_be_bytes());
        key.push(name.len() as u8);
        key.extend(name.bytes());
    }
    key
}

/// The places of the blocks of a disk with a map. `finish` marks them.
struct Blocks {
    block: usize,
    next: usize,
}

impl Blocks {
    fn take(&mut self, count: usize) -> usize {
        let first = self.next;
        self.next += count;
        first
    }
}

fn plus_fork(size: usize, block: usize, extents: &[(usize, usize)]) -> Vec<u8> {
    let mut fork = vec![0; 80];
    put(&mut fork, 0, &(size as u64).to_be_bytes());
    put32(&mut fork, 12, size.div_ceil(block) as u32);
    for (n, (first, count)) in extents.iter().take(8).enumerate() {
        put32(&mut fork, 16 + 8 * n, *first as u32);
        put32(&mut fork, 20 + 8 * n, *count as u32);
    }
    fork
}

fn name(n: usize) -> String {
    format!(
        "{} {n:02}",
        if n.is_multiple_of(2) { "file" } else { "FILE" }
    )
}

/// Map, volume of so many bytes, and some free sectors
fn disk(volume_bytes: usize) -> (Vec<u8>, usize) {
    let volume = 64 * 512;
    let mut bytes = vec![0; volume + volume_bytes + 16 * 512];
    put(&mut bytes, 0, b"ER");
    put16(&mut bytes, 2, 512);
    let parts = [
        ("Apple", "Apple_partition_map", 1, 63),
        ("a disk", "Apple_HFS", 64, volume_bytes / 512),
        ("", "Apple_Free", 64 + volume_bytes / 512, 16),
    ];
    for (n, (name, kind, first, count)) in parts.into_iter().enumerate() {
        let at = 512 * (n + 1);
        put(&mut bytes, at, b"PM");
        put32(&mut bytes, at + 4, 3);
        put32(&mut bytes, at + 8, first as u32);
        put32(&mut bytes, at + 12, count as u32);
        put(&mut bytes, at + 16, name.as_bytes());
        put(&mut bytes, at + 48, kind.as_bytes());
    }
    (bytes, volume)
}

pub fn plus() -> Made {
    const BLOCK: usize = 1024;
    const NODE: usize = 4096;
    const BLOCKS: usize = 512;
    let (mut bytes, volume) = disk(BLOCK * BLOCKS);
    let mut blocks = Blocks {
        block: BLOCK,
        next: 2,
    };
    let bitmap = blocks.take(1);

    // Files have two blocks, but the first one has ten pieces.
    let mut catalog = vec![];
    let folder = |number: u32, things: u32| {
        let mut data = vec![0; 88];
        put16(&mut data, 0, 1);
        put32(&mut data, 4, things);
        put32(&mut data, 8, number);
        data
    };
    let thread = |kind: u16, parent: u32, name: &str| {
        let mut data = kind.to_be_bytes().to_vec();
        data.extend([0; 2]);
        data.extend(parent.to_be_bytes());
        data.extend((name.len() as u16).to_be_bytes());
        data.extend(name.bytes().flat_map(|letter| [0, letter]));
        data
    };
    catalog.push((key(true, 1, "Volume"), folder(2, 1)));
    catalog.push((key(true, 2, ""), thread(3, 1, "Volume")));
    catalog.push((key(true, 2, "a folder"), folder(FOLDER, FILES as u32)));
    catalog.push((key(true, FOLDER, ""), thread(3, 2, "a folder")));
    let mut more = vec![];
    for n in 0..FILES {
        let mut data = vec![0; 248];
        put16(&mut data, 0, 2);
        put32(&mut data, 8, FIRST + n as u32);
        if n == 0 {
            // It has attributes.
            put16(&mut data, 2, 4);
        }
        let fork = if n == 0 {
            let pieces: Vec<_> = (0..10).map(|_| (blocks.take(2), 1)).collect();
            let mut rest = vec![0; 64];
            for (n, (first, count)) in pieces[8..].iter().enumerate() {
                put32(&mut rest, 8 * n, *first as u32);
                put32(&mut rest, 8 * n + 4, *count as u32);
            }
            let mut key = vec![0, 10, 0, 0];
            key.extend(FIRST.to_be_bytes());
            key.extend(8u32.to_be_bytes());
            more.push((key, rest));
            plus_fork(10 * BLOCK - 5, BLOCK, &pieces)
        } else {
            plus_fork(BLOCK + 1, BLOCK, &[(blocks.take(2), 2)])
        };
        put(&mut data, 88, &fork);
        catalog.push((key(true, FOLDER, &name(n)), data));
    }
    for n in 0..FILES {
        let number = FIRST + n as u32;
        catalog.push((key(true, number, ""), thread(4, FOLDER, &name(n))));
    }

    // One attribute within the tree, and one with a block of its own
    let attribute = |file: u32, name: &str| {
        let mut key = (12 + 2 * name.len() as u16).to_be_bytes().to_vec();
        key.extend([0; 2]);
        key.extend(file.to_be_bytes());
        key.extend([0; 4]);
        key.extend((name.len() as u16).to_be_bytes());
        key.extend(name.bytes().flat_map(|letter| [0, letter]));
        key
    };
    let mut within = vec![0; 20];
    put32(&mut within, 0, 0x10);
    put32(&mut within, 12, 4);
    let mut outside = vec![0; 8];
    put32(&mut outside, 0, 0x20);
    outside.extend(plus_fork(700, BLOCK, &[(blocks.take(1), 1)]));
    let attributes = [
        (attribute(FIRST, "one"), within),
        (attribute(FIRST, "two"), outside),
    ];

    let shape = |max_key, variable| Shape {
        node: NODE,
        max_key,
        variable,
        is_plus: true,
    };
    let mut store = |tree: Vec<u8>| {
        let first = blocks.take(tree.len().div_ceil(BLOCK));
        let at = volume + first * BLOCK;
        put(&mut bytes, at, &tree);
        let fork = plus_fork(tree.len(), BLOCK, &[(first, tree.len().div_ceil(BLOCK))]);
        (at..at + tree.len(), fork)
    };
    let (extents, extents_fork) = store(tree(&shape(10, false), &more));
    let (catalog, catalog_fork) = store(tree(&shape(516, true), &catalog));
    let (attributes, attributes_fork) = store(tree(&shape(266, true), &attributes));

    // The holes between the pieces of the first file are free.
    let free = blocks.next;
    let bitmap = volume + bitmap * blocks.block;
    let holes: Vec<usize> = (0..10).map(|n| 3 + 2 * n + 1).collect();
    let mut used = 0;
    for n in (0..free).chain([BLOCKS - 1]) {
        if !holes.contains(&n) {
            bytes[bitmap + n / 8] |= 0x80 >> (n % 8);
            used += 1;
        }
    }

    let header = volume + 1024;
    put(&mut bytes, header, b"H+");
    put16(&mut bytes, header + 2, 4);
    put32(&mut bytes, header + 4, 1 << 8);
    put(&mut bytes, header + 8, b"8.10");
    put32(&mut bytes, header + 16, 0xb000_0000);
    put32(&mut bytes, header + 32, FILES as u32);
    put32(&mut bytes, header + 36, 1);
    put32(&mut bytes, header + 40, BLOCK as u32);
    put32(&mut bytes, header + 44, BLOCKS as u32);
    put32(&mut bytes, header + 48, (BLOCKS - used) as u32);
    put32(&mut bytes, header + 64, FIRST + FILES as u32);
    // Names in Roman letters
    bytes[header + 79] = 1;
    let bitmap_fork = plus_fork(BLOCK, BLOCK, &[((bitmap - volume) / BLOCK, 1)]);
    put32(&mut bytes, header + 56, 4096);
    put32(&mut bytes, header + 60, 4096);
    let forks = [bitmap_fork, extents_fork, catalog_fork, attributes_fork];
    put(&mut bytes, header + 112, &forks.concat());
    for fork in [112, 192, 272, 352] {
        put32(&mut bytes, header + fork + 8, 4096);
    }
    let copy = volume + BLOCK * BLOCKS - 1024;
    bytes.copy_within(header..header + 512, copy);
    Made {
        bytes,
        volume,
        header,
        copy,
        bitmap,
        extents,
        catalog,
        attributes,
        start: volume,
        block: BLOCK,
        blocks: BLOCKS,
        free,
        node: NODE,
    }
}

fn old_extents(extents: &[(usize, usize)]) -> Vec<u8> {
    let mut bytes = vec![0; 12];
    for (n, (first, count)) in extents.iter().take(3).enumerate() {
        put16(&mut bytes, 4 * n, *first as u16);
        put16(&mut bytes, 4 * n + 2, *count as u16);
    }
    bytes
}

pub fn old() -> Made {
    const BLOCK: usize = 1024;
    const BLOCKS: usize = 500;
    // Boot blocks, header, bitmap; and the copy at the end
    let (mut bytes, volume) = disk(4 * 512 + BLOCK * BLOCKS + 2 * 512);
    let start = volume + 4 * 512;
    let mut blocks = Blocks {
        block: BLOCK,
        next: 0,
    };
    let folder = |number: u32, things: u16| {
        let mut data = vec![0; 70];
        data[0] = 1;
        put16(&mut data, 4, things);
        put32(&mut data, 6, number);
        data
    };
    let thread = |kind: u8, parent: u32, name: &str| {
        let mut data = vec![0; 46];
        data[0] = kind;
        put32(&mut data, 10, parent);
        data[14] = name.len() as u8;
        put(&mut data, 15, name.as_bytes());
        data
    };
    let mut catalog = vec![
        (key(false, 1, "Old"), folder(2, 1)),
        (key(false, 2, ""), thread(3, 1, "Old")),
        (key(false, 2, "a folder"), folder(FOLDER, FILES as u16)),
        (key(false, FOLDER, ""), thread(3, 2, "a folder")),
    ];
    let mut more = vec![];
    for n in 0..FILES {
        let mut data = vec![0; 102];
        data[0] = 2;
        // Every third one has a thread.
        data[2] = if n % 3 == 0 { 0x82 } else { 0x80 };
        put32(&mut data, 20, FIRST + n as u32);
        let (size, extents) = if n == 0 {
            let pieces: Vec<_> = (0..5).map(|_| (blocks.take(2), 1)).collect();
            let mut key = vec![7, 0xff];
            key.extend(FIRST.to_be_bytes());
            key.extend(3u16.to_be_bytes());
            more.push((key, old_extents(&pieces[3..])));
            (5 * BLOCK, old_extents(&pieces))
        } else {
            (2 * BLOCK, old_extents(&[(blocks.take(2), 2)]))
        };
        // The data of the first one are resources.
        let at = if n == 0 { (36, 86) } else { (26, 74) };
        put32(&mut data, at.0, size as u32 - 3);
        put32(&mut data, at.0 + 4, size as u32);
        put(&mut data, at.1, &extents);
        catalog.push((key(false, FOLDER, &name(n)), data));
    }
    for n in (0..FILES).step_by(3) {
        let number = FIRST + n as u32;
        catalog.push((key(false, number, ""), thread(4, FOLDER, &name(n))));
    }
    let shape = |max_key| Shape {
        node: 512,
        max_key,
        variable: false,
        is_plus: false,
    };
    let header = volume + 1024;
    let mut store = |tree: Vec<u8>, at: usize| {
        let count = tree.len().div_ceil(BLOCK);
        let first = blocks.take(count);
        let place = start + first * BLOCK;
        put(&mut bytes, place, &tree);
        put32(&mut bytes, header + at, (count * BLOCK) as u32);
        put(&mut bytes, header + at + 4, &old_extents(&[(first, count)]));
        place..place + tree.len()
    };
    let extents = store(tree(&shape(7), &more), 130);
    let catalog = store(tree(&shape(37), &catalog), 146);

    let free = blocks.next;
    let bitmap = volume + 3 * 512;
    let mut used = 0;
    for n in 0..free {
        if n >= 10 || n.is_multiple_of(2) {
            bytes[bitmap + n / 8] |= 0x80 >> (n % 8);
            used += 1;
        }
    }
    put(&mut bytes, header, b"BD");
    put32(&mut bytes, header + 2, 0xa000_0000);
    put16(&mut bytes, header + 10, 1 << 8);
    put16(&mut bytes, header + 14, 3);
    put16(&mut bytes, header + 18, BLOCKS as u16);
    put32(&mut bytes, header + 20, BLOCK as u32);
    for clump in [24, 74, 78] {
        put32(&mut bytes, header + clump, 4096);
    }
    put16(&mut bytes, header + 28, 4);
    put32(&mut bytes, header + 30, FIRST + FILES as u32);
    put16(&mut bytes, header + 34, (BLOCKS - used) as u16);
    put16(&mut bytes, header + 82, 1);
    put(&mut bytes, header + 36, b"\x03Old");
    put32(&mut bytes, header + 84, FILES as u32);
    put32(&mut bytes, header + 88, 1);
    let copy = start + BLOCK * BLOCKS;
    bytes.copy_within(header..header + 512, copy);
    Made {
        bytes,
        volume,
        header,
        copy,
        bitmap,
        extents,
        catalog,
        attributes: 0..0,
        start,
        block: blocks.block,
        blocks: BLOCKS,
        free,
        node: 512,
    }
}

impl Made {
    /// The place of a record of a tree, by the number of its node
    pub fn record(&self, tree: &Range<usize>, node: usize, record: usize) -> usize {
        let start = tree.start + node * self.node;
        let at = start + self.node - 2 * (record + 1);
        start + usize::from(u16::from_be_bytes([self.bytes[at], self.bytes[at + 1]]))
    }

    /// The place of the data of the entry of a file, by its number
    pub fn file(&self, number: u32) -> usize {
        let nodes = self.catalog.len() / self.node;
        for node in 1..nodes {
            let start = self.catalog.start + node * self.node;
            if self.bytes[start + 8] != 0xff {
                continue;
            }
            let count = u16::from_be_bytes([self.bytes[start + 10], self.bytes[start + 11]]);
            for n in 0..count.into() {
                let at = self.record(&self.catalog, node, n);
                let is_plus = self.node > 512;
                let (key, kind, name) = if is_plus {
                    let length = u16::from_be_bytes([self.bytes[at], self.bytes[at + 1]]);
                    (2 + usize::from(length), [0, 2], 8)
                } else {
                    (1 + usize::from(self.bytes[at]), [2, 0], 20)
                };
                let data = at + key.next_multiple_of(2);
                let kind_there = if is_plus {
                    [self.bytes[data], self.bytes[data + 1]]
                } else {
                    [self.bytes[data], 0]
                };
                if kind_there == kind && get32(&self.bytes, data + name) == number {
                    return data;
                }
            }
        }
        panic!("no file {number}");
    }
}
