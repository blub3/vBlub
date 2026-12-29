use super::tables::{Place, Tables};
use crate::{Error, Finding, FindingKind, Report, Result, Weight};
use std::collections::{HashMap, HashSet};

/// Longer files are refused. With the usual clusters, they have 8 TB. A file can
/// say that it is much longer than the space that it takes, and somebody could
/// make one only to fill the memory of whoever checks it.
const MAX_CLUSTERS: u64 = 1 << 27;

/// What is wrong with an image, in numbers of clusters
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Findings {
    /// Marked as used, but not used. They only waste space, and are normal if
    /// a program died while it wrote the image.
    pub leaked: u64,
    /// Used for two things, so that writing one destroys the other
    pub doubly_used: u64,
    /// Used, but not marked so: other programs would overwrite them.
    pub unprotected: u64,
    /// Entries of tables that lead nowhere
    pub invalid: u64,
}

impl Findings {
    /// Whether the image can be used without losing data
    pub fn is_sound(&self) -> bool {
        self.doubly_used == 0 && self.unprotected == 0 && self.invalid == 0
    }
}

/// What a look at the file of an image found
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layer {
    /// The size of the file
    pub file: u64,
    /// Bytes of the file that nothing uses
    pub wasted: u64,
    pub report: Report,
}

/// The first findings of an image, however many there are
struct Found {
    cluster_bytes: u64,
    /// More than are told, in no order
    first: Vec<(u64, FindingKind)>,
    /// Where the last one of each kind was
    last: HashMap<FindingKind, u64>,
    damage: u64,
    waste: u64,
}

impl Found {
    fn add(&mut self, kind: FindingKind, at: u64) {
        let last = self.last.insert(kind, at);
        // Clusters in a row are one finding.
        if kind != FindingKind::Entry && last == Some(at.wrapping_sub(self.cluster_bytes)) {
            return;
        }
        match weight(kind) {
            Weight::Damage => self.damage += 1,
            Weight::Waste => self.waste += 1,
        }
        self.first.push((at, kind));
        if self.first.len() as u64 > 16 * Report::LIMIT {
            self.sort();
        }
    }

    /// Only keeps what a report takes.
    fn sort(&mut self) {
        self.first.sort_by_key(|(at, _)| *at);
        let mut left = [Report::LIMIT; 2];
        self.first.retain(|(_, kind)| {
            let left = &mut left[usize::from(weight(*kind) == Weight::Waste)];
            let is_kept = *left > 0;
            *left -= u64::from(is_kept);
            is_kept
        });
    }

    fn report(mut self) -> Report {
        self.sort();
        let mut report = Report::default();
        for (at, kind) in self.first {
            let volume = None;
            report.add(Finding { kind, at, volume });
        }
        (report.damage, report.waste) = (self.damage, self.waste);
        report
    }
}

fn weight(kind: FindingKind) -> Weight {
    let (at, volume) = (0, None);
    Finding { kind, at, volume }.weight()
}

pub fn look(tables: &Tables) -> Result<Layer> {
    let cluster_bytes = tables.cluster_bytes() as u64;
    let mut found = Found {
        cluster_bytes,
        first: vec![],
        last: HashMap::new(),
        damage: 0,
        waste: 0,
    };
    let findings = check(tables, &mut |kind, at| found.add(kind, at))?;
    Ok(Layer {
        file: tables.storage.size()?,
        wasted: findings.leaked * cluster_bytes,
        report: found.report(),
    })
}

/// How often each cluster of the file is used. The system only gives memory for
/// the parts that are not zero.
struct Uses(Vec<u32>);

impl Uses {
    /// Compressed data may share a cluster, other things may not.
    const EXCLUSIVE: u32 = 1 << 31;

    fn add(&mut self, cluster: u64, exclusive: bool) {
        // Whoever read the tables has made sure that all places are in the file.
        if let Some(uses) = self.0.get_mut(cluster as usize) {
            if *uses & !Self::EXCLUSIVE < Self::EXCLUSIVE - 1 {
                *uses += 1;
            }
            if exclusive {
                *uses |= Self::EXCLUSIVE;
            }
        }
    }

