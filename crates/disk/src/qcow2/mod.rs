//! QCOW2 images ("Qcow2 Image File Format", the specification in QEMU's
//! documentation). New images have version 3; version 2 works too.

mod check;
mod compressed;
mod give_back;
mod header;
mod merge;
mod tables;

pub use check::{Findings, Layer};
pub use give_back::GiveBack;
pub use header::{BaseFormat, BaseName};
pub use merge::Target;

use crate::{Access, Base, Error, Result, Storage, position::implement_io, size_of_base};
use compressed::Unpacked;
use header::{CLUSTER_BITS_RANGE, Header};
use std::{
    collections::{HashMap, hash_map::Entry},
    io::{self, SeekFrom},
};
use tables::{Place, Tables};

/// The usual size of a cluster: 64 KB
pub const CLUSTER_BITS: u32 = 16;

/// An image that takes space as it is needed. What was never written comes
/// from the base image, if there is one, or is zero.
pub struct Qcow2 {
    tables: Tables,
    base: Option<LinkedBase>,
    unpacked: Unpacked,
    position: u64,
}

struct LinkedBase {
    image: Box<dyn Base>,
    size: u64,
}

impl LinkedBase {
    fn new(mut image: Box<dyn Base>) -> Result<Self> {
        let size = size_of_base(image.as_mut())?;
        Ok(Self { image, size })
    }

    /// Reads zeros behind `end` and behind the end of the image.
    fn read_at(&mut self, position: u64, end: u64, data: &mut [u8]) -> Result<()> {
        let end = end.min(self.size);
        let count = crate::position::clip(position, end, data.len());
        let (data, rest) = data.split_at_mut(count);
        rest.fill(0);
        if !data.is_empty() {
            self.image.seek(SeekFrom::Start(position))?;
            self.image.read_exact(data)?;
        }
        Ok(())
    }
}

/// An image that was opened, before it is known what it is linked to
pub struct Opened(Tables);

impl Opened {
    /// The image that this one is linked to. It was not opened: the caller has
    /// to decide whether the name is acceptable.
    pub fn base(&self) -> Option<&BaseName> {
        self.0.header.base.as_ref()
    }

    pub fn size(&self) -> u64 {
        self.0.header.size
    }

    /// Whether nothing was written since the image was created, so that all of
    /// its contents are those of the base
    pub fn is_empty(&self) -> bool {
        self.0.l1.iter().all(|entry| *entry == 0)
    }

    /// For an image that is linked to `base`
    pub fn with_base(self, base: Box<dyn Base>) -> Result<Qcow2> {
        if self.base().is_none() {
            return Err(Error::BaseUnexpected);
        }
        Ok(Qcow2 {
            tables: self.0,
            base: Some(LinkedBase::new(base)?),
            unpacked: Unpacked::default(),
            position: 0,
        })
    }

    pub fn without_base(self) -> Result<Qcow2> {
        if self.base().is_some() {
            return Err(Error::BaseMissing);
        }
        Ok(Qcow2 {
            tables: self.0,
            base: None,
            unpacked: Unpacked::default(),
            position: 0,
        })
    }

    /// Checks the file of this image, and says where something is wrong. Its base
    /// has to be checked by itself.
    pub fn look(&self) -> Result<Layer> {
        check::look(&self.0)
    }

    /// See [`Qcow2::check`]. The base is not needed for it.
    pub fn check(&self) -> Result<Findings> {
        check::check(&self.0, &mut |_, _| {})
    }
}

impl Qcow2 {
    /// Opens an image. It must not be open for writing anywhere else.
    pub fn open(storage: impl Storage + 'static, access: Access) -> Result<Opened> {
        Tables::open(Box::new(storage), access).map(Opened)
    }

    /// A new disk full of zeros in an empty file. Clusters have 2 to the power
    /// of `cluster_bits` bytes, usually [`CLUSTER_BITS`].
    pub fn create(storage: impl Storage + 'static, size: u64, cluster_bits: u32) -> Result<Self> {
        Self::new(Box::new(storage), size, cluster_bits, None, None)
    }

