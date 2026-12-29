//! Vertices that come one value after the other in registers, as with `glBegin`
//! (R5xx guide, 7.4.6). ATI's driver for Mac OS X does so for the outlines of
//! faces, as only these vertices can say which edges are visible.
//!
//! `VAP_VF_CNTL` starts a primitive, without its number of vertices. Guess, from
//! what the driver does: a position ends each vertex. The register at its end
//! gives the primitive its name, `VAP_VTX_ST_END_OF_PKT`.

use super::R300;
use super::registers as r;

/// Most parts of a vertex
const PARTS: u32 = 18;
/// Most vertices, as `VAP_VF_CNTL` can count them
const MOST: usize = 0xffff;

/// The first registers of the parts that a vertex has, in the order in which
/// `VAP_PROG_STREAM_CNTL` counts them
fn parts(card: &R300) -> impl Iterator<Item = u32> {
    // No guide has this register. Mesa names the bits for the position, the normal,
    // the first color and the texture coordinates. Guess: between them are more
    // colors.
    let has = card.register(r::VAP_VTX_ASSEMBLY);
    (0..PARTS)
        .filter(move |n| has >> n & 1 != 0)
        .map(|n| match n {
            0 => r::VAP_VTX_ST_POS_0_X_4,
            1 => r::VAP_VTX_ST_NORM_0_X,
            2..=9 => r::VAP_VTX_ST_CLR_0_R + (n - 2) * 16,
            _ => r::VAP_VTX_ST_TEX_0_S + (n - 10) * 16,
        })
}

/// Words of a vertex in `Waiting::data`: whether the edge after it is visible, and
/// four for each part
pub(super) fn size(card: &R300) -> usize {
    1 + parts(card).count() * 4
}

impl R300 {
    /// What else a write to a register of a vertex does. The register already has
    /// its value.
    pub(super) fn after_vertex_write(&mut self, address: u32, value: u32) {
        const ONE: u32 = 1.0_f32.to_bits();
        // The other places for a position have fewer components.
        let (component, components) = match address {
            r::VAP_VTX_ST_POS_0_X_4..r::VAP_VTX_ST_NORM_0_X => {
                ((address - r::VAP_VTX_ST_POS_0_X_4) / 4, 4)
            }
            r::VAP_VTX_ST_POS_0_X_2..r::VAP_VTX_ST_NORM_0_PKD => {
                ((address - r::VAP_VTX_ST_POS_0_X_2) / 4, 2)
            }
            r::VAP_VTX_ST_POS_0_X_3..r::VAP_VTX_ST_END_OF_PKT => {
                ((address - r::VAP_VTX_ST_POS_0_X_3) / 4, 3)
            }
            r::VAP_VTX_ST_CLR_0_PKD..r::VAP_VTX_ST_POS_0_X_2 => {
                let color = r::VAP_VTX_ST_CLR_0_R + (address - r::VAP_VTX_ST_CLR_0_PKD) * 4;
                for n in 0..4 {
                    // Guess: red has the lowest bits.
                    let part = (value >> (n * 8) & 0xff) as f32 / 255.0;
                    self.set(color + n * 4, part.to_bits());
                }
                return;
            }
            _ => return,
        };
        self.set(r::VAP_VTX_ST_POS_0_X_4 + component * 4, value);
        if component + 1 < components {
            return;
        }
        for (n, value) in [(2, 0), (3, ONE)] {
            if n >= components {
                self.set(r::VAP_VTX_ST_POS_0_X_4 + n * 4, value);
            }
        }
        self.add_vertex();
    }

    fn set(&mut self, address: u32, value: u32) {
        self.registers[super::index(address)] = value;
    }

    fn add_vertex(&mut self) {
        if !self.waits_for_vertices() {
            return;
        }
        let mut vertex = vec![self.register(r::VAP_VTX_ST_EDGE_FLAGS) & 1];
        for part in parts(self) {
            vertex.extend(self.registers_from::<4>(part));
        }
        if let Some(waiting) = &mut self.waiting
            && waiting.data.len() < MOST * vertex.len()
        {
            waiting.data.extend(vertex);
        }
    }

    pub(super) fn waits_for_vertices(&self) -> bool {
        let waiting = self.waiting.as_ref();
        waiting.is_some_and(|waiting| waiting.control >> 4 & 3 == 0)
    }

    /// The primitive with its number of vertices, and their data
    pub(super) fn take_vertices(&mut self) -> Option<(u32, Vec<u32>)> {
        if !self.waits_for_vertices() {
            return None;
        }
        let waiting = self.waiting.take()?;
        let count = (waiting.data.len() / size(self)).min(MOST);
        let control = waiting.control & 0xffff | (count as u32) << 16;
        (count > 0).then_some((control, waiting.data))
    }
}
