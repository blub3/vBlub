//! B-trees of HFS and HFS Plus (Technical Note TN1150, "B-Trees")

use super::{
    Halt, Look,
    bytes::{Bits, half, word},
    finding::{FindingKind, Tree},
    space::{Fork, Space},
};
use std::cmp::Ordering;

/// Bytes at the start of each node
const DESCRIPTOR: usize = 14;
/// The deepest tree that is possible; a damaged header could say anything.
const MAX_DEPTH: u16 = 16;

/// Each node of a real tree has more than one file.
const MAX_NODES: u32 = 1 << 26;

const LEAF: u8 = 0xff;
const INDEX: u8 = 0;
const HEADER: u8 = 1;
const MAP: u8 = 2;

pub struct Kind {
    pub tree: Tree,
    /// Keys start with two bytes for their length instead of one.
    pub is_plus: bool,
    /// Keys in index nodes are as long as they say.
    pub variable: bool,
    /// None if the order is not certain
    pub compare: fn(&[u8], &[u8]) -> Option<Ordering>,
}

/// One record: its key, starting with the length, its data and their place
pub struct Record<'a> {
    pub key: &'a [u8],
    pub data: &'a [u8],
    pub at: u64,
}

/// A node whose offsets are possible
struct Node {
    bytes: Vec<u8>,
    at: u64,
    /// One more than there are records: the last one is for the free space.
    offsets: Vec<usize>,
}

impl Node {
    fn next(&self) -> u32 {
        word(&self.bytes, 0)
    }

    fn previous(&self) -> u32 {
        word(&self.bytes, 4)
    }

    fn kind(&self) -> u8 {
        self.bytes[8]
    }

    fn height(&self) -> u8 {
        self.bytes[9]
    }

    fn records(&self) -> usize {
        self.offsets.len() - 1
    }

    fn record(&self, n: usize) -> &[u8] {
        &self.bytes[self.offsets[n]..self.offsets[n + 1]]
    }
}

struct Header {
    depth: u16,
    root: u32,
    leaf_records: u32,
    first_leaf: u32,
    last_leaf: u32,
    node_bytes: usize,
    max_key: usize,
    nodes: u32,
    free_nodes: u32,
}

pub struct Walk<'a> {
    pub space: &'a Space,
    pub fork: &'a Fork,
    pub kind: Kind,
}

/// What the nodes of one level have told so far
#[derive(Default)]
struct Level {
    /// The node that was listed last
    last: Option<Listed>,
    last_key: Option<Vec<u8>>,
}

struct Listed {
    number: u32,
    /// Its links, unless something was wrong with it already
    links: Option<Links>,
}

struct Links {
    next: u32,
    at: u64,
}

/// A walk that is under way. It keeps one node for each level, because a tree can
/// list more than there is memory for.
struct Progress<'a> {
    header: Header,
    place: u64,
    action: &'a mut dyn FnMut(&mut Look, Record),
    /// By height, with the leaves first
    levels: Vec<Level>,
    first_leaf: Option<u32>,
    used: Bits,
    entries: u64,
    complete: bool,
}

