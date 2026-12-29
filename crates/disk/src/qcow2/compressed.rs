//! Clusters that other programs compressed. We only read them; what is written
//! goes to a new cluster.

use crate::{Error, Result, Storage};
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};

/// The cluster that was unpacked last, because a guest reads it in parts
#[derive(Default)]
pub struct Unpacked {
    /// Of the compressed data. They never change, as new clusters only come
    /// after all others.
    offset: Option<u64>,
    data: Vec<u8>,
}

impl Unpacked {
    pub fn get(
        &mut self,
        storage: &dyn Storage,
        offset: u64,
        bytes: usize,
        cluster_bytes: usize,
    ) -> Result<&[u8]> {
        if self.offset != Some(offset) {
            self.offset = None;
            let mut packed = vec![0; bytes];
            storage.read_at(offset, &mut packed)?;
            self.data.resize(cluster_bytes, 0);
            // The data end in the last sector, so something else may follow.
            let mut state = DecompressorOxide::new();
            let flags = inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
            let (_, _, count) = decompress(&mut state, &packed, &mut self.data, 0, flags);
            if count != cluster_bytes {
                return Err(Error::Damaged("compressed cluster"));
            }
            self.offset = Some(offset);
        }
        Ok(&self.data)
    }
}
