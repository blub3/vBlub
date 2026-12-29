//! Where the clusters of the disk are in the file, and which are in use.
//!
//! New clusters are always added at the end of the file, even if there are
//! free ones before it. They read as zero, and nothing that a damaged image
//! still needs is overwritten.
//!
//! Every change is written at once, and nothing refers to a cluster before its
//! contents and its reference count are in the file. If the program dies, some
//! clusters may be marked as used that are not.

use super::header::{self, Header, MAX_L1_BYTES, MAX_REFCOUNT_TABLE_BYTES};
use crate::{Access, Error, Result, Storage};
use std::{collections::HashMap, ops::Range};

/// In both kinds of entry: nobody else uses the cluster.
const OWNED: u64 = 1 << 63;
const COMPRESSED: u64 = 1 << 62;
/// The cluster reads as zero, wherever it is.
const ZERO: u64 = 1;
const OFFSET: u64 = 0x00ff_ffff_ffff_fe00;

/// L2 tables to keep. With clusters of 64 KB, each is for 512 MB of the disk.
const CACHED_TABLES: usize = 64;

/// Where the contents of a cluster are
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// In the base image, or zero without one
    Base,
    /// Zero. There may be a cluster for it, of which nobody else knows.
    Zero(Option<u64>),
    File {
        offset: u64,
        owned: bool,
    },
    Compressed {
        offset: u64,
        bytes: usize,
    },
}

struct CachedTable {
    entries: Vec<u64>,
    last_use: u64,
}

pub struct Tables {
    pub storage: Box<dyn Storage>,
    pub header: Header,
    writable: bool,
    pub l1: Vec<u64>,
    pub refcount_table: Vec<u64>,
    /// By index in the L1 table
    l2: HashMap<usize, CachedTable>,
    uses: u64,
    /// Clusters that the file has, the last one perhaps in part
    pub file_clusters: u64,
    /// Where the next new cluster goes. After an interruption, this can be
    /// behind the end of the file.
    next: u64,
}

fn to_words(bytes: &[u8]) -> Vec<u64> {
    let (words, _) = bytes.as_chunks();
    words.iter().map(|word| u64::from_be_bytes(*word)).collect()
}

fn to_bytes(words: &[u64]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_be_bytes()).collect()
}

impl Tables {
    pub fn open(storage: Box<dyn Storage>, access: Access) -> Result<Self> {
        let header = Header::read(storage.as_ref(), access)?;
        let writable = access == Access::Write;
        if writable && header.snapshots != 0 {
            return Err(Error::Unsupported("snapshots within the image"));
        }
        let mut tables = Self {
            writable,
            l1: vec![],
            refcount_table: vec![],
            l2: HashMap::new(),
            uses: 0,
            file_clusters: storage.size()?.div_ceil(1 << header.cluster_bits),
            next: 0,
            storage,
            header,
        };
        let header = &tables.header;
        let l1_bytes = u64::from(header.l1_entries) * 8;
        if l1_bytes < tables.l1_entries(header.size) * 8 {
            return Err(Error::Damaged("the L1 table is too short"));
        }
        if l1_bytes > MAX_L1_BYTES {
            return Err(Error::Damaged("size of the L1 table"));
        }
        tables.l1 = tables.read_table(header.l1_offset, l1_bytes, "place of the L1 table")?;
        let clusters = u64::from(header.refcount_table_clusters);
        let bytes = clusters << header.cluster_bits;
        if bytes == 0 || bytes > MAX_REFCOUNT_TABLE_BYTES {
            return Err(Error::Damaged("size of the reference count table"));
        }
        let place = "place of the reference count table";
        tables.refcount_table = tables.read_table(header.refcount_table_offset, bytes, place)?;
        if writable {
            let (l1, counts) = (tables.l1_clusters(), tables.refcount_table_clusters());
            if l1.start < counts.end && counts.start < l1.end {
                return Err(Error::Damaged("tables on top of each other"));
            }
            for entry in tables.refcount_table.iter().filter(|entry| **entry != 0) {
                tables.check_place(*entry, "place of reference counts")?;
            }
            tables.next = tables.file_clusters.max(tables.end_of_counted()?);
        }
        Ok(tables)
    }

