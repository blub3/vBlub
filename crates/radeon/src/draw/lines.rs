//! Lines as the card draws them: as parallelograms (R5xx guide, 10.7.2 and 10.7.3).
//! Hosts have narrower lines, other ends, or no place across a line.

use std::sync::{Arc, LazyLock};

use super::whole::pass_through;
use super::{Draw, Fill, Input, Topology};
use crate::shader::vertex::{CONSTANTS, INPUTS, OUTPUTS, VertexProgram};
use crate::spirv::{Position, VERTEX_WINDOW_OFFSET, VERTEX_WINDOW_SCALE};

/// Where the ends of a line point to
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ends {
    Horizontal,
    Vertical,
    /// The one of the two that is nearer to a right angle
    Square,
    Perpendicular,
}

/// The coordinates that the card makes for a line go to this output: from one side
/// to the other, zero, and one, which stands for lines.
pub(crate) struct Across {
    pub output: u8,
    pub sides: [f32; 2],
}

type Vertex = [[f32; 4]; OUTPUTS];

/// Makes triangles of the lines. This has to run the vertex program, as a corner
/// needs both ends of its line.
pub(crate) fn widen(draw: &mut Draw, ends: Ends, across: Option<Across>) {
    static PASS_THROUGH: LazyLock<Arc<VertexProgram>> = LazyLock::new(|| pass_through().into());

    let vertices: Vec<Vertex> = (0..draw.vertex_count).map(|n| vertex(draw, n)).collect();
    let mut quads: Vec<Vertex> = Vec::new();
    let mut indices = Vec::new();
    for line in draw.indices.as_chunks::<2>().0 {
        let [Some(a), Some(b)] = line.map(|n| vertices.get(n as usize)) else {
            continue;
        };
        let Some([a, b]) = visible(draw, *a, *b) else {
            continue;
        };
        let [from, to] = [&a, &b].map(|vertex| place(draw, vertex[0]));
        let (Some(from), Some(to)) = (from, to) else {
            continue;
        };
        let way = [0, 1].map(|n| to.pixel[n] - from.pixel[n]);
        let side = side(way, draw.line_width / 2.0, ends);
        let area = way[0] * side[1] - way[1] * side[0];
        if area == 0.0 || !area.is_finite() {
            continue;
        }
        let first = quads.len() as u32;
        // Lines have no back: both triangles turn the same way, and begin with the
        // vertex that gives flat colors.
        let corners = if area > 0.0 {
            [0, 1, 2, 0, 2, 3]
        } else {
            [0, 2, 1, 0, 3, 2]
        };
        indices.extend(corners.map(|corner| first + corner));
        for (vertex, at, sign) in [(&a, &from, 0), (&b, &to, 0), (&b, &to, 1), (&a, &from, 1)] {
            let mut corner = *vertex;
            for n in 0..2 {
                let distance = if sign == 0 { -side[n] } else { side[n] };
                corner[0][n] += distance * at.per_pixel[n];
            }
            if let Some(across) = &across {
                corner[usize::from(across.output) % OUTPUTS] = [across.sides[sign], 0.0, 1.0, 0.0];
            }
            quads.push(corner);
        }
    }

    let varyings = &draw.vertex_interface.varyings;
    let mut used: Vec<u8> = varyings.iter().map(|varying| varying.output).collect();
    used.push(0);
    used.sort_unstable();
    used.dedup();
    draw.vertex_interface.inputs = used.iter().fold(0, |all, n| all | 1 << n);
    draw.inputs = used
        .into_iter()
        .map(|index| Input {
            index,
            values: quads.iter().map(|v| v[usize::from(index)]).collect(),
        })
        .collect();
    draw.vertex_program = PASS_THROUGH.clone();
    draw.vertex_count = quads.len();
    draw.indices = indices;
    draw.topology = Topology::Triangles;
    draw.fill = [Fill::Solid; 2];
    draw.line_width = 1.0;
    (draw.cull_front, draw.cull_back) = (false, false);
    draw.front_positive = true;
}

