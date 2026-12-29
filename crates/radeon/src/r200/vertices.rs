//! Vertices from the commands or the memory (Mesa's r200_reg.h, `SE_VTX_FMT_0`,
//! `SE_VTX_FMT_1` and `SE_VTX_NUM_ARRAYS`)

use std::borrow::Cow;

use super::registers as r;
use super::{R200, lights};
use crate::card::{Array, Board};
use crate::draw::codes::primitives;
use crate::draw::{DrawError, Input, Swap, Topology};

/// Number of the input with the position. A color and texture coordinates follow.
pub(super) const POSITION: u8 = 0;
pub(super) const COLOR: u8 = 1;
pub(super) const COORDINATES: u8 = 2;
/// Sets of texture coordinates
pub(super) const SETS: u32 = 6;
pub(super) const NORMAL: u8 = COORDINATES + SETS as u8;
/// The second color, which specular light can have
pub(super) const SECOND: u8 = NORMAL + 1;
pub(super) const FOG: u8 = SECOND + 1;
pub(super) const POINT_SIZE: u8 = FOG + 1;
pub(super) const WEIGHTS: u8 = POINT_SIZE + 1;
/// Colors from the third on, which only programs use
pub(super) const MORE_COLORS: u8 = WEIGHTS + 1;
/// No program can read those after this one. Renderers have a limit for inputs.
const LAST_USED: u8 = MORE_COLORS + 1;

/// Whether an input can be a color of bytes
fn is_color(input: u8) -> bool {
    matches!(input, COLOR | SECOND) || (MORE_COLORS..MORE_COLORS + 6).contains(&input)
}
const ARRAYS: u32 = 12;

/// Where a command says that its vertices are
#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Commands(&'a [u32]),
    /// In the arrays that the registers describe
    Memory,
    /// There, too, and the command has the numbers of those to take
    Indices(&'a [u32]),
}

pub(super) struct Vertices {
    pub count: usize,
    pub inputs: Vec<Input>,
    pub topology: Topology,
    pub indices: Vec<u32>,
}

impl Vertices {
    /// `control` is `SE_VF_CNTL`.
    pub fn new(
        card: &R200,
        control: u32,
        source: Source,
        board: &mut dyn Board,
    ) -> Result<Self, DrawError> {
        let walk = match source {
            Source::Indices(_) => 1,
            Source::Memory => 2,
            Source::Commands(_) => 3,
        };
        if control >> 4 & 3 != walk {
            return Err(DrawError::Unsupported(
                "vertices from another place than the command says (SE_VF_CNTL)",
            ));
        }
        let mut elements = elements(card)?;
        let corners = control >> 16;
        // Each vertex is read once, however many triangles share it.
        let shared = match source {
            Source::Indices(words) => Some(Shared::new(indices(control, words)?)),
            _ => None,
        };
        let count = shared.as_ref().map_or(corners, |s| s.used.len() as u32);
        let data = match source {
            Source::Commands(data) => Cow::Borrowed(data),
            Source::Memory | Source::Indices(_) => {
                let arrays = arrays(card, &mut elements)?;
                let used = match &shared {
                    Some(shared) => Cow::Borrowed(&shared.used),
                    None => Cow::Owned((0..count).collect()),
                };
                Cow::Owned(fetch(card, &used, &arrays, board)?)
            }
        };
        let words = |elements: &[Element]| elements.iter().map(|e| e.words).sum::<usize>();
        if data.len() < words(&elements) * count as usize {
            elements.retain(|element| element.input != FOG);
        }
        let size = words(&elements);
        if data.len() < size * count as usize {
            return Err(DrawError::ShortVertex);
        }
        const RED_FIRST: u32 = 1 << 6;
        let has_z = card.register(r::SE_VTX_FMT_0) & 1 != 0;
        let mut inputs = Vec::new();
        let mut start = 0;
        for Element { input, words } in elements {
            if input > LAST_USED {
                start += words;
                continue;
            }
            let vertices = data.chunks_exact(size).take(count as usize);
            let values = vertices.map(|vertex| {
                let words = &vertex[start..start + words];
                if let (true, &[color]) = (is_color(input), words) {
                    let [blue, green, red, alpha] =
                        color.to_le_bytes().map(|byte| f32::from(byte) / 255.0);
                    return match control & RED_FIRST {
                        0 => [red, green, blue, alpha],
                        _ => [blue, green, red, alpha],
                    };
                }
                let mut value = [0.0, 0.0, 0.0, 1.0];
                for (to, &from) in value.iter_mut().zip(words) {
                    *to = f32::from_bits(from);
                }
                // The same order as for bytes. Mesa's header only names the bit. That it counts
                // for numbers, too, is taken from what has to be red: Flurry in Mac OS X
                // 10.2 when red is chosen, and the bricks of Unreal Tournament in OpenGL,
                // which its own software renderer shows red. Guess: numbers with the bit
                // set, and colors of three numbers. None were seen. With normals as a color
                // for a program the bit is set, and they are in order.
                if is_color(input) && control & RED_FIRST == 0 {
                    value.swap(0, 2);
                }
                // X, Y and W. The header has a bit for each of Z and W, and nothing about
                // one without the other. Future Cop's pictures show the order.
                if input == POSITION && words.len() == 3 && !has_z {
                    value = [value[0], value[1], 0.0, value[2]];
                }
                // Guess: the third is Q. Mesa's header only has the number of words. ATI's
                // RAVE for Mac OS 9 sends three, and Unreal Tournament and Future Cop look
                // right like this, but all that were seen are 1. Whoever needs R takes it
                // from Z: cubes and volumes.
                if (COORDINATES..NORMAL).contains(&input) && words.len() == 3 {
                    value[3] = value[2];
                }
                value
            });
            inputs.push(Input {
                index: input,
                values: values.collect(),
            });
            start += words;
        }
        let provoking = card.register(r::SE_CNTL) >> 6 & 3;
        let kind = control & 0xf;
        if kind == RECTANGLES {
            if shared.is_some() {
                return Err(DrawError::Unsupported(
                    "rectangles with indices (SE_VF_CNTL)",
                ));
            }
            return Ok(rectangles(inputs, count));
        }
        let (topology, mut indices) = match kind {
            // Guess: like with lines, the first one is drawn.
            CORNERS => (Topology::Points, (0..corners / 3).map(|n| 3 * n).collect()),
            // Tiger's driver sends each edge of a face like this if only the lines are
            // drawn: from the first corner to the second, and the third is also one of
            // the face. Hidden faces have lines here, too.
            EDGES => {
                let (topology, mut ends) =
                    primitives(LINES, corners / 3 * 2, provoking, "SE_VF_CNTL")?;
                for end in &mut ends {
                    *end = *end / 2 * 3 + *end % 2;
                }
                (topology, ends)
            }
            SPRITES => {
                return Err(DrawError::Unsupported("points with a picture (SE_VF_CNTL)"));
            }
            _ => primitives(kind, corners, provoking, "SE_VF_CNTL")?,
        };
        if let Some(shared) = shared {
            for index in &mut indices {
                *index = shared.places[*index as usize];
            }
        }
        Ok(Self {
            count: count as usize,
            inputs,
            topology,
            indices,
        })
    }
}

