//! A small, slow rasterizer: the reference for the pictures of a real renderer.
//!
//! It draws solid triangles and points with depth test and blending. Textures have
//! no smaller levels. [`Raster::missing`] names what else the draws wanted. The shaders run
//! in the interpreters.

#![allow(dead_code, reason = "each user needs other parts of this module")]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use vblub_radeon::card::Event;
use vblub_radeon::draw::{
    Area, Blend, BlendFactor, BlendFunction, BlendOperation, ColorFormat, Depth, DepthFormat, Draw,
    Fill, Filter, Layout, Swap, Target, Texture, Topology, Wrap,
};
use vblub_radeon::recording::{Recording, ReplayError};
use vblub_radeon::shader::{Pixel, Textures};
use vblub_radeon::shader::{fragment, vertex};
use vblub_radeon::spirv::{
    CLIP_PLANES, Clamp, Compare, FRAGMENT_ALPHA, FRAGMENT_FOG, FRAGMENT_FOG_SCALE, FRAGMENT_KEYS,
    FRAGMENT_POINT, Fog, Initial, KEY_DISTANCE, PointSize, Position, TEXTURE_UNITS, TextureKind,
    VERTEX_CLIP_PLANES, VERTEX_POINT, VERTEX_WINDOW_OFFSET, VERTEX_WINDOW_SCALE,
};
use vblub_radeon::texture::{Colors, Picture};
use vblub_radeon::tiling::Tiling;

pub mod png;

type Vector = [f32; 4];

const PAGE: u32 = 4096;

/// Where the card's own memory is in its address space, as Leopard's driver sets it.
/// Targets elsewhere have their bytes swapped.
pub const CARD: Range<u32> = 0..128 << 20;

/// The card's address space. What was never written is zero.
#[derive(Default)]
pub struct Memory(BTreeMap<u32, Box<[u8; PAGE as usize]>>);

impl Memory {
    pub fn read_all(&self, mut address: u32, mut to: &mut [u8]) {
        while !to.is_empty() {
            let start = (address % PAGE) as usize;
            let (part, rest) = to.split_at_mut(to.len().min(PAGE as usize - start));
            match self.0.get(&(address / PAGE)) {
                Some(page) => part.copy_from_slice(&page[start..][..part.len()]),
                None => part.fill(0),
            }
            address = address.wrapping_add(part.len() as u32);
            to = rest;
        }
    }

    pub fn write_all(&mut self, mut address: u32, mut from: &[u8]) {
        while !from.is_empty() {
            let start = (address % PAGE) as usize;
            let (part, rest) = from.split_at(from.len().min(PAGE as usize - start));
            let page = self.0.entry(address / PAGE);
            let page = page.or_insert_with(|| Box::new([0; PAGE as usize]));
            page[start..][..part.len()].copy_from_slice(part);
            address = address.wrapping_add(part.len() as u32);
            from = rest;
        }
    }

    pub fn read(&self, address: u32) -> u8 {
        let page = self.0.get(&(address / PAGE));
        page.map_or(0, |page| page[(address % PAGE) as usize])
    }

    pub fn write(&mut self, address: u32, value: u8) {
        let page = self.0.entry(address / PAGE);
        page.or_insert_with(|| Box::new([0; PAGE as usize]))[(address % PAGE) as usize] = value;
    }
}

#[derive(Default)]
pub struct Raster {
    pub memory: Memory,
    /// What the recording said last about the contents of the memory
    recorded: Memory,
    /// What draws wanted and did not get
    pub missing: BTreeSet<&'static str>,
}

/// A vertex as numbers that can all be interpolated: clip coordinates,
/// distances to the clip planes, the size of a point, varyings
type Vertex = Vec<f32>;

const DISTANCES: usize = 4;
const SIZE: usize = DISTANCES + CLIP_PLANES;
const VARYINGS: usize = SIZE + 1;

/// Pixels that a coordinate may be away from the start of the target. Triangles
/// are cut there, so that their edges can be calculated exactly.
const GUARD: f32 = 16_384.0;
/// Steps of a coordinate in a pixel
const STEPS: f32 = 256.0;

/// A corner of a triangle in the window
struct Corner {
    x: i64,
    y: i64,
    z: f32,
    reciprocal_w: f32,
}

