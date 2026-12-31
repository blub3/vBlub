//! Draws what the card's registers describe

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use vblub_radeon::device::{Held, PixelCopy, Pixels};
use vblub_radeon::draw::{Draw, Fill, Filter, Target, Texture, Topology};
use vblub_radeon::shader::fragment::TARGETS;
use vblub_radeon::spirv::{
    self, Compare, FRAGMENT_ALPHA, FRAGMENT_BINDING, FRAGMENT_BORDERS, FRAGMENT_OLD, Logic, Lookup,
    Output, PointSize, TEXTURE_BINDING, TEXTURE_UNITS, VERTEX_BINDING,
};
use vblub_radeon::tiling::Tiling;

use crate::batch::{Batches, Open};
use crate::buffer::Buffer;
use crate::count::{Counter, Query};
use crate::gpu::Shared;
use crate::image::{Image, Shape, aspects};
use crate::kept::{self, Copied, Kept, Kind, PAGE};
use crate::limits::{self, LARGEST_DRAW};
use crate::pipeline::{Framebuffer, Layout, Pipeline, Shaders, State, TEXTURE, UNIFORM};
use crate::surface::{self, Rectangle, Surface};
use crate::texture::{self, Border, Textures, Upload};
use crate::{Error, Gpu, bounds};

mod logic;
mod samples;

use logic::imitation;
use samples::FirstSample;

/// The address space of the card. Bytes that do not exist read as zero.
pub trait Memory {
    fn read(&mut self, address: u32, to: &mut [u8]);
    fn write(&mut self, address: u32, from: &[u8]);

    /// The card's own memory, if pictures in it may stay on the device
    fn card(&self) -> Option<&dyn Cells> {
        None
    }

    /// A number that is another one whenever something may have changed that a draw
    /// reads. Without one, textures are read again for each draw.
    fn version(&self) -> Option<u64> {
        None
    }

    /// Whether an address is on the card, and not in the memory of the host. Only
    /// targets there have their bytes swapped.
    fn is_on_card(&self, address: u32) -> bool {
        self.card()
            .is_none_or(|card| card.place(address, 1).is_some())
    }
}

/// The card's own memory. Places are offsets from its start.
pub trait Cells {
    /// Where something at an address is, if all of its bytes are on the card
    fn place(&self, address: u32, bytes: u32) -> Option<u32>;
    fn load(&self, place: u32, to: &mut [u8]);
    fn store(&self, place: u32, from: &[u8]);
    /// The renderer is about to hold these pages, or to read them and write all of
    /// them back (`Copy`). When this returns, nobody uses them against that. There is
    /// one call for all pages of a draw or a copy, before it reads any.
    fn reserve(&self, pages: &[(Range<u32>, Held)]);
    /// The draw or copy is over. What nobody holds is free again.
    fn end_reservation(&self);
    /// Whether these pages are held or reserved at least like that. Only debug builds
    /// ask.
    fn is_reserved(&self, places: Range<u32>, held: Held) -> bool;
    /// From now on, others need [`Renderer::settle`] before some accesses to the
    /// page at this place. If that is more than before, the page is reserved.
    fn hold(&self, place: u32, held: Held);
    /// Whether something at this address may be different since a
    /// [`next_version`](Self::next_version). To ask for it can make later writes there
    /// slower, as they have to be noticed.
    fn has_changed(&self, _address: u32, _bytes: u32, _version: u64) -> bool {
        true
    }
    /// To call after something was read. Stands for its contents.
    fn next_version(&self) -> u64 {
        0
    }
    /// So many bytes of textures were read or decoded for a draw. That takes time, and
    /// everything else of the machine waits.
    fn note_work(&self, _bytes: u64) {}
}

impl Cells for vblub_radeon::device::Memory {
    fn place(&self, address: u32, bytes: u32) -> Option<u32> {
        let last = address.checked_add(bytes.checked_sub(1)?)?;
        let place = self.on_card(address)? as u32;
        self.on_card(last).map(|_| place)
    }

    fn load(&self, place: u32, to: &mut [u8]) {
        self.load(place, to);
    }

    fn store(&self, place: u32, from: &[u8]) {
        self.store(place, from);
    }

    fn reserve(&self, pages: &[(Range<u32>, Held)]) {
        self.reserve(pages);
    }

    fn end_reservation(&self) {
        self.end_reservation();
    }

    fn note_work(&self, bytes: u64) {
        self.note_work(bytes);
    }

    fn is_reserved(&self, places: Range<u32>, held: Held) -> bool {
        self.is_reserved(places, held)
    }

    fn hold(&self, place: u32, held: Held) {
        self.hold(place, held);
    }

    fn has_changed(&self, address: u32, bytes: u32, version: u64) -> bool {
        self.has_changed(address, bytes, version)
    }

    fn next_version(&self) -> u64 {
        self.next_version()
    }
}

/// Every device has as many.
const INPUTS: u32 = 16;
/// Uniform blocks may have to start at multiples of this on some devices, but of
/// no more.
pub(crate) const ALIGNMENT: usize = 256;
/// How many images for targets, and how many pipelines are kept
const IMAGES: usize = 32;
const PIPELINES: usize = 1024;
/// For all these images, besides those of one draw
const IMAGE_BYTES: u64 = 256 << 20;
/// What is left of the pictures when there were too many. To let go of one means to
/// wait for the device, so it is not done for each new one.
const LEFT_IMAGES: usize = IMAGES / 4 * 3;
const LEFT_IMAGE_BYTES: u64 = IMAGE_BYTES / 4 * 3;

/// Draws one after the other and keeps what the next ones may need.
pub struct Renderer {
    // First, as it waits until the device needs nothing of the rest any more
    batches: Batches,
    counter: Counter,
    kept: Vec<Kept>,
    layout: Layout,
    pipelines: HashMap<State, Pipeline>,
    shaders: Shaders,
    targets: Vec<Image>,
    shapes: Vec<Shape>,
    first_samples: Vec<FirstSample>,
    is_smooth: bool,
    starts_at_first_pixel: bool,
    textures: Textures,
    to_device: Option<Buffer>,
    from_device: Option<Buffer>,
    missing: BTreeSet<&'static str>,
    waited: Duration,
    searches: u64,
    /// Draws and copies so far. Pictures remember when somebody needed them last.
    now: u64,
    // Last, as it waits until everything is done
    gpu: Gpu,
}

const ONE_SAMPLE: vk::SampleCountFlags = vk::SampleCountFlags::TYPE_1;

/// Where on the card something is that has to be up to date in the memory
fn settled_places(address: u32, bytes: u32, card: &dyn Cells) -> Option<Range<u32>> {
    if let Some(place) = card.place(address, bytes) {
        return Some(place..place + bytes);
    }
    // It may still begin or end there.
    let last = address.wrapping_add(bytes.saturating_sub(1));
    let is_near = [address, last]
        .iter()
        .any(|at| card.place(*at, 1).is_some());
    is_near.then_some(0..u32::MAX)
}

/// The pages on the card with something at these addresses, which may also begin or
/// end elsewhere
fn pages_at(address: u32, bytes: u32, card: &dyn Cells) -> impl Iterator<Item = Range<u32>> {
    let offsets = (0..bytes)
        .step_by(PAGE as usize)
        .chain(bytes.checked_sub(1));
    offsets.filter_map(move |offset| {
        let place = card.place(address.wrapping_add(offset), 1)?;
        Some(place..place + 1)
    })
}

/// What a draw takes out of the card's memory and puts back: also pixels between
/// those that it changes
fn copied_pages(draw: &Draw, area: Rectangle, card: &dyn Cells) -> Vec<(Range<u32>, Held)> {
    let [_, top, _, height] = area;
    let targets = draw.targets.iter();
    let targets = targets.map(|t| (t.address, t.layout, t.format.bytes(), t.pitch));
    let depth = draw.depth.iter();
    let depth = depth.map(|d| (d.address, d.layout, surface::depth_bytes(d), d.pitch));
    let all = targets
        .chain(depth)
        .flat_map(|(address, layout, bytes, pitch)| {
            let tiling = Tiling::new(layout, bytes, pitch.wrapping_mul(bytes));
            let lines = tiling.lines(top, top + height);
            pages_at(address.wrapping_add(lines.start), lines.len() as u32, card)
        });
    all.map(|places| (places, Held::Copy)).collect()
}

/// A memory of which only reserved pages are read and written, as far as they are on
/// the card
struct Reserved<'a>(&'a mut dyn Memory);

impl Reserved<'_> {
    fn check(&self, address: u32, bytes: usize) {
        if cfg!(debug_assertions)
            && let Some(card) = self.0.card()
        {
            for places in pages_at(address, bytes as u32, card) {
                assert!(
                    card.is_reserved(places.clone(), Held::Copy),
                    "{places:#x?} is not reserved"
                );
            }
        }
    }
}

impl Memory for Reserved<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.check(address, to.len());
        self.0.read(address, to);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.check(address, from.len());
        self.0.write(address, from);
    }

    fn is_on_card(&self, address: u32) -> bool {
        self.0.is_on_card(address)
    }
}

/// A target or the depth, during a draw
struct Attachment {
    surface: Surface,
    /// Its image in `Renderer::targets`
    image: usize,
    /// Where its pixels are in the buffer on the way back
    offset: usize,
    copies: Vec<vk::BufferImageCopy>,
    /// The same for the way to the device
    uploads: Vec<vk::BufferImageCopy>,
    bytes: usize,
}