/// Vertices with numbers, of which several corners may have the same one
struct Shared {
    /// Each number once, in order
    used: Vec<u32>,
    /// For each corner, the place of its number in `used`
    places: Vec<u32>,
}

impl Shared {
    fn new(mut numbers: Vec<u32>) -> Self {
        let first = numbers.iter().copied().min().unwrap_or_default();
        let last = numbers.iter().copied().max().unwrap_or_default();
        let span = (last - first) as usize;
        let mut used = Vec::new();
        // The numbers of a draw are mostly close together. Then a table is much faster
        // than sorting them. The guest chooses them, so its size has a limit.
        if span < 1024 + 8 * numbers.len() {
            let mut table = vec![0; span + 1];
            for &number in &numbers {
                table[(number - first) as usize] = 1;
            }
            for (number, place) in (first..=last).zip(&mut table) {
                if *place != 0 {
                    *place = used.len() as u32;
                    used.push(number);
                }
            }
            for number in &mut numbers {
                *number = table[(*number - first) as usize];
            }
        } else {
            used.clone_from(&numbers);
            used.sort_unstable();
            used.dedup();
            for number in &mut numbers {
                *number = used.binary_search(number).unwrap_or_default() as u32;
            }
        }
        Self {
            used,
            places: numbers,
        }
    }
}

const RECTANGLES: u32 = 8;
const LINES: u32 = 2;
/// Points and lines with the other corners of their faces
const CORNERS: u32 = 9;
const EDGES: u32 = 10;
const SPRITES: u32 = 11;

