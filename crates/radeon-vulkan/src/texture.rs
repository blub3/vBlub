//! Textures and how to look them up

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use ash::vk;
use vblub_radeon::draw::{
    Filter, Layout, Texture, TextureFormat, TextureSource, Wrap, YuvConversion,
};
use vblub_radeon::spirv::{Place, TextureKind};
use vblub_radeon::texture::Colors;

use crate::batch::Batches;
use crate::gpu::Shared;
use crate::image::{Image, Shape};
use crate::{Cells, Error, Memory, limits};

/// Bytes of all textures that are kept, on the card and as colors
const KEPT: u64 = 512 << 20;
/// Every device can have more.
const SAMPLERS: usize = 1024;
/// A texture that was the same so often when it was read again probably stays like
/// that. Then the card watches it. Others would only make the processor slower that
/// writes them.
const WATCHED: u32 = 3;

#[derive(Default)]
pub(crate) struct Textures {
    kept: HashMap<Key, Kept>,
    bytes: u64,
    samplers: HashMap<SamplerKey, Sampler>,
    /// For reading them again
    contents: Vec<u8>,
}

struct Kept {
    /// What it was made of, to see whether that has changed
    contents: Vec<u8>,
    /// [`Memory::version`] when it was the same as `contents`
    version: Option<u64>,
    /// How often it was read and still the same
    same: u32,
    /// [`Cells::next_version`] after that, if the card
    /// watches it
    watched: Option<u64>,
    image: Image,
    bytes: u64,
}

impl Kept {
    /// Whether the card's memory still has these contents. Its newest pixels are there.
    fn is_current(&self, address: u32, card: &dyn Cells) -> bool {
        let mut now = vec![0; self.contents.len()];
        card.place(address, now.len() as u32).is_some_and(|place| {
            card.load(place, &mut now);
            now == self.contents
        })
    }
}

/// A new image, and what must be copied into it first: from which offset in the
/// buffer, and to which part
pub(crate) struct Upload {
    pub image: vk::Image,
    pub parts: Vec<vk::BufferImageCopy>,
}

/// What an image depends on: the description without the unit and all that the
/// sampler does
#[derive(PartialEq, Eq, Hash)]
struct Key {
    address: u32,
    kind: TextureKind,
    format: TextureFormat,
    /// Width, height and depth
    size: [u32; 3],
    pitch: Option<u32>,
    levels: u32,
    faces_apart: Option<u32>,
    layout: Layout,
    signed: [bool; 4],
    swizzle: [TextureSource; 4],
    gamma: bool,
    yuv: YuvConversion,
}

impl Key {
    fn new(texture: &Texture) -> Self {
        // Everything has a name here, so that nobody forgets something new.
        let Texture {
            unit: _,
            address,
            kind,
            format,
            width,
            height,
            depth,
            pitch,
            levels,
            faces_apart,
            layout,
            signed,
            swizzle,
            gamma,
            yuv,
            wrap: _,
            magnify: _,
            minify: _,
            mipmap: _,
            layers: _,
            largest_level: _,
            level_bias: _,
            anisotropy: _,
            border: _,
        } = *texture;
        Self {
            address,
            kind,
            format,
            size: [width, height, depth],
            pitch,
            levels,
            faces_apart,
            layout,
            signed,
            swizzle,
            gamma,
            yuv,
        }
    }
}

/// Floats as their bits
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SamplerKey {
    wrap: [vk::SamplerAddressMode; 3],
    filters: [vk::Filter; 2],
    levels: vk::SamplerMipmapMode,
    range: [u32; 2],
    anisotropy: u32,
    border: vk::BorderColor,
}

struct Sampler {
    sampler: vk::Sampler,
    shared: Arc<Shared>,
}

impl Drop for Sampler {
    fn drop(&mut self) {
        // SAFETY: the device is done with it.
        unsafe { self.shared.device.destroy_sampler(self.sampler, None) };
    }
}

impl Textures {
    pub fn are_many(&self) -> bool {
        self.bytes > KEPT || self.samplers.len() > SAMPLERS
    }

    /// Frees some if there are too many. Nothing may use them any more.
    pub fn tidy(&mut self) {
        if self.bytes > KEPT {
            self.clear();
        }
        if self.samplers.len() > SAMPLERS {
            self.samplers.clear();
        }
    }

