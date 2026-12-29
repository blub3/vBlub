//! Work on whole images: merging a layer with what is below it, and copies
//! without unused space.
//!
//! Each can stop at any point. The image then still has its old contents, and
//! the work can start again.

use super::{BaseName, LinkedBase, Opened, Place, Qcow2};
use crate::{Base, Error, Raw, Result, Storage};
use std::io::{SeekFrom, Write};

/// An image that a layer can be merged into
pub trait Target: Base + Write {
    fn size(&self) -> u64;
    fn enlarge(&mut self, size: u64) -> Result<()>;
}

impl Target for Raw {
    fn size(&self) -> u64 {
        self.size()
    }

    fn enlarge(&mut self, size: u64) -> Result<()> {
        self.enlarge(size)
    }
}

impl Target for Qcow2 {
    fn size(&self) -> u64 {
        self.size()
    }

    fn enlarge(&mut self, size: u64) -> Result<()> {
        self.enlarge(size)
    }
}

fn is_zero(data: &[u8]) -> bool {
    data.iter().all(|byte| *byte == 0)
}

impl Opened {
    /// Writes everything that this layer has into its base, which has the
    /// contents of both afterwards and can take the place of the layer.
    ///
    /// Until then, the layer must stay: it covers whatever changed in the base.
    /// Any other image that is linked to the base would be destroyed, so the
    /// caller has to make sure that there is none, and that nobody else uses
    /// the two.
    pub fn merge_into(self, base: &mut dyn Target) -> Result<()> {
        if self.base().is_none() {
            return Err(Error::BaseUnexpected);
        }
        let size = self.0.header.size;
        if size < base.size() {
            // What the layer hides at the end would come back.
            return Err(Error::Smaller);
        }
        if size > base.size() {
            base.enlarge(size)?;
            base.flush()?;
        }
        // Only what the layer has itself is read, so it needs no base.
        let mut layer = Qcow2 {
            tables: self.0,
            base: None,
            unpacked: Default::default(),
            position: 0,
        };
        let mut old = vec![];
        layer.for_each_cluster(|layer, cluster, position, data| {
            let place = layer.tables.find(cluster)?;
            if place == Place::Base {
                return Ok(());
            }
            layer.read_cluster(place, cluster, 0, data)?;
            // Saves space, and time when this is repeated.
            old.resize(data.len(), 0);
            base.seek(SeekFrom::Start(position))?;
            base.read_exact(&mut old)?;
            if old != data {
                base.seek(SeekFrom::Start(position))?;
                base.write_all(data)?;
            }
            Ok(())
        })?;
        Ok(base.flush()?)
    }
}

impl Qcow2 {
    /// Calls `action` with each cluster of the disk, its position and a buffer
    /// for its contents. The last one can be shorter.
    fn for_each_cluster(
        &mut self,
        mut action: impl FnMut(&mut Self, u64, u64, &mut [u8]) -> Result<()>,
    ) -> Result<()> {
        let cluster_bytes = self.tables.cluster_bytes() as u64;
        let mut data = vec![0; cluster_bytes as usize];
        let size = self.size();
        for cluster in 0..size.div_ceil(cluster_bytes) {
            let position = cluster * cluster_bytes;
            let count = cluster_bytes.min(size - position) as usize;
            action(self, cluster, position, &mut data[..count])?;
        }
        Ok(())
    }

    /// Copies what is missing from the base, which is only read, and ends the
    /// link to it.
    pub fn detach(&mut self) -> Result<()> {
        if self.base.is_none() {
            return Err(Error::BaseUnexpected);
        }
        self.tables.prepare_write()?;
        self.for_each_cluster(|image, cluster, _, data| {
            if image.tables.find(cluster)? == Place::Base {
                image.read_cluster(Place::Base, cluster, 0, data)?;
                // Without a base, what is missing is zero anyway.
                if !is_zero(data) {
                    image.write_cluster(cluster, 0, data)?;
                }
            }
            Ok(())
        })?;
        // Otherwise the link could be gone before the data are there.
        self.tables.storage.sync()?;
        self.tables.unlink_base()?;
        self.base = None;
        Ok(self.tables.storage.sync()?)
    }

    /// Writes an image with the same contents, link and size of clusters into an
    /// empty file. It has only the clusters that are needed: not those that
    /// are free, zero, or equal to the base.
    pub fn copy_compact(&mut self, storage: impl Storage + 'static) -> Result<()> {
        let header = &self.tables.header;
        let (size, bits, name) = (header.size, header.cluster_bits, header.base.clone());
        // It only gets whole clusters, so it does not have to read the base.
        let mut copy = Self::new(Box::new(storage), size, bits, name, None)?;
        let mut below = vec![];
        self.for_each_cluster(|image, cluster, _, data| {
            let place = image.tables.find(cluster)?;
            if place == Place::Base {
                return Ok(());
            }
            image.read_cluster(place, cluster, 0, data)?;
            below.resize(data.len(), 0);
            image.read_cluster(Place::Base, cluster, 0, &mut below)?;
            if data == below {
                Ok(())
            } else if is_zero(data) {
                copy.tables.link_zero(cluster)
            } else {
                copy.write_cluster(cluster, 0, data)
            }
        })?;
        Ok(copy.tables.storage.sync()?)
    }

    /// Writes an image with the same contents into an empty file, which does not
    /// need `lower` any more, the image that this one is linked to. It is linked
    /// to `base` instead: what `lower` is linked to, if anything.
    pub fn copy_without(
        &mut self,
        lower: &mut Self,
        base: Option<(BaseName, Box<dyn Base>)>,
        storage: impl Storage + 'static,
    ) -> Result<()> {
        let (size, bits) = (self.size(), self.tables.header.cluster_bits);
        let (name, base) = match base {
            Some((name, base)) => (Some(name), Some(LinkedBase::new(base)?)),
            None => (None, None),
        };
        let mut copy = Self::new(Box::new(storage), size, bits, name, base)?;
        let same_clusters = lower.tables.header.cluster_bits == bits;
        let mut below = vec![];
        self.for_each_cluster(|image, cluster, position, data| {
            let place = image.tables.find(cluster)?;
            // Beyond its end, `lower` hides what its base may have there.
            let is_in_lower = position + data.len() as u64 <= lower.size();
            if place == Place::Base
                && same_clusters
                && is_in_lower
                && lower.tables.find(cluster)? == Place::Base
            {
                return Ok(());
            }
            image.read_cluster(place, cluster, 0, data)?;
            below.resize(data.len(), 0);
            copy.read_cluster(Place::Base, cluster, 0, &mut below)?;
            if data == below {
                Ok(())
            } else if is_zero(data) {
                copy.tables.link_zero(cluster)
            } else {
                copy.write_cluster(cluster, 0, data)
            }
        })?;
        Ok(copy.tables.storage.sync()?)
    }

    /// Writes an image with the same contents that needs no base into an empty
    /// file.
    pub fn copy_whole(&mut self, storage: impl Storage + 'static) -> Result<()> {
        let bits = self.tables.header.cluster_bits;
        let mut copy = Self::create(storage, self.size(), bits)?;
        self.for_each_cluster(|image, cluster, _, data| {
            let place = image.tables.find(cluster)?;
            image.read_cluster(place, cluster, 0, data)?;
            if is_zero(data) {
                Ok(())
            } else {
                copy.write_cluster(cluster, 0, data)
            }
        })?;
        Ok(copy.tables.storage.sync()?)
    }
}
