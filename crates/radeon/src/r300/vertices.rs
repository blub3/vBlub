//! Collects vertices and indices of a primitive (R3xx guide, 1.10; R5xx guide,
//! 7.4.7 and 7.7).

use std::collections::BTreeMap;

use super::registers as r;
use super::{R300, immediate};
use crate::card::{Array, Board};
use crate::draw::codes::primitives;
use crate::draw::{DrawError, Input, Swap, Topology};
use crate::shader::vertex::INPUTS;

const ELEMENTS: u32 = 16;
const ARRAYS: usize = 16;

/// Vertices with their data, and which of them form primitives
pub(super) struct Vertices {
    pub count: usize,
    pub inputs: Vec<Input>,
    pub topology: Topology,
    pub indices: Vec<u32>,
}

impl Vertices {
    /// `control` is `VAP_VF_CNTL`, `data` what the commands contained.
    pub fn new(
        card: &R300,
        control: u32,
        data: &[u32],
        board: &mut dyn Board,
    ) -> Result<Self, DrawError> {
        let count = control >> 16;
        let mut inputs = Inputs::new(card)?;
        // Vertices before edges that nobody shall see
        let mut hidden = Vec::new();
        // Places of the vertices among those that were read, in drawing order
        let order: Vec<u32> = match control >> 4 & 3 {
            1 => fetch(card, &indices(card, control, data)?, board, &mut inputs)?,
            2 => {
                let numbers: Vec<u32> = (0..count).collect();
                fetch(card, &numbers, board, &mut inputs)?
            }
            3 => {
                let size = (card.register(r::VAP_VTX_SIZE) & 0x7f) as usize;
                if size == 0 {
                    return Err(DrawError::Unsupported("vertices without data"));
                }
                inputs.add_all(data, size)?;
                (0..inputs.count as u32).collect()
            }
            _ => {
                for vertex in data
                    .chunks_exact(immediate::size(card))
                    .take(count as usize)
                {
                    hidden.push(vertex[0] == 0);
                    inputs.add_parts(vertex[1..].as_chunks().0)?;
                }
                (0..inputs.count as u32).collect()
            }
        };

        // Registers may have changed while the primitive waited for its data.
        if order.len() < count as usize || order.iter().any(|&n| n as usize >= inputs.count) {
            return Err(DrawError::ShortVertex);
        }
        let provoking = card.register(r::GA_COLOR_CONTROL) >> 16 & 3;
        let outline = has_outlines(card)
            .then(|| outline(control & 0xf, count, &hidden))
            .flatten();
        let (topology, corners) = match outline {
            Some(corners) => (Topology::Lines, corners),
            None => primitives(control & 0xf, count, provoking, "VAP_VF_CNTL")?,
        };
        Ok(Self {
            count: inputs.count,
            inputs: inputs.inputs,
            topology,
            indices: corners.iter().map(|&n| order[n as usize]).collect(),
        })
    }
}

fn indices(card: &R300, control: u32, data: &[u32]) -> Result<Vec<u32>, DrawError> {
    const DUAL_INDEX_MODE: u32 = 1 << 13;
    if control & DUAL_INDEX_MODE != 0 {
        return Err(DrawError::Unsupported("two indices for each vertex"));
    }
    let count = (control >> 16) as usize;
    let all: Vec<u32> = if control >> 11 & 1 != 0 {
        data.to_vec()
    } else {
        // The lower half comes first.
        data.iter()
            .flat_map(|word| [word & 0xffff, word >> 16])
            .collect()
    };
    let smallest = card.register(r::VAP_VF_MIN_VTX_INDX) & 0x00ff_ffff;
    let largest = card.register(r::VAP_VF_MAX_VTX_INDX) & 0x00ff_ffff;
    Ok(all
        .iter()
        .take(count)
        .map(|n| (*n).min(largest).max(smallest))
        .collect())
}

/// The places of vertices by their numbers
enum Places {
    /// From the smallest number on. Most draws use numbers next to each other.
    Near(u32, Vec<Option<u32>>),
    Far(BTreeMap<u32, u32>),
}

impl Places {
    fn new(numbers: &[u32]) -> Self {
        let first = numbers.iter().copied().min().unwrap_or(0);
        let last = numbers.iter().copied().max().unwrap_or(0);
        let count = (last - first) as usize + 1;
        if count <= 256 + numbers.len() * 4 {
            Self::Near(first, vec![None; count])
        } else {
            Self::Far(BTreeMap::new())
        }
    }

    fn get_or_insert(&mut self, number: u32, new: u32) -> u32 {
        match self {
            Self::Near(first, places) => *places[(number - *first) as usize].get_or_insert(new),
            Self::Far(places) => *places.entry(number).or_insert(new),
        }
    }
}