    /// Frees all. Nothing may use them any more.
    pub fn clear(&mut self) {
        self.kept.clear();
        self.bytes = 0;
    }

    /// The view of a texture if the same draw has made an image for it already, for
    /// another unit. A processor may write to the texture in between, but a second image
    /// would replace the first one, which then never gets a layout.
    pub fn view_again(&self, texture: &Texture, uploads: &[Upload]) -> Option<vk::ImageView> {
        // Most draws have none.
        if uploads.is_empty() {
            return None;
        }
        let image = &self.kept.get(&Key::new(texture))?.image;
        let is_new = uploads.iter().any(|new| new.image == image.image);
        is_new.then_some(image.view)
    }

    /// The view of a texture, and what must be copied for it. `data` gets the
    /// colors. Nothing if the texture cannot be used. `batches` get the image with
    /// the contents before, as earlier draws may need it, even if this one fails.
    pub fn view(
        &mut self,
        shared: &Arc<Shared>,
        texture: &Texture,
        memory: &mut dyn Memory,
        data: &mut Vec<u8>,
        batches: &mut Batches,
        missing: &mut BTreeSet<&'static str>,
    ) -> Result<Option<(vk::ImageView, Option<Upload>)>, Error> {
        let key = Key::new(texture);
        let mut kept = self.kept.get_mut(&key);
        if let Some(kept) = &kept
            && kept.version.is_some()
            && kept.version == memory.version()
        {
            return Ok(Some((kept.image.view, None)));
        }
        if let Some(kept) = &mut kept
            && let Some(card) = memory.card()
            && let Some(watched) = kept.watched
            && !card.has_changed(texture.address, texture.size() as u32, watched)
        {
            debug_assert!(kept.is_current(texture.address, card), "a stale texture");
            kept.version = memory.version();
            return Ok(Some((kept.image.view, None)));
        }
        // The renderer has checked the size.
        self.contents.resize(texture.size() as usize, 0);
        memory.read(texture.address, &mut self.contents);
        if let Some(card) = memory.card() {
            card.note_work(texture.size());
        }
        // Reading may first bring pixels back from the device.
        let version = memory.version();
        if let Some(kept) = &mut kept
            && kept.contents == self.contents
        {
            kept.version = version;
            kept.same += 1;
            if kept.same >= WATCHED {
                kept.watched = memory.card().map(|card| card.next_version());
            }
            return Ok(Some((kept.image.view, None)));
        }

        // As many as Vulkan has for this size
        let largest = texture.width.max(texture.height).max(texture.depth);
        let count = texture.levels.clamp(1, largest.max(1).ilog2() + 1);
        if let Some(card) = memory.card() {
            card.note_work(limits::texture_bytes(texture));
        }
        let mut pictures = Vec::new();
        for (n, level) in (0..count).zip(texture.levels()) {
            for layer in 0..level.layers {
                match texture.decode(&self.contents, n, layer) {
                    Ok(picture) => pictures.push((n, layer, picture)),
                    Err(_) => {
                        missing.insert("a texture that cannot be decoded");
                        return Ok(None);
                    }
                }
            }
        }
        let is_float = pictures
            .iter()
            .any(|(_, _, picture)| matches!(picture.colors, Colors::Floats(_)));
        let shape = Shape {
            format: match is_float {
                true => vk::Format::R32G32B32A32_SFLOAT,
                false => vk::Format::R8G8B8A8_UNORM,
            },
            width: texture.width,
            height: texture.height,
            depth: match texture.kind {
                TextureKind::Volume => texture.depth,
                _ => 1,
            },
            levels: count,
            view: match texture.kind {
                TextureKind::Plane => vk::ImageViewType::TYPE_2D,
                TextureKind::Volume => vk::ImageViewType::TYPE_3D,
                TextureKind::Cube => vk::ImageViewType::CUBE,
            },
            samples: vk::SampleCountFlags::TYPE_1,
            usage: vk::ImageUsageFlags::SAMPLED,
        };
        if texture.kind == TextureKind::Cube && texture.width != texture.height {
            missing.insert("cube maps that are not square");
            return Ok(None);
        }
        let image = Image::new(shared, shape)?;
        let mut parts = Vec::new();
        for (level, layer, picture) in pictures {
            // Copies start at multiples of a pixel.
            data.resize(data.len().next_multiple_of(16), 0);
            parts.push(image.part(vk::ImageAspectFlags::COLOR, level, layer, data.len()));
            match picture.colors {
                Colors::Bytes(colors) => data.extend_from_slice(colors.as_flattened()),
                Colors::Floats(colors) => {
                    let values = colors.as_flattened().iter();
                    data.extend(values.flat_map(|value| value.to_ne_bytes()));
                }
            }
        }
        let (view, new) = (image.view, image.image);
        let contents = self.contents.clone();
        let kept = Kept {
            bytes: (contents.len() as u64 + limits::texture_bytes(texture))
                .max(limits::LEAST_IMAGE),
            contents,
            version,
            same: 0,
            watched: None,
            image,
        };
        self.bytes += kept.bytes;
        if let Some(old) = self.kept.insert(key, kept) {
            self.bytes -= old.bytes;
            batches.keep([old.image]);
        }
        Ok(Some((view, Some(Upload { image: new, parts }))))
    }