/// What a renderer knows before it prepares a draw
struct Known<'a> {
    /// The place in the targets where the images start
    origin: [u32; 2],
    /// Views of some textures by their units
    views: &'a [(u8, vk::ImageView)],
    samples: vk::SampleCountFlags,
    /// What is in the targets now, if the shader needs it, and the size of these
    /// pictures
    old: &'a [vk::ImageView],
    size: [u32; 2],
}

/// What a draw needs besides its targets
struct Prepared {
    uploads: Vec<Upload>,
    units: Vec<(u8, vk::ImageView, vk::Sampler)>,
    /// Offset and size of the uniform blocks in the data, which also has the
    /// vertices and indices
    blocks: [(usize, usize); 2],
    vertices: usize,
    indices: usize,
    state: State,
}

/// A draw, and where its parts are on the device
struct Pass<'a> {
    draw: &'a Draw,
    shared: &'a Shared,
    layout: vk::PipelineLayout,
    set: vk::DescriptorSet,
    pipeline: &'a Pipeline,
    /// Which pixels change
    area: Rectangle,
    /// Which pixel of the targets is the first one of the images
    origin: [u32; 2],
    buffer: vk::Buffer,
    vertices: usize,
    indices: usize,
    count: usize,
    depth_format: Option<vk::Format>,
    query: Option<Query>,
}

impl Pass<'_> {
    /// # Safety
    ///
    /// Everything exists until the commands are done, fits to the pipeline, and
    /// the images have the layout `GENERAL`.
    unsafe fn begin(
        &self,
        framebuffer: &Framebuffer,
        device: &ash::Device,
        commands: vk::CommandBuffer,
    ) {
        let [x, y] = self.origin;
        let [left, top, width, height] = self.area;
        let begin = vk::RenderPassBeginInfo::default()
            .render_pass(self.pipeline.pass)
            .framebuffer(framebuffer.framebuffer)
            .render_area(rectangle([left - x, top - y, width, height]));
        // SAFETY: as demanded above
        unsafe {
            if let Some(query) = self.query {
                query.prepare(device, commands);
            }
            device.cmd_begin_render_pass(commands, &begin, vk::SubpassContents::INLINE);
        }
    }

    /// # Safety
    ///
    /// After [`begin`](Self::begin), or in a pass that draws to the same, if this
    /// one has no query
    unsafe fn record(&self, device: &ash::Device, commands: vk::CommandBuffer) {
        let Self { draw, shared, .. } = self;
        let [x, y] = self.origin;
        let [left, top, width, height] = self.area;
        let viewport = viewport(draw, x, y);
        // SAFETY: as demanded above
        unsafe {
            let graphics = vk::PipelineBindPoint::GRAPHICS;
            if let Some(query) = self.query {
                query.begin(device, commands);
            }
            device.cmd_bind_pipeline(commands, graphics, self.pipeline.pipeline);
            let sets = [self.set];
            device.cmd_bind_descriptor_sets(commands, graphics, self.layout, 0, &sets, &[]);
            device.cmd_bind_vertex_buffers(commands, 0, &[self.buffer], &[self.vertices as u64]);
            let kind = vk::IndexType::UINT32;
            device.cmd_bind_index_buffer(commands, self.buffer, self.indices as u64, kind);
            device.cmd_set_viewport(commands, 0, &[viewport]);
            device.cmd_set_blend_constants(commands, &draw.blend_constant);
            let bias = depth_bias(draw, self.depth_format);
            device.cmd_set_depth_bias(commands, bias[0], 0.0, bias[1]);
            let wide = shared.features.wide_lines != 0;
            let limits = shared.limits.line_width_range;
            let line = if wide { draw.line_width } else { 1.0 };
            device.cmd_set_line_width(commands, limited(line, limits[0].min(1.0), limits[1]));
            let faces = vk::StencilFaceFlags::FRONT_AND_BACK;
            let stencil = draw.stencil.map_or([0; 3], |s| {
                [s.compare_mask, s.write_mask, s.reference].map(u32::from)
            });
            device.cmd_set_stencil_compare_mask(commands, faces, stencil[0]);
            device.cmd_set_stencil_write_mask(commands, faces, stencil[1]);
            device.cmd_set_stencil_reference(commands, faces, stencil[2]);
            for part in &draw.areas {
                let (right, bottom) = (left + width, top + height);
                let [from_x, to_x] = [part.left, part.right].map(|x| x.clamp(left, right));
                let [from_y, to_y] = [part.top, part.bottom].map(|y| y.clamp(top, bottom));
                if from_x >= to_x || from_y >= to_y {
                    continue;
                }
                let size = [to_x - from_x, to_y - from_y];
                let scissor = rectangle([from_x - x, from_y - y, size[0], size[1]]);
                device.cmd_set_scissor(commands, 0, &[scissor]);
                device.cmd_draw_indexed(commands, self.count as u32, 1, 0, 0, 0);
            }
            if let Some(query) = self.query {
                query.end(device, commands);
            }
        }
    }
}

impl Renderer {
    pub fn new(gpu: Gpu) -> Result<Self, Error> {
        Ok(Self {
            batches: Batches::new(&gpu)?,
            counter: Counter::new(&gpu.shared)?,
            kept: Vec::new(),
            layout: Layout::new(&gpu.shared)?,
            pipelines: HashMap::new(),
            shaders: Shaders::default(),
            targets: Vec::new(),
            shapes: Vec::new(),
            first_samples: Vec::new(),
            is_smooth: true,
            starts_at_first_pixel: false,
            textures: Textures::default(),
            to_device: None,
            from_device: None,
            missing: BTreeSet::new(),
            waited: Duration::ZERO,
            searches: 0,
            now: 0,
            gpu,
        })
    }

    pub fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// Whether to draw with several samples per pixel if the guest wants that. It
    /// looks better and takes longer.
    pub fn set_smooth(&mut self, is_smooth: bool) {
        self.is_smooth = is_smooth;
    }

    /// Draws that go through the memory take all pixels from the first one of the targets
    /// on, not only those that they reach. Then the device rounds places as it does in
    /// pictures that stay on it, so that both can be compared. It is slower.
    pub fn set_starts_at_first_pixel(&mut self, starts: bool) {
        self.starts_at_first_pixel = starts;
    }

    /// Counts the pixels that draws change from now on, beginning with zero.
    pub fn count_pixels(&mut self) {
        self.counter.start();
    }

    /// How many pixels there were since [`count_pixels`](Self::count_pixels), if
    /// that was called. Waits for the device. A pixel counts once for each draw
    /// that changes it.
    pub fn counted(&mut self) -> Result<Option<u64>, Error> {
        self.batches.finish()?;
        self.counter.sum()
    }