    /// An image without contents and of size 0
    pub fn create(storage: Box<dyn Storage>, header: Header) -> Result<Self> {
        if storage.size()? != 0 {
            return Err(Error::NotEmpty);
        }
        // Header, reference count table, one block of reference counts
        let bits = header.cluster_bits;
        let clusters = 3;
        let header = Header {
            size: 0,
            l1_entries: 0,
            l1_offset: 0,
            refcount_table_offset: 1 << bits,
            refcount_table_clusters: 1,
            ..header
        };
        let first = header.write()?;
        let mut refcount_table = vec![0; 1 << (bits - 3)];
        refcount_table[0] = 2 << bits;
        storage.write_at(1 << bits, &to_bytes(&refcount_table))?;
        storage.write_at(0, &first)?;
        let mut tables = Self {
            storage,
            header,
            writable: true,
            l1: vec![],
            refcount_table,
            l2: HashMap::new(),
            uses: 0,
            file_clusters: clusters,
            next: clusters,
        };
        for cluster in 0..clusters {
            tables.set_refcount(cluster, 1)?;
        }
        Ok(tables)
    }

    pub fn cluster_bytes(&self) -> usize {
        1 << self.header.cluster_bits
    }

    /// Entries that the L1 table needs for a disk of this size
    fn l1_entries(&self, size: u64) -> u64 {
        size.div_ceil(1 << (2 * self.header.cluster_bits - 3))
    }

    fn clusters_for(&self, bytes: u64) -> u64 {
        bytes.div_ceil(1 << self.header.cluster_bits)
    }

    fn read_table(&self, offset: u64, bytes: u64, what: &'static str) -> Result<Vec<u64>> {
        if bytes == 0 {
            return Ok(vec![]);
        }
        let end = offset.checked_add(bytes);
        let last = end.map(|end| (end - 1) >> self.header.cluster_bits);
        let in_file = last.is_some_and(|last| last < self.file_clusters);
        if offset == 0 || !offset.is_multiple_of(1 << self.header.cluster_bits) || !in_file {
            return Err(Error::Damaged(what));
        }
        let mut data = vec![0; bytes as usize];
        self.storage.read_at(offset, &mut data)?;
        Ok(to_words(&data))
    }

    /// Clusters of the L1 table
    pub fn l1_clusters(&self) -> Range<u64> {
        let start = self.header.l1_offset >> self.header.cluster_bits;
        start..start + self.clusters_for(self.l1.len() as u64 * 8)
    }

    /// Clusters of the reference count table
    pub fn refcount_table_clusters(&self) -> Range<u64> {
        let start = self.header.refcount_table_offset >> self.header.cluster_bits;
        start..start + u64::from(self.header.refcount_table_clusters)
    }

    /// Whether a cluster can be at `offset`
    fn check_place(&self, offset: u64, what: &'static str) -> Result<()> {
        let cluster = offset >> self.header.cluster_bits;
        let possible = offset.is_multiple_of(1 << self.header.cluster_bits)
            && cluster != 0
            && cluster < self.file_clusters
            && !self.l1_clusters().contains(&cluster)
            && !self.refcount_table_clusters().contains(&cluster);
        if possible {
            Ok(())
        } else {
            Err(Error::Damaged(what))
        }
    }

    /// Place of the L2 table that an L1 entry names
    pub fn table_place(&self, entry: u64) -> Result<Option<u64>> {
        let offset = entry & OFFSET;
        if entry & !(OFFSET | OWNED) != 0 {
            return Err(Error::Damaged("L1 table"));
        }
        if offset == 0 {
            return Ok(None);
        }
        self.check_place(offset, "L1 table")?;
        Ok(Some(offset))
    }

    /// What an L2 entry means
    pub fn place(&self, entry: u64) -> Result<Place> {
        const WHAT: &str = "L2 table";
        if entry & COMPRESSED != 0 {
            let offset_bits = 62 - (self.header.cluster_bits - 8);
            let offset = entry & ((1 << offset_bits) - 1);
            let sectors = (entry & (COMPRESSED - 1)) >> offset_bits;
            // The end of the sectors that the data use
            let end = (offset & !511) + (sectors + 1) * 512;
            if entry & OWNED != 0 || offset >> 56 != 0 {
                return Err(Error::Damaged(WHAT));
            }
            for cluster in self.compressed_clusters(offset, (end - offset) as usize) {
                self.check_place(cluster << self.header.cluster_bits, WHAT)?;
            }
            return Ok(Place::Compressed {
                offset,
                bytes: (end - offset) as usize,
            });
        }
        let offset = entry & OFFSET;
        let owned = entry & OWNED != 0;
        let zero = entry & ZERO != 0;
        let reserved = entry & !(OFFSET | OWNED | ZERO) != 0;
        if reserved || zero && self.header.version < 3 || owned && offset == 0 {
            return Err(Error::Damaged(WHAT));
        }
        if offset != 0 {
            self.check_place(offset, WHAT)?;
        }
        Ok(match (zero, offset) {
            (true, 0) => Place::Zero(None),
            (true, offset) if owned => Place::Zero(Some(offset)),
            // Whoever else uses the cluster is not known.
            (true, _) => return Err(Error::Unsupported("shared empty clusters")),
            (false, 0) => Place::Base,
            (false, offset) => Place::File { offset, owned },
        })
    }

