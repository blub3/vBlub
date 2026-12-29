//! Counts the pixels that draws change, for guests that ask what one can see.

use std::sync::Arc;

use ash::{Device, vk};

use crate::Error;
use crate::gpu::Shared;

const QUERIES: u32 = 1024;

/// Counts nothing until somebody wants it, as each draw needs a query for it.
pub(crate) struct Counter {
    pool: vk::QueryPool,
    /// How many samples a pixel has in each draw since the last sum
    draws: Vec<u32>,
    sum: Option<u64>,
    shared: Arc<Shared>,
}

/// Where the device counts a draw
#[derive(Clone, Copy)]
pub(crate) struct Query {
    pool: vk::QueryPool,
    number: u32,
    flags: vk::QueryControlFlags,
}

impl Counter {
    pub fn new(shared: &Arc<Shared>) -> Result<Self, Error> {
        let info = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::OCCLUSION)
            .query_count(QUERIES);
        Ok(Self {
            // SAFETY: the description is complete.
            pool: unsafe { shared.device.create_query_pool(&info, None) }?,
            draws: Vec::new(),
            sum: None,
            shared: shared.clone(),
        })
    }

    pub fn start(&mut self) {
        self.draws.clear();
        self.sum = Some(0);
    }

    pub fn is_full(&self) -> bool {
        self.draws.len() >= QUERIES as usize
    }

    /// A query for the next draw, if somebody wants to know. The commands of that
    /// must run before the next sum.
    pub fn next(&mut self, samples: vk::SampleCountFlags) -> Option<Query> {
        self.sum?;
        debug_assert!(!self.is_full(), "the sum has to come first");
        let number = self.draws.len() as u32;
        self.draws.push(samples.as_raw());
        let is_exact = self.shared.features.occlusion_query_precise != 0;
        Some(Query {
            pool: self.pool,
            number,
            flags: if is_exact {
                vk::QueryControlFlags::PRECISE
            } else {
                vk::QueryControlFlags::empty()
            },
        })
    }

    /// The number of pixels since the start, if there was one. The device must be
    /// done with all draws.
    pub fn sum(&mut self) -> Result<Option<u64>, Error> {
        let Some(sum) = &mut self.sum else {
            return Ok(None);
        };
        if !self.draws.is_empty() {
            let mut counts = vec![0u64; self.draws.len()];
            // SAFETY: `next` gave out these queries, and their commands are done.
            unsafe {
                let flags = vk::QueryResultFlags::TYPE_64;
                let device = &self.shared.device;
                device.get_query_pool_results(self.pool, 0, &mut counts, flags)?;
            }
            // Guess: the card counts pixels and not samples, as its guides say.
            let pixels = counts.iter().zip(self.draws.drain(..));
            *sum += pixels
                .map(|(count, samples)| count.div_ceil(u64::from(samples)))
                .sum::<u64>();
        }
        Ok(Some(*sum))
    }
}

impl Query {
    /// # Safety
    ///
    /// Not within a pass
    pub unsafe fn prepare(self, device: &Device, commands: vk::CommandBuffer) {
        // SAFETY: the query exists, and nobody uses it any more.
        unsafe { device.cmd_reset_query_pool(commands, self.pool, self.number, 1) };
    }

    /// # Safety
    ///
    /// After [`prepare`](Self::prepare), within a pass
    pub unsafe fn begin(self, device: &Device, commands: vk::CommandBuffer) {
        // SAFETY: as demanded above
        unsafe { device.cmd_begin_query(commands, self.pool, self.number, self.flags) };
    }

    /// # Safety
    ///
    /// After [`begin`](Self::begin), in the same pass
    pub unsafe fn end(self, device: &Device, commands: vk::CommandBuffer) {
        // SAFETY: as demanded above
        unsafe { device.cmd_end_query(commands, self.pool, self.number) };
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        // SAFETY: whoever owns it waits for the device first.
        unsafe { self.shared.device.destroy_query_pool(self.pool, None) };
    }
}
