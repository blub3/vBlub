//! Layout and colors of textures

use vblub_radeon::draw::{
    Filter, Layout, MicroTiling, Swap, Texture, TextureFormat as F, TextureSource, Wrap,
    YuvConversion,
};
use vblub_radeon::spirv::TextureKind;
use vblub_radeon::texture::{Colors, TextureError};
use vblub_radeon::tiling::Tiling;

/// A texture of which red, green, blue and alpha are components 2, 1, 0 and 3,
/// like those of most drivers
fn texture(format: F, width: u32, height: u32) -> Texture {
    Texture {
        unit: 0,
        address: 0,
        kind: TextureKind::Plane,
        format,
        width,
        height,
        depth: 1,
        pitch: None,
        levels: 1,
        faces_apart: None,
        layout: Layout {
            macro_tiled: false,
            micro_tiled: MicroTiling::Linear,
            swap: Swap::None,
        },
        signed: [false; 4],
        swizzle: [2, 1, 0, 3].map(TextureSource::Component),
        gamma: false,
        yuv: YuvConversion::None,
        wrap: [Wrap::Repeat; 3],
        magnify: Filter::Nearest,
        minify: Filter::Nearest,
        mipmap: None,
        layers: None,
        largest_level: 0,
        level_bias: 0.0,
        anisotropy: 1,
        border: 0,
    }
}

fn bytes(texture: &Texture, contents: &[u8], level: u32, layer: u32) -> Vec<[u8; 4]> {
    match texture.decode(contents, level, layer).unwrap().colors {
        Colors::Bytes(colors) => colors,
        colors => panic!("{colors:?}"),
    }
}

fn floats(texture: &Texture, contents: &[u8]) -> Vec<[f32; 4]> {
    match texture.decode(contents, 0, 0).unwrap().colors {
        Colors::Floats(colors) => colors,
        colors => panic!("{colors:?}"),
    }
}

fn near(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.003)
}

#[test]
fn integers_become_colors() {
    let one = |format, contents: &[u8]| bytes(&texture(format, 1, 1), contents, 0, 0)[0];
    assert_eq!(one(F::X8Y8Z8W8, &[1, 2, 3, 4]), [3, 2, 1, 4]);
    // Highest bits first: red, green, blue
    let red = 0xf800_u16.to_le_bytes();
    assert_eq!(one(F::X5Y6Z5, &red), [255, 0, 0, 0]);
    assert_eq!(one(F::X4Y4Z4W4, &[0x23, 0xf1]), [0x11, 0x22, 0x33, 0xff]);
    assert_eq!(one(F::X1Y5Z5W5, &[0x1f, 0x80]), [0, 0, 255, 255]);
    assert_eq!(one(F::X3Y3Z2, &[0b1110_0001]), [255, 0, 85, 0]);
    // Missing bytes are zero.
    assert_eq!(one(F::X8Y8Z8W8, &[]), [0; 4]);

    let mut luminance = texture(F::X8, 2, 1);
    luminance.swizzle = [TextureSource::Component(0); 4];
    luminance.swizzle[3] = TextureSource::One;
    assert_eq!(
        bytes(&luminance, &[7, 8], 0, 0),
        [[7, 7, 7, 255], [8, 8, 8, 255]]
    );
    luminance.swizzle[0] = TextureSource::Zero;
    assert_eq!(bytes(&luminance, &[7, 8], 0, 0)[0], [0, 7, 7, 255]);
}

#[test]
fn other_numbers_need_floats() {
    let one = |format, contents: &[u8]| floats(&texture(format, 1, 1), contents)[0];
    let wide = [0xffff_u16, 0x8000, 0, 0x4000]
        .map(u16::to_le_bytes)
        .concat();
    assert!(near(one(F::X16Y16Z16W16, &wide), [0.0, 0.5, 1.0, 0.25]));
    let half = [0x3c00_u16, 0xc000, 0x0001, 0x7c00].map(u16::to_le_bytes);
    let color = one(F::Float16x4, &half.concat());
    assert_eq!(color, [2f32.powi(-24), -2.0, 1.0, f32::INFINITY]);
    let single = [1.5f32, -3.0].map(f32::to_le_bytes).concat();
    assert_eq!(one(F::Float32x2, &single), [0.0, -3.0, 1.5, 0.0]);

    let mut signed = texture(F::X8Y8Z8W8, 1, 1);
    signed.signed = [true, true, true, false];
    let color = floats(&signed, &[0x80, 0x81, 0x7f, 0xff])[0];
    assert_eq!(color, [1.0, -1.0, -1.0, 1.0]);

    let mut gamma = texture(F::X8Y8Z8W8, 1, 1);
    gamma.gamma = true;
    let color = floats(&gamma, &[255, 0, 128, 128])[0];
    assert!(near(color, [0.216, 0.0, 1.0, 0.502]), "{color:?}");
    let unknown = texture(F::DepthFloat24, 1, 1).decode(&[0; 4], 0, 0);
    assert_eq!(unknown, Err(TextureError::Undocumented(F::DepthFloat24)));
}