    /// The clusters that compressed data are in
    pub fn compressed_clusters(&self, offset: u64, bytes: usize) -> Range<u64> {
        let bits = self.header.cluster_bits;
        offset >> bits..((offset + bytes as u64 - 1) >> bits) + 1
    }

    fn split(&self, cluster: u64) -> (usize, usize) {
        let bits = self.header.cluster_bits - 3;
        let index = cluster as usize & ((1 << bits) - 1);
        ((cluster >> bits) as usize, index)
    }

    /// Reads an L2 table past the cache.
    pub fn read_l2(&self, offset: u64) -> Result<Vec<u64>> {
        let mut data = vec![0; self.cluster_bytes()];
        self.storage.read_at(offset, &mut data)?;
        Ok(to_words(&data))
    }

    /// Where the contents of a cluster of the disk are
    pub fn find(&mut self, cluster: u64) -> Result<Place> {
        let (table, index) = self.split(cluster);
        self.uses += 1;
        if let Some(cached) = self.l2.get_mut(&table) {
            cached.last_use = self.uses;
            let entry = cached.entries[index];
            return self.place(entry);
        }
        let l1_entry = *self.l1.get(table).ok_or(Error::Damaged("L1 table"))?;
        let Some(offset) = self.table_place(l1_entry)? else {
            return Ok(Place::Base);
        };
        let entries = self.read_l2(offset)?;
        let entry = entries[index];
        self.cache(table, entries);
        self.place(entry)
    }

    fn cache(&mut self, table: usize, entries: Vec<u64>) {
        if self.l2.len() >= CACHED_TABLES {
            let oldest = self.l2.iter().min_by_key(|(_, cached)| cached.last_use);
            if let Some(oldest) = oldest.map(|(table, _)| *table) {
                self.l2.remove(&oldest);
            }
        }
        let last_use = self.uses;
        self.l2.insert(table, CachedTable { entries, last_use });
    }

    /// Lets a cluster of the disk be at `offset`, which nobody else uses.
    pub fn link(&mut self, cluster: u64, offset: u64) -> Result<()> {
        self.set_entry(cluster, offset | OWNED)
    }

    /// Lets a cluster of the disk be zero without a place in the file, whatever
    /// the base has there. Only for images of version 3.
    pub fn link_zero(&mut self, cluster: u64) -> Result<()> {
        self.set_entry(cluster, ZERO)
    }

    /// From now on, what is not in the file is zero.
    pub fn unlink_base(&mut self) -> Result<()> {
        self.storage.write_at(header::BASE_AT, &[0; 12])?;
        self.header.base = None;
        Ok(())
    }

    fn set_entry(&mut self, cluster: u64, entry: u64) -> Result<()> {
        let (table, index) = self.split(cluster);
        let l1_entry = *self.l1.get(table).ok_or(Error::Damaged("L1 table"))?;
        if let Some(place) = self.table_place(l1_entry)? {
            if l1_entry & OWNED == 0 {
                // That needs snapshots, and an image with them is not writable.
                return Err(Error::Damaged("L1 table"));
            }
            self.storage
                .write_at(place + index as u64 * 8, &entry.to_be_bytes())?;
            if let Some(cached) = self.l2.get_mut(&table) {
                cached.entries[index] = entry;
            }
            return Ok(());
        }
        let mut entries = vec![0; self.cluster_bytes() / 8];
        entries[index] = entry;
        let place = self.allocate(1)?;
        self.storage.write_at(place, &to_bytes(&entries))?;
        let l1_entry = place | OWNED;
        let l1_place = self.header.l1_offset + table as u64 * 8;
        self.storage.write_at(l1_place, &l1_entry.to_be_bytes())?;
        self.l1[table] = l1_entry;
        self.cache(table, entries);
        Ok(())
    }

    /// To be called before the first change
    pub fn prepare_write(&mut self) -> Result<()> {
        if !self.writable {
            return Err(Error::ReadOnly);
        }
        if self.header.autoclear != 0 {
            // They stand for additional data that we do not keep up to date.
            self.storage.write_at(header::AUTOCLEAR_AT, &[0; 8])?;
            self.header.autoclear = 0;
        }
        Ok(())
    }