impl Raster {
    /// Takes contents of a texture from a recording. There, nobody drew into the
    /// memory. So only what changed since the last time comes from the guest, and
    /// the rest stays as we have drawn it.
    pub fn load(&mut self, address: u32, bytes: &[u8]) {
        for (n, &byte) in (0..).zip(bytes) {
            let address = address.wrapping_add(n);
            if self.recorded.read(address) != byte {
                self.recorded.write(address, byte);
                self.memory.write(address, byte);
            }
        }
    }

    /// Takes what was copied into the memory. It replaces what was drawn there.
    pub fn copy(&mut self, address: u32, bytes: &[u8]) {
        for (n, &byte) in (0..).zip(bytes) {
            let address = address.wrapping_add(n);
            self.recorded.write(address, byte);
            self.memory.write(address, byte);
        }
    }

    pub fn draw(&mut self, draw: &Draw) {
        self.note_missing(draw);
        let vertices: Vec<Vertex> = (0..draw.vertex_count).map(|n| vertex(draw, n)).collect();
        let textures = self.textures(draw);
        match draw.topology {
            Topology::Points => {
                for vertex in draw
                    .indices
                    .iter()
                    .filter_map(|&n| vertices.get(n as usize))
                {
                    let [a, b, c, d] = &point(draw, vertex);
                    self.triangle(draw, [a, b, c], a, &textures);
                    self.triangle(draw, [a, c, d], a, &textures);
                }
                return;
            }
            Topology::Lines => return,
            Topology::Triangles => {}
        }
        for triangle in draw.indices.as_chunks::<3>().0 {
            let corners = [0, 1, 2].map(|n| vertices.get(triangle[n] as usize));
            let [Some(a), Some(b), Some(c)] = corners else {
                continue;
            };
            let polygon = clip(draw, vec![a.clone(), b.clone(), c.clone()]);
            for n in 2..polygon.len() {
                let triangle = [&polygon[0], &polygon[n - 1], &polygon[n]];
                self.triangle(draw, triangle, a, &textures);
            }
        }
    }

    fn note_missing(&mut self, draw: &Draw) {
        let filtered = |t: &Texture| {
            !is_linear(t) && [t.magnify, t.minify].iter().any(|&f| f != Filter::Nearest)
                || t.layers.is_some_and(|f| f != Filter::Nearest)
        };
        let missing = [
            (draw.topology == Topology::Lines, "lines"),
            (draw.fill != [Fill::Solid; 2], "faces that are not solid"),
            (draw.stencil.is_some(), "stencil"),
            (draw.logic_operation.is_some(), "logic operations"),
            (draw.textures.iter().any(filtered), "filtered textures"),
            (
                draw.textures.iter().any(|t| t.mipmap.is_some()),
                "smaller levels of textures",
            ),
            (
                draw.textures.iter().any(|t| t.kind == TextureKind::Cube),
                "cube maps",
            ),
            (
                draw.depth
                    .is_some_and(|d| matches!(d.format, DepthFormat::Float16 { .. })),
                "depth as floats",
            ),
            (
                draw.targets.iter().any(|t| t.signed != [false; 4]),
                "signed targets",
            ),
        ];
        let missing = missing.into_iter().filter(|(is_missing, _)| *is_missing);
        self.missing.extend(missing.map(|(_, name)| name));
        self.missing.extend(&draw.ignored);
    }

    fn textures(&mut self, draw: &Draw) -> Units {
        let mut units = Units::default();
        for texture in &draw.textures {
            if texture.kind == TextureKind::Cube {
                continue;
            }
            // Only the largest level
            let Some(level) = texture.levels().next() else {
                continue;
            };
            let mut bytes = vec![0; level.bytes() as usize];
            self.memory.read_all(texture.address, &mut bytes);
            let layers = (0..level.layers).map(|layer| texture.decode(&bytes, 0, layer));
            match layers.collect::<Result<Vec<_>, _>>() {
                Ok(layers) => {
                    let unit = usize::from(texture.unit) % TEXTURE_UNITS;
                    units.pictures[unit] = Some((*texture, layers));
                    if draw.fragment_interface.keyed >> unit & 1 != 0 {
                        units.keys[unit] = Some(draw.fragment_block[FRAGMENT_KEYS + unit]);
                    }
                }
                Err(_) => {
                    self.missing.insert("a texture that cannot be decoded");
                }
            }
        }
        units
    }

