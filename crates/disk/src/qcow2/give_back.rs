//! Giving the host the space of a layer that the guest does not need any more

use super::{Opened, Place, Qcow2, Unpacked, check, check::Layer, tables::Tables};
use crate::{
    Access, Contents, Error, Result, Storage,
    look::{is_within, look},
};
use std::mem;

/// How often to ask whether to go on
const STEP: u64 = 1 << 20;

/// How giving back space ended
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GiveBack {
    /// The new file is complete, safe, and can take the place of the old one.
    /// It has so many bytes.
    Done(u64),
    /// Nothing was written, because it is not certain what is empty.
    Refused {
        layer: Box<Layer>,
        /// None if the layer itself is damaged already
        contents: Option<Box<Contents>>,
    },
    Cancelled,
}

impl Opened {
    /// The bytes of the file that are not needed: for parts of the disk that the
    /// guest does not use, and for nothing at all. `contents` are those of the
    /// whole disk, with all layers above this one.
    pub fn can_give_back(&self, contents: &Contents) -> Result<u64> {
        let mut bytes = self.look()?.wasted;
        self.for_each_place(contents, |place, is_empty| {
            if is_empty {
                bytes += match place {
                    Place::File { .. } | Place::Zero(Some(_)) => self.0.cluster_bytes() as u64,
                    Place::Compressed { bytes, .. } => bytes as u64,
                    Place::Base | Place::Zero(None) => 0,
                };
            }
        })?;
        Ok(bytes)
    }

    /// The bytes that the new file of [`Qcow2::give_back`] needs at most, while
    /// the old one is still there. That can be more than the old one has if its
    /// contents are compressed, because they will not be.
    pub fn room_to_give_back(&self, contents: &Contents) -> Result<u64> {
        let header = &self.0.header;
        let mut clusters = 0;
        self.for_each_place(contents, |place, is_empty| {
            let is_kept = matches!(place, Place::File { .. } | Place::Compressed { .. });
            clusters += u64::from(is_kept && !is_empty);
        })?;
        clusters += self.0.l1.iter().filter(|entry| **entry != 0).count() as u64;
        let l1 = self.0.l1_clusters();
        // The header, and the table of reference counts with its smaller ones
        clusters += l1.end - l1.start + 1;
        let counts = 1 << (header.cluster_bits - 1);
        let entries = 1 << (header.cluster_bits - 3);
        let mut tables = 1;
        while tables * entries * counts < 2 * clusters {
            tables *= 2;
        }
        clusters += 2 * tables;
        clusters += clusters.div_ceil(counts - 1) + 1;
        Ok(clusters << header.cluster_bits)
    }

    /// Calls `action` with the place of each cluster that has an entry, and
    /// whether it is in an empty part of the disk.
    fn for_each_place(
        &self,
        contents: &Contents,
        mut action: impl FnMut(Place, bool),
    ) -> Result<()> {
        let bits = self.0.header.cluster_bits;
        for (table, l1_entry) in (0..).zip(&self.0.l1) {
            let Some(offset) = self.0.table_place(*l1_entry)? else {
                continue;
            };
            for (n, entry) in (0..).zip(self.0.read_l2(offset)?) {
                let cluster: u64 = (table << (bits - 3)) + n;
                let start = cluster << bits;
                let end = (start + (1 << bits)).min(self.size());
                action(self.0.place(entry)?, is_within(start..end, contents));
            }
        }
        Ok(())
    }
}