#[test]
fn compressed_blocks_have_16_texels() {
    let mut texture = texture(F::Dxt1, 8, 2);
    // Red, green, blue and alpha, as ATI's driver takes them
    texture.swizzle = [2, 1, 0, 3].map(TextureSource::Component);
    // Red and blue, with mixtures; then a block with transparent texels
    let first = [0x00, 0xf8, 0x1f, 0x00, 0b11_10_01_00, 0, 0, 0];
    let second = [0x1f, 0x00, 0x00, 0xf8, 0b11_10_01_00, 0, 0, 0];
    let contents = [first, second].concat();
    let colors = bytes(&texture, &contents, 0, 0);
    assert_eq!(colors.len(), 16);
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    assert_eq!(
        colors[..8],
        [
            red,
            blue,
            [170, 0, 85, 255],
            [85, 0, 170, 255],
            blue,
            red,
            [127, 0, 127, 255],
            [0; 4],
        ]
    );
    assert_eq!(colors[8..12], [red; 4]);

    texture.width = 4;
    texture.format = F::Dxt3;
    let alpha = [0x10, 0xf2, 0, 0, 0, 0, 0, 0];
    let colors = bytes(&texture, &[alpha, second].concat(), 0, 0);
    let alphas = |colors: &[[u8; 4]]| colors[..4].iter().map(|c| c[3]).collect::<Vec<_>>();
    assert_eq!(alphas(&colors), [0, 17, 34, 255]);
    // Always four colors
    assert_eq!(colors[3][..3], [170, 0, 85]);
    texture.format = F::Dxt5;
    texture.swizzle = [3, 2, 1, 0].map(TextureSource::Component);
    let codes = 1 | 2 << 3 | 7 << 6;
    let alpha = [210, 0, codes as u8, (codes >> 8) as u8, 0, 0, 0, 0];
    let colors = bytes(&texture, &[alpha, second].concat(), 0, 0);
    assert_eq!(alphas(&colors), [0, 180, 30, 210]);
    assert_eq!(colors[3][..3], [170, 0, 85]);
    let alpha = [0, 100, codes as u8, (codes >> 8) as u8, 0, 0, 0, 0];
    let colors = bytes(&texture, &[alpha, second].concat(), 0, 0);
    assert_eq!(alphas(&colors), [100, 20, 255, 0]);
}

#[test]
fn brightness_and_color_can_be_separate() {
    let mut texture = texture(F::Vyuy422, 2, 1);
    texture.yuv = YuvConversion::Clamped;
    // White and black, then red
    let gray = bytes(&texture, &[235, 128, 16, 128], 0, 0);
    assert_eq!(gray, [[255; 4], [0, 0, 0, 255]]);
    let red = bytes(&texture, &[81, 90, 81, 240], 0, 0)[1];
    assert!(red[0] > 250 && red[1] < 5 && red[2] < 5, "{red:?}");
    texture.format = F::Yvyu422;
    assert_eq!(bytes(&texture, &[90, 81, 240, 81], 0, 0)[0], red);
    texture.format = F::Avyu444;
    texture.width = 1;
    let color = bytes(&texture, &[90, 81, 240, 7], 0, 0)[0];
    assert_eq!(color, [red[0], red[1], red[2], 7]);
    texture.yuv = YuvConversion::Unclamped;
    assert!(floats(&texture, &[128, 255, 128, 0])[0][0] > 1.05);
    texture.format = F::Y8;
    assert_eq!(bytes(&texture, &[9], 0, 0), [[9, 9, 9, 255]]);
}

#[test]
fn the_processor_may_have_another_byte_order() {
    let mut texture = texture(F::X8Y8Z8W8, 1, 1);
    texture.layout.swap = Swap::Bytes32;
    assert_eq!(bytes(&texture, &[4, 3, 2, 1], 0, 0), [[3, 2, 1, 4]]);
    texture.format = F::X4Y4Z4W4;
    texture.layout.swap = Swap::Bytes16;
    let color = bytes(&texture, &[0xf1, 0x23], 0, 0)[0];
    assert_eq!(color, [0x11, 0x22, 0x33, 0xff]);
}