    /// Makes a layout of the new images of the last draw.
    ///
    /// # Safety
    ///
    /// Like for [`Image::wait`]
    pub unsafe fn wait(
        &self,
        uploads: &[Upload],
        device: &ash::Device,
        commands: vk::CommandBuffer,
    ) {
        for kept in self.kept.values() {
            if uploads.iter().any(|new| new.image == kept.image.image) {
                // SAFETY: as demanded above
                unsafe { kept.image.wait(device, commands) };
            }
        }
    }

    pub fn sampler(
        &mut self,
        shared: &Arc<Shared>,
        texture: &Texture,
        border: vk::BorderColor,
        missing: &mut BTreeSet<&'static str>,
    ) -> Result<vk::Sampler, Error> {
        let key = sampler_key(shared, texture, border, missing);
        self.sampler_of(shared, key)
    }

    /// For exactly the texels of a picture
    pub fn plain_sampler(&mut self, shared: &Arc<Shared>) -> Result<vk::Sampler, Error> {
        let key = SamplerKey {
            wrap: [vk::SamplerAddressMode::CLAMP_TO_EDGE; 3],
            filters: [vk::Filter::NEAREST; 2],
            levels: vk::SamplerMipmapMode::NEAREST,
            range: [0.0_f32.to_bits(); 2],
            anisotropy: 1.0_f32.to_bits(),
            border: vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
        };
        self.sampler_of(shared, key)
    }

    fn sampler_of(&mut self, shared: &Arc<Shared>, key: SamplerKey) -> Result<vk::Sampler, Error> {
        if let Some(known) = self.samplers.get(&key) {
            return Ok(known.sampler);
        }
        let float = f32::from_bits;
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(key.filters[0])
            .min_filter(key.filters[1])
            .mipmap_mode(key.levels)
            .address_mode_u(key.wrap[0])
            .address_mode_v(key.wrap[1])
            .address_mode_w(key.wrap[2])
            .anisotropy_enable(float(key.anisotropy) > 1.0)
            .max_anisotropy(float(key.anisotropy))
            .min_lod(float(key.range[0]))
            .max_lod(float(key.range[1]))
            .border_color(key.border);
        // SAFETY: all values are within the limits of the device.
        let sampler = unsafe { shared.device.create_sampler(&info, None) }?;
        let kept = Sampler {
            sampler,
            shared: shared.clone(),
        };
        self.samplers.insert(key, kept);
        Ok(sampler)
    }
}

/// The border of a texture
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Border {
    Sampler(vk::BorderColor),
    /// No sampler has it. A shader can mix it from two lookups with these borders.
    Mixed([vk::BorderColor; 2], [f32; 4]),
}

/// How the shader has to change coordinates, and the border
pub(crate) fn lookup(shared: &Shared, texture: &Texture) -> ([Place; 3], Border) {
    const BLACK: vk::BorderColor = vk::BorderColor::FLOAT_TRANSPARENT_BLACK;
    const WHITE: vk::BorderColor = vk::BorderColor::FLOAT_OPAQUE_WHITE;
    let wraps = wraps(texture, filters(shared, texture));
    let places = wraps.map(|(_, place)| place);
    let has_border = |(mode, _)| mode == vk::SamplerAddressMode::CLAMP_TO_BORDER;
    if !wraps.into_iter().any(has_border) {
        return (places, Border::Sampler(BLACK));
    }
    let border = match texture.border_color() {
        [0.0, 0.0, 0.0, 0.0] => Border::Sampler(BLACK),
        [0.0, 0.0, 0.0, 1.0] => Border::Sampler(vk::BorderColor::FLOAT_OPAQUE_BLACK),
        [1.0, 1.0, 1.0, 1.0] => Border::Sampler(WHITE),
        color => Border::Mixed([BLACK, WHITE], color),
    };
    (places, border)
}