/// Reads each vertex once. Returns the place of the vertex for each number.
fn fetch(
    card: &R300,
    numbers: &[u32],
    board: &mut dyn Board,
    inputs: &mut Inputs,
) -> Result<Vec<u32>, DrawError> {
    let count = (card.register(r::VAP_VTX_NUM_ARRAYS) & 0x1f) as usize;
    let arrays: Vec<Array> = (0..count.min(ARRAYS))
        .map(|n| {
            // One register with the sizes of two arrays, then their addresses
            let pair = r::VAP_VTX_AOS_ATTR + n as u32 / 2 * 12;
            let sizes = card.register(pair) >> (n % 2 * 16);
            Array {
                address: card.register(pair + 4 + n as u32 % 2 * 4) & !3,
                words: sizes & 0x7f,
                stride: sizes >> 8 & 0x7f,
            }
        })
        .collect();
    let swap = Swap::from_bits(card.register(r::VAP_CNTL_STATUS));

    let mut places = Places::new(numbers);
    let mut wanted = Vec::with_capacity(numbers.len());
    let mut order = Vec::with_capacity(numbers.len());
    for &number in numbers {
        let next = wanted.len() as u32;
        let place = places.get_or_insert(number, next);
        order.push(place);
        if place == next {
            wanted.push(number);
        }
    }
    let size = arrays.iter().map(|array| array.words as usize).sum();
    let result = inputs.check(size);
    if result.is_err() {
        // The card notices it at the first vertex.
        wanted.truncate(1);
    }
    let mut words = vec![0; size * wanted.len()];
    board.read_arrays(&arrays, &wanted, &mut words, swap);
    if !wanted.is_empty() {
        result?;
        inputs.add_all(&words, size)?;
    }
    Ok(order)
}

/// Converts vertices to what the vertex program gets.
struct Inputs {
    /// Each with the place of its input in `inputs`
    elements: Vec<(Element, usize)>,
    inputs: Vec<Input>,
    count: usize,
}

impl Inputs {
    fn new(card: &R300) -> Result<Self, DrawError> {
        let mut inputs: Vec<Input> = Vec::new();
        let elements = Element::all(card)?.into_iter().map(|element| {
            let index = element.input;
            let known = inputs.iter().position(|input| input.index == index);
            let place = known.unwrap_or_else(|| {
                let values = Vec::new();
                inputs.push(Input { index, values });
                inputs.len() - 1
            });
            (element, place)
        });
        let elements = elements.collect();
        Ok(Self {
            elements,
            inputs,
            count: 0,
        })
    }

    /// Whether vertices with so many words have enough for all elements
    fn check(&self, size: usize) -> Result<(), DrawError> {
        let mut words = &vec![0; size][..];
        let mut elements = self.elements.iter();
        elements.try_for_each(|(element, _)| element.read(&mut words).map(|_| ()))
    }

    /// Adds vertices with so many words each, which are those of all their arrays. One
    /// element after the other, as an element has the same form in all vertices.
    fn add_all(&mut self, words: &[u32], size: usize) -> Result<(), DrawError> {
        let count = words.len().checked_div(size).unwrap_or(0);
        if count == 0 {
            // Even a vertex without words is one, and too short.
            return if size == 0 { self.check(size) } else { Ok(()) };
        }
        let first = self.count;
        self.count += count;
        for input in &mut self.inputs {
            input.values.resize(self.count, [0.0; 4]);
        }
        let mut start = 0;
        for (element, place) in &self.elements {
            let values = &mut self.inputs[*place].values[first..];
            let mut left = 0;
            for (vertex, input) in words.chunks_exact(size).zip(values) {
                let mut words = &vertex[start..];
                let value = element.read(&mut words)?;
                left = words.len();
                element.write(value, input);
            }
            start = size - left;
        }
        Ok(())
    }

    /// Adds a vertex with a part for each element.
    fn add_parts(&mut self, parts: &[[u32; 4]]) -> Result<(), DrawError> {
        for input in &mut self.inputs {
            input.values.push([0.0; 4]);
        }
        for (n, (element, place)) in self.elements.iter().enumerate() {
            let part = parts.get(n).ok_or(DrawError::ShortVertex)?;
            let value = element.read(&mut &part[..])?;
            if let Some(last) = self.inputs[*place].values.last_mut() {
                element.write(value, last);
            }
        }
        self.count += 1;
        Ok(())
    }
}

/// What a part of a vertex's data is and where it goes
/// (`VAP_PROG_STREAM_CNTL`)
struct Element {
    kind: u32,
    /// Words to ignore after it
    skip: usize,
    input: u8,
    signed: bool,
    normalize: bool,
    /// `VAP_PSC_SGN_NORM_CNTL`
    method: u32,
    /// Sources for each component, and which to write
    swizzle: u32,
}

impl Element {
    fn all(card: &R300) -> Result<Vec<Self>, DrawError> {
        let mut elements = Vec::new();
        for n in 0..ELEMENTS {
            let half = |address| card.register(address + n / 2 * 4) >> (n % 2 * 16) & 0xffff;
            let control = half(r::VAP_PROG_STREAM_CNTL);
            const LAST: u32 = 1 << 13;
            elements.push(Self {
                kind: control & 0xf,
                skip: (control >> 4 & 0xf) as usize,
                input: (control >> 8 & 0x1f) as u8 % INPUTS as u8,
                signed: control >> 14 & 1 != 0,
                normalize: control >> 15 & 1 != 0,
                method: card.register(r::VAP_PSC_SGN_NORM_CNTL) >> (n * 2) & 3,
                swizzle: half(r::VAP_PROG_STREAM_CNTL_EXT),
            });
            if control & LAST != 0 {
                return Ok(elements);
            }
        }
        Err(DrawError::Unsupported("vertex data without an end"))
    }

