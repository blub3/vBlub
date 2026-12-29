//! Where a draw can change pixels. Drivers often let small things be drawn
//! without saying so: Leopard shows an icon that changed with a point, and with
//! the whole screen as the visible area.

use vblub_radeon::draw::{Draw, Fill, Topology};
use vblub_radeon::shader::vertex::{CONSTANTS, INPUTS, OUTPUTS};
use vblub_radeon::spirv::{PointSize, Position, VERTEX_POINT, VERTEX_WINDOW_OFFSET};
use vblub_radeon::spirv::{VERTEX_WINDOW_SCALE, VertexInterface};

use crate::surface::Rectangle;

/// With more vertices, finding out costs more than it saves.
const VERTICES: usize = 64;
/// The same for all instructions of these vertices
const EXECUTED: u64 = 1 << 16;
/// In pixels, as devices calculate a bit differently. For places far away, one
/// part in so many is added.
const MARGIN: f32 = 2.0;
const PRECISION: f32 = 1.0 / 256.0;

/// The part of `area` that the primitives can reach, or all of it if that is not
/// known. The size is zero if there is nothing.
pub(crate) fn reached(draw: &Draw, area: Rectangle) -> Rectangle {
    let Some([x, y]) = window(draw) else {
        return area;
    };
    let part = |[low, high]: [f32; 2], start: u32, size: u32| {
        let more = |place: f32| MARGIN + place.abs() * PRECISION;
        let end = start + size;
        // Conversions stop at the limits.
        let first = ((low - more(low)).floor() as u32).clamp(start, end);
        let last = ((high + more(high)).ceil() as u32).clamp(first, end);
        [first, last - first]
    };
    let [left, top, width, height] = area;
    let ([left, width], [top, height]) = (part(x, left, width), part(y, top, height));
    [left, top, width, height]
}

/// Smallest and largest x and y of all primitives in pixels, if they are easy to
/// find out
fn window(draw: &Draw) -> Option<[[f32; 2]; 2]> {
    let is_easy = draw.vertex_count <= VERTICES
        && draw.topology != Topology::Lines
        && draw.fill == [Fill::Solid; 2]
        && draw.vertex_program.executed() * draw.vertex_count as u64 <= EXECUTED;
    if !is_easy {
        return None;
    }
    let mut result = [[f32::INFINITY, f32::NEG_INFINITY]; 2];
    for vertex in 0..draw.vertex_count {
        let outputs = outputs(draw, vertex);
        let [x, y, w] = clip_position(draw, &draw.vertex_interface, outputs[0]);
        let size = point_size(draw, &outputs);
        // What is behind the viewer ends anywhere.
        if !(w > 1e-6 && w.is_finite()) {
            return None;
        }
        for (n, place) in [x, y].into_iter().enumerate() {
            let middle = place / w * draw.viewport.scale[n] + draw.viewport.offset[n];
            let [low, high] = [middle - size[n] / 2.0, middle + size[n] / 2.0];
            if !(low.is_finite() && high.is_finite()) {
                return None;
            }
            result[n] = [result[n][0].min(low), result[n][1].max(high)];
        }
    }
    Some(result)
}

fn outputs(draw: &Draw, vertex: usize) -> [[f32; 4]; OUTPUTS] {
    let mut inputs = [[0.0; 4]; INPUTS];
    for input in &draw.inputs {
        let value = input.values.get(vertex).copied();
        inputs[usize::from(input.index) % INPUTS] = value.unwrap_or_default();
    }
    let constants = &draw.vertex_block[..CONSTANTS];
    draw.vertex_program.run(&inputs, constants)
}

/// X, y and w, as the vertex module gives them to the device
fn clip_position(draw: &Draw, interface: &VertexInterface, output: [f32; 4]) -> [f32; 3] {
    let [x, y, _, w] = output;
    let Position::Window {
        reciprocal_w,
        divided,
    } = interface.position
    else {
        return [x, y, w];
    };
    let w = match w {
        _ if !reciprocal_w => w,
        0.0 => 1.0,
        w => 1.0 / w,
    };
    let block = &draw.vertex_block;
    let (scale, offset) = (block[VERTEX_WINDOW_SCALE], block[VERTEX_WINDOW_OFFSET]);
    let factor = if divided { w } else { 1.0 };
    let [x, y] = [0, 1].map(|n| output[n] * scale[n] * factor + offset[n] * w);
    [x, y, w]
}

/// Width and height, zero for triangles
fn point_size(draw: &Draw, outputs: &[[f32; 4]; OUTPUTS]) -> [f32; 2] {
    let [height, smallest, largest, width] = draw.vertex_block[VERTEX_POINT];
    match draw.vertex_interface.point_size {
        PointSize::None => [0.0; 2],
        PointSize::Uniform => [width, height],
        PointSize::Output(n) => {
            let size = outputs[usize::from(n) % OUTPUTS][0];
            // Whatever the program asks for
            [if size <= largest {
                size.max(smallest)
            } else {
                largest
            }; 2]
        }
    }
}