/// Each rectangle has three corners, and we add the fourth, which is across from the one
/// at the right angle. Mac OS 9 has that one in the middle, and Tiger clears depths with
/// one that begins there. Guess: the card finds it like this. For three corners without
/// a right angle between a row and a column, it is the one in the middle.
fn rectangles(mut inputs: Vec<Input>, count: u32) -> Vertices {
    let whole = count / 3;
    let places = inputs.iter().find(|input| input.index == POSITION);
    let mut indices = Vec::new();
    let mut angles = Vec::new();
    for n in 0..whole {
        let first = 3 * n;
        let corner = |k: usize| {
            let [x, y, ..] = places.map_or([0.0; 4], |input| input.values[first as usize + k]);
            [x, y]
        };
        let angle = [1, 0, 2].into_iter().find(|&k| {
            let [[x, y], a, b] = [k, (k + 1) % 3, (k + 2) % 3].map(corner);
            a[0] == x && b[1] == y || a[1] == y && b[0] == x
        });
        let angle = angle.unwrap_or(1);
        let [second, third, fourth] = [first + 1, first + 2, count + n];
        // Around the rectangle, both halves from the first corner on
        let around = match angle {
            0 => [second, fourth, third],
            1 => [second, third, fourth],
            _ => [fourth, second, third],
        };
        for pair in around.windows(2) {
            indices.extend([first, pair[0], pair[1]]);
        }
        angles.push(angle);
    }
    for input in &mut inputs {
        for (n, &angle) in angles.iter().enumerate() {
            let [a, b, c] = [angle, (angle + 1) % 3, (angle + 2) % 3]
                .map(|corner| input.values[3 * n + corner]);
            input
                .values
                .push([0, 1, 2, 3].map(|part| b[part] + c[part] - a[part]));
        }
    }
    Vertices {
        count: (count + whole) as usize,
        inputs,
        topology: Topology::Triangles,
        indices,
    }
}

/// The numbers of the vertices for each corner
fn indices(control: u32, words: &[u32]) -> Result<Vec<u32>, DrawError> {
    let count = (control >> 16) as usize;
    const WIDE: u32 = 1 << 11;
    let numbers: Vec<u32> = if control & WIDE != 0 {
        words.iter().copied().take(count).collect()
    } else {
        // The lower half comes first, as the rectangles of Quake 3 show.
        let halves = words.iter().flat_map(|word| [word & 0xffff, word >> 16]);
        halves.take(count).collect()
    };
    if numbers.len() < count {
        return Err(DrawError::ShortVertex);
    }
    Ok(numbers)
}

/// A part of a vertex
struct Element {
    input: u8,
    /// A color with only one has a byte for each component.
    words: usize,
}

/// The arrays, each with one element or with several whole ones. Their sizes count:
/// Leopard's driver promises four words for colors and coordinates, and has one and two.
/// The guest chooses all numbers
/// here and in `fetch`, so they are checked before anything is read.
fn arrays(card: &R200, elements: &mut Vec<Element>) -> Result<Vec<Array>, DrawError> {
    let number = card.register(r::SE_VTX_NUM_ARRAYS) & 0x1f;
    if number > ARRAYS {
        return Err(DrawError::reserved("SE_VTX_NUM_ARRAYS", number));
    }
    let sizes = |n| card.register(r::SE_VTX_AOS_ATTR01 + n / 2 * 12) >> (n % 2 * 16);
    let given: u32 = (0..number).map(|n| sizes(n) & 0x7f).sum();
    // The drivers of Tiger and Leopard promise a part of the fog for vertices with only a
    // position and a color, and have two arrays.
    let promised: usize = elements.iter().map(|element| element.words).sum();
    if given as usize != promised && number as usize != elements.len() {
        elements.retain(|element| element.input != FOG);
    }
    // Tiger's driver promises a color for faces with lights, and has no array for it.
    let others = elements.iter().filter(|element| element.input != COLOR);
    let (count, words) = others.fold((0, 0), |(n, sum), element| (n + 1, sum + element.words));
    if lights::need_no_color(card) && number == count && given as usize <= words {
        elements.retain(|element| element.input != COLOR);
    }
    let each_has_one = number as usize == elements.len();
    let mut elements = elements.iter_mut();
    let arrays = (0..number).map(|n| {
        let pair = r::SE_VTX_AOS_ATTR01 + n / 2 * 12;
        let sizes = sizes(n);
        let array = Array {
            address: card.register(pair + 4 + n % 2 * 4) & !3,
            words: sizes & 0x7f,
            stride: sizes >> 8 & 0x7f,
        };
        let words = array.words as usize;
        let fits = if each_has_one {
            elements.next().is_some_and(|element| {
                let promised = std::mem::replace(&mut element.words, words);
                match element.input {
                    // Leopard's driver has four if all vertices share a normal, as the
                    // rims of its rooks in Chess do. The last one is 0.
                    NORMAL => words == 3 || words == 4,
                    _ if words > promised => false,
                    POSITION => words >= 2,
                    input if is_color(input) => words != 2,
                    FOG | POINT_SIZE | WEIGHTS => words == promised,
                    // Of four promised ones it is not known which one is missing.
                    _ => words != 3 || promised == 3,
                }
            })
        } else {
            // Quake 3 for Mac OS 9 has whole vertices in one array.
            let mut left = words;
            while left > 0
                && let Some(element) = elements.next()
                && let Some(rest) = left.checked_sub(element.words)
            {
                left = rest;
            }
            left == 0
        };
        if words == 0 || !fits {
            return Err(DrawError::Unsupported(
                "arrays of this size (SE_VTX_AOS_ATTR01)",
            ));
        }
        // With 0 all vertices have the same value.
        if (1..array.words).contains(&array.stride) {
            return Err(DrawError::Unsupported(
                "vertices that overlap (SE_VTX_AOS_ATTR01)",
            ));
        }
        Ok(array)
    });
    let arrays = arrays.collect::<Result<Vec<_>, _>>()?;
    if elements.next().is_some() {
        return Err(DrawError::Unsupported(
            "parts without an array (SE_VTX_NUM_ARRAYS)",
        ));
    }
    Ok(arrays)
}