/// The texture with which Leopard smooths the edges of its Dock
#[test]
fn small_levels_of_the_r200_are_wider() {
    let mut texture = texture(F::X8, 256, 256);
    texture.levels = 9;
    texture.layout.macro_tiled = true;
    texture.layout.micro_tiled = MicroTiling::Tiled;
    let small = |texture: &Texture| {
        let levels = texture.levels().skip(4);
        levels.map(|level| level.offset).collect::<Vec<_>>()
    };
    assert_eq!(small(&texture), [87040, 87296, 87360, 87392, 87424]);
    texture.layout.micro_tiled = MicroTiling::Wide;
    assert_eq!(small(&texture), [87040, 87296, 87424, 87488, 87520]);
    assert_eq!(texture.size(), 87552);
    // Blocks have 16 by 2 texels, of which the levels only use the first ones.
    texture.swizzle = [TextureSource::Component(0); 4];
    let mut contents = vec![0; 87552];
    for line in 0..8 {
        contents[87296 + line * 16..][..8].fill(1);
    }
    contents[87488..87490].fill(2);
    contents[87504..87506].fill(2);
    contents[87520] = 3;
    for (level, value) in [(5, 1), (7, 2), (8, 3)] {
        let colors = bytes(&texture, &contents, level, 0);
        assert!(colors.iter().all(|color| color[0] == value), "{level}");
    }
}

#[test]
fn levels_follow_each_other() {
    let mut texture = texture(F::X8Y8Z8W8, 256, 64);
    texture.levels = 9;
    texture.layout.macro_tiled = true;
    texture.layout.micro_tiled = MicroTiling::Tiled;
    let levels: Vec<_> = texture.levels().collect();
    // Macro tiles have 32 by 16 texels here.
    let tiled = levels.iter().map(|level| level.layout.macro_tiled);
    let expected = [true, true, true, false, false, false, false, false, false];
    assert!(tiled.eq(expected));
    assert_eq!(levels[1].offset, 256 * 64 * 4);
    assert_eq!([levels[1].width, levels[1].height], [128, 32]);
    // The smallest one still has a whole block.
    let last = levels[8];
    assert_eq!([last.width, last.height, last.pitch], [1, 1, 16]);
    assert_eq!(texture.size(), last.offset + 32);

    // Lines count as they are in memory: a target of Leopard, one tile wide
    let mut target = texture;
    (target.width, target.height, target.levels) = (51, 78, 1);
    target.layout.micro_tiled = MicroTiling::Linear;
    target.pitch = Some(64);
    assert!(target.levels().all(|level| level.layout.macro_tiled));

    // Layers and faces are within a level.
    texture.levels = 2;
    texture.width = 64;
    texture.kind = TextureKind::Cube;
    texture.layout.macro_tiled = false;
    let levels: Vec<_> = texture.levels().collect();
    assert_eq!(levels[1].offset, 6 * 64 * 64 * 4);
    let mut contents = vec![0; texture.size() as usize];
    let place = levels[1].offset as usize + 5 * levels[1].layer_bytes as usize;
    contents[place..place + 4].copy_from_slice(&[1, 2, 3, 4]);
    assert_eq!(bytes(&texture, &contents, 1, 5)[0], [3, 2, 1, 4]);
    assert_eq!(texture.decode(&contents, 1, 6), Err(TextureError::Absent));
    assert_eq!(texture.decode(&contents, 2, 0), Err(TextureError::Absent));
    texture.kind = TextureKind::Volume;
    texture.depth = 4;
    let layers = texture.levels().map(|level| level.layers);
    assert!(layers.eq([4, 2]));
}