    /// Makes room in the L1 table for a disk of this size.
    pub fn reserve_l1(&mut self, size: u64) -> Result<()> {
        let needed = self.l1_entries(size);
        if needed * 8 > MAX_L1_BYTES {
            return Err(Error::TooLarge);
        }
        let old = self.l1_clusters();
        let old_entries = self.l1.len();
        if needed as usize <= old_entries {
            return Ok(());
        }
        let clusters = self.clusters_for(needed * 8);
        let in_place = clusters == old.end - old.start;
        let mut l1 = self.l1.clone();
        l1.resize(needed as usize, 0);
        let offset = if in_place {
            let place = self.header.l1_offset + old_entries as u64 * 8;
            self.storage
                .write_at(place, &to_bytes(&l1[old_entries..]))?;
            self.header.l1_offset
        } else {
            let offset = self.allocate(clusters)?;
            self.storage.write_at(offset, &to_bytes(&l1))?;
            offset
        };
        let mut fields = (needed as u32).to_be_bytes().to_vec();
        fields.extend(offset.to_be_bytes());
        self.storage.write_at(header::L1_AT, &fields)?;
        self.header.l1_entries = needed as u32;
        self.header.l1_offset = offset;
        self.l1 = l1;
        if !in_place {
            self.release(old)?;
        }
        Ok(())
    }

    pub fn set_size(&mut self, size: u64) -> Result<()> {
        self.storage
            .write_at(header::SIZE_AT, &size.to_be_bytes())?;
        self.header.size = size;
        Ok(())
    }

    // Reference counts

    /// How many clusters one block of reference counts is for
    pub fn counts_per_block(&self) -> u64 {
        1 << (self.header.cluster_bits + 3 - self.header.refcount_order)
    }

    /// The reference counts in a block
    pub fn read_block(&self, offset: u64) -> Result<Vec<u64>> {
        let mut data = vec![0; self.cluster_bytes()];
        self.storage.read_at(offset, &mut data)?;
        let order = self.header.refcount_order;
        if order < 3 {
            let bits = 1 << order;
            let mask = (1 << bits) - 1;
            let counts = data.iter().flat_map(|byte| {
                let byte = u64::from(*byte);
                (0..8).step_by(bits).map(move |shift| byte >> shift & mask)
            });
            return Ok(counts.collect());
        }
        let join = |sum, byte: &u8| sum << 8 | u64::from(*byte);
        let counts = data.chunks(1 << (order - 3));
        Ok(counts.map(|count| count.iter().fold(0, join)).collect())
    }

    /// The first cluster after all that are counted as used, if that is behind
    /// the end of the file. An interruption can leave it like this.
    fn end_of_counted(&self) -> Result<u64> {
        /// More can only be in a damaged image.
        const LIMIT: usize = 64;
        let per_block = self.counts_per_block();
        let first = (self.file_clusters / per_block) as usize;
        let blocks = self.refcount_table.iter().enumerate().skip(first);
        let blocks: Vec<_> = blocks.filter(|(_, offset)| **offset != 0).collect();
        if blocks.len() > LIMIT {
            return Err(Error::Damaged("the file is too short"));
        }
        for (n, offset) in blocks.into_iter().rev() {
            let counts = self.read_block(*offset)?;
            if let Some(last) = counts.iter().rposition(|count| *count != 0) {
                return Ok(n as u64 * per_block + last as u64 + 1);
            }
        }
        Ok(0)
    }

    /// Place of the block that has the reference count of `cluster`, and the
    /// number of the count in it
    fn count_place(&self, cluster: u64) -> (usize, u64) {
        let per_block = self.counts_per_block();
        ((cluster / per_block) as usize, cluster % per_block)
    }

    /// Reads and changes a reference count, whose block must exist.
    fn change_refcount(&mut self, cluster: u64, change: impl Fn(u64) -> u64) -> Result<()> {
        const WHAT: &str = "reference counts";
        let (block, n) = self.count_place(cluster);
        let block = self.refcount_table.get(block).copied().unwrap_or(0);
        if block == 0 {
            return Err(Error::Damaged(WHAT));
        }
        let order = self.header.refcount_order;
        let bits = 1 << order;
        let bytes = (bits as usize).div_ceil(8);
        let place = block + ((n << order) >> 3);
        let shift = (n << order) & 7;
        let mask = u64::MAX >> (64 - bits);
        let mut data = [0; 8];
        self.storage.read_at(place, &mut data[8 - bytes..])?;
        let old = u64::from_be_bytes(data);
        let new = old & !(mask << shift) | (change(old >> shift & mask) & mask) << shift;
        let data = new.to_be_bytes();
        Ok(self.storage.write_at(place, &data[8 - bytes..])?)
    }