fn vertex(draw: &Draw, n: usize) -> Vertex {
    let mut inputs = [[0.0; 4]; INPUTS];
    for input in &draw.inputs {
        let value = input.values.get(n).copied();
        inputs[usize::from(input.index) % INPUTS] = value.unwrap_or_default();
    }
    let constants = &draw.vertex_block[..CONSTANTS];
    draw.vertex_program.run(&inputs, constants)
}

/// The part of a line that is in front of the viewer
fn visible(draw: &Draw, mut a: Vertex, mut b: Vertex) -> Option<[Vertex; 2]> {
    for (n, varying) in draw.vertex_interface.varyings.iter().enumerate() {
        if draw.fragment_interface.flat >> n & 1 != 0 {
            let output = usize::from(varying.output) % OUTPUTS;
            b[output] = a[output];
        }
    }
    const NEAREST: f32 = 1e-6;
    let near = match draw.vertex_interface.position {
        Position::Window { .. } => return Some([a, b]),
        Position::Clip => [0.0, 0.0, 1.0, 0.0],
        Position::ClipSymmetric => [0.0, 0.0, 1.0, 1.0],
    };
    let planes = [([0.0, 0.0, 0.0, 1.0], NEAREST), (near, 0.0)];
    for (plane, least) in &planes[..if draw.depth_clip { 2 } else { 1 }] {
        let distance =
            |vertex: &Vertex| (0..4).map(|n| vertex[0][n] * plane[n]).sum::<f32>() - least;
        let distances = [distance(&a), distance(&b)];
        let mix = |part: f32| -> Vertex {
            std::array::from_fn(|n| std::array::from_fn(|c| a[n][c] + (b[n][c] - a[n][c]) * part))
        };
        let part = distances[0] / (distances[0] - distances[1]);
        match distances.map(|distance| distance >= 0.0) {
            [true, true] => {}
            [true, false] => b = mix(part),
            [false, true] => a = mix(part),
            [false, false] => return None,
        }
    }
    Some([a, b])
}

struct Place {
    pixel: [f32; 2],
    /// How far one pixel is in the coordinates of the vertex
    per_pixel: [f32; 2],
}

/// Where the vertex module and the host put a position
fn place(draw: &Draw, position: [f32; 4]) -> Option<Place> {
    let w = position[3];
    let (w, scale, offset) = match draw.vertex_interface.position {
        Position::Clip | Position::ClipSymmetric => (w, [1.0; 2], [0.0; 2]),
        Position::Window {
            reciprocal_w,
            divided,
        } => {
            let w = match w {
                _ if !reciprocal_w => w,
                0.0 => 1.0,
                w => 1.0 / w,
            };
            let [scale, offset] =
                [VERTEX_WINDOW_SCALE, VERTEX_WINDOW_OFFSET].map(|n| draw.vertex_block[n]);
            let factor = if divided { w } else { 1.0 };
            (w, [0, 1].map(|n| scale[n] * factor), [offset[0], offset[1]])
        }
    };
    let host = draw.viewport;
    let place = Place {
        pixel: [0, 1]
            .map(|n| (position[n] * scale[n] / w + offset[n]) * host.scale[n] + host.offset[n]),
        per_pixel: [0, 1].map(|n| w / (scale[n] * host.scale[n])),
    };
    let numbers = [place.pixel, place.per_pixel];
    let is_usable = w > 0.0 && numbers.as_flattened().iter().all(|n| n.is_finite());
    is_usable.then_some(place)
}

/// From the middle of a line to one of its sides
fn side([x, y]: [f32; 2], half: f32, ends: Ends) -> [f32; 2] {
    match ends {
        Ends::Horizontal => [half, 0.0],
        Ends::Vertical => [0.0, half],
        Ends::Square if x.abs() > y.abs() => [0.0, half],
        Ends::Square => [half, 0.0],
        Ends::Perpendicular => {
            let length = x.hypot(y);
            [-y / length * half, x / length * half]
        }
    }
}
