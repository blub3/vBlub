//! Fast clears of buffers with several samples per pixel.
//!
//! A command empties the mask of such a buffer. Pixels that nobody has drawn to
//! since then have the color in `RB3D_COLOR_CLEAR_VALUE`, as long as `RB3D_CCTL`
//! turns the mask on. We fill the buffer right before the first draw to it.
//!
//! Depths have a mask, too, also without several samples (R3xx guide,
//! `ZB_DEPTHCLEARVALUE`; R5xx guide, 10.4.4).

use vblub_state::{Reader, StateError, Writer};

use super::R300;
use super::describe::{SMOOTH, depth, number, samples};
use super::registers as r;
use super::resolve::{CHANNELS, SAMPLES};
use crate::draw::codes::argb;
use crate::draw::whole::{fill, fill_depths, show};
use crate::draw::{ColorFormat, DepthFormat, Draw, DrawError, Target};
use crate::shader::fragment::Register;

/// Pixels for each word of the mask. That it is as many as Mesa has for cards
/// with two pipes fits what Leopard's driver clears for the window of Chess.
const PIXELS: u32 = 32 * 16;
const MASK_ENABLE: u32 = 1 << 10;
/// Lines of the largest target
const MOST_LINES: u32 = 2560;

/// The parts of a mask that a command has emptied, and that nobody has drawn with
/// since then. Buffers share a mask: each has its part, at the offset in its
/// registers.
#[derive(Debug, Default)]
pub(super) struct Emptied(Vec<Part>);

#[derive(Clone, Copy, Debug)]
struct Part {
    start: u32,
    words: u32,
}

/// More than a mask has room for with any windows of use
const PARTS: usize = 64;
/// Steps of the offset for each word. Leopard's driver puts the masks of its
/// windows without gaps, and this fits their sizes.
const STEPS: u32 = 32;

impl Emptied {
    /// `start` is in the unit of the registers with the offsets, as Leopard's
    /// driver has shown.
    pub fn add(&mut self, start: u32, words: u32) {
        let end = |part: &Part| part.start.saturating_add(part.words.saturating_mul(STEPS));
        let new = Part { start, words };
        self.0
            .retain(|part| end(part) <= start || end(&new) <= part.start);
        if words == 0 {
            return;
        }
        if self.0.len() == PARTS {
            self.0.remove(0);
        }
        self.0.push(new);
    }

    /// The words of the part that begins here
    pub fn at(&self, offset: u32) -> Option<u32> {
        let part = self.0.iter().find(|part| part.start == offset);
        part.map(|part| part.words)
    }

    pub fn remove(&mut self, offset: u32) {
        self.0.retain(|part| part.start != offset);
    }

    pub fn save(&self, to: &mut Writer) {
        to.count(self.0.len());
        for part in &self.0 {
            to.u32s(&[part.start, part.words]);
        }
    }

    pub fn restore(from: &mut Reader) -> Result<Self, StateError> {
        let mut emptied = Self::default();
        for _ in 0..from.count(PARTS)? {
            let [start, words] = from.u32s()?;
            emptied.add(start, words);
        }
        Ok(emptied)
    }
}

/// The draw that fills the buffer, if the mask is on. `words` is how many of the
/// mask are empty.
pub(super) fn clear(card: &R300, words: u32) -> Option<Result<Draw, DrawError>> {
    let smooth = card.register(r::GB_AA_CONFIG) & SMOOTH != 0;
    if !smooth || card.register(r::RB3D_CCTL) & MASK_ENABLE == 0 {
        return None;
    }
    let pitch = card.register(r::RB3D_COLORPITCH);
    const ARGB8888: u32 = 6;
    if pitch >> 21 & 0xf != ARGB8888 {
        return Some(Err(DrawError::Unsupported(
            "fast clears of other formats than ARGB8888",
        )));
    }
    let width = pitch & 0x3ffe;
    let lines = words.saturating_mul(PIXELS) / (card.register(r::RB3D_CMASK_PITCH) & 0x3ffe).max(1);
    let lines = lines.min(MOST_LINES);
    let samples = card.register(r::GB_AA_CONFIG);
    let mut draw = fill(width, 0..lines, show(Register::Constant(0)));
    draw.fragment_block[0] = argb(card.register(r::RB3D_COLOR_CLEAR_VALUE));
    draw.fragment_interface.targets[0] = true;
    draw.samples = number(samples);
    draw.targets = vec![Target {
        index: 0,
        address: card.register(r::RB3D_COLOROFFSET) & !0x1f,
        pitch: width,
        format: ColorFormat::Argb8888,
        float: false,
        components: CHANNELS,
        signed: [false; 4],
        layout: SAMPLES,
    }];
    Some(Ok(draw))
}

/// Fast clears are on, in `ZB_BW_CNTL`.
const FAST_FILL: u32 = 1 << 2;

/// The draw that fills the depth buffer, and its stencils, if there is one and
/// its mask is on. `words` is how many of the mask are empty.
pub(super) fn clear_depths(card: &R300, words: u32) -> Option<Result<Draw, DrawError>> {
    if card.register(r::ZB_BW_CNTL) & FAST_FILL == 0 {
        return None;
    }
    let buffer = match depth(card) {
        Ok(buffer) => buffer?,
        Err(error) => return Some(Err(error)),
    };
    if buffer.format != DepthFormat::Integer24Stencil8 {
        return Some(Err(DrawError::Unsupported(
            "fast clears of depths with 16 bits",
        )));
    }
    // Two bits of the mask stand for 4 by 4 pixels or for 8 by 8. By Mesa's
    // table, a word clears that for each of the two pipes.
    let pixels = match card.register(r::GB_Z_PEQ_CONFIG) & 1 {
        0 => PIXELS,
        _ => PIXELS * 4,
    };
    let pitch = (card.register(r::ZB_ZMASK_PITCH) & 0x3ffc).max(1);
    let lines = (words.saturating_mul(pixels) / pitch).min(MOST_LINES);
    let value = card.register(r::ZB_DEPTHCLEARVALUE);
    let z = (f64::from(value >> 8) / f64::from(0xff_ffff)) as f32;
    let mut draw = fill_depths(buffer, lines, z, value as u8);
    draw.samples = samples(card).unwrap_or(1);
    Some(Ok(draw))
}