    /// What draws wanted and did not get
    pub fn missing(&self) -> &BTreeSet<&'static str> {
        &self.missing
    }

    /// Roughly the memory of the images that are kept for targets
    pub fn image_bytes(&self) -> u64 {
        let kept = self.kept.iter().map(Kept::bytes);
        let targets = self.shapes.iter().map(|shape| shape.bytes());
        kept.chain(targets.map(|bytes| bytes.max(limits::LEAST_IMAGE)))
            .sum()
    }

    /// How long all draws together waited for the device
    pub fn waited(&self) -> Duration {
        self.waited + self.batches.waited()
    }

    /// How many draws needed a search for the pixels that they can reach. That can take
    /// longer than all the rest of a draw.
    pub fn searches(&self) -> u64 {
        self.searches
    }

    /// Draws what is in the targets in the memory, or in newer pictures of them.
    /// After an error nothing has changed there.
    pub fn draw(&mut self, draw: &Draw, memory: &mut dyn Memory) -> Result<(), Error> {
        let narrowed = narrowed(draw);
        let draw = narrowed.as_ref().unwrap_or(draw);
        let colorless = colorless(draw);
        let draw = colorless.as_ref().unwrap_or(draw);
        let Some(whole) = whole_area(draw) else {
            return Ok(());
        };
        let indices = indices(draw);
        if indices.is_empty() {
            return Ok(());
        }
        let shared = self.gpu.shared.clone();
        check(draw, &shared)?;
        let is_small = |area| {
            limits::draw_bytes(draw, area, indices.len(), shared.packs_colors) <= LARGEST_DRAW
        };
        let kinds = memory.card().and_then(|card| self.kinds(draw, whole, card));
        let is_known = kinds
            .as_ref()
            .is_some_and(|kinds| self.has_all(draw, whole, kinds));
        let area = if is_known && is_small(whole) {
            whole
        } else {
            self.searches += 1;
            let area @ [_, _, width, height] = bounds::reached(draw, whole);
            if width == 0 || height == 0 {
                return Ok(());
            }
            if !is_small(area) {
                return Err(Error::TooMuch);
            }
            area
        };
        self.note_missing(draw, &shared);
        self.now += 1;
        if let (Some(kinds), Some(card)) = (&kinds, memory.card()) {
            self.note_use(draw, kinds, card);
        }
        self.tidy(memory)?;
        if self.counter.is_full() {
            self.counted()?;
        }
        let result = self.draw_somewhere(draw, whole, area, kinds, &indices, memory);
        if let Some(card) = memory.card() {
            card.end_reservation();
        }
        if result.is_err() {
            // Some may be waiting for contents that they never get.
            self.batches.finish()?;
            self.textures.clear();
        }
        result
    }

    fn draw_somewhere(
        &mut self,
        draw: &Draw,
        whole: Rectangle,
        area: Rectangle,
        kinds: Option<Vec<(Kind, vk::Format)>>,
        indices: &[u32],
        memory: &mut dyn Memory,
    ) -> Result<(), Error> {
        if let Some(kinds) = kinds {
            return self.draw_kept(draw, whole, area, kinds, indices, memory);
        }
        // The slow way
        let area = if self.starts_at_first_pixel {
            let all = [0, 0, area[0] + area[2], area[1] + area[3]];
            let packs = self.gpu.shared.packs_colors;
            if limits::draw_bytes(draw, all, indices.len(), packs) > LARGEST_DRAW {
                return Err(Error::TooMuch);
            }
            all
        } else {
            area
        };
        if let Some(card) = memory.card() {
            card.reserve(&copied_pages(draw, area, card));
            for target in &draw.targets {
                let bytes = target.pitch.saturating_mul(target.format.bytes());
                let tiling = Tiling::new(target.layout, target.format.bytes(), bytes);
                let bytes = tiling.lines(0, whole[1] + whole[3]).end;
                self.settle_address(target.address, bytes, true, card)?;
            }
            if let Some(depth) = &draw.depth {
                let size = surface::depth_bytes(depth);
                let tiling = Tiling::new(depth.layout, size, depth.pitch.saturating_mul(size));
                let bytes = tiling.lines(0, whole[1] + whole[3]).end;
                self.settle_address(depth.address, bytes, true, card)?;
            }
            for texture in &draw.textures {
                let bytes = u32::try_from(texture.size()).unwrap_or(u32::MAX);
                self.settle_address(texture.address, bytes, false, card)?;
            }
        }
        self.batches.finish()?;
        self.draw_copied(draw, area, indices, memory)
    }

    /// Remembers that this draw needs the pictures that it goes to, and those that are
    /// its textures, as far as they are here.
    fn note_use(&mut self, draw: &Draw, kinds: &[(Kind, vk::Format)], card: &dyn Cells) {
        for texture in &draw.textures {
            let bytes = u32::try_from(texture.size()).unwrap_or(u32::MAX);
            let place = card.place(texture.address, bytes);
            if let Some(n) = place.and_then(|place| self.source(texture, place)) {
                self.kept[n].used = self.now;
            }
        }
        for kept in &mut self.kept {
            if kinds.iter().any(|(kind, _)| kept.kind == *kind) {
                kept.used = self.now;
            }
        }
    }

    /// Frees what is kept if it is too much.
    fn tidy(&mut self, memory: &dyn Memory) -> Result<(), Error> {
        let has_many_images = self.targets.len().max(self.kept.len()) > IMAGES;
        let has_images = has_many_images || self.image_bytes() > IMAGE_BYTES;
        // They name shaders by numbers.
        let has_pipelines = self.pipelines.len().max(self.shaders.len()) > PIPELINES;
        if !(has_images || has_pipelines || self.textures.are_many()) {
            return Ok(());
        }
        self.batches.finish()?;
        self.textures.tidy();
        if has_images {
            // Nothing gets lost with these, so they go first.
            self.targets.clear();
            self.shapes.clear();
            for kept in &mut self.kept {
                kept.copies.clear();
            }
            self.drop_unused(memory.card())?;
        }
        if has_pipelines {
            self.pipelines.clear();
            self.shaders = Shaders::default();
        }
        Ok(())
    }

    /// Lets go of the pictures that nobody has needed for the longest time, until there is
    /// room for new ones. Samples and what `spread` did not know get lost with a picture,
    /// so those in use must stay, and all that this draw needs do.
    fn drop_unused(&mut self, card: Option<&dyn Cells>) -> Result<(), Error> {
        let mut order: Vec<_> = (0..self.kept.len()).collect();
        order.sort_by_key(|&n| self.kept[n].used);
        let (mut count, mut bytes) = (self.kept.len(), self.image_bytes());
        order.retain(|&n| {
            let kept = &self.kept[n];
            let is_much = count > LEFT_IMAGES || bytes > LEFT_IMAGE_BYTES;
            let goes = is_much && kept.used < self.now;
            if goes {
                count -= 1;
                bytes -= kept.bytes();
            }
            goes
        });
        if let Some(card) = card {
            self.write_back(&order, card)?;
        }
        // Commands for the way back may still use the images.
        self.batches.finish()?;
        // From the end on, so that the other numbers stay right.
        order.sort_unstable_by_key(|&n| std::cmp::Reverse(n));
        for n in order {
            let old = self.kept.swap_remove(n);
            if let Some(card) = card {
                self.hold(old.places(0..old.height), card);
            }
        }
        Ok(())
    }

    /// Takes the pixels of the targets from the memory, and puts them back after
    /// the draw.
    fn draw_copied(
        &mut self,
        draw: &Draw,
        area: Rectangle,
        indices: &[u32],
        memory: &mut dyn Memory,
    ) -> Result<(), Error> {
        let [left, top, width, height] = area;
        let shared = self.gpu.shared.clone();
        let limits = &shared.limits;
        if width > limits.max_framebuffer_width || height > limits.max_framebuffer_height {
            return Err(Error::TooMuch);
        }
        let memory = &mut Reserved(memory);
        // Everything for the device goes into one buffer.
        let mut data = Vec::new();
        let mut from = 0;
        let mut attachments = Vec::new();
        for target in &draw.targets {
            let bytes = target.format.bytes();
            let (address, pitch) = (target.address, target.pitch);
            let mut surface = Surface::read(address, target.layout, bytes, pitch, area, memory);
            let format = surface::color_format(target, shared.packs_colors);
            let start = align(&mut data);
            surface::decode_color(target, shared.packs_colors, &mut surface, &mut data);
            let shape = Shape::target(format, width, height);
            let image = self.image(&shared, shape, &attachments, &[])?;
            attachments.push(self.attachment(surface, image, format, start, data.len(), &mut from));
        }
        let mut old = Vec::new();
        if logic::needs_old(draw, &shared) {
            for target in &draw.targets {
                let shape = Shape {
                    usage: vk::ImageUsageFlags::SAMPLED,
                    ..Shape::target(
                        surface::color_format(target, shared.packs_colors),
                        width,
                        height,
                    )
                };
                old.push(self.image(&shared, shape, &attachments, &old)?);
            }
        }
        let mut depth_format = None;
        if let Some(depth) = &draw.depth
            && let Some((format, _)) = surface::depth_format(depth, shared.depth)
        {
            let bytes = if format == vk::Format::D16_UNORM {
                2
            } else {
                4
            };
            let (address, pitch) = (depth.address, depth.pitch);
            let mut surface = Surface::read(address, depth.layout, bytes, pitch, area, memory);
            let start = align(&mut data);
            surface::decode_depth(depth.format, shared.depth, &mut surface, &mut data);
            let shape = Shape::target(format, width, height);
            let image = self.image(&shared, shape, &attachments, &old)?;
            attachments.push(self.attachment(surface, image, format, start, data.len(), &mut from));
            depth_format = Some(format);
        }

        let known = Known {
            origin: [left, top],
            views: &[],
            samples: ONE_SAMPLE,
            old: &old
                .iter()
                .map(|&n| self.targets[n].view)
                .collect::<Vec<_>>(),
            size: [width, height],
        };
        // Textures are only read, so nobody has to wait for that.
        let prepared = self.prepare(draw, indices, depth_format, known, memory.0, &mut data)?;
        let Prepared { uploads, units, .. } = &prepared;
        let pipeline = &self.pipelines[&prepared.state];
        let views: Vec<_> = attachments
            .iter()
            .map(|attachment| self.targets[attachment.image].view)
            .collect();
        let framebuffer = Framebuffer::new(&shared, pipeline.pass, &views, [width, height])?;

        let usage = vk::BufferUsageFlags::TRANSFER_SRC
            | vk::BufferUsageFlags::VERTEX_BUFFER
            | vk::BufferUsageFlags::INDEX_BUFFER
            | vk::BufferUsageFlags::UNIFORM_BUFFER;
        let to_device = buffer(&mut self.to_device, &shared, data.len(), usage)?;
        to_device.bytes_mut()[..data.len()].copy_from_slice(&data);
        let to_device = to_device.buffer;
        let usage = vk::BufferUsageFlags::TRANSFER_DST;
        let from_device = buffer(&mut self.from_device, &shared, from, usage)?.buffer;
        describe(
            &shared,
            self.layout.set,
            to_device,
            0,
            prepared.blocks,
            units,
        );

        let pass = Pass {
            draw,
            shared: &shared,
            layout: self.layout.layout,
            set: self.layout.set,
            pipeline,
            area,
            origin: [left, top],
            buffer: to_device,
            vertices: prepared.vertices,
            indices: prepared.indices,
            count: indices.len(),
            depth_format,
            query: self.counter.next(ONE_SAMPLE),
        };
        let general = vk::ImageLayout::GENERAL;
        let (targets, textures) = (&self.targets, &self.textures);
        let wait_for_targets = |device: &ash::Device, commands| {
            let images = attachments.iter().map(|attachment| attachment.image);
            for n in images.chain(old.iter().copied()) {
                // SAFETY: only called while recording, before anything else that
                // uses these images
                unsafe { targets[n].wait(device, commands) };
            }
        };
        let start = Instant::now();
        // SAFETY: all objects were made for each other just now or for a draw
        // with the same description, offsets are within the buffers, and
        // everything stays until the device is done.
        unsafe {
            self.gpu.run(|device, commands| {
                let copy = |image, parts: &[vk::BufferImageCopy]| {
                    device.cmd_copy_buffer_to_image(commands, to_device, image, general, parts);
                };
                wait_for_targets(device, commands);
                textures.wait(uploads, device, commands);
                for attachment in &attachments {
                    copy(targets[attachment.image].image, &attachment.uploads);
                }
                for (&n, attachment) in old.iter().zip(&attachments) {
                    copy(targets[n].image, &attachment.uploads);
                }
                for Upload { image, parts } in uploads {
                    copy(*image, parts);
                }
                wait_for_targets(device, commands);
                textures.wait(uploads, device, commands);

                pass.begin(&framebuffer, device, commands);
                pass.record(device, commands);
                device.cmd_end_render_pass(commands);

                wait_for_targets(device, commands);
                for attachment in &attachments {
                    let image = targets[attachment.image].image;
                    let parts = &attachment.copies;
                    device.cmd_copy_image_to_buffer(commands, image, general, from_device, parts);
                }
                show_to_host(device, commands);
            })
        }?;
        self.waited += start.elapsed();

        let bytes = self.from_device.as_ref().map_or(&[][..], Buffer::bytes);
        for (n, attachment) in attachments.iter_mut().enumerate() {
            let part = &bytes[attachment.offset..][..attachment.bytes];
            match draw.targets.get(n) {
                Some(target) => {
                    let surface = &mut attachment.surface;
                    surface::encode_color(target, shared.packs_colors, part, surface);
                }
                None => {
                    if let Some(depth) = &draw.depth {
                        let surface = &mut attachment.surface;
                        surface::encode_depth(depth.format, shared.depth, part, surface);
                    }
                }
            }
            attachment.surface.write(memory);
        }
        Ok(())
    }

    /// Collects all that a draw needs besides its targets.
    fn prepare(
        &mut self,
        draw: &Draw,
        indices: &[u32],
        depth_format: Option<vk::Format>,
        known: Known<'_>,
        memory: &mut dyn Memory,
        data: &mut Vec<u8>,
    ) -> Result<Prepared, Error> {
        let shared = self.gpu.shared.clone();
        let mut interface = draw.fragment_interface.clone();
        let mut uploads = Vec::new();
        let mut units = Vec::new();
        interface.textures = [None; TEXTURE_UNITS];
        if let Some(imitation) = imitation(draw, &shared) {
            interface.output = imitation.output;
        }
        let mut fragment_block = draw.fragment_block.clone();
        let is_free = |unit: &u8| draw.textures.iter().all(|texture| texture.unit != *unit);
        let mut spare: Vec<u8> = (0..TEXTURE_UNITS as u8).filter(is_free).collect();
        if let Some(code) = draw.logic_operation.filter(|_| !known.old.is_empty()) {
            let sampler = self.textures.plain_sampler(&shared)?;
            let mut old = [None; TARGETS];
            for (target, view) in draw.targets.iter().zip(known.old) {
                let Some(unit) = spare.pop() else { break };
                units.push((unit, *view, sampler));
                old[usize::from(target.index)] = Some((unit, surface::channel_widths(target)));
            }
            interface.output = Output::Color;
            interface.logic = Some(Logic { code, old });
            let [width, height] = known.size.map(|size| 1.0 / size as f32);
            fragment_block[FRAGMENT_OLD] = [width, height, 0.0, 0.0];
        }
        // What is blended gets its last bits from the device.
        if draw.blend.is_none() {
            for target in &draw.targets {
                if surface::is_packed(surface::color_format(target, shared.packs_colors)) {
                    let widths = surface::channel_widths(target);
                    interface.rounded[usize::from(target.index)] = widths;
                }
            }
        }
        for texture in &draw.textures {
            let (batches, missing) = (&mut self.batches, &mut self.missing);
            let known = known.views.iter().find(|(unit, _)| *unit == texture.unit);
            let known = known.map(|(_, view)| *view);
            let view = match known.or_else(|| self.textures.view_again(texture, &uploads)) {
                Some(view) => Some((view, None)),
                None => self
                    .textures
                    .view(&shared, texture, memory, data, batches, missing)?,
            };
            // Without a texture, the unit gives opaque black.
            let Some((view, upload)) = view else { continue };
            uploads.extend(upload);
            let unit = usize::from(texture.unit) % TEXTURE_UNITS;
            let (places, border) = texture::lookup(&shared, texture);
            let mut white = None;
            let border = match border {
                Border::Sampler(border) => border,
                Border::Mixed([black, other], color) => {
                    white = spare.pop();
                    if let Some(white) = white {
                        let sampler = self.textures.sampler(&shared, texture, other, missing)?;
                        units.push((white, view, sampler));
                    } else {
                        missing.insert("borders with colors, as no unit is left");
                    }
                    fragment_block[FRAGMENT_BORDERS + unit] = color;
                    black
                }
            };
            let sampler = self.textures.sampler(&shared, texture, border, missing)?;
            units.push((texture.unit, view, sampler));
            interface.textures[unit] = Some(texture.kind);
            interface.lookups[unit] = Lookup { places, white };
        }

        let [_, x, y, _] = &mut fragment_block[FRAGMENT_ALPHA];
        [*x, *y] = known.origin.map(|n| n as f32);
        let blocks = [&draw.vertex_block, &fragment_block].map(|block| {
            let start = align(data);
            extend(data, block.as_flattened().iter().map(|v| v.to_ne_bytes()));
            (start, data.len() - start)
        });
        let vertices = align(data);
        let inputs = write_vertices(draw, data);
        let index_start = align(data);
        extend(data, indices.iter().map(|index| index.to_ne_bytes()));

        let (program, fragment) = (&draw.vertex_program, &draw.fragment_program);
        let shaders = [
            self.shaders
                .vertex(program, &draw.vertex_interface, shared.host),
            self.shaders.fragment(fragment, &interface, shared.host),
        ];
        let mut state = state(draw, shaders, &shared, inputs, depth_format);
        state.samples = known.samples;
        if interface.logic.is_some() {
            (state.blend, state.logic_operation) = (None, None);
        }
        if !self.pipelines.contains_key(&state) {
            let pipeline = Pipeline::new(&shared, &self.layout, &self.shaders, &state)?;
            self.pipelines.insert(state.clone(), pipeline);
        }
        Ok(Prepared {
            uploads,
            units,
            blocks,
            vertices,
            indices: index_start,
            state,
        })
    }

    /// Whether the search for the pixels that a draw can reach would save nothing: all
    /// in this area are here, and count as newer than the card's memory already.
    fn has_all(&self, draw: &Draw, area: Rectangle, kinds: &[(Kind, vk::Format)]) -> bool {
        let count = self.samples(draw);
        kinds.iter().all(|(kind, _)| {
            let Some(kept) = self.kept.iter().find(|kept| kept.kind == *kind) else {
                return false;
            };
            let keeps_samples = match &kept.samples {
                None => count == ONE_SAMPLE,
                // Samples outside of what a draw without them reaches must stay. If one
                // with them reaches nothing, no new samples may replace the pixels, as
                // their stencils can be wrong. For stencils that are wrong already, only
                // a draw with a test needs the area, as others do not change them either.
                Some(samples) => {
                    count == samples.count
                        && samples.old.is_empty()
                        && (draw.stencil.is_none() || !samples.is_wrong_in(area))
                }
            };
            keeps_samples
                && kept
                    .newer
                    .is_some_and(|newer| kept::around(newer, area) == newer)
        })
    }

    /// Draws to pictures that stay on the device.
    fn draw_kept(
        &mut self,
        draw: &Draw,
        whole: Rectangle,
        area: Rectangle,
        kinds: Vec<(Kind, vk::Format)>,
        indices: &[u32],
        memory: &mut dyn Memory,
    ) -> Result<(), Error> {
        let Some(card) = memory.card() else {
            return Ok(());
        };
        let shared = self.gpu.shared.clone();
        self.separate(&kinds, card)?;
        let mut depth_format = None;
        let mut targets = Vec::new();
        for (kind, format) in kinds {
            if let Kind::Depth(_) = kind {
                depth_format = Some(format);
            }
            targets.push(self.find(kind, format, whole[1] + whole[3], card)?);
        }
        let drawn = area[1]..area[1] + area[3];
        self.reserve(draw, &targets, &drawn, card);

        // All that may need the results of earlier draws comes first, as the
        // data for this one must not be in a batch that ends. And textures come
        // before targets: a picture that is both read and under a target is up to
        // date for the first, and stale after the second.
        let mut known = Vec::new();
        for texture in &draw.textures {
            let bytes = u32::try_from(texture.size()).unwrap_or(u32::MAX);
            let Some(place) = card.place(texture.address, bytes) else {
                self.settle_address(texture.address, bytes, false, card)?;
                continue;
            };
            let source = self.source(texture, place);
            self.settle_others(place..place + bytes, false, source.as_slice(), card)?;
            if let Some(n) = source {
                self.load(n, 0..texture.height, card)?;
                let at = self.copy(n, [texture.width, texture.height])?;
                known.push((texture.unit, self.kept[n].copies[at].image.view));
            }
        }
        for &n in &targets {
            let lines = self.kept[n].whole_blocks(drawn.clone());
            let needed = kept::hull(&self.kept[n].stale, &lines);
            let places = self.kept[n].places(needed);
            self.settle_others(places, true, &targets, card)?;
        }
        for &n in &targets {
            // The area of the newer pixels grows, and must not have stale ones.
            let lines = self.kept[n].whole_blocks(drawn.clone());
            let lines = kept::hull(&self.kept[n].newer_lines(), &lines);
            self.load(n, lines, card)?;
        }
        let samples = self.samples(draw);
        for &n in &targets {
            if samples == ONE_SAMPLE {
                self.average(n)?;
            } else {
                self.spread(n, samples, memory)?;
                self.doubt(draw, area, n);
            }
        }

        let images = targets.iter().map(|&n| &self.kept[n]);
        // A draw can also have no targets, if somebody only wants to know what one could see.
        let size = [
            images.clone().map(|kept| kept.width).min(),
            images.map(|kept| kept.height).min(),
        ];
        let size = [0, 1].map(|n| size[n].unwrap_or(area[n] + area[n + 2]));
        let mut old = Vec::new();
        if logic::needs_old(draw, &shared) {
            for &n in &targets[..draw.targets.len()] {
                let at = self.copy(n, size)?;
                old.push(self.kept[n].copies[at].image.view);
            }
        }

        let mut data = Vec::new();
        let known = Known {
            origin: [0, 0],
            views: &known,
            samples,
            old: &old,
            size,
        };
        let prepared = self.prepare(draw, indices, depth_format, known, memory, &mut data)?;
        let Prepared {
            mut uploads, units, ..
        } = prepared;
        let (buffer, start) = self.batches.add(&data)?;
        for part in uploads.iter_mut().flat_map(|upload| &mut upload.parts) {
            part.buffer_offset += start as u64;
        }
        let set = self.batches.set(&self.layout)?;
        describe(&shared, set, buffer, start, prepared.blocks, &units);

        let pipeline = &self.pipelines[&prepared.state];
        let images = targets.iter().map(|&n| &self.kept[n]);
        let targets_of = images.clone().map(|kept| kept.target(samples));
        let views: Vec<_> = targets_of.map(|image| image.view).collect();
        let pass = Pass {
            draw,
            shared: &shared,
            layout: self.layout.layout,
            set,
            pipeline,
            area,
            origin: [0, 0],
            buffer,
            vertices: start + prepared.vertices,
            indices: start + prepared.indices,
            count: indices.len(),
            depth_format,
            query: self.counter.next(samples),
        };
        let (device, general) = (&shared.device, vk::ImageLayout::GENERAL);
        let place = Open {
            views,
            targets: prepared.state.targets.clone(),
            area,
        };
        let open = match pass.query {
            None if uploads.is_empty() => self.batches.commands_within(&place),
            _ => None,
        };
        let commands = match open {
            Some(commands) => commands,
            None => {
                let framebuffer = Framebuffer::new(&shared, pipeline.pass, &place.views, size)?;
                let commands = self.batches.commands()?;
                // SAFETY: as below
                unsafe {
                    self.textures.wait(&uploads, device, commands);
                    for Upload { image, parts } in &uploads {
                        device.cmd_copy_buffer_to_image(commands, buffer, *image, general, parts);
                    }
                    self.textures.wait(&uploads, device, commands);
                    for kept in images {
                        kept.target(samples).wait(device, commands);
                    }
                    pass.begin(&framebuffer, device, commands);
                }
                self.batches.leave_open(place);
                self.batches.keep_framebuffer(framebuffer);
                commands
            }
        };
        // SAFETY: all objects were made for each other just now or for a draw
        // with the same description, and offsets are within the buffer.
        // Everything stays until the commands are done, as `tidy` and `find`
        // see to that, and `batches` keeps the rest.
        unsafe { pass.record(device, commands) };
        let Some(card) = memory.card() else {
            return Ok(());
        };
        for &n in &targets {
            self.changed(n, area, card);
            let kept = &mut self.kept[n];
            match &mut kept.samples {
                Some(several) if samples != ONE_SAMPLE => several.is_newer = true,
                _ => kept.outdate_samples(&(area[1]..area[1] + area[3])),
            }
        }
        self.batches.count_draw()
    }

    /// Reserves all pages that a draw to these lines of the targets needs. Most draws
    /// need none, as the pictures are here already.
    fn reserve(&self, draw: &Draw, targets: &[usize], drawn: &Range<u32>, card: &dyn Cells) {
        let mut pages = Vec::new();
        let mut read = Vec::new();
        for texture in &draw.textures {
            let bytes = u32::try_from(texture.size()).unwrap_or(u32::MAX);
            read.extend(settled_places(texture.address, bytes, card));
            if let Some(place) = card.place(texture.address, bytes)
                && let Some(n) = self.source(texture, place)
            {
                let kept = &self.kept[n];
                let (needed, _) = kept.needed(0..texture.height);
                pages.push((kept.places(needed), Held::Copy));
            }
        }
        for &n in targets {
            pages.extend(self.kept[n].reservation(drawn, &read));
        }
        if !pages.is_empty() {
            card.reserve(&pages);
        }
    }

    /// Remembers that these pixels of a picture are new.
    fn changed(&mut self, n: usize, area: Rectangle, card: &dyn Cells) {
        let kept = &mut self.kept[n];
        let before = kept.newer_lines();
        let lines = kept.whole_blocks(area[1]..area[1] + area[3]);
        let area = [area[0], lines.start, area[2], lines.end - lines.start];
        kept.newer = Some(kept.newer.map_or(area, |newer| kept::around(newer, area)));
        kept.version += 1;
        if kept.newer_lines() != before {
            let places = kept.places(kept.newer_lines());
            self.hold(places, card);
        }
    }

    /// Copies pixels from one kept picture to another, or within one, as if it
    /// read all of them first. Returns false if it does not have both. Then the
    /// caller has to do it in the memory.
    pub fn copy_pixels(&mut self, copy: &PixelCopy, card: &dyn Cells) -> Result<bool, Error> {
        let result = self.copy_kept(copy, card);
        card.end_reservation();
        result
    }

    fn copy_kept(&mut self, copy: &PixelCopy, card: &dyn Cells) -> Result<bool, Error> {
        let [width, height] = copy.size;
        let Some((from, to)) = self.both(copy, card) else {
            return Ok(false);
        };
        self.now += 1;
        for n in [from, to] {
            self.kept[n].used = self.now;
        }
        let lines = |pixels: &Pixels| pixels.at[1]..pixels.at[1] + height;
        let (read, written) = (lines(&copy.from), lines(&copy.to));
        let places = self.kept[from].places(read.clone());
        if from != to && kept::overlap(&places, &self.kept[to].places(written.clone())) {
            return Ok(false);
        }
        // In the order of a draw with a texture, for the same reasons. All stale
        // lines may be read again, not only those that the copy needs.
        let stale = &self.kept[from].stale;
        let needed = if kept::overlap(stale, &read) {
            self.kept[from].places(kept::hull(stale, &read))
        } else {
            places
        };
        let (loaded, _) = self.kept[from].needed(read.clone());
        let mut pages = vec![(self.kept[from].places(loaded), Held::Copy)];
        pages.extend(self.kept[to].reservation(&written, std::slice::from_ref(&needed)));
        card.reserve(&pages);
        self.settle_others(needed, false, &[from], card)?;
        self.load(from, read.clone(), card)?;
        let needed = kept::hull(&self.kept[to].stale, &written);
        let places = self.kept[to].places(needed);
        self.settle_others(places, true, &[to], card)?;
        let needed = kept::hull(&self.kept[to].newer_lines(), &written);
        self.load(to, needed, card)?;

        let columns = |pixels: &Pixels| pixels.at[0]..pixels.at[0] + width;
        let is_over_itself = from == to
            && kept::overlap(&read, &written)
            && kept::overlap(&columns(&copy.from), &columns(&copy.to));
        self.average(from)?;
        self.average(to)?;
        self.kept[to].outdate_samples(&written);
        let source = if is_over_itself {
            let size = [self.kept[from].width, self.kept[from].height];
            let at = self.copy(from, size)?;
            &self.kept[from].copies[at].image
        } else {
            &self.kept[from].image
        };
        let target = &self.kept[to].image;
        let commands = self.batches.commands()?;
        let (device, general) = (&self.gpu.shared.device, vk::ImageLayout::GENERAL);
        let part = image_copy(
            copy.from.at,
            copy.to.at,
            copy.size,
            vk::ImageAspectFlags::COLOR,
        );
        // SAFETY: both images have these pixels and the same format, and they
        // stay until the commands are done.
        unsafe {
            source.wait(device, commands);
            target.wait(device, commands);
            let (from, to) = (source.image, target.image);
            device.cmd_copy_image(commands, from, general, to, general, &[part]);
        }
        let [x, y] = copy.to.at;
        self.changed(to, [x, y, width, height], card);
        self.batches.count_draw()?;
        Ok(true)
    }

    /// The pictures that a copy is from and to, if they have all of its pixels
    /// with the same order of colors
    fn both(&self, copy: &PixelCopy, card: &dyn Cells) -> Option<(usize, usize)> {
        let find = |pixels: &Pixels, components| {
            let place = card.place(pixels.address, 1)?;
            let mut all = self.kept.iter();
            all.position(|kept| kept.has(pixels, place, copy.size, components))
        };
        let from = find(&copy.from, None)?;
        let to = find(&copy.to, self.kept[from].components())?;
        Some((from, to))
    }

    /// The pictures that a draw goes to, with formats. None if they cannot stay
    /// on the device: they must be exact there, on the card, as large as the draw
    /// needs, and apart from each other.
    fn kinds(
        &self,
        draw: &Draw,
        whole: Rectangle,
        card: &dyn Cells,
    ) -> Option<Vec<(Kind, vk::Format)>> {
        let (right, bottom) = (whole[0] + whole[2], whole[1] + whole[3]);
        if right.max(bottom) > kept::MOST {
            return None;
        }
        let packs = self.gpu.shared.packs_colors;
        let targets = draw.targets.iter().map(|target| {
            let format = surface::color_format(target, packs);
            (Kind::color(target, 0), format, target.address)
        });
        let known = self.gpu.shared.depth;
        let depth = draw.depth.iter().filter_map(|depth| {
            let (format, _) = surface::depth_format(depth, known)?;
            Some((Kind::depth(depth, 0), format, depth.address))
        });
        let mut used: Vec<Range<u32>> = Vec::new();
        let mut kinds = Vec::new();
        for (mut kind, format, address) in targets.chain(depth) {
            let fits = (right..=kept::MOST).contains(&kind.pitch());
            if !(fits && kind.is_exact(packs)) {
                return None;
            }
            let bytes = kind.tiling().lines(0, bottom).end;
            let place = card.place(address, bytes)?;
            match &mut kind {
                Kind::Color(target) => target.address = place,
                Kind::Depth(depth) => depth.address = place,
            }
            let places = place..place + bytes;
            if used.iter().any(|other| kept::overlap(other, &places)) {
                return None;
            }
            used.push(places);
            kinds.push((kind, format));
        }
        Some(kinds)
    }

    /// Lets go of targets with more lines than this draw needs, if another target
    /// is in those lines now.
    fn separate(&mut self, kinds: &[(Kind, vk::Format)], card: &dyn Cells) -> Result<(), Error> {
        let known = |kept: &Kept| kinds.iter().any(|(kind, _)| kept.kind == *kind);
        let places = |kept: &Kept| kept.places(0..kept.height);
        let used: Vec<_> = self.kept.iter().filter(|kept| known(kept)).collect();
        let is_apart = used.iter().enumerate().all(|(n, kept)| {
            let mut others = used[..n].iter();
            // The other one may also be new.
            let new = kinds.iter().filter(|(kind, _)| *kind != kept.kind);
            let mut new = new.map(|(kind, _)| kind.place());
            !others.any(|other| kept::overlap(&places(kept), &places(other)))
                && !new.any(|place| places(kept).contains(&place))
        });
        if is_apart {
            return Ok(());
        }
        for n in (0..self.kept.len()).rev() {
            if !known(&self.kept[n]) {
                continue;
            }
            let places = places(&self.kept[n]);
            self.settle(places.clone(), false, card)?;
            let old = self.kept.swap_remove(n);
            self.hold(places, card);
            self.batches.keep(old.into_images());
        }
        Ok(())
    }

    /// The picture with at least so many lines
    fn find(
        &mut self,
        kind: Kind,
        format: vk::Format,
        height: u32,
        card: &dyn Cells,
    ) -> Result<usize, Error> {
        let known = self.kept.iter().position(|kept| kept.kind == kind);
        if let Some(n) = known
            && self.kept[n].height >= height
        {
            return Ok(n);
        }
        let shared = self.gpu.shared.clone();
        let image = Image::new(&shared, Shape::target(format, kind.pitch(), height))?;
        let new = Kept::new(kind, image, format, height, self.now);
        let Some(n) = known else {
            self.kept.push(new);
            return Ok(self.kept.len() - 1);
        };
        // It grows. The new one begins with what is in the memory.
        let places = self.kept[n].places(0..self.kept[n].height);
        self.settle(places.clone(), false, card)?;
        let old = std::mem::replace(&mut self.kept[n], new);
        self.hold(places, card);
        self.batches.keep(old.into_images());
        Ok(n)
    }

    /// The picture that has the contents of a texture, if it saves a way through
    /// the memory
    fn source(&self, texture: &Texture, place: u32) -> Option<usize> {
        let found = self
            .kept
            .iter()
            .position(|kept| kept.is_texture(texture, place));
        found.filter(|&n| {
            let kept = &self.kept[n];
            kept.newer.is_some() || !kept::overlap(&kept.stale, &(0..texture.height))
        })
    }

    /// Brings these lines up to date with the memory.
    fn load(&mut self, n: usize, lines: Range<u32>, card: &dyn Cells) -> Result<(), Error> {
        let known = &self.gpu.shared;
        let kept = &self.kept[n];
        let (needed, rest) = kept.needed(lines);
        if needed.is_empty() {
            return Ok(());
        }
        let area = [0, needed.start, kept.width, needed.end - needed.start];
        let data = kept.kind.decode(known, area, card);
        self.average(n)?;
        let (buffer, start) = self.batches.add(&data)?;
        let commands = self.batches.commands()?;
        let kept = &mut self.kept[n];
        kept.outdate_samples(&needed);
        let parts = kept.parts(area, start);
        // The stencil comes last.
        if aspects(kept.format).contains(vk::ImageAspectFlags::STENCIL) {
            let count = area[2] as usize * area[3] as usize;
            let stencils = &data[data.len() - count..];
            kept.note_stencils(needed.start, stencils);
        }
        let device = &self.gpu.shared.device;
        let general = vk::ImageLayout::GENERAL;
        // SAFETY: the pixels are in the buffer and in the image.
        unsafe {
            kept.image.wait(device, commands);
            device.cmd_copy_buffer_to_image(commands, buffer, kept.image.image, general, &parts);
        }
        kept.stale = rest;
        kept.version += 1;
        let places = kept.places(needed);
        self.hold(places, card);
        Ok(())
    }

    /// A copy of the first pixels of a picture as they are now. So a draw can also
    /// change what it reads. Returns which of its copies it is.
    fn copy(&mut self, n: usize, size: [u32; 2]) -> Result<usize, Error> {
        self.average(n)?;
        let commands = self.batches.commands()?;
        let shared = &self.gpu.shared;
        let kept = &mut self.kept[n];
        let known = kept.copies.iter().position(|copy| copy.size == size);
        let at = match known {
            Some(at) if kept.copies[at].version == kept.version => {
                return Ok(at);
            }
            Some(at) => at,
            None => {
                let shape = Shape {
                    usage: vk::ImageUsageFlags::SAMPLED,
                    ..Shape::target(kept.format, size[0], size[1])
                };
                kept.copies.push(Copied {
                    size,
                    version: 0,
                    image: Image::new(shared, shape)?,
                });
                kept.copies.len() - 1
            }
        };
        let to = &mut kept.copies[at];
        to.version = kept.version;
        let part = image_copy([0; 2], [0; 2], size, aspects(kept.format));
        let (device, general) = (&shared.device, vk::ImageLayout::GENERAL);
        // SAFETY: both images have these pixels and the same format.
        unsafe {
            kept.image.wait(device, commands);
            to.image.wait(device, commands);
            let (from, to) = (kept.image.image, to.image.image);
            device.cmd_copy_image(commands, from, general, to, general, &[part]);
        }
        // SAFETY: as above
        unsafe { to.image.wait(device, commands) };
        Ok(at)
    }

    /// To call before an access that [`Cells::hold`] does not allow. Newer pixels
    /// get into the memory. If it is a write, the pictures are read again later.
    pub fn settle(
        &mut self,
        places: Range<u32>,
        write: bool,
        card: &dyn Cells,
    ) -> Result<(), Error> {
        // So whole pages become free, and not every write to one has to ask.
        let start = places.start / PAGE * PAGE;
        let end = places.end.checked_next_multiple_of(PAGE);
        self.settle_others(start..end.unwrap_or(u32::MAX), write, &[], card)
    }

    /// The same for addresses, which may also be outside of the card
    fn settle_address(
        &mut self,
        address: u32,
        bytes: u32,
        write: bool,
        card: &dyn Cells,
    ) -> Result<(), Error> {
        match settled_places(address, bytes, card) {
            Some(places) => self.settle(places, write, card),
            None => Ok(()),
        }
    }

    /// The same for all pictures except some, and for exactly these places
    fn settle_others(
        &mut self,
        places: Range<u32>,
        write: bool,
        except: &[usize],
        card: &dyn Cells,
    ) -> Result<(), Error> {
        let mut touched = Vec::new();
        for (n, kept) in self.kept.iter().enumerate() {
            let lines = kept.lines(&places);
            if !except.contains(&n) && !lines.is_empty() {
                touched.push((n, lines));
            }
        }
        if write {
            // Lines between two stale ones become stale as well.
            for (n, lines) in &mut touched {
                *lines = kept::hull(&self.kept[*n].stale, lines);
            }
        }
        let is_newer =
            |(n, lines): &&(usize, Range<u32>)| kept::overlap(&self.kept[*n].newer_lines(), lines);
        let newer: Vec<_> = touched.iter().filter(is_newer).map(|(n, _)| *n).collect();
        self.write_back(&newer, card)?;
        if write {
            for (n, lines) in touched {
                let kept = &mut self.kept[n];
                if kept.stale != lines {
                    kept.stale = lines.clone();
                    kept.version += 1;
                    let places = kept.places(lines);
                    self.hold(places, card);
                }
            }
        }
        Ok(())
    }

    /// Puts the newer pixels of these pictures into the memory.
    fn write_back(&mut self, pictures: &[usize], card: &dyn Cells) -> Result<(), Error> {
        let mut parts = Vec::new();
        let mut bytes = 0_usize;
        for &n in pictures {
            self.average(n)?;
            if let Some(area) = self.kept[n].newer.take() {
                let start = bytes.next_multiple_of(ALIGNMENT);
                bytes = start + self.kept[n].buffer_bytes(area);
                parts.push((n, area, start..bytes));
            }
        }
        if parts.is_empty() {
            return Ok(());
        }
        let shared = self.gpu.shared.clone();
        let usage = vk::BufferUsageFlags::TRANSFER_DST;
        // Nothing uses the buffer: all that ever did has been waited for.
        let to = buffer(&mut self.from_device, &shared, bytes, usage)?.buffer;
        let commands = self.batches.commands()?;
        let (device, general) = (&shared.device, vk::ImageLayout::GENERAL);
        for (n, area, place) in &parts {
            let kept = &self.kept[*n];
            let copies = kept.parts(*area, place.start);
            // SAFETY: the image has these pixels, and the buffer room for them.
            unsafe {
                kept.image.wait(device, commands);
                device.cmd_copy_image_to_buffer(commands, kept.image.image, general, to, &copies);
            }
        }
        // SAFETY: commands are being recorded.
        unsafe { show_to_host(device, commands) };
        self.batches.finish()?;
        let data = self.from_device.as_ref().map_or(&[][..], Buffer::bytes);
        for (n, area, place) in &parts {
            let kind = self.kept[*n].kind;
            kind.encode(&shared, *area, &data[place.clone()], card);
        }
        for (n, area, _) in parts {
            let places = self.kept[n].places(area[1]..area[1] + area[3]);
            self.hold(places, card);
        }
        Ok(())
    }

    /// Tells the memory what the pictures have of the pages with these places.
    fn hold(&self, places: Range<u32>, card: &dyn Cells) {
        for page in places.start / PAGE..places.end.div_ceil(PAGE) {
            let place = page * PAGE;
            let held = self.kept.iter().map(|kept| kept.held(place)).max();
            card.hold(place, held.unwrap_or_default());
        }
    }

    /// Everything in the card's memory is new. Pictures are read again, and what
    /// was newer in them is lost. Nobody has to ask for them until then.
    pub fn forget(&mut self) {
        for kept in &mut self.kept {
            kept.newer = None;
            kept.stale = 0..kept.height;
            kept.version += 1;
            if let Some(samples) = &mut kept.samples {
                samples.is_newer = false;
                samples.old = 0..kept.height;
            }
        }
    }

    /// An image for a target that no other one uses in this draw
    fn image(
        &mut self,
        shared: &Arc<Shared>,
        shape: Shape,
        used: &[Attachment],
        old: &[usize],
    ) -> Result<usize, Error> {
        let is_free =
            |n: &usize| used.iter().all(|attachment| attachment.image != *n) && !old.contains(n);
        let known = (0..self.shapes.len()).find(|n| self.shapes[*n] == shape && is_free(n));
        if let Some(n) = known {
            return Ok(n);
        }
        self.targets.push(Image::new(shared, shape)?);
        self.shapes.push(shape);
        Ok(self.targets.len() - 1)
    }

    /// `start` and `end` say where its pixels are on the way to the device.
    fn attachment(
        &self,
        surface: Surface,
        image: usize,
        format: vk::Format,
        start: usize,
        end: usize,
        from: &mut usize,
    ) -> Attachment {
        let offset = from.next_multiple_of(ALIGNMENT);
        let bytes = end - start;
        *from = offset + bytes;
        let shape = self.shapes[image];
        let count = shape.width as usize * shape.height as usize;
        let parts = |offset: usize| {
            let known = [
                (vk::ImageAspectFlags::COLOR, 0),
                (vk::ImageAspectFlags::DEPTH, 0),
                // Behind the depth, which has four bytes then
                (vk::ImageAspectFlags::STENCIL, count * 4),
            ];
            let known = known.into_iter();
            let used = known.filter(|(aspect, _)| aspects(format).contains(*aspect));
            let image = &self.targets[image];
            used.map(|(aspect, more)| image.part(aspect, 0, 0, offset + more))
                .collect()
        };
        Attachment {
            surface,
            image,
            offset,
            copies: parts(offset),
            uploads: parts(start),
            bytes,
        }
    }

    fn note_missing(&mut self, draw: &Draw, shared: &Shared) {
        let features = &shared.features;
        let has_floats = draw.targets.iter().any(|target| target.float);
        let has_old = logic::needs_old(draw, shared);
        let is_float = |target: &Target| surface::is_kept_as_floats(target, shared.packs_colors);
        let scale = draw.viewport.scale[2];
        let offset = draw.viewport.offset[2];
        let depths = [offset, offset + scale];
        let missing = [
            (
                draw.samples > 1 && self.samples(draw) == ONE_SAMPLE,
                "several samples per pixel",
            ),
            (
                draw.fill != [Fill::Solid; 2] && features.fill_mode_non_solid == 0
                    || draw.fill[0] != draw.fill[1],
                "faces that are not solid",
            ),
            (
                draw.logic_operation.is_some() && has_floats,
                "logic operations on floats",
            ),
            (
                draw.logic_operation.is_some()
                    && !has_old
                    && (draw.targets.iter().any(is_float)
                        || features.logic_op == 0
                            && imitation(draw, shared).is_none_or(|it| !it.is_exact)),
                "logic operations, as no unit is left",
            ),
            (
                // Two triangles are mostly a rectangle.
                has_old && indices(draw).len() > 6,
                "logic operations of parts of a draw that lie over each other",
            ),
            (
                draw.topology == Topology::Lines
                    && draw.line_width != 1.0
                    && features.wide_lines == 0,
                "wide lines",
            ),
            (
                draw.depth_bias[0] != draw.depth_bias[1],
                "different depth biases for front and back",
            ),
            (
                draw.depth
                    .is_some_and(|depth| surface::depth_format(&depth, shared.depth).is_none()),
                "depth as floats",
            ),
            (
                draw.targets.iter().any(|t| t.signed != [false; 4]),
                "signed targets",
            ),
            (
                draw.depth.is_some() && depths.iter().any(|z| !(0.0..=1.0).contains(z)),
                "depth ranges outside of 0 to 1",
            ),
            (
                !draw.depth_clip && features.depth_clamp == 0,
                "pixels outside of the depth range",
            ),
            (
                draw.blend.is_some_and(|b| b.color.clamp != b.alpha.clamp)
                    && draw.targets.iter().any(|t| t.float),
                "blended floats with limits",
            ),
            (
                draw.textures
                    .iter()
                    .any(|t| t.layers.is_some_and(|f| Some(f) != Some(t.magnify)) && f_volume(t)),
                "another filter between layers than within",
            ),
        ];
        let missing = missing.into_iter().filter(|(is_missing, _)| *is_missing);
        self.missing.extend(missing.map(|(_, name)| name));
        self.missing.extend(&draw.ignored);
    }
}