    fn triangle(&mut self, draw: &Draw, vertices: [&Vertex; 3], first: &Vertex, textures: &Units) {
        let corners = vertices.map(|vertex| {
            let reciprocal_w = 1.0 / vertex[3];
            let [x, y, z] = [0, 1, 2].map(|n| {
                vertex[n] * reciprocal_w * draw.viewport.scale[n] + draw.viewport.offset[n]
            });
            Corner {
                x: (x * STEPS).round() as i64,
                y: (y * STEPS).round() as i64,
                z,
                reciprocal_w,
            }
        });
        let [a, b, c] = &corners;
        let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
        let is_point = draw.topology == Topology::Points;
        let front = is_point || (area > 0) == draw.front_positive;
        if area == 0
            || if is_point {
                false
            } else if front {
                draw.cull_front
            } else {
                draw.cull_back
            }
        {
            return;
        }
        let bias = draw.depth_bias[usize::from(!front)].map_or(0.0, |bias| {
            let edges = [(b, a), (c, a)].map(|(to, from)| {
                let [x, y] = [to.x - from.x, to.y - from.y].map(|d| d as f32 / STEPS);
                (x, y, to.z - from.z)
            });
            let [(x1, y1, z1), (x2, y2, z2)] = edges;
            let size = x1 * y2 - x2 * y1;
            let slopes = [(z1 * y2 - z2 * y1) / size, (x1 * z2 - x2 * z1) / size];
            bias.constant + bias.slope * slopes[0].abs().max(slopes[1].abs())
        });

        // The whole pixels around the triangle
        let whole = |value: i64| value.div_euclid(STEPS as i64).max(0) as u32;
        let range = |values: [i64; 3]| {
            let [low, high] = [values.iter().min(), values.iter().max()];
            (
                whole(low.copied().unwrap_or(0)),
                whole(high.copied().unwrap_or(0)) + 1,
            )
        };
        let (left, right) = range([a.x, b.x, c.x]);
        let (top, bottom) = range([a.y, b.y, c.y]);
        for part in &draw.areas {
            for y in part.top.max(top)..part.bottom.min(bottom) {
                for x in part.left.max(left)..part.right.min(right) {
                    let Some(weights) = cover(&corners, area, x, y) else {
                        continue;
                    };
                    let z: f32 = (0..3).map(|n| weights[n] * corners[n].z).sum();
                    let over_w = [0, 1, 2].map(|n| weights[n] * corners[n].reciprocal_w);
                    let sum: f32 = over_w.iter().sum();
                    let perspective = over_w.map(|weight| weight / sum);
                    let varying = |index: u8, component: u8| {
                        let interface = &draw.fragment_interface;
                        let at = VARYINGS + usize::from(index) * 4 + usize::from(component);
                        if interface.flat >> index & 1 != 0 {
                            return first.get(at).copied().unwrap_or(0.0);
                        }
                        let weights = if interface.linear {
                            weights
                        } else {
                            perspective
                        };
                        let value = |n: usize| vertices[n].get(at).copied().unwrap_or(0.0);
                        (0..3).map(|n| weights[n] * value(n)).sum()
                    };
                    self.pixel(draw, [x, y], z + bias, front, &varying, textures);
                }
            }
        }
    }

    fn pixel(
        &mut self,
        draw: &Draw,
        [x, y]: [u32; 2],
        z: f32,
        front: bool,
        varying: &dyn Fn(u8, u8) -> f32,
        textures: &Units,
    ) {
        let interface = &draw.fragment_interface;
        let mut temporaries = [[0.0; 4]; fragment::TEMPORARIES];
        for (register, components) in &interface.registers {
            temporaries[usize::from(*register) % fragment::TEMPORARIES] =
                components.map(|initial| match initial {
                    Initial::One => 1.0,
                    Initial::Varying {
                        index,
                        component,
                        back,
                    } => varying(back.filter(|_| !front).unwrap_or(index), component),
                    // `point` puts them behind the others.
                    Initial::PointS => varying(interface.varyings, 0),
                    Initial::PointT => varying(interface.varyings, 1),
                    Initial::WindowX => x as f32 + 0.5,
                    Initial::WindowY => y as f32 + 0.5,
                    Initial::Zero => 0.0,
                });
        }
        let mut constants = [[0.0; 4]; fragment::CONSTANTS];
        for (to, from) in constants.iter_mut().zip(&draw.fragment_block) {
            *to = *from;
        }
        let mut units = textures;
        let program = &draw.fragment_program;
        textures.met_key.set(false);
        let pixel: Pixel = program.run(temporaries, &constants, &mut units);

        let reference = draw.fragment_block[FRAGMENT_ALPHA][0];
        // Guess, like in the module
        let alpha = (limited(pixel.targets[0][3]) * 255.0 + 0.5).floor();
        if pixel.killed || textures.met_key.get() || !passes(interface.alpha_test, alpha, reference)
        {
            return;
        }
        let z = pixel.depth.filter(|_| interface.depth).unwrap_or(z);
        if let Some(depth) = &draw.depth
            && !self.depth_test(depth, x, y, z)
        {
            return;
        }
        let [scale, offset, ..] = draw.fragment_block[FRAGMENT_FOG_SCALE];
        let part = match interface.fog {
            Fog::None => None,
            Fog::Constant => Some(draw.fragment_block[FRAGMENT_FOG][3]),
            Fog::Linear(n) => Some((varying(n, 3) * scale + offset).clamp(0.0, 1.0)),
        };
        for target in &draw.targets {
            let mut color = pixel.targets[usize::from(target.index) % fragment::TARGETS];
            if let Some(part) = part.filter(|_| !target.float) {
                for (value, fog) in color
                    .iter_mut()
                    .zip(&draw.fragment_block[FRAGMENT_FOG][..3])
                {
                    let own = limited(*value);
                    *value = own + (fog - own) * part;
                }
            }
            self.blend(draw, target, x, y, color);
        }
    }