    /// A new disk that has the contents of `base` until it is written. `name`
    /// is only stored. The base must never change afterwards.
    pub fn create_linked(
        storage: impl Storage + 'static,
        name: &BaseName,
        base: Box<dyn Base>,
        cluster_bits: u32,
    ) -> Result<Self> {
        let base = LinkedBase::new(base)?;
        let name = Some(name.clone());
        Self::new(Box::new(storage), base.size, cluster_bits, name, Some(base))
    }

    /// Like `create_linked` for an image that is never opened again
    pub(crate) fn create_unnamed(
        storage: impl Storage + 'static,
        base: Box<dyn Base>,
        cluster_bits: u32,
    ) -> Result<Self> {
        let base = LinkedBase::new(base)?;
        Self::new(Box::new(storage), base.size, cluster_bits, None, Some(base))
    }

    fn new(
        storage: Box<dyn Storage>,
        size: u64,
        cluster_bits: u32,
        name: Option<BaseName>,
        base: Option<LinkedBase>,
    ) -> Result<Self> {
        if !CLUSTER_BITS_RANGE.contains(&cluster_bits) {
            return Err(Error::Unsupported("this size of clusters"));
        }
        let header = Header {
            version: 3,
            cluster_bits,
            size: 0,
            l1_entries: 0,
            l1_offset: 0,
            refcount_table_offset: 0,
            refcount_table_clusters: 0,
            snapshots: 0,
            autoclear: 0,
            refcount_order: 4,
            base: name,
            has_bitmaps: false,
        };
        let mut tables = Tables::create(storage, header)?;
        tables.reserve_l1(size)?;
        tables.set_size(size)?;
        Ok(Self {
            tables,
            base,
            unpacked: Unpacked::default(),
            position: 0,
        })
    }

    pub fn size(&self) -> u64 {
        self.tables.header.size
    }

    /// The bytes that a raw image needs at most if it has holes where nothing was
    /// written to this one. What comes from the base is not counted.
    pub fn used(&self) -> Result<u64> {
        // No table is read twice, however often a damaged image refers to it.
        let mut known = HashMap::new();
        let mut clusters = 0u64;
        for entry in &self.tables.l1 {
            let Some(offset) = self.tables.table_place(*entry)? else {
                continue;
            };
            clusters += match known.entry(offset) {
                Entry::Occupied(count) => *count.get(),
                Entry::Vacant(place) => {
                    let mut count = 0;
                    for entry in self.tables.read_l2(offset)? {
                        let place = self.tables.place(entry)?;
                        let is_used =
                            matches!(place, Place::File { .. } | Place::Compressed { .. });
                        count += u64::from(is_used);
                    }
                    *place.insert(count)
                }
            };
        }
        Ok(clusters
            .saturating_mul(self.tables.cluster_bytes() as u64)
            .min(self.size()))
    }

    /// Adds empty space at the end.
    pub fn enlarge(&mut self, size: u64) -> Result<()> {
        let old = self.size();
        if size < old {
            return Err(Error::Smaller);
        }
        self.tables.prepare_write()?;
        self.tables.reserve_l1(size)?;
        // Images of other programs can have something behind the old end: in
        // the last cluster, or in a longer base.
        let cluster = self.tables.cluster_bytes() as u64;
        let base_end = self.base.as_ref().map_or(0, |base| base.size);
        let mut end = base_end;
        if !old.is_multiple_of(cluster) && self.tables.find(old / cluster)? != Place::Base {
            end = end.max(old.next_multiple_of(cluster));
        }
        let end = end.min(size);
        let zeros = vec![0; cluster as usize];
        let mut position = old;
        while position < end {
            let next = (position / cluster + 1) * cluster;
            let count = next.min(end) - position;
            self.write_at(position, &zeros[..count as usize])?;
            position += count;
        }
        self.tables.set_size(size)
    }

    /// Compares which clusters are used with which are marked as used. Changes
    /// nothing.
    pub fn check(&self) -> Result<Findings> {
        check::check(&self.tables, &mut |_, _| {})
    }

