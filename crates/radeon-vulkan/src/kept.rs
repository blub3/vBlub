//! Pictures that stay on the device from one draw to the next

use std::ops::Range;

use ash::vk;
use vblub_radeon::device::{Held, Pixels};
use vblub_radeon::draw::{ColorFormat, Depth, Swap, Target, Texture, TextureFormat, TextureSource};
use vblub_radeon::shader::fragment::Channel;
use vblub_radeon::spirv::{Compare, TextureKind};
use vblub_radeon::tiling::Tiling;

use crate::gpu::Shared;
use crate::image::{DEPTH_BLOCK, Image, Shape, aspects};
use crate::limits::LEAST_IMAGE;
use crate::surface::{self, Rectangle, Surface};
use crate::{Cells, Memory};

pub(crate) const PAGE: u32 = 4096;
/// More pixels are never used on the card, and every device has as many.
pub(crate) const MOST: u32 = 4096;

/// What a picture is, without what may change from draw to draw. Addresses are
/// places in the card's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Color(Target),
    Depth(Depth),
}

/// A color or depth buffer. Each of its lines is in one of three states: the same
/// here and in the card's memory, newer here, or stale, which means that it is
/// newer there.
pub(crate) struct Kept {
    pub kind: Kind,
    pub image: Image,
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
    tiling: Tiling,
    /// Around all that is newer here. It has no stale lines.
    pub newer: Option<Rectangle>,
    pub stale: Range<u32>,
    /// Changes with the contents.
    pub version: u64,
    /// For draws that use it as a texture
    pub copies: Vec<Copied>,
    /// If something was drawn with several samples per pixel
    pub samples: Option<Samples>,
    /// When somebody needed it last, see `Renderer::now`
    pub used: u64,
    /// For each line as it came from the card's memory. Empty if there are none
    stencils: Vec<Stencils>,
}

/// The stencils of a line
#[derive(Clone, Default)]
struct Stencils {
    first: u8,
    /// Columns around all that are not like the first one
    others: Range<u32>,
}

/// The same picture with several samples per pixel. `Kept::image` is what everybody
/// else sees: the average of the colors, and the depth of the first sample.
pub(crate) struct Samples {
    pub image: Image,
    pub count: vk::SampleCountFlags,
    /// Whether something was drawn that `Kept::image` lacks. Then no lines are old.
    pub is_newer: bool,
    /// Lines in which `Kept::image` is newer
    pub old: Range<u32>,
    /// All samples had to get the same stencil. For each line, these are the columns
    /// around all pixels that had another one, as far as nobody has set them since then.
    /// Empty if there are no stencils
    pub wrong: Vec<Range<u32>>,
}

impl Samples {
    /// Whether some stencils in this area are not those of the guest
    pub fn is_wrong_in(&self, [left, top, width, height]: Rectangle) -> bool {
        let columns = left..left + width;
        let lines = self.wrong.iter().skip(top as usize).take(height as usize);
        lines.into_iter().any(|wrong| overlap(wrong, &columns))
    }

    /// Somebody has set all stencils of the first pixels in the first lines.
    pub fn set_stencils(&mut self, [width, height]: [u32; 2]) {
        for wrong in self.wrong.iter_mut().take(height as usize) {
            if wrong.end <= width {
                *wrong = 0..0;
            } else {
                wrong.start = wrong.start.max(width);
            }
        }
    }
}

/// The first pixels of the first lines
pub(crate) struct Copied {
    pub size: [u32; 2],
    pub version: u64,
    pub image: Image,
}

/// Places in the card's memory as addresses, for pictures that stay on the device.
/// Nobody may write what is read there, or read what gets newer pixels.
pub(crate) struct Places<'a>(pub &'a dyn Cells);

impl Places<'_> {
    fn check(&self, place: u32, bytes: usize, held: Held) {
        debug_assert!(
            self.0.is_reserved(place..place + bytes as u32, held),
            "{bytes:#x} bytes at {place:#x} are not reserved for {held:?}"
        );
    }
}