fn f_volume(texture: &vblub_radeon::draw::Texture) -> bool {
    texture.kind == spirv::TextureKind::Volume && texture.layers != Some(Filter::Anisotropic)
}

/// Fails for what no pipeline can be made for.
fn check(draw: &Draw, shared: &Shared) -> Result<(), Error> {
    let vertex = &draw.vertex_interface;
    // One for the place on a point
    let varyings = draw.fragment_interface.varyings as usize + 1;
    let floats = varyings * 4;
    let limits = &shared.limits;
    let viewport = &draw.viewport;
    let fault = if vertex.inputs >> INPUTS != 0 {
        "more than 16 vertex inputs"
    } else if usize::from(draw.fragment_interface.varyings) != vertex.varyings.len() {
        "programs that do not fit each other"
    } else if floats > limits.max_fragment_input_components as usize
        || floats > limits.max_vertex_output_components as usize
    {
        "so many varyings"
    } else if vertex.clip_planes != 0 && shared.features.shader_clip_distance == 0 {
        "clip planes"
    } else if !shared.blends_floats
        && draw.blend.is_some()
        && draw
            .targets
            .iter()
            .any(|t| surface::is_kept_as_floats(t, shared.packs_colors))
    {
        "blended floats"
    } else if !(viewport.scale[0] > 0.0
        && viewport.scale[0] * 2.0 <= limits.max_viewport_dimensions[0] as f32
        && viewport.scale[1] != 0.0
        && viewport.scale[1].abs() * 2.0 <= limits.max_viewport_dimensions[1] as f32
        && viewport.offset[..2].iter().all(|v| v.abs() < 8192.0))
    {
        "such a viewport"
    } else {
        return Ok(());
    };
    Err(Error::Unsupported(fault))
}