/// The words of the vertices with these numbers, one vertex after the other. They are
/// in order.
fn fetch(
    card: &R200,
    numbers: &[u32],
    arrays: &[Array],
    board: &mut dyn Board,
) -> Result<Vec<u32>, DrawError> {
    let (Some(&first), Some(&last)) = (numbers.first(), numbers.last()) else {
        return Ok(Vec::new());
    };
    if !board.has_arrays(arrays, first..=last) {
        return Err(DrawError::Unsupported(
            "vertices where there is no memory (SE_VTX_AOS_ADDR0)",
        ));
    }
    let size: u32 = arrays.iter().map(|array| array.words).sum();
    let mut data = vec![0; size as usize * numbers.len()];
    let swap = Swap::from_bits(card.register(r::SE_VAP_CNTL_STATUS));
    board.read_arrays(arrays, numbers, &mut data, swap);
    Ok(data)
}

/// The parts of a vertex in their order
fn elements(card: &R200) -> Result<Vec<Element>, DrawError> {
    let format = card.register(r::SE_VTX_FMT_0);
    const Z: u32 = 1;
    const W: u32 = 1 << 1;
    const NORMAL_0: u32 = 1 << 6;
    const SIZE_OF_POINT: u32 = 1 << 7;
    const PART_OF_FOG: u32 = 1 << 8;
    const WEIGHT_COUNT: u32 = 7 << 2;
    /// Two bits for each of eight
    const COLORS: u32 = 0xffff << 11;
    const KNOWN: u32 = Z | W | WEIGHT_COUNT | NORMAL_0 | SIZE_OF_POINT | PART_OF_FOG | COLORS;
    if format & !KNOWN != 0 || format >> 2 & 7 > 4 {
        return Err(DrawError::Unsupported(
            "this data in vertices (SE_VTX_FMT_0)",
        ));
    }
    let mut elements = Vec::new();
    let mut add = |input, words| elements.push(Element { input, words });
    add(
        POSITION,
        match format & (Z | W) {
            0 => 2,
            Z => 3,
            W => 3,
            _ => 4,
        },
    );
    match format >> 2 & 7 {
        0 => {}
        weights => add(WEIGHTS, weights as usize),
    }
    if format & NORMAL_0 != 0 {
        add(NORMAL, 3);
    }
    if format & SIZE_OF_POINT != 0 {
        add(POINT_SIZE, 1);
    }
    if format & PART_OF_FOG != 0 {
        add(FOG, 1);
    }
    for n in 0..8 {
        let input = match n {
            0 => COLOR,
            1 => SECOND,
            _ => MORE_COLORS + n - 2,
        };
        match format >> (11 + 2 * n) & 3 {
            0 => {}
            // A byte for each component, or three or four numbers
            1 => add(input, 1),
            words => add(input, words as usize + 1),
        }
    }
    for set in 0..SETS {
        let words = card.register(r::SE_VTX_FMT_1) >> (set * 3) & 7;
        match words {
            0 => {}
            1..=4 => add(COORDINATES + set as u8, words as usize),
            _ => {
                return Err(DrawError::Unsupported(
                    "more than four texture coordinates (SE_VTX_FMT_1)",
                ));
            }
        }
    }
    Ok(elements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_vertices_are_used_once() {
        let check = |numbers: &[u32], used: &[u32], places: &[u32]| {
            let shared = Shared::new(numbers.to_vec());
            assert_eq!((&shared.used[..], &shared.places[..]), (used, places));
        };
        check(&[], &[], &[]);
        check(&[7, 5, 9, 9, 5, 6], &[5, 6, 7, 9], &[2, 0, 3, 3, 0, 1]);
        // Too far apart for a table, up to the largest number
        check(&[u32::MAX, 0, u32::MAX], &[0, u32::MAX], &[1, 0, 1]);
        // Both ways at the limit of the table
        for far in [1024 + 15, 1024 + 16] {
            check(&[far, 0], &[0, far], &[1, 0]);
        }
        check(
            &[u32::MAX, u32::MAX - 1],
            &[u32::MAX - 1, u32::MAX],
            &[1, 0],
        );
    }
}