#[test]
fn tiles_are_put_in_order() {
    let kinds = [MicroTiling::Linear, MicroTiling::Tiled, MicroTiling::Square];
    for (format, size) in [(F::X8, 1), (F::X16, 2), (F::X8Y8Z8W8, 4), (F::Float16x4, 8)] {
        for (macro_tiled, micro_tiled) in [false, true]
            .into_iter()
            .flat_map(|m| kinds.map(|k| (m, k)))
        {
            let mut texture = texture(format, 300, 70);
            texture.layout.macro_tiled = macro_tiled;
            texture.layout.micro_tiled = micro_tiled;
            texture.swizzle = [TextureSource::Component(0); 4];
            texture.pitch = Some(320);
            let level = texture.levels().next().unwrap();
            let tiling = Tiling::new(level.layout, size, level.pitch);
            let mut contents = vec![0; texture.size() as usize];
            // Each texel gets a number, of which the lowest bits are in memory.
            for (x, y) in (0..300).flat_map(|x| (0..70).map(move |y| (x, y))) {
                let at = tiling.offset(x, y) as usize;
                contents[at] = (y * 7 + x) as u8;
            }
            let picture = texture.decode(&contents, 0, 0).unwrap();
            assert_eq!([picture.width, picture.height], [300, 70]);
            let value = |n: usize| match &picture.colors {
                Colors::Bytes(colors) => u32::from(colors[n][0]),
                Colors::Floats(colors) if size == 8 => (colors[n][0] * 2f32.powi(24)) as u32,
                Colors::Floats(colors) => (colors[n][0] * 65535.0).round() as u32,
            };
            for (x, y) in (0..300).flat_map(|x| (0..70).map(move |y| (x, y))) {
                let expected = (y * 7 + x) & 0xff;
                assert_eq!(
                    value((y * 300 + x) as usize),
                    expected,
                    "{format:?} {x} {y}"
                );
            }
        }
    }
}

/// Texels of four bytes have a faster way.
#[test]
fn four_bytes_can_come_in_any_order() {
    use TextureSource::{Component, One, Zero};
    let swizzles = [
        [2, 1, 0, 3].map(Component),
        [Component(2), Component(1), Component(0), One],
        [One, Component(3), Zero, Component(1)],
    ];
    let swaps = [Swap::None, Swap::Bytes16, Swap::Bytes32, Swap::Halves32];
    for (swizzle, swap) in swizzles.iter().flat_map(|a| swaps.map(|b| (*a, b))) {
        for (macro_tiled, micro_tiled) in [
            (false, MicroTiling::Linear),
            (true, MicroTiling::Linear),
            (true, MicroTiling::Tiled),
        ] {
            let mut texture = texture(F::X8Y8Z8W8, 37, 21);
            (texture.swizzle, texture.pitch) = (swizzle, Some(64));
            texture.layout = Layout {
                macro_tiled,
                micro_tiled,
                swap,
            };
            let level = texture.levels().next().unwrap();
            let tiling = Tiling::new(level.layout, 4, level.pitch);
            // Some at the end are missing, also a part of a texel.
            let count = texture.size() as usize / 2 + 2;
            let contents: Vec<_> = (0..count).map(|n| (n * 7 + n / 251) as u8).collect();
            let colors = bytes(&texture, &contents, 0, 0);
            assert_eq!(colors.len(), 37 * 21);
            for (n, color) in (0..).zip(colors) {
                let at = tiling.offset(n % 37, n / 37);
                let byte = |n: u8| contents.get(((at + u32::from(n)) ^ swap.lanes()) as usize);
                let expected = swizzle.map(|source| match source {
                    Component(n) => byte(n).copied().unwrap_or(0),
                    Zero => 0,
                    One => 255,
                });
                assert_eq!(color, expected, "{:?} {n}", texture.layout);
            }
        }
    }
}

#[test]
fn borders_have_the_texture_s_format() {
    let mut texture = texture(F::X8Y8Z8W8, 1, 1);
    texture.border = 0xff33_0066;
    assert!(near(texture.border_color(), [0.2, 0.0, 0.4, 1.0]));
    texture.format = F::Dxt5;
    texture.swizzle = [3, 2, 1, 0].map(TextureSource::Component);
    assert!(near(texture.border_color(), [0.2, 0.0, 0.4, 1.0]));
    texture.format = F::X1Y5Z5W5;
    texture.swizzle = [0, 1, 2, 3].map(TextureSource::Component);
    texture.border = 0x8000;
    assert_eq!(texture.border_color(), [0.0, 0.0, 0.0, 1.0]);
}

/// The largest textures that registers can describe, without their contents
#[test]
fn extreme_textures_are_harmless() {
    let mut texture = texture(F::Float32x4, 2048, 2048);
    texture.levels = 16;
    texture.depth = 1 << 15;
    texture.pitch = Some(1 << 14);
    texture.kind = TextureKind::Volume;
    texture.layout.macro_tiled = true;
    assert!(texture.size() > 1 << 40);
    assert!(texture.decode(&[1; 100], 15, 0).is_ok());
    assert!(texture.decode(&[1; 100], 3, (1 << 12) - 1).is_ok());
    texture.pitch = Some(1);
    texture.format = F::Dxt1;
    assert!(texture.decode(&[1; 100], 1, 0).is_ok());
}