/// The draw without what its area has too much, if that is one pixel more than a line
/// of the targets has. ATI's driver for Mac OS X clears like this: 641 by 481 pixels
/// of a picture with 640 by 480, whose depths begin right after it. The draw ends above
/// them, so with the area that it reaches both can stay on the device. The pixel after
/// the line, which would be elsewhere in the picture, is not drawn.
fn narrowed(draw: &Draw) -> Option<Draw> {
    let pitches = draw.targets.iter().map(|target| target.pitch);
    let pitch = pitches.chain(draw.depth.iter().map(|depth| depth.pitch));
    let pitch = pitch.min()?;
    let whole @ [left, _, width, _] = whole_area(draw)?;
    if left + width != pitch.checked_add(1)? {
        return None;
    }
    let [left, top, width, height] = bounds::reached(draw, whole);
    let mut draw = draw.clone();
    for area in &mut draw.areas {
        area.left = area.left.max(left);
        area.top = area.top.max(top);
        area.right = area.right.min(left + width).min(pitch);
        area.bottom = area.bottom.min(top + height);
    }
    draw.areas
        .retain(|area| area.left < area.right && area.top < area.bottom);
    Some(draw)
}

/// The draw without its colors, if it does not write them and its lines of them would
/// reach into its depths. ATI's driver for Mac OS X clears the depths of a part at the
/// lower edge with one line too much, and they begin where the colors end.
fn colorless(draw: &Draw) -> Option<Draw> {
    let depth = draw.depth.as_ref()?;
    if draw.color_mask != [false; 4] || draw.targets.is_empty() {
        return None;
    }
    let [_, top, _, height] = whole_area(draw)?;
    let pitches = draw.targets.iter().map(|target| target.pitch);
    let mut sizes = pitches.chain([depth.pitch, top + height]);
    if !sizes.all(|size| size <= kept::MOST) {
        return None;
    }
    let places = |kind: Kind, address: u32| {
        let bytes = kind.tiling().lines(0, top + height).end;
        address..address.saturating_add(bytes)
    };
    let depths = places(Kind::depth(depth, 0), depth.address);
    let mut targets = draw.targets.iter();
    let is_apart = targets
        .all(|target| !kept::overlap(&places(Kind::color(target, 0), target.address), &depths));
    if is_apart {
        return None;
    }
    let mut draw = draw.clone();
    draw.targets.clear();
    Some(draw)
}