    /// How often it is used, and whether something needs it for itself
    fn get(&self, cluster: u64) -> (u64, bool) {
        let uses = self.0.get(cluster as usize).copied().unwrap_or(0);
        let count = uses & !Self::EXCLUSIVE;
        (count.into(), uses & Self::EXCLUSIVE != 0)
    }
}

/// Calls `found` with what is wrong and where that is in the file.
pub fn check(tables: &Tables, found: &mut dyn FnMut(FindingKind, u64)) -> Result<Findings> {
    if tables.header.snapshots != 0 {
        return Err(Error::Unsupported("snapshots within the image"));
    }
    if tables.header.has_bitmaps {
        return Err(Error::Unsupported("bitmaps"));
    }
    let bits = tables.header.cluster_bits;
    let mut findings = Findings::default();
    let clusters = tables.file_clusters;
    if clusters > MAX_CLUSTERS {
        return Err(Error::Unsupported("more parts than can be checked"));
    }
    let mut uses = Uses(vec![0; clusters as usize]);
    uses.add(0, true);
    for cluster in tables.l1_clusters().chain(tables.refcount_table_clusters()) {
        uses.add(cluster, true);
    }

    // No table is read twice, however often a damaged image refers to it.
    let mut seen = HashSet::new();
    for (n, entry) in (0..).zip(&tables.l1) {
        let offset = match tables.table_place(*entry) {
            Ok(None) => continue,
            Ok(Some(offset)) => offset,
            Err(_) => {
                findings.invalid += 1;
                found(FindingKind::Entry, tables.header.l1_offset + n * 8);
                continue;
            }
        };
        uses.add(offset >> bits, true);
        if !seen.insert(offset) {
            continue;
        }
        let table = offset;
        for (n, entry) in (0..).zip(tables.read_l2(offset)?) {
            match tables.place(entry) {
                Ok(Place::Base | Place::Zero(None)) => {}
                Ok(Place::Zero(Some(offset)) | Place::File { offset, .. }) => {
                    uses.add(offset >> bits, true);
                }
                Ok(Place::Compressed { offset, bytes }) => {
                    for cluster in tables.compressed_clusters(offset, bytes) {
                        uses.add(cluster, false);
                    }
                }
                Err(_) => {
                    findings.invalid += 1;
                    found(FindingKind::Entry, table + n * 8);
                }
            }
        }
    }

    let mut blocks = vec![None; tables.refcount_table.len()];
    for (n, offset) in tables.refcount_table.iter().enumerate() {
        let cluster = offset >> bits;
        let aligned = offset.is_multiple_of(1 << bits);
        if *offset == 0 {
            continue;
        }
        if !aligned || cluster >= clusters {
            findings.invalid += 1;
            let at = tables.header.refcount_table_offset + n as u64 * 8;
            found(FindingKind::Entry, at);
            continue;
        }
        uses.add(cluster, true);
        if seen.insert(*offset) {
            blocks[n] = Some(*offset);
        }
    }

    let per_block = tables.counts_per_block();
    let mut compare = |cluster: u64, marked: u64| {
        let (count, exclusive) = uses.get(cluster);
        let doubly = count > 1 && exclusive;
        for (is_so, sum, kind) in [
            (doubly, &mut findings.doubly_used, FindingKind::ClusterTwice),
            (
                marked > count,
                &mut findings.leaked,
                FindingKind::ClusterWasted,
            ),
            (
                marked < count,
                &mut findings.unprotected,
                FindingKind::ClusterUnprotected,
            ),
        ] {
            if is_so {
                *sum += 1;
                found(kind, cluster << bits);
            }
        }
    };
    blocks.resize(
        blocks.len().max(clusters.div_ceil(per_block) as usize),
        None,
    );
    for (n, block) in (0..).zip(blocks) {
        let first: u64 = n * per_block;
        match block {
            Some(offset) => {
                for (cluster, marked) in (first..).zip(tables.read_block(offset)?) {
                    compare(cluster, marked);
                }
            }
            // Nothing marks these.
            None => (first..clusters.min(first + per_block)).for_each(|n| compare(n, 0)),
        }
    }
    Ok(findings)
}