    /// Also writes the depth.
    fn depth_test(&mut self, depth: &Depth, x: u32, y: u32, z: f32) -> bool {
        // With the place of the lowest bit
        let (bytes, shift, most) = match depth.format {
            DepthFormat::Integer16 => (2, 0, 0xffff),
            DepthFormat::Integer24Stencil8 => (4, 8, 0xff_ffff),
            DepthFormat::Stencil8Integer24 => (4, 0, 0xff_ffff),
            DepthFormat::Float16 { .. } => return true,
        };
        let at = place(depth.address, depth.layout, bytes, depth.pitch, x, y);
        let old = self.element(at, bytes) as u32;
        // With 64 bits, as 24 bits and a half do not fit into 32
        let new = (f64::from(z.clamp(0.0, 1.0)) * f64::from(most)).round() as u32;
        let passed = passes(depth.compare, new, old >> shift & most);
        if passed && depth.write {
            let value = new << shift | old & !(most << shift);
            self.set_element(at, bytes, value.into());
        }
        passed
    }

    fn blend(&mut self, draw: &Draw, target: &Target, x: u32, y: u32, color: Vector) {
        let limit = |color: Vector| match target.float {
            true => color,
            false => color.map(limited),
        };
        let source = limit(color);
        let destination = self.color(target, x, y);
        let mut result = source;
        if let Some(Blend { color, alpha }) = &draw.blend {
            for (n, value) in result.iter_mut().enumerate() {
                let function = if n == 3 { alpha } else { color };
                *value = combine(function, n, source, destination, draw.blend_constant);
            }
            result = limit(result);
        }
        for n in 0..4 {
            if !draw.color_mask[n] {
                result[n] = destination[n];
            }
        }
        let widths = widths(target.format);
        let mut bits = 0;
        let mut shift = 0;
        for (&width, &channel) in widths.iter().zip(&target.components) {
            let value = result[channel as usize];
            let value = match (target.float, width) {
                (true, 32) => value.to_bits(),
                (true, _) => to_half(value),
                _ => (f64::from(value) * ((1_u64 << width) - 1) as f64).round() as u32,
            };
            bits |= u128::from(value) << shift;
            shift += width;
        }
        let bytes = shift / 8;
        let at = place(target.address, target.layout, bytes, target.pitch, x, y);
        self.set_element(at, bytes, bits);
    }

    /// What a target holds. Channels without a place are zero, or one for alpha.
    pub fn color(&self, target: &Target, x: u32, y: u32) -> Vector {
        let widths = widths(target.format);
        let bytes = widths.iter().sum::<u32>() / 8;
        let at = place(target.address, target.layout, bytes, target.pitch, x, y);
        let mut bits = self.element(at, bytes);
        let mut color = [0.0, 0.0, 0.0, 1.0];
        for (&width, &channel) in widths.iter().zip(&target.components) {
            let most = (1_u64 << width) - 1;
            let value = bits as u64 & most;
            color[channel as usize] = match (target.float, width) {
                (true, 32) => f32::from_bits(value as u32),
                (true, _) => from_half(value as u32),
                _ => (value as f64 / most as f64) as f32,
            };
            bits >>= width;
        }
        color
    }