impl Walk<'_> {
    /// Goes through the whole tree and calls `action` for each record of its
    /// leaves. The result says whether all of them were there.
    pub fn run(
        &self,
        look: &mut Look,
        action: &mut dyn FnMut(&mut Look, Record),
    ) -> Result<bool, Halt> {
        let tree = self.kind.tree;
        let place = self.space.place(self.fork, 0).unwrap_or(self.space.start);
        let Some((header, first)) = self.header(look)? else {
            look.found(FindingKind::TreeHeader(tree), place);
            return Ok(false);
        };
        let mut used = Bits::new(header.nodes.into());
        used.set(0);
        let mut progress = Progress {
            place,
            action,
            levels: (0..header.depth).map(|_| Level::default()).collect(),
            first_leaf: None,
            used,
            entries: 0,
            complete: true,
            header,
        };
        if progress.header.depth > 0 {
            let (root, depth) = (progress.header.root, progress.header.depth);
            self.visit(look, &mut progress, root, None, depth)?;
        }
        for height in 1..=progress.header.depth {
            // Nothing follows the last node of a level.
            self.follow(look, &mut progress, height, 0);
        }
        let Progress {
            header,
            levels,
            first_leaf,
            mut used,
            entries,
            complete,
            ..
        } = progress;
        let last_leaf = levels.first().and_then(|level| level.last.as_ref());
        if let (Some(first), Some(last)) = (first_leaf, last_leaf)
            && (first, last.number) != (header.first_leaf, header.last_leaf)
        {
            look.found(FindingKind::TreeHeader(tree), place);
        }
        if complete && entries != u64::from(header.leaf_records) {
            look.found(FindingKind::TreeCount(tree), place);
        }
        self.compare_map(look, &header, first, &mut used, complete, place)?;
        Ok(complete)
    }

    /// The node listed before, on the same level, has to name this one as the next.
    fn follow(&self, look: &mut Look, progress: &mut Progress, height: u16, number: u32) {
        let last = progress.levels[usize::from(height) - 1].last.as_mut();
        if let Some(links) = last.and_then(|last| last.links.take())
            && links.next != number
        {
            look.found(FindingKind::TreeLinks(self.kind.tree), links.at);
        }
    }

    /// Looks at a node and all below it. `start` is the key that it is listed with.
    fn visit(
        &self,
        look: &mut Look,
        progress: &mut Progress,
        number: u32,
        start: Option<&[u8]>,
        height: u16,
    ) -> Result<(), Halt> {
        let tree = self.kind.tree;
        let is_leaf = height == 1;
        self.follow(look, progress, height, number);
        if is_leaf {
            progress.first_leaf.get_or_insert(number);
        }
        let listed = Listed {
            number,
            links: None,
        };
        let level = &mut progress.levels[usize::from(height) - 1];
        let previous = level.last.replace(listed).map_or(0, |last| last.number);

        if number >= progress.header.nodes || progress.used.get(number.into()) {
            look.found(FindingKind::TreeLinks(tree), progress.place);
            progress.complete = false;
            return Ok(());
        }
        progress.used.set(number.into());
        let kind = if is_leaf { LEAF } else { INDEX };
        let node = self.node(look, progress.header.node_bytes, number)?;
        let node = node.filter(|node| {
            let is_right = node.kind() == kind && u16::from(node.height()) == height;
            is_right && node.records() > 0
        });
        let Some(node) = node else {
            look.found(
                FindingKind::TreeNode(tree),
                self.at(&progress.header, number),
            );
            progress.complete = false;
            return Ok(());
        };
        if node.previous() == previous {
            let links = Links {
                next: node.next(),
                at: node.at,
            };
            let last = progress.levels[usize::from(height) - 1].last.as_mut();
            last.expect("this one").links = Some(links);
        } else {
            look.found(FindingKind::TreeLinks(tree), node.at);
        }

        let mut in_order = true;
        for n in 0..node.records() {
            let record = node.record(n);
            let at = node.at + node.offsets[n] as u64;
            let Some((key, data)) = self.split(&progress.header, record, is_leaf) else {
                look.found(FindingKind::TreeNode(tree), at);
                progress.complete = false;
                continue;
            };
            if n == 0
                && let Some(start) = start
            {
                in_order &= (self.kind.compare)(start, key) != Some(Ordering::Greater);
            }
            let last_key = &mut progress.levels[usize::from(height) - 1].last_key;
            if let Some(last) = last_key {
                let order = (self.kind.compare)(last, key);
                in_order &= matches!(order, None | Some(Ordering::Less));
            }
            *last_key = Some(key.to_vec());
            if is_leaf {
                progress.entries += 1;
                let at = at + (record.len() - data.len()) as u64;
                (progress.action)(look, Record { key, data, at });
            } else if data.len() >= 4 {
                self.visit(look, progress, word(data, 0), Some(key), height - 1)?;
            } else {
                look.found(FindingKind::TreeNode(tree), at);
                progress.complete = false;
            }
        }
        if !in_order {
            look.found(FindingKind::TreeOrder(tree), node.at);
        }
        Ok(())
    }

    fn at(&self, header: &Header, number: u32) -> u64 {
        let offset = u64::from(number) * header.node_bytes as u64;
        let place = self.space.place(self.fork, offset);
        place.unwrap_or(self.space.start)
    }

    fn header(&self, look: &mut Look) -> Result<Option<(Header, Node)>, Halt> {
        let mut start = [0; DESCRIPTOR + 30];
        if !self.space.read(look, self.fork, 0, &mut start)? {
            return Ok(None);
        }
        let record = &start[DESCRIPTOR..];
        let header = Header {
            depth: half(record, 0),
            root: word(record, 2),
            leaf_records: word(record, 6),
            first_leaf: word(record, 10),
            last_leaf: word(record, 14),
            node_bytes: half(record, 18).into(),
            max_key: half(record, 20).into(),
            nodes: word(record, 22),
            free_nodes: word(record, 26),
        };
        let is_possible = header.node_bytes.is_power_of_two()
            && header.node_bytes >= 512
            && (1..=MAX_NODES).contains(&header.nodes)
            && u64::from(header.nodes) == self.fork.size / header.node_bytes as u64
            && header.depth <= MAX_DEPTH
            && header.max_key < header.node_bytes / 2
            && (header.depth == 0) == (header.root == 0)
            && (header.depth > 0 || header.leaf_records == 0);
        if !is_possible {
            return Ok(None);
        }
        let node = self.node(look, header.node_bytes, 0)?;
        let node = node.filter(|node| node.kind() == HEADER && node.records() == 3);
        Ok(node.map(|node| (header, node)))
    }

    fn node(&self, look: &mut Look, bytes: usize, number: u32) -> Result<Option<Node>, Halt> {
        look.step(bytes as u64)?;
        let offset = u64::from(number) * bytes as u64;
        let mut data = vec![0; bytes];
        if !self.space.read(look, self.fork, offset, &mut data)? {
            return Ok(None);
        }
        let records = usize::from(half(&data, 10));
        if records >= (bytes - DESCRIPTOR) / 2 {
            return Ok(None);
        }
        let offsets = (0..=records).map(|n| half(&data, bytes - 2 * (n + 1)).into());
        let offsets: Vec<usize> = offsets.collect();
        let is_possible = offsets[0] == DESCRIPTOR
            && offsets.is_sorted_by(|a, b| a < b)
            && offsets.iter().all(|offset| offset.is_multiple_of(2))
            && offsets[records] <= bytes - 2 * (records + 1);
        Ok(is_possible.then(|| Node {
            bytes: data,
            at: self.space.place(self.fork, offset).unwrap_or(0),
            offsets,
        }))
    }

    /// The key and the data of a record
    fn split<'a>(
        &self,
        header: &Header,
        record: &'a [u8],
        is_leaf: bool,
    ) -> Option<(&'a [u8], &'a [u8])> {
        let (field, says) = if self.kind.is_plus {
            (2, usize::from(half(record, 0)))
        } else {
            (1, usize::from(record[0]))
        };
        let is_fixed = !is_leaf && !self.kind.variable;
        if says == 0 || says > header.max_key || is_fixed && says != header.max_key {
            return None;
        }
        // Data start at even places.
        let end = field + says;
        let data = record.get(end.next_multiple_of(2)..)?;
        Some((&record[..end], data))
    }

    /// Compares which nodes are in use with which are marked so.
    fn compare_map(
        &self,
        look: &mut Look,
        header: &Header,
        first: Node,
        used: &mut Bits,
        complete: bool,
        place: u64,
    ) -> Result<(), Halt> {
        let tree = self.kind.tree;
        let mut map = first.record(2).to_vec();
        let mut next = first.next();
        while next != 0 {
            if next >= header.nodes || used.get(next.into()) {
                look.found(FindingKind::TreeLinks(tree), place);
                return Ok(());
            }
            used.set(next.into());
            let node = self.node(look, header.node_bytes, next)?;
            let node = node.filter(|node| node.kind() == MAP && node.records() == 1);
            let Some(node) = node else {
                look.found(FindingKind::TreeNode(tree), self.at(header, next));
                return Ok(());
            };
            map.extend(node.record(0));
            next = node.next();
        }
        if !complete {
            // Nobody knows what the missing parts use.
            return Ok(());
        }
        let nodes = u64::from(header.nodes);
        let marked = Bits::from_disk(&map, nodes);
        // Marks behind the last node would count when the tree grows.
        let all = map.len() as u64 * 8;
        let wrong = all < nodes
            || Bits::from_disk(&map, all).count() != marked.count()
            || (0..nodes).any(|node| marked.get(node) != used.get(node));
        if wrong {
            look.found(FindingKind::TreeMap(tree), place);
        } else if nodes - used.count() != u64::from(header.free_nodes) {
            look.found(FindingKind::TreeHeader(tree), place);
        }
        Ok(())
    }
}