impl Memory for Places<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.check(address, to.len(), Held::Copy);
        self.0.load(address, to);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.check(address, from.len(), Held::Newer);
        self.0.store(address, from);
    }
}

impl Kind {
    pub fn color(target: &Target, place: u32) -> Self {
        let mut target = Target {
            index: 0,
            address: place,
            ..*target
        };
        target.layout.swap = Swap::None;
        Self::Color(target)
    }

    pub fn depth(depth: &Depth, place: u32) -> Self {
        let mut depth = Depth {
            address: place,
            compare: Compare::Always,
            write: false,
            ..*depth
        };
        depth.layout.swap = Swap::None;
        Self::Depth(depth)
    }

    /// Whether an image has the same values as the card's memory. If not, it must
    /// go through there after each draw, as the next one would see colors that
    /// are more exact than on the card, or channels that do not exist there.
    ///
    /// Depth is a little more exact if the device has floats for it. The card
    /// compares like with like, and so does the device.
    pub fn is_exact(&self, packs: bool) -> bool {
        let Self::Color(target) = self else {
            return true;
        };
        if surface::is_packed(surface::color_format(target, packs)) {
            return true;
        }
        let channels = target.components.map(|channel| 1 << channel as u32);
        let has_all = channels.iter().fold(0, |all, channel| all | channel) == 0b1111;
        let formats = [ColorFormat::Argb8888, ColorFormat::Argb32323232];
        let is_whole = target.format == ColorFormat::Argb8888 || target.float;
        has_all && is_whole && formats.contains(&target.format)
    }

    pub fn place(&self) -> u32 {
        match self {
            Self::Color(target) => target.address,
            Self::Depth(depth) => depth.address,
        }
    }

    /// Pixels in a line
    pub fn pitch(&self) -> u32 {
        match self {
            Self::Color(target) => target.pitch,
            Self::Depth(depth) => depth.pitch,
        }
    }

    /// Of a pixel
    fn bytes(&self) -> u32 {
        match self {
            Self::Color(target) => target.format.bytes(),
            Self::Depth(depth) => surface::depth_bytes(depth),
        }
    }

    pub fn tiling(&self) -> Tiling {
        let layout = match self {
            Self::Color(target) => target.layout,
            Self::Depth(depth) => depth.layout,
        };
        Tiling::new(layout, self.bytes(), self.pitch() * self.bytes())
    }

    fn read(&self, area: Rectangle, card: &dyn Cells) -> Surface {
        let layout = match self {
            Self::Color(target) => target.layout,
            Self::Depth(depth) => depth.layout,
        };
        let (place, pitch) = (self.place(), self.pitch());
        Surface::read(place, layout, self.bytes(), pitch, area, &mut Places(card))
    }

    /// The pixels in the device's format
    pub fn decode(&self, known: &Shared, area: Rectangle, card: &dyn Cells) -> Vec<u8> {
        let mut data = Vec::new();
        let mut surface = self.read(area, card);
        match self {
            Self::Color(target) => {
                surface::decode_color(target, known.packs_colors, &mut surface, &mut data);
            }
            Self::Depth(depth) => {
                surface::decode_depth(depth.format, known.depth, &mut surface, &mut data);
            }
        }
        data
    }

    /// Puts pixels in the device's format into the card's memory.
    pub fn encode(&self, known: &Shared, area: Rectangle, data: &[u8], card: &dyn Cells) {
        if let Self::Color(target) = self
            && surface::write_colors(target, known.packs_colors, data, area, &mut Places(card))
        {
            return;
        }
        let mut surface = self.read(area, card);
        match self {
            Self::Color(target) => {
                surface::encode_color(target, known.packs_colors, data, &mut surface);
            }
            Self::Depth(depth) => {
                surface::encode_depth(depth.format, known.depth, data, &mut surface)
            }
        }
        surface.write(&mut Places(card));
    }
}