/// The rectangle around all areas
fn whole_area(draw: &Draw) -> Option<Rectangle> {
    let areas = draw.areas.iter();
    let areas = areas.filter(|area| area.left < area.right && area.top < area.bottom);
    let [left, top, right, bottom] = areas.fold([u32::MAX, u32::MAX, 0, 0], |[l, t, r, b], a| {
        [l.min(a.left), t.min(a.top), r.max(a.right), b.max(a.bottom)]
    });
    (left < right).then(|| [left, top, right - left, bottom - top])
}

/// The vertices to draw. Points have four each, and are two triangles.
fn indices(draw: &Draw) -> Vec<u32> {
    let exists = |index: &u32| (*index as usize) < draw.vertex_count;
    match draw.topology {
        Topology::Points => {
            let points = draw.indices.iter().filter(|&index| exists(index));
            points
                .flat_map(|point| [0, 1, 2, 0, 2, 3].map(|corner| point * 4 + corner))
                .collect()
        }
        Topology::Lines => whole::<2>(&draw.indices, exists),
        Topology::Triangles => whole::<3>(&draw.indices, exists),
    }
}

fn whole<const N: usize>(indices: &[u32], exists: impl Fn(&u32) -> bool) -> Vec<u32> {
    let groups = indices.as_chunks::<N>().0.iter();
    let whole = groups.filter(|group| group.iter().all(&exists));
    whole.flatten().copied().collect()
}