    /// The upper left part of a target, as bytes for a [`png`]
    pub fn picture(&self, target: &Target, width: u32, height: u32) -> Vec<[u8; 4]> {
        let places = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        places
            .map(|(x, y)| self.color(target, x, y).map(byte))
            .collect()
    }

    fn element(&self, at: Place, bytes: u32) -> u128 {
        (0..bytes).fold(0, |bits, n| {
            let byte = self.memory.read(at.address.wrapping_add(n) ^ at.lanes);
            bits | u128::from(byte) << (n * 8)
        })
    }

    fn set_element(&mut self, at: Place, bytes: u32, value: u128) {
        for n in 0..bytes {
            let at = at.address.wrapping_add(n) ^ at.lanes;
            self.memory.write(at, (value >> (n * 8)) as u8);
        }
    }
}

/// Leopard's shaders divide by the alpha of pixels that are not there. Guess, like
/// Direct3D: NaN becomes zero.
fn limited(value: f32) -> f32 {
    match value.is_nan() {
        true => 0.0,
        false => value.clamp(0.0, 1.0),
    }
}

/// A pixel in the memory
#[derive(Clone, Copy)]
struct Place {
    address: u32,
    /// See `Swap::lanes`
    lanes: u32,
}

fn place(address: u32, layout: Layout, bytes: u32, pitch: u32, x: u32, y: u32) -> Place {
    let tiling = Tiling::new(layout, bytes, pitch.wrapping_mul(bytes));
    let swap = if CARD.contains(&address) {
        Swap::None
    } else {
        layout.swap
    };
    Place {
        address: address.wrapping_add(tiling.offset(x, y)),
        lanes: swap.lanes(),
    }
}

/// Runs the vertex program, and then does what the module does after it.
fn vertex(draw: &Draw, number: usize) -> Vertex {
    let interface = &draw.vertex_interface;
    let block = &draw.vertex_block;
    let mut inputs = [[0.0; 4]; vertex::INPUTS];
    for input in &draw.inputs {
        let value = input.values.get(number).copied();
        inputs[usize::from(input.index) % vertex::INPUTS] = value.unwrap_or_default();
    }
    let outputs = draw
        .vertex_program
        .run(&inputs, &block[..vertex::CONSTANTS]);
    let original = outputs[0];
    let [x, y, z, w] = original;
    let position = match interface.position {
        Position::Clip => original,
        Position::ClipSymmetric => [x, y, (z + w) * 0.5, w],
        Position::Window {
            reciprocal_w,
            divided,
        } => {
            let w = match w {
                _ if !reciprocal_w => w,
                0.0 => 1.0,
                w => 1.0 / w,
            };
            let (scale, offset) = (block[VERTEX_WINDOW_SCALE], block[VERTEX_WINDOW_OFFSET]);
            let factor = if divided { w } else { 1.0 };
            let [x, y, z] = [0, 1, 2].map(|n| original[n] * scale[n] * factor + offset[n] * w);
            [x, y, z, w]
        }
    };
    let mut vertex = position.to_vec();
    for n in 0..CLIP_PLANES {
        let plane = block[VERTEX_CLIP_PLANES + n];
        let distance = (0..4).map(|c| original[c] * plane[c]).sum();
        let used = interface.clip_planes >> n & 1 != 0;
        vertex.push(if used { distance } else { 0.0 });
    }
    vertex.push(match interface.point_size {
        PointSize::Output(n) => outputs[usize::from(n) % vertex::OUTPUTS][0],
        _ => 0.0,
    });
    for varying in &interface.varyings {
        let value = outputs[usize::from(varying.output) % vertex::OUTPUTS];
        vertex.extend((0..4).map(
            |n| match if n == 3 { varying.alpha } else { varying.color } {
                Clamp::None => value[n],
                Clamp::One => value[n].clamp(0.0, 1.0),
                Clamp::Eight => value[n].clamp(-7.9999, 7.9999),
            },
        ));
    }
    vertex
}

/// The corners of a point: left bottom, right bottom, right top, left top.
/// Behind the varyings are its own texture coordinates.
fn point(draw: &Draw, center: &Vertex) -> [Vertex; 4] {
    let [height, smallest, largest, width] = draw.vertex_block[VERTEX_POINT];
    let size = match draw.vertex_interface.point_size {
        PointSize::Output(_) => [center[SIZE].clamp(smallest, largest); 2],
        _ => [width, height],
    };
    let [s0, t0, s1, t1] = draw.fragment_block[FRAGMENT_POINT];
    let corners = [
        ([-0.5, 0.5], [s0, t0]),
        ([0.5, 0.5], [s1, t0]),
        ([0.5, -0.5], [s1, t1]),
        ([-0.5, -0.5], [s0, t1]),
    ];
    corners.map(|(side, coordinates)| {
        let mut corner = center.clone();
        for n in 0..2 {
            corner[n] += side[n] * size[n] / draw.viewport.scale[n] * center[3];
        }
        corner.extend(coordinates);
        corner.extend([0.0; 2]);
        corner
    })
}