impl Kept {
    /// A picture of which nothing is here yet
    pub fn new(kind: Kind, image: Image, format: vk::Format, height: u32, now: u64) -> Self {
        let has_stencils = aspects(format).contains(vk::ImageAspectFlags::STENCIL);
        let stencils = if has_stencils { height as usize } else { 0 };
        Self {
            kind,
            image,
            format,
            width: kind.pitch(),
            height,
            tiling: kind.tiling(),
            newer: None,
            stale: 0..height,
            version: 0,
            copies: Vec::new(),
            samples: None,
            used: now,
            stencils: vec![Stencils::default(); stencils],
        }
    }

    /// These stencils came from the card's memory, for whole lines from this one on.
    pub fn note_stencils(&mut self, top: u32, stencils: &[u8]) {
        let lines = stencils.chunks_exact(self.width as usize);
        for (known, line) in self.stencils.iter_mut().skip(top as usize).zip(lines) {
            let first = line[0];
            let is_other = |one: &u8| *one != first;
            let start = line.iter().position(is_other);
            let end = line.iter().rposition(is_other);
            let others = start
                .zip(end)
                .map(|(start, end)| start as u32..end as u32 + 1);
            let others = others.unwrap_or_default();
            *known = Stencils { first, others };
        }
    }

    /// The stencil with which most of these lines begin, and the columns around all that
    /// are not like it. None if the picture has no stencils
    pub fn guess_stencil(&self, lines: &Range<u32>) -> Option<(u8, Vec<Range<u32>>)> {
        let lines = self
            .stencils
            .get(lines.start as usize..lines.end as usize)?;
        let mut counts = [0_u32; 256];
        for line in lines {
            counts[usize::from(line.first)] += 1;
        }
        // The lowest one of several
        let most = (0..=u8::MAX)
            .rev()
            .max_by_key(|n| counts[usize::from(*n)])?;
        let wrong = lines.iter().map(|line| match line.first == most {
            true => line.others.clone(),
            false => 0..self.width,
        });
        (!lines.is_empty()).then(|| (most, wrong.collect()))
    }

    /// What to draw to with so many samples
    pub fn target(&self, samples: vk::SampleCountFlags) -> &Image {
        match &self.samples {
            Some(several) if several.count == samples => &several.image,
            _ => &self.image,
        }
    }

    /// Somebody changed lines of `image`.
    pub fn outdate_samples(&mut self, lines: &Range<u32>) {
        if let Some(samples) = &mut self.samples {
            samples.old = hull(&samples.old, lines);
        }
    }

    /// All that the device may still use
    pub fn into_images(self) -> impl Iterator<Item = Image> {
        let copies = self.copies.into_iter().map(|copy| copy.image);
        let samples = self.samples.map(|samples| samples.image);
        copies.chain(samples).chain([self.image])
    }

    pub fn bytes(&self) -> u64 {
        let bytes = |[width, height]: [u32; 2]| Shape::target(self.format, width, height).bytes();
        let all = bytes([self.width, self.height]);
        let samples = self.samples.iter();
        let samples = samples.map(|samples| all * u64::from(samples.count.as_raw()));
        let copies = self.copies.iter().map(|copy| bytes(copy.size));
        let images = [all].into_iter().chain(samples).chain(copies);
        images.map(|bytes| bytes.max(LEAST_IMAGE)).sum()
    }

    /// Where these lines are in the card's memory
    pub fn places(&self, lines: Range<u32>) -> Range<u32> {
        let bytes = self.tiling.lines(lines.start, lines.end);
        let place = self.kind.place();
        place + bytes.start..place + bytes.end
    }