/// Returns the locations of the inputs.
fn write_vertices(draw: &Draw, data: &mut Vec<u8>) -> Vec<u32> {
    let used = |n: &u32| draw.vertex_interface.inputs >> n & 1 != 0;
    let locations: Vec<u32> = (0..INPUTS).filter(used).collect();
    let values: Vec<_> = locations
        .iter()
        .map(|&n| draw.inputs.iter().find(|input| u32::from(input.index) == n))
        .collect();
    let copies = if draw.topology == Topology::Points {
        4
    } else {
        1
    };
    for vertex in 0..draw.vertex_count {
        for _ in 0..copies {
            for input in &values {
                let value = input.and_then(|input| input.values.get(vertex));
                let value = value.copied().unwrap_or_default();
                extend(data, value.iter().map(|v| v.to_ne_bytes()));
            }
        }
    }
    locations
}

fn state(
    draw: &Draw,
    shaders: [usize; 2],
    shared: &Shared,
    inputs: Vec<u32>,
    depth: Option<vk::Format>,
) -> State {
    let features = &shared.features;
    let is_point = draw.topology == Topology::Points;
    debug_assert_eq!(
        is_point,
        draw.vertex_interface.point_size != PointSize::None
    );
    let mut cull = vk::CullModeFlags::empty();
    // Points have no back.
    if draw.cull_front && draw.topology == Topology::Triangles {
        cull |= vk::CullModeFlags::FRONT;
    }
    if draw.cull_back && draw.topology == Topology::Triangles {
        cull |= vk::CullModeFlags::BACK;
    }
    State {
        shaders,
        inputs,
        topology: draw.topology,
        fill: match is_point || features.fill_mode_non_solid == 0 {
            true => Fill::Solid,
            false => draw.fill[0],
        },
        cull,
        // The triangles of points turn this way.
        front_positive: draw.front_positive && !is_point,
        depth_clamp: !draw.depth_clip && features.depth_clamp != 0,
        targets: draw
            .targets
            .iter()
            .map(|target| {
                (
                    target.index.into(),
                    surface::color_format(target, shared.packs_colors),
                )
            })
            .collect(),
        color_mask: draw.color_mask,
        blend: match imitation(draw, shared) {
            Some(imitation) => Some(imitation.blend),
            None => draw.blend.filter(|_| draw.logic_operation.is_none()),
        },
        logic_operation: draw.logic_operation.filter(|_| features.logic_op != 0),
        depth,
        depth_compare: draw.depth.map_or(Compare::Always, |depth| depth.compare),
        depth_write: draw.depth.is_some_and(|depth| depth.write),
        stencil: draw.stencil.map(|stencil| [stencil.front, stencil.back]),
        samples: ONE_SAMPLE,
    }
}