/// How far a vertex is on the visible side of a plane
type Distance = dyn Fn(&Vertex) -> f32;

/// Cuts off what is not visible (Sutherland and Hodgman's algorithm).
fn clip(draw: &Draw, mut polygon: Vec<Vertex>) -> Vec<Vertex> {
    let (scale, offset) = (draw.viewport.scale, draw.viewport.offset);
    let mut planes: Vec<Box<Distance>> = vec![Box::new(|v| v[3] - 1e-6)];
    for n in 0..2 {
        planes.push(Box::new(move |v| {
            scale[n] * v[n] + (offset[n] + GUARD) * v[3]
        }));
        planes.push(Box::new(move |v| {
            (GUARD - offset[n]) * v[3] - scale[n] * v[n]
        }));
    }
    if draw.depth_clip {
        planes.push(Box::new(|v| v[2]));
        planes.push(Box::new(|v| v[3] - v[2]));
    }
    for n in 0..CLIP_PLANES {
        planes.push(Box::new(move |v| v[DISTANCES + n]));
    }
    for distance in planes {
        let mut rest = Vec::new();
        for (n, to) in polygon.iter().enumerate() {
            let from = &polygon[(n + polygon.len() - 1) % polygon.len()];
            let (before, after) = (distance(from), distance(to));
            if (before >= 0.0) != (after >= 0.0) {
                let part = before / (before - after);
                let between = from.iter().zip(to).map(|(a, b)| a + (b - a) * part);
                rest.push(between.collect());
            }
            if after >= 0.0 {
                rest.push(to.clone());
            }
        }
        polygon = rest;
    }
    polygon
}

/// How near the middle of a pixel is to each corner, if it is in the triangle.
/// Of the pixels on edges, those on left and on horizontal upper ones belong to
/// it.
fn cover(corners: &[Corner; 3], area: i64, x: u32, y: u32) -> Option<[f32; 3]> {
    let middle = |n: u32| (n as f32 * STEPS + STEPS / 2.0) as i64;
    let (x, y) = (middle(x), middle(y));
    let mut weights = [0.0; 3];
    for (n, weight) in weights.iter_mut().enumerate() {
        let (from, to) = (&corners[(n + 1) % 3], &corners[(n + 2) % 3]);
        let sign = area.signum();
        let (along_x, along_y) = ((to.x - from.x) * sign, (to.y - from.y) * sign);
        let side = along_x * (y - from.y) - along_y * (x - from.x);
        let belongs = along_y < 0 || along_y == 0 && along_x > 0;
        if side < 0 || side == 0 && !belongs {
            return None;
        }
        *weight = (side as f64 / area.abs() as f64) as f32;
    }
    Some(weights)
}

fn passes<T: PartialOrd>(compare: Compare, new: T, old: T) -> bool {
    match compare {
        Compare::Never => false,
        Compare::Less => new < old,
        Compare::Equal => new == old,
        Compare::LessOrEqual => new <= old,
        Compare::Greater => new > old,
        Compare::NotEqual => new != old,
        Compare::GreaterOrEqual => new >= old,
        Compare::Always => true,
    }
}

/// Channel `n` of a blended color
fn combine(
    function: &BlendFunction,
    n: usize,
    source: Vector,
    destination: Vector,
    constant: Vector,
) -> f32 {
    use BlendFactor as F;
    let factor = |factor| match factor {
        F::Zero => 0.0,
        F::One => 1.0,
        F::SourceColor => source[n],
        F::OneMinusSourceColor => 1.0 - source[n],
        F::DestinationColor => destination[n],
        F::OneMinusDestinationColor => 1.0 - destination[n],
        F::SourceAlpha => source[3],
        F::OneMinusSourceAlpha => 1.0 - source[3],
        F::DestinationAlpha => destination[3],
        F::OneMinusDestinationAlpha => 1.0 - destination[3],
        F::SourceAlphaSaturate if n == 3 => 1.0,
        F::SourceAlphaSaturate => source[3].min(1.0 - destination[3]),
        F::ConstantColor => constant[n],
        F::OneMinusConstantColor => 1.0 - constant[n],
        F::ConstantAlpha => constant[3],
        F::OneMinusConstantAlpha => 1.0 - constant[3],
    };
    let (new, old) = (source[n], destination[n]);
    let [a, b] = [
        new * factor(function.source),
        old * factor(function.destination),
    ];
    let result = match function.operation {
        BlendOperation::Add => a + b,
        BlendOperation::Subtract => a - b,
        BlendOperation::ReverseSubtract => b - a,
        // These have no factors, like those of graphics APIs.
        BlendOperation::Minimum => new.min(old),
        BlendOperation::Maximum => new.max(old),
    };
    match function.clamp {
        true => result.clamp(0.0, 1.0),
        false => result,
    }
}