fn filters(shared: &Shared, texture: &Texture) -> [vk::Filter; 2] {
    let can_filter = shared.filters_floats || texture.has_bytes();
    [texture.magnify, texture.minify].map(|filter| match filter {
        Filter::Linear | Filter::Anisotropic if can_filter => vk::Filter::LINEAR,
        _ => vk::Filter::NEAREST,
    })
}

fn wraps(texture: &Texture, filters: [vk::Filter; 2]) -> [(vk::SamplerAddressMode, Place); 3] {
    use vk::SamplerAddressMode as Mode;
    let is_nearest = filters == [vk::Filter::NEAREST; 2];
    let used = match texture.kind {
        TextureKind::Plane => 2,
        TextureKind::Volume => 3,
        // Coordinates never leave the faces.
        TextureKind::Cube => 0,
    };
    let mut wraps = [(Mode::CLAMP_TO_EDGE, Place::Same); 3];
    for (to, from) in wraps.iter_mut().zip(texture.wrap).take(used) {
        *to = match from {
            Wrap::Repeat => (Mode::REPEAT, Place::Same),
            Wrap::Mirror => (Mode::MIRRORED_REPEAT, Place::Same),
            Wrap::ClampToEdge => (Mode::CLAMP_TO_EDGE, Place::Same),
            // Without a filter, a place at the edge has only a texel.
            Wrap::ClampHalfToBorder if is_nearest => (Mode::CLAMP_TO_EDGE, Place::Same),
            Wrap::ClampHalfToBorder => (Mode::CLAMP_TO_BORDER, Place::Limited),
            Wrap::ClampToBorder => (Mode::CLAMP_TO_BORDER, Place::Same),
            Wrap::MirrorOnceToBorder if is_nearest => (Mode::CLAMP_TO_BORDER, Place::Mirrored),
            // With a filter, the border would also be in the middle.
            Wrap::MirrorOnceToEdge | Wrap::MirrorOnceHalfToBorder | Wrap::MirrorOnceToBorder => {
                (Mode::CLAMP_TO_EDGE, Place::Mirrored)
            }
        };
    }
    wraps
}

fn sampler_key(
    shared: &Shared,
    texture: &Texture,
    border: vk::BorderColor,
    missing: &mut BTreeSet<&'static str>,
) -> SamplerKey {
    let filters = filters(shared, texture);
    let is_nearest = [texture.magnify, texture.minify].map(|filter| filter == Filter::Nearest);
    if is_nearest != filters.map(|filter| filter == vk::Filter::NEAREST) {
        missing.insert("filtered textures of floats");
    }
    let mirrored = [Wrap::MirrorOnceHalfToBorder, Wrap::MirrorOnceToBorder];
    if filters != [vk::Filter::NEAREST; 2]
        && texture.kind != TextureKind::Cube
        && texture.wrap.iter().any(|wrap| mirrored.contains(wrap))
    {
        missing.insert("filtered textures that are mirrored once and have a border");
    }
    let wrap = wraps(texture, filters).map(|(mode, _)| mode);

    let first = texture.largest_level as f32;
    let last = match texture.mipmap {
        // Less than half still means the first level, but more than zero lets
        // the device choose the filter for smaller textures.
        None => first + 0.25,
        Some(_) => vk::LOD_CLAMP_NONE,
    };
    let is_anisotropic = [texture.magnify, texture.minify].contains(&Filter::Anisotropic);
    let anisotropy = if is_anisotropic && shared.features.sampler_anisotropy != 0 {
        f32::from(texture.anisotropy).clamp(1.0, shared.limits.max_sampler_anisotropy)
    } else {
        1.0
    };
    SamplerKey {
        wrap,
        filters,
        levels: match texture.mipmap {
            None | Some(Filter::Nearest) => vk::SamplerMipmapMode::NEAREST,
            Some(_) => vk::SamplerMipmapMode::LINEAR,
        },
        range: [first, last].map(f32::to_bits),
        anisotropy: anisotropy.to_bits(),
        border,
    }
}