impl Qcow2 {
    /// Writes this layer into the empty file `new`, without the parts that the
    /// guest does not use. They are zero from then on, whatever is below. All
    /// other bytes are the same, and so are the size and the link to the base.
    ///
    /// First it looks at the file and at the whole disk, as [`Opened::look`] and
    /// [`look`](crate::look()) do, and refuses if anything is damaged, was not
    /// closed, or is not known. In the end it opens the new file, reads the
    /// whole disk through it and compares every byte.
    ///
    /// The caller has to make sure that
    /// - nobody uses the machine during all of this, or changes one of its disks;
    /// - this is the topmost layer, and no snapshot and no saved machine needs
    ///   its file: others may need what is empty here, and the memory of a saved
    ///   machine knows the old contents;
    /// - there is room for the new file, see [`Opened::room_to_give_back`].
    ///
    /// The old file is not changed. Unless the result is [`GiveBack::Done`], the
    /// new one should be deleted. `go_on` gets how much is done and how much
    /// there is, and returns false to cancel.
    pub fn give_back(
        &mut self,
        new: impl Storage + 'static,
        go_on: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<GiveBack> {
        if new.size()? != 0 {
            return Err(Error::NotEmpty);
        }
        let size = self.size();
        let all = size.saturating_mul(3);
        let layer = Box::new(check::look(&self.tables)?);
        if layer.report.damage > 0 {
            let contents = None;
            return Ok(GiveBack::Refused { layer, contents });
        }
        let Some(contents) = look(self, &mut |done, _| go_on(done, all))? else {
            return Ok(GiveBack::Cancelled);
        };
        if !contents.is_clean() {
            let contents = Some(Box::new(contents));
            return Ok(GiveBack::Refused { layer, contents });
        }

        let header = &self.tables.header;
        let (bits, name) = (header.cluster_bits, header.base.clone());
        let mut copy = Self::new(Box::new(new), size, bits, name, None)?;
        let mut below = vec![];
        let is_complete = self.for_each_part(
            &contents,
            &mut |done| go_on(size + done, all),
            |image, cluster, is_empty, data| {
                let place = image.tables.find(cluster)?;
                if place == Place::Base {
                    return Ok(());
                }
                if is_empty {
                    data.fill(0);
                } else {
                    image.read_cluster(place, cluster, 0, data)?;
                }
                below.resize(data.len(), 0);
                image.read_cluster(Place::Base, cluster, 0, &mut below)?;
                if data == below {
                    Ok(())
                } else if data.iter().all(|byte| *byte == 0) {
                    copy.tables.link_zero(cluster)
                } else {
                    copy.write_cluster(cluster, 0, data)
                }
            },
        )?;
        if !is_complete {
            return Ok(GiveBack::Cancelled);
        }
        let storage = copy.tables.storage;
        storage.sync()?;

        // Whatever the first one remembers is gone: only the file counts.
        let tables = Tables::open(storage, Access::Read)?;
        if tables.header.size != size || check::look(&tables)?.report.damage > 0 {
            return Err(Error::Different);
        }
        let mut copy = Self {
            tables,
            base: None,
            unpacked: Unpacked::default(),
            position: 0,
        };
        let mut there = vec![];
        let is_complete = self.for_each_part(
            &contents,
            &mut |done| go_on(2 * size + done, all),
            |image, cluster, is_empty, data| {
                let place = image.tables.find(cluster)?;
                if is_empty && place != Place::Base {
                    data.fill(0);
                } else {
                    image.read_cluster(place, cluster, 0, data)?;
                }
                there.resize(data.len(), 0);
                // Both have the same base, but only one of them at a time.
                mem::swap(&mut image.base, &mut copy.base);
                let place = copy.tables.find(cluster);
                let result =
                    place.and_then(|place| copy.read_cluster(place, cluster, 0, &mut there));
                mem::swap(&mut image.base, &mut copy.base);
                result?;
                if data == there {
                    Ok(())
                } else {
                    Err(Error::Different)
                }
            },
        )?;
        if !is_complete {
            return Ok(GiveBack::Cancelled);
        }
        Ok(GiveBack::Done(copy.tables.storage.size()?))
    }

    /// Calls `action` with each cluster of the disk, whether it is in an empty
    /// part, and a buffer for its contents. The result is false if `go_on` says
    /// that it should stop.
    fn for_each_part(
        &mut self,
        contents: &Contents,
        go_on: &mut dyn FnMut(u64) -> bool,
        mut action: impl FnMut(&mut Self, u64, bool, &mut [u8]) -> Result<()>,
    ) -> Result<bool> {
        let size = self.size();
        let cluster_bytes = self.tables.cluster_bytes() as u64;
        let mut data = vec![0; cluster_bytes as usize];
        for cluster in 0..size.div_ceil(cluster_bytes) {
            let position = cluster * cluster_bytes;
            if position.is_multiple_of(STEP) && !go_on(position) {
                return Ok(false);
            }
            let end = size.min(position + cluster_bytes);
            let is_empty = is_within(position..end, contents);
            let data = &mut data[..(end - position) as usize];
            action(self, cluster, is_empty, data)?;
        }
        Ok(go_on(size))
    }
}