/// Bits of the components, from the lowest on
fn widths(format: ColorFormat) -> &'static [u32] {
    match format {
        ColorFormat::Argb1555 => &[5, 5, 5, 1],
        ColorFormat::Rgb565 => &[5, 6, 5],
        ColorFormat::Argb8888 => &[8; 4],
        ColorFormat::Argb32323232 => &[32; 4],
        ColorFormat::I8 => &[8],
        ColorFormat::Argb16161616 => &[16; 4],
        ColorFormat::Uv88 => &[8; 2],
        ColorFormat::Argb4444 => &[4; 4],
    }
}

/// Floats with 5 bits of exponent and 10 of mantissa. Too small ones become
/// zero, too large ones infinite.
fn to_half(value: f32) -> u32 {
    let bits = value.to_bits();
    let sign = bits >> 16 & 0x8000;
    let magnitude = bits & 0x7fff_ffff;
    sign | match magnitude {
        ..0x3880_0000 => 0,
        0x3880_0000..0x4780_0000 => ((magnitude - 0x3800_0000 + 0x1000) >> 13).min(0x7c00),
        0x7f80_0001.. => 0x7e00,
        _ => 0x7c00,
    }
}

pub fn from_half(bits: u32) -> f32 {
    let magnitude = match bits & 0x7fff {
        ..0x400 => 0,
        rest @ 0x400..0x7c00 => (rest << 13) + 0x3800_0000,
        rest => 0x7f80_0000 | rest << 13,
    };
    f32::from_bits(magnitude | (bits & 0x8000) << 16)
}

/// Whether four texels get mixed however large they are on the screen
fn is_linear(texture: &Texture) -> bool {
    texture.kind == TextureKind::Plane
        && [texture.magnify, texture.minify] == [Filter::Linear; 2]
        && texture.mipmap.is_none()
        && texture
            .wrap
            .iter()
            .all(|wrap| *wrap != Wrap::MirrorOnceHalfToBorder)
}

/// Textures of a draw with all layers of their largest level
#[derive(Default)]
struct Units {
    pictures: [Option<(Texture, Vec<Picture>)>; TEXTURE_UNITS],
    /// Pixels with this color are not drawn.
    keys: [Option<Vector>; TEXTURE_UNITS],
    met_key: Cell<bool>,
}

impl Textures for &Units {
    fn sample(&mut self, unit: u8, coordinate: [f32; 3], _bias: f32) -> Vector {
        let color = self.color(unit, coordinate);
        let is_key = |key: Vector| (0..4).all(|n| (color[n] - key[n]).abs() < KEY_DISTANCE);
        if self.keys[usize::from(unit) % TEXTURE_UNITS].is_some_and(is_key) {
            self.met_key.set(true);
        }
        color
    }
}

impl Units {
    fn color(&self, unit: u8, coordinate: [f32; 3]) -> Vector {
        let Some((texture, layers)) = &self.pictures[usize::from(unit) % TEXTURE_UNITS] else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        let depth = layers.len() as u32;
        if is_linear(texture)
            && let Some(picture) = layers.first()
        {
            return linear(texture, picture, coordinate);
        }
        let texel = |n: usize, size: u32| {
            let at = f64::from(coordinate[n]) * f64::from(size);
            wrap(texture.wrap[n], at.floor(), size)
        };
        let places = (|| {
            let layer = match texture.kind {
                TextureKind::Volume => texel(2, depth)?,
                _ => 0,
            };
            let picture = layers.get(layer)?;
            let (x, y) = (texel(0, picture.width)?, texel(1, picture.height)?);
            Some((picture, y * picture.width as usize + x))
        })();
        match places {
            None => texture.border_color(),
            Some((picture, at)) => color(picture, at),
        }
    }
}