/// Lets the processor read what was copied into buffers.
///
/// # Safety
///
/// Commands are being recorded.
unsafe fn show_to_host(device: &ash::Device, commands: vk::CommandBuffer) {
    let barrier = vk::MemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::HOST_READ);
    let (from, to) = (
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::HOST,
    );
    let none = vk::DependencyFlags::empty();
    // SAFETY: as demanded above
    unsafe { device.cmd_pipeline_barrier(commands, from, to, none, &[barrier], &[], &[]) };
}

/// `start` is where the data of the draw begins in the buffer.
fn describe(
    shared: &Shared,
    set: vk::DescriptorSet,
    buffer: vk::Buffer,
    start: usize,
    blocks: [(usize, usize); 2],
    units: &[(u8, vk::ImageView, vk::Sampler)],
) {
    let blocks = blocks.map(|(offset, bytes)| {
        [vk::DescriptorBufferInfo {
            buffer,
            offset: (start + offset) as u64,
            range: bytes as u64,
        }]
    });
    let images: Vec<_> = units
        .iter()
        .map(|&(unit, image_view, sampler)| {
            let info = vk::DescriptorImageInfo {
                sampler,
                image_view,
                image_layout: vk::ImageLayout::GENERAL,
            };
            (unit, [info])
        })
        .collect();
    let write = || vk::WriteDescriptorSet::default().dst_set(set);
    let mut writes: Vec<_> = [VERTEX_BINDING, FRAGMENT_BINDING]
        .into_iter()
        .zip(&blocks)
        .map(|(binding, block)| {
            write()
                .dst_binding(binding)
                .descriptor_type(UNIFORM)
                .buffer_info(block)
        })
        .collect();
    writes.extend(images.iter().map(|(unit, info)| {
        write()
            .dst_binding(TEXTURE_BINDING + u32::from(*unit) % TEXTURE_UNITS as u32)
            .descriptor_type(TEXTURE)
            .image_info(info)
    }));
    // SAFETY: no commands are running that use the set.
    unsafe { shared.device.update_descriptor_sets(&writes, &[]) };
}

/// A buffer with at least so many bytes
fn buffer<'a>(
    place: &'a mut Option<Buffer>,
    shared: &Arc<Shared>,
    bytes: usize,
    usage: vk::BufferUsageFlags,
) -> Result<&'a mut Buffer, Error> {
    if place.as_ref().is_none_or(|b| b.bytes().len() < bytes) {
        *place = None;
        let bytes = bytes.next_power_of_two().max(1 << 16);
        return Ok(place.insert(Buffer::new(shared, bytes, usage)?));
    }
    place.as_mut().ok_or(Error::NoMemory)
}

/// Adds words. This is much faster than one byte after the other.
fn extend(data: &mut Vec<u8>, words: impl ExactSizeIterator<Item = [u8; 4]>) {
    let start = data.len();
    data.resize(start + words.len() * 4, 0);
    let places = data[start..].as_chunks_mut().0;
    places
        .iter_mut()
        .zip(words)
        .for_each(|(place, word)| *place = word);
}

fn align(data: &mut Vec<u8>) -> usize {
    data.resize(data.len().next_multiple_of(ALIGNMENT), 0);
    data.len()
}

fn rectangle([left, top, width, height]: Rectangle) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D {
            x: left as i32,
            y: top as i32,
        },
        extent: vk::Extent2D { width, height },
    }
}

/// The images start at `left` and `top` of the targets.
fn viewport(draw: &Draw, left: u32, top: u32) -> vk::Viewport {
    let (scale, offset) = (draw.viewport.scale, draw.viewport.offset);
    vk::Viewport {
        x: offset[0] - scale[0] - left as f32,
        y: offset[1] - scale[1] - top as f32,
        width: scale[0] * 2.0,
        height: scale[1] * 2.0,
        min_depth: limited(offset[2], 0.0, 1.0),
        max_depth: limited(offset[2] + scale[2], 0.0, 1.0),
    }
}

/// Like `clamp`, but also for what is not a number, as the guest can put that into any
/// register: it becomes the least.
fn limited(value: f32, least: f32, most: f32) -> f32 {
    value.max(least).min(most)
}

/// Constant, in units of the format, and slope
fn depth_bias(draw: &Draw, format: Option<vk::Format>) -> [f32; 2] {
    let units = match format {
        Some(vk::Format::D16_UNORM) => (1_u32 << 16) as f32,
        // For floats it is so for the depths from 0.5 on.
        _ => (1_u32 << 24) as f32,
    };
    draw.depth_bias[0].map_or([0.0; 2], |bias| [bias.constant * units, bias.slope])
}

/// Between images for colors
fn image_copy(
    from: [u32; 2],
    to: [u32; 2],
    [width, height]: [u32; 2],
    aspect_mask: vk::ImageAspectFlags,
) -> vk::ImageCopy {
    let layers = vk::ImageSubresourceLayers {
        aspect_mask,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    let [from, to] = [from, to].map(|[x, y]| vk::Offset3D {
        x: x as i32,
        y: y as i32,
        z: 0,
    });
    vk::ImageCopy::default()
        .src_subresource(layers)
        .dst_subresource(layers)
        .src_offset(from)
        .dst_offset(to)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
}