    /// All lines that have something at these places
    pub fn lines(&self, places: &Range<u32>) -> Range<u32> {
        let all = self.places(0..self.height);
        let (start, end) = (places.start.max(all.start), places.end.min(all.end));
        if start >= end {
            return 0..0;
        }
        // Lines come in groups with the height of a tile.
        let group = self.tiling.lines(0, 1).end;
        let unit = self.tiling.height_unit();
        let first = (start - all.start) / group * unit;
        let last = (end - all.start).div_ceil(group) * unit;
        self.whole_blocks(first..last)
    }

    /// Copies of depth start with a block: from others, the device of
    /// [`DEPTH_BLOCK`] gets the lines of the first block in a wrong order.
    pub fn whole_blocks(&self, lines: Range<u32>) -> Range<u32> {
        let block = match self.kind {
            Kind::Color(_) => 1,
            Kind::Depth(_) => DEPTH_BLOCK,
        };
        let end = lines.end.next_multiple_of(block);
        lines.start / block * block..end.min(self.height)
    }

    /// Which lines to read to have at least these up to date, and which are stale
    /// after that
    pub fn needed(&self, lines: Range<u32>) -> (Range<u32>, Range<u32>) {
        let Range { start, end } = self.stale;
        let needed = start.max(lines.start)..end.min(lines.end);
        // Stale lines follow each other, so those that stay must be on one side.
        if needed.is_empty() {
            (0..0, start..end)
        } else if needed.start == start {
            let rest = needed.end..end;
            (needed, if rest.is_empty() { 0..0 } else { rest })
        } else if needed.end == end {
            let rest = start..needed.start;
            (needed, rest)
        } else {
            (start..end, 0..0)
        }
    }

    /// The pages that others must not use while somebody draws to these lines, if
    /// that is not so already. Before that, places that are `read` get up to date in
    /// the memory, which may end that this picture is newer.
    pub fn reservation(&self, drawn: &Range<u32>, read: &[Range<u32>]) -> Vec<(Range<u32>, Held)> {
        let before = self.newer_lines();
        let lines = hull(&before, &self.whole_blocks(drawn.clone()));
        let all = self.places(before.clone());
        let page = |place: u32| place / PAGE;
        let is_read = !before.is_empty()
            && read
                .iter()
                .any(|read| page(read.start) <= page(all.end) && page(all.start) <= page(read.end));
        // Then it may have to read others, too.
        let needed = match is_read {
            true => self.stale.clone(),
            false => self.needed(lines.clone()).0,
        };
        let mut pages = Vec::new();
        if !needed.is_empty() {
            pages.push((self.places(needed), Held::Copy));
        }
        if is_read || lines != before {
            pages.push((self.places(lines), Held::Newer));
        }
        pages
    }

    pub fn newer_lines(&self) -> Range<u32> {
        self.newer
            .map_or(0..0, |[_, top, _, height]| top..top + height)
    }

    /// Whether the picture has something in the page at this place
    pub fn held(&self, page: u32) -> Held {
        let lines = self.lines(&(page..page.saturating_add(PAGE)));
        if lines.is_empty() {
            Held::No
        } else if overlap(&lines, &self.newer_lines()) {
            Held::Newer
        } else if self.stale.start <= lines.start && lines.end <= self.stale.end {
            Held::No
        } else {
            Held::Copy
        }
    }

    /// Whether this texture is the start of the picture, with the same colors
    pub fn is_texture(&self, texture: &Texture, place: u32) -> bool {
        let Kind::Color(target) = self.kind else {
            return false;
        };
        let Some(level) = texture.levels().next() else {
            return false;
        };
        let has_same_bits = match (target.format, texture.format) {
            (ColorFormat::Argb8888, TextureFormat::X8Y8Z8W8) => true,
            (ColorFormat::Argb1555, TextureFormat::X1Y5Z5W5)
            | (ColorFormat::Rgb565, TextureFormat::X5Y6Z5) => surface::is_packed(self.format),
            _ => false,
        };
        let has_alpha = target.format != ColorFormat::Rgb565;
        let same_order = (0..)
            .zip(texture.swizzle)
            .all(|(channel, source)| match source {
                TextureSource::Component(n) => {
                    (channel < 3 || has_alpha)
                        && target.components[n as usize & 3] as usize == channel
                }
                // The device gives this for a picture without alpha.
                source => channel == 3 && !has_alpha && source == TextureSource::One,
            });
        same_order
            && target.address == place
            && has_same_bits
            && texture.has_bytes()
            && target.pitch * self.kind.bytes() == level.pitch
            && target.layout == level.layout
            && texture.kind == TextureKind::Plane
            && texture.levels == 1
            && texture.width <= self.width
            && texture.height <= self.height
    }