    /// Takes the element from the front of `words`.
    fn read(&self, words: &mut &[u32]) -> Result<[f32; 4], DrawError> {
        let mut next = || {
            let (&word, rest) = words.split_first().ok_or(DrawError::ShortVertex)?;
            *words = rest;
            Ok(word)
        };
        let mut value = [0.0, 0.0, 0.0, 1.0];
        match self.kind {
            0..=3 => {
                for component in &mut value[..=self.kind as usize] {
                    *component = f32::from_bits(next()?);
                }
            }
            4 | 5 => {
                let word = next()?;
                value = [0, 8, 16, 24].map(|shift| self.convert(word, shift, 8));
                if self.kind == 5 {
                    value.swap(0, 2);
                }
            }
            6 | 7 => {
                for pair in value.chunks_mut(2).take(self.kind as usize - 5) {
                    let word = next()?;
                    pair[0] = self.convert(word, 0, 16);
                    pair[1] = self.convert(word, 16, 16);
                }
            }
            8 | 9 => {
                let word = next()?;
                let parts = if self.kind == 8 {
                    [(0, 10), (10, 10), (20, 10)]
                } else {
                    [(0, 11), (11, 11), (22, 10)]
                };
                for (component, (shift, bits)) in value.iter_mut().zip(parts) {
                    *component = self.convert(word, shift, bits);
                }
            }
            kind => return Err(DrawError::reserved("VAP_PROG_STREAM_CNTL", kind)),
        }
        // An element at the end of a vertex may skip what does not exist.
        *words = words.get(self.skip..).unwrap_or_default();
        Ok(value)
    }

    fn convert(&self, word: u32, shift: u32, bits: u32) -> f32 {
        let unsigned = word >> shift & ((1 << bits) - 1);
        if !self.signed {
            let largest = (1 << bits) - 1;
            let divisor = if self.normalize { largest } else { 1 };
            return unsigned as f32 / divisor as f32;
        }
        let value = ((unsigned << (32 - bits)) as i32 >> (32 - bits)) as f32;
        if !self.normalize {
            return value;
        }
        let largest = ((1 << (bits - 1)) - 1) as f32;
        match self.method {
            0 => value / largest,
            1 => (value / largest).max(-1.0),
            // The guide's formula says 2^n, but its examples 2^n - 1.
            _ => (2.0 * value + 1.0) / ((1 << bits) - 1) as f32,
        }
    }

    fn write(&self, value: [f32; 4], input: &mut [f32; 4]) {
        /// Each component to its own place, as nearly always
        const PLAIN: u32 = 0xf688;
        if self.swizzle == PLAIN {
            *input = value;
            return;
        }
        for (n, component) in input.iter_mut().enumerate() {
            if self.swizzle >> (12 + n) & 1 != 0 {
                *component = match self.swizzle >> (n * 3) & 7 {
                    source @ 0..=3 => value[source as usize],
                    4 => 0.0,
                    // Guess: the reserved values are like one.
                    _ => 1.0,
                };
            }
        }
    }
}

/// Whether faces are only outlines. Then edges within quads must not be seen, which
/// they would be if hosts drew the outlines of triangles.
fn has_outlines(card: &R300) -> bool {
    const LINES: u32 = 1 << 4 | 1 << 7;
    const GOURAUD: u32 = 0xaaaa;
    let mode = card.register(r::GA_POLY_MODE);
    // Lines have no front or back, and their flat colors come from other vertices.
    mode & 3 != 0
        && mode & 0x3f0 == LINES
        && card.register(r::SU_CULL_MODE) & 3 == 0
        && card.register(r::GA_COLOR_CONTROL) & 0xffff == GOURAUD
}

/// The visible edges of faces, as lines. `None` if they are those of the triangles.
fn outline(kind: u32, count: u32, hidden: &[bool]) -> Option<Vec<u32>> {
    let is_hidden = |n: u32| hidden.get(n as usize).copied().unwrap_or(false);
    let mut corners = Vec::new();
    let mut face = |face: &[u32]| {
        for (n, &from) in face.iter().enumerate() {
            if !is_hidden(from) {
                corners.extend([from, face[(n + 1) % face.len()]]);
            }
        }
    };
    match kind {
        4 if hidden.contains(&true) => {
            (0..count / 3).for_each(|n| face(&[0, 1, 2].map(|corner| 3 * n + corner)));
        }
        13 => (0..count / 4).for_each(|n| face(&[0, 1, 2, 3].map(|corner| 4 * n + corner))),
        14 => {
            let faces = (count / 2).saturating_sub(1);
            (0..faces).for_each(|n| face(&[0, 1, 3, 2].map(|corner| 2 * n + corner)));
        }
        15 if count > 2 => face(&(0..count).collect::<Vec<_>>()),
        _ => return None,
    }
    Some(corners)
}