    fn set_refcount(&mut self, cluster: u64, count: u64) -> Result<()> {
        self.change_refcount(cluster, |_| count)
    }

    /// Tells that something does not use these clusters any more.
    pub fn release(&mut self, clusters: Range<u64>) -> Result<()> {
        clusters
            .into_iter()
            .try_for_each(|n| self.change_refcount(n, |count| count.saturating_sub(1)))
    }

    /// Returns the place of new clusters that follow each other. They read as
    /// zero and have a reference count of 1.
    pub fn allocate(&mut self, count: u64) -> Result<u64> {
        loop {
            let (first, _) = self.count_place(self.next);
            let (last, _) = self.count_place(self.next + count - 1);
            if last >= self.refcount_table.len() {
                self.enlarge_refcount_table()?;
                continue;
            }
            match (first..=last).find(|n| self.refcount_table[*n] == 0) {
                Some(block) => self.add_block(block)?,
                None => break,
            }
        }
        let clusters = self.next..self.next + count;
        let offset = clusters.start << self.header.cluster_bits;
        if clusters.end << self.header.cluster_bits > OFFSET {
            return Err(Error::TooLarge);
        }
        // Whatever goes wrong from here on, they are not given out again.
        self.next = clusters.end;
        self.file_clusters = self.next;
        for cluster in clusters {
            self.set_refcount(cluster, 1)?;
        }
        Ok(offset)
    }

    /// Adds a block of reference counts, at the next free place.
    fn add_block(&mut self, block: usize) -> Result<()> {
        let cluster = self.next;
        let offset = cluster << self.header.cluster_bits;
        self.next += 1;
        self.file_clusters = self.next;
        // It must be in the file as a whole.
        self.storage
            .write_at(offset, &vec![0; self.cluster_bytes()])?;
        let counts_itself = self.count_place(cluster).0 == block;
        if counts_itself {
            self.refcount_table[block] = offset;
        }
        let result = self.set_refcount(cluster, 1).and_then(|()| {
            let place = self.header.refcount_table_offset + block as u64 * 8;
            Ok(self.storage.write_at(place, &offset.to_be_bytes())?)
        });
        self.refcount_table[block] = if result.is_ok() { offset } else { 0 };
        result
    }

    /// Moves the table to a place where it can be twice as long. The blocks
    /// that count the new clusters may not exist yet, so all are made at once.
    fn enlarge_refcount_table(&mut self) -> Result<()> {
        let bits = self.header.cluster_bits;
        let old = self.refcount_table_clusters();
        let table_clusters = 2 * (old.end - old.start);
        if table_clusters << bits > MAX_REFCOUNT_TABLE_BYTES {
            return Err(Error::TooLarge);
        }
        let mut table = self.refcount_table.clone();
        table.resize(2 * table.len(), 0);
        // First the table, then the blocks that are missing for them all
        let first = self.next;
        let mut end = first + table_clusters;
        let mut block = self.count_place(first).0;
        let mut new_blocks = vec![];
        while block <= self.count_place(end - 1).0 {
            let entry = table.get_mut(block).ok_or(Error::TooLarge)?;
            if *entry == 0 {
                *entry = end << bits;
                new_blocks.push(end << bits);
                end += 1;
            }
            block += 1;
        }
        self.next = end;
        self.file_clusters = end;
        for offset in &new_blocks {
            self.storage
                .write_at(*offset, &vec![0; self.cluster_bytes()])?;
        }
        let offset = first << bits;
        self.storage.write_at(offset, &to_bytes(&table))?;
        let old_table = std::mem::replace(&mut self.refcount_table, table);
        let mut fields = offset.to_be_bytes().to_vec();
        fields.extend((table_clusters as u32).to_be_bytes());
        let result = (first..end)
            .try_for_each(|cluster| self.set_refcount(cluster, 1))
            .and_then(|()| Ok(self.storage.write_at(header::REFCOUNT_TABLE_AT, &fields)?));
        if result.is_err() {
            self.refcount_table = old_table;
            return result;
        }
        self.header.refcount_table_offset = offset;
        self.header.refcount_table_clusters = table_clusters as u32;
        self.release(old)
    }
}
