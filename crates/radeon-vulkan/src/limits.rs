//! How much memory a draw may take. All sizes come from the guest, which must not
//! be able to fill the memory of the host.

use ash::vk;
use vblub_radeon::draw::{Draw, Texture, Topology};
use vblub_radeon::tiling::Tiling;

use crate::surface::{self, Rectangle};

/// For the pixels, textures and vertices of a draw as the device gets them. It is
/// twice the memory of the card. Buffers and images can take some times as much.
pub(crate) const LARGEST_DRAW: u64 = 256 << 20;

/// An image counts at least as so many bytes, however few pixels it has. Vulkan's objects
/// for a single texel took 6 KB with Mesa's lavapipe, and each image has memory of its
/// own, of which Vulkan promises only 4096 pieces. With this, there are at most 2048
/// textures and 1024 other images, and those of the last draw.
pub(crate) const LEAST_IMAGE: u64 = 256 << 10;

/// Roughly how many bytes a draw needs
pub(crate) fn draw_bytes(draw: &Draw, area: Rectangle, indices: usize, packs: bool) -> u64 {
    let [_, top, width, height] = area;
    let pixels = u64::from(width) * u64::from(height);
    let lines = |layout, bytes: u32, pitch: u32| {
        let tiling = Tiling::new(layout, bytes, pitch.wrapping_mul(bytes));
        tiling.lines(top, top.saturating_add(height)).len() as u64
    };
    let targets = draw.targets.iter().map(|target| {
        let bytes = target.format.bytes();
        let copy = lines(target.layout, bytes, target.pitch);
        copy.max(pixels * format_bytes(surface::color_format(target, packs)))
    });
    // At most 4 bytes with the stencil in the card's memory, and 5 in ours
    let depth = draw.depth.iter();
    let depth = depth.map(|depth| lines(depth.layout, 4, depth.pitch).max(pixels * 5));
    let textures = draw.textures.iter().map(texture_bytes);
    let copies = if draw.topology == Topology::Points {
        4
    } else {
        1
    };
    let inputs = u64::from(draw.vertex_interface.inputs.count_ones());
    let vertices = draw.vertex_count as u64 * copies * inputs * 16;
    let all = targets.chain(depth).chain(textures);
    all.fold(vertices + indices as u64 * 4, u64::saturating_add)
}

/// The larger one of a texture in the card's memory and its colors in ours
pub(crate) fn texture_bytes(texture: &Texture) -> u64 {
    let texel = if texture.has_bytes() { 4 } else { 16 };
    let texels = texture.levels().map(|level| {
        let plane = u64::from(level.width) * u64::from(level.height);
        plane.saturating_mul(level.layers.into())
    });
    let texels = texels.fold(0, u64::saturating_add);
    texels.saturating_mul(texel).max(texture.size())
}

/// Of a pixel in an image for a target
pub(crate) fn format_bytes(format: vk::Format) -> u64 {
    match format {
        vk::Format::R32G32B32A32_SFLOAT => 16,
        vk::Format::D32_SFLOAT_S8_UINT => 8,
        format if surface::is_packed(format) => 2,
        _ => 4,
    }
}