fn color(picture: &Picture, at: usize) -> Vector {
    match &picture.colors {
        Colors::Bytes(colors) => colors[at].map(|value| f32::from(value) / 255.0),
        Colors::Floats(colors) => colors[at],
    }
}

/// Mixes the four texels around a place, whose middles are at halves.
fn linear(texture: &Texture, picture: &Picture, coordinate: [f32; 3]) -> Vector {
    let sizes = [picture.width, picture.height];
    // The middle between edge and border is a place like others, but the last one.
    let is_half = [0, 1].map(|n| texture.wrap[n] == Wrap::ClampHalfToBorder);
    let places = [0, 1].map(|n| {
        let place = f64::from(coordinate[n]);
        let place = if is_half[n] {
            place.clamp(0.0, 1.0)
        } else {
            place
        };
        place * f64::from(sizes[n]) - 0.5
    });
    let starts = places.map(f64::floor);
    let parts = [0, 1].map(|n| (places[n] - starts[n]) as f32);
    let mut result = [0.0; 4];
    for (right, below) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let step = [right, below];
        let at = [0, 1].map(|n| {
            let at = starts[n] + f64::from(step[n]);
            let mode = if is_half[n] {
                Wrap::ClampToBorder
            } else {
                texture.wrap[n]
            };
            wrap(mode, at, sizes[n])
        });
        let texel = match at {
            [Some(x), Some(y)] => color(picture, y * picture.width as usize + x),
            _ => texture.border_color(),
        };
        let weights = [0, 1].map(|n| match step[n] {
            0 => 1.0 - parts[n],
            _ => parts[n],
        });
        for (to, from) in result.iter_mut().zip(texel) {
            *to += from * weights[0] * weights[1];
        }
    }
    result
}

/// The texel for a whole number, or nothing for the border. Clamping to half of the border
/// never reaches it without a filter.
fn wrap(wrap: Wrap, at: f64, size: u32) -> Option<usize> {
    let size = i64::from(size);
    // Stays far from the limits of the numbers, also with NaN
    let at = at.clamp(-1e15, 1e15) as i64;
    let mirrored = if at < 0 { -1 - at } else { at };
    let inside = |at: i64| (0..size).contains(&at).then_some(at);
    let at = match wrap {
        Wrap::Repeat => at.rem_euclid(size),
        Wrap::Mirror => {
            let at = at.rem_euclid(size * 2);
            at.min(size * 2 - 1 - at)
        }
        Wrap::ClampToEdge | Wrap::ClampHalfToBorder => at.clamp(0, size - 1),
        Wrap::MirrorOnceToEdge | Wrap::MirrorOnceHalfToBorder => mirrored.min(size - 1),
        Wrap::ClampToBorder => inside(at)?,
        Wrap::MirrorOnceToBorder => inside(mirrored)?,
    };
    Some(at as usize)
}

/// What a replay drew to last
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    pub target: Target,
    pub width: u32,
    pub height: u32,
}

impl Drawn {
    fn new(draw: &Draw) -> Option<Self> {
        let most = |edge: fn(&Area) -> u32| draw.areas.iter().map(edge).max();
        Some(Self {
            target: *draw.targets.first()?,
            width: most(|area| area.right)?,
            height: most(|area| area.bottom)?,
        })
    }
}

/// Draws to the memory of the rasterizer, which does not have to do it itself.
pub type Paint<'a> = &'a mut dyn FnMut(&mut Raster, &Draw);

/// Draws a recording. `each` learns about all events, and for draws where the
/// result is. What the 2D engine did is not in recordings.
pub fn replay(
    recording: &Recording,
    paint: Paint,
    each: &mut dyn FnMut(&Raster, &Event, Option<Drawn>),
) -> Result<Raster, ReplayError> {
    let mut raster = Raster::default();
    recording.replay(&mut |event, textures| {
        for (address, bytes) in textures.copies() {
            raster.copy(address, bytes);
        }
        let mut drawn = None;
        if let Event::Draw(draw) = &event {
            for texture in &draw.textures {
                match textures.get(texture) {
                    Some(bytes) => raster.load(texture.address, bytes),
                    None => {
                        raster.missing.insert("a texture that was not recorded");
                    }
                }
            }
            paint(&mut raster, draw);
            drawn = Drawn::new(draw);
        }
        each(&raster, &event, drawn);
    })?;
    Ok(raster)
}