    /// Which channel is in which byte, for colors of 32 bits
    pub fn components(&self) -> Option<[Channel; 4]> {
        match self.kind {
            Kind::Color(target) if target.format == ColorFormat::Argb8888 => {
                Some(target.components)
            }
            _ => None,
        }
    }

    /// Whether all these pixels, whose picture starts at this place, are colors
    /// of 32 bits in this picture, in this order if it matters
    pub fn has(
        &self,
        pixels: &Pixels,
        place: u32,
        [width, height]: [u32; 2],
        components: Option<[Channel; 4]>,
    ) -> bool {
        let Kind::Color(target) = self.kind else {
            return false;
        };
        let fits = |start: u32, count, all| start.checked_add(count).is_some_and(|end| end <= all);
        self.components().is_some()
            && (components.is_none() || components == self.components())
            && target.address == place
            && target.pitch * 4 == pixels.pitch
            && target.layout == pixels.layout
            && fits(pixels.at[0], width, self.width)
            && fits(pixels.at[1], height, self.height)
    }

    /// How to copy these pixels from or to a buffer
    pub fn parts(&self, area: Rectangle, offset: usize) -> Vec<vk::BufferImageCopy> {
        let count = area[2] as usize * area[3] as usize;
        let known = [
            (vk::ImageAspectFlags::COLOR, 0),
            (vk::ImageAspectFlags::DEPTH, 0),
            // Behind the depth, which has four bytes then
            (vk::ImageAspectFlags::STENCIL, count * 4),
        ];
        let known = known.into_iter();
        known
            .filter(|(aspect, _)| aspects(self.format).contains(*aspect))
            .map(|(aspect, more)| {
                let part = self.image.part(aspect, 0, 0, offset + more);
                part.image_offset(vk::Offset3D {
                    x: area[0] as i32,
                    y: area[1] as i32,
                    z: 0,
                })
                .image_extent(vk::Extent3D {
                    width: area[2],
                    height: area[3],
                    depth: 1,
                })
            })
            .collect()
    }

    /// Bytes of these pixels in a buffer
    pub fn buffer_bytes(&self, area: Rectangle) -> usize {
        let pixel = match self.format {
            vk::Format::D16_UNORM => 2,
            vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT => 5,
            vk::Format::R32G32B32A32_SFLOAT => 16,
            format if surface::is_packed(format) => 2,
            _ => 4,
        };
        area[2] as usize * area[3] as usize * pixel
    }
}

pub(crate) fn overlap(a: &Range<u32>, b: &Range<u32>) -> bool {
    a.start.max(b.start) < a.end.min(b.end)
}

/// Around both
pub(crate) fn hull(a: &Range<u32>, b: &Range<u32>) -> Range<u32> {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.clone(),
        (_, true) => a.clone(),
        _ => a.start.min(b.start)..a.end.max(b.end),
    }
}

pub(crate) fn around(a: Rectangle, b: Rectangle) -> Rectangle {
    let [left, top] = [0, 1].map(|n| a[n].min(b[n]));
    let [right, bottom] = [0, 1].map(|n| (a[n] + a[n + 2]).max(b[n] + b[n + 2]));
    [left, top, right - left, bottom - top]
}