    /// Calls `action` for the part of each cluster that belongs to `length`
    /// bytes from `position`: with the cluster, the place in it, and which
    /// bytes these are.
    fn split(
        &mut self,
        position: u64,
        length: usize,
        mut action: impl FnMut(&mut Self, u64, usize, std::ops::Range<usize>) -> Result<()>,
    ) -> Result<()> {
        let cluster_bytes = self.tables.cluster_bytes();
        let mut done = 0;
        while done < length {
            let here = position + done as u64;
            let within = (here % cluster_bytes as u64) as usize;
            let count = (cluster_bytes - within).min(length - done);
            let cluster = here / cluster_bytes as u64;
            action(self, cluster, within, done..done + count)?;
            done += count;
        }
        Ok(())
    }

    pub(crate) fn read_at(&mut self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.split(position, data.len(), |image, cluster, within, part| {
            let place = image.tables.find(cluster)?;
            image.read_cluster(place, cluster, within, &mut data[part])
        })
        .map_err(Into::into)
    }

    fn read_cluster(
        &mut self,
        place: Place,
        cluster: u64,
        within: usize,
        data: &mut [u8],
    ) -> Result<()> {
        match (place, &mut self.base) {
            (Place::File { offset, .. }, _) => {
                self.tables.storage.read_at(offset + within as u64, data)?;
            }
            (Place::Compressed { offset, bytes }, _) => {
                let storage = self.tables.storage.as_ref();
                let cluster_bytes = self.tables.cluster_bytes();
                let whole = self.unpacked.get(storage, offset, bytes, cluster_bytes)?;
                data.copy_from_slice(&whole[within..within + data.len()]);
            }
            (Place::Base, Some(base)) => {
                let position = (cluster << self.tables.header.cluster_bits) + within as u64;
                base.read_at(position, self.tables.header.size, data)?;
            }
            (Place::Base, None) | (Place::Zero(_), _) => data.fill(0),
        }
        Ok(())
    }

    pub(crate) fn write_at(&mut self, position: u64, data: &[u8]) -> io::Result<()> {
        self.tables.prepare_write()?;
        self.split(position, data.len(), |image, cluster, within, part| {
            image.write_cluster(cluster, within, &data[part])
        })
        .map_err(Into::into)
    }

    fn write_cluster(&mut self, cluster: u64, within: usize, data: &[u8]) -> Result<()> {
        let old = self.tables.find(cluster)?;
        if let Place::File {
            offset,
            owned: true,
        } = old
        {
            return Ok(self.tables.storage.write_at(offset + within as u64, data)?);
        }
        // The rest of the cluster keeps its contents.
        let mut whole = vec![];
        let cluster_bytes = self.tables.cluster_bytes();
        if data.len() < cluster_bytes {
            whole.resize(cluster_bytes, 0);
            self.read_cluster(old, cluster, 0, &mut whole)?;
            whole[within..within + data.len()].copy_from_slice(data);
        }
        let offset = match old {
            Place::Zero(Some(offset)) => offset,
            _ => self.tables.allocate(1)?,
        };
        // New clusters are zero already, so often only the data are written.
        if whole.is_empty() || old == Place::Zero(None) || old == Place::Base && self.base.is_none()
        {
            self.tables.storage.write_at(offset + within as u64, data)?;
        } else {
            self.tables.storage.write_at(offset, &whole)?;
        }
        self.tables.link(cluster, offset)?;
        // Only now the old contents are not needed any more.
        match old {
            Place::File { offset, .. } => {
                let old = offset >> self.tables.header.cluster_bits;
                self.tables.release(old..old + 1)
            }
            Place::Compressed { offset, bytes } => {
                let clusters = self.tables.compressed_clusters(offset, bytes);
                self.tables.release(clusters)
            }
            _ => Ok(()),
        }
    }

    fn sync(&mut self) -> io::Result<()> {
        self.tables.storage.sync()
    }
}

implement_io!(Qcow2);
