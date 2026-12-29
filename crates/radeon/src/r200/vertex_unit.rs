//! The fixed way through the vertex unit, as steps of a vertex program (Mesa's
//! r200_reg.h)
//!
//! The header names the registers and the places in the vector memory. What the numbers
//! mean is taken from what ATI's driver in Tiger writes for a program that sets one thing
//! after the other (`tests/guest/fixed.c`), and from what Apple's own renderer draws then.

use super::registers as r;
use super::vertices::{COORDINATES, NORMAL, POSITION};
use super::{R200, SHININESS, lights};
use crate::shader::vertex::{
    Address, Component, Destination, DestinationFile, Instruction, MathOpcode, MathOperation,
    ScalarSource, SourceFile, SourceRegister, Step, VectorOpcode, VectorOperation, VectorSource,
};

/// Vector with the first matrix. Four are one matrix, one for each row.
pub(super) const MATRICES: usize = 0x80;
/// How fog gets denser: nothing, summand, and factor of the distance
const FOG: usize = 0x5d;
/// From the viewer to what is far away
const VIEW: usize = 0x5e;

/// Constants of the vertex program: the matrix, then a scale for the coordinates of
/// each texture unit
pub(super) const SCALES: u8 = 4;
const PLACE_ROWS: u8 = 16;
const NORMAL_ROWS: u8 = PLACE_ROWS + 3;
/// Shininess of the front and of the back, a half, and nothing
pub(super) const NUMBERS: u8 = NORMAL_ROWS + 3;
const FOG_NUMBERS: u8 = NUMBERS + 1;
const VIEW_FAR: u8 = FOG_NUMBERS + 1;
/// Four for each set of coordinates
const COORDINATE_ROWS: u8 = VIEW_FAR + 1;
/// All after this belong to [`lights`].
pub(super) const LIGHTS: u8 = COORDINATE_ROWS + 24;

/// Temporaries. Those from `FIRST_OF_LIGHTS` on belong to [`lights`].
const POINT: u8 = 0;
const DIRECTION: u8 = 1;
const VIEWED: u8 = 2;
const REFLECTED: u8 = 3;
const SPHERE: u8 = 4;
const DISTANCE: u8 = 5;
const MADE: u8 = 6;
pub(super) const FIRST_OF_LIGHTS: u8 = 7;

const NORMALIZE: u32 = 3 << 3;

/// A vertex program that grows, and its constants
pub(super) struct Unit<'a> {
    pub card: &'a R200,
    pub steps: Vec<Step>,
    pub block: Vec<[f32; 4]>,
    /// Which of the temporaries that several parts need are there
    has_point: bool,
    has_direction: bool,
    has_view: bool,
    has_reflection: bool,
    has_sphere: bool,
}

impl<'a> Unit<'a> {
    pub fn new(card: &'a R200, block: Vec<[f32; 4]>) -> Self {
        let mut unit = Self {
            card,
            steps: Vec::new(),
            block,
            has_point: false,
            has_direction: false,
            has_view: false,
            has_reflection: false,
            has_sphere: false,
        };
        let [front, back] = [SHININESS, SHININESS + 1].map(|n| card.scalar(n));
        unit.set(NUMBERS, [front, back, 0.5, 0.0]);
        unit
    }

    pub fn set(&mut self, constant: u8, value: [f32; 4]) {
        self.block[usize::from(constant)] = value;
    }

    pub fn put(&mut self, opcode: VectorOpcode, sources: &[VectorSource], to: Destination) {
        let mut all = [VectorSource::ZERO; 3];
        all[..sources.len()].copy_from_slice(sources);
        self.steps
            .push(Step::Execute(Instruction::Vector(VectorOperation {
                opcode,
                sources: all,
                destination: to,
            })));
    }

    /// The scalar product of three components goes to one component.
    pub fn dot(&mut self, a: VectorSource, mut b: VectorSource, index: u8, component: usize) {
        b.components[3] = Component::Zero;
        self.put(VectorOpcode::DotProduct, &[a, b], one(index, component));
    }

    pub fn math(&mut self, opcode: MathOpcode, from: &[(u8, Component)], to: Destination) {
        let mut sources = [ScalarSource::ZERO; 3];
        for (source, &(index, component)) in sources.iter_mut().zip(from) {
            source.register = temporary(index).register;
            source.component = component;
        }
        self.steps
            .push(Step::Execute(Instruction::Math(MathOperation {
                opcode,
                sources,
                destination: to,
            })));
    }

    /// Makes the length 1. W of the register is used up.
    pub fn normalize(&mut self, index: u8) {
        let it = temporary(index);
        self.dot(it, it, index, 3);
        let root = MathOpcode::ReciprocalRootOrZero;
        self.math(root, &[(index, Component::W)], one(index, 3));
        let sources = [it, all(it, Component::W)];
        self.put(VectorOpcode::Multiply, &sources, to(index, XYZ));
    }

    pub fn is_normalized(&self) -> bool {
        self.card.register(r::SE_TCL_LIGHT_MODEL_CTL_0) & NORMALIZE != 0
    }

    /// Multiplies with rows that are constants.
    fn multiply(&mut self, from: VectorSource, rows: u8, select: u32, index: u8) {
        let matrix = MATRICES + (self.card.register(select) as usize & 0xff) * 4;
        for n in 0..3 {
            let row = rows + n as u8;
            self.set(row, self.card.vector(matrix + n));
            self.put(
                VectorOpcode::DotProduct,
                &[from, constant(row)],
                one(index, n),
            );
        }
    }

    /// Where the vertex is if the viewer is at 0
    pub fn point(&mut self) -> VectorSource {
        if !self.has_point {
            let select = r::SE_TCL_MATRIX_SEL_0;
            self.multiply(input(POSITION), PLACE_ROWS, select, POINT);
            self.has_point = true;
        }
        with_one(temporary(POINT))
    }

    /// The normal as the viewer sees it
    pub fn direction(&mut self) -> VectorSource {
        if !self.has_direction {
            let mut normal = input(NORMAL);
            normal.components[3] = Component::Zero;
            let select = r::SE_TCL_MATRIX_SEL_1;
            self.multiply(normal, NORMAL_ROWS, select, DIRECTION);
            if self.is_normalized() {
                self.normalize(DIRECTION);
            }
            self.has_direction = true;
        }
        temporary(DIRECTION)
    }

    /// The direction from the viewer to the vertex
    pub fn view(&mut self) -> VectorSource {
        let is_near = self.card.register(r::SE_TCL_LIGHT_MODEL_CTL_0) & lights::NEAR_VIEWER != 0;
        if !is_near {
            let view = self.card.vector(VIEW);
            // Guess: that is where the viewer looks to, if nobody says so.
            let is_unset = view[..3] == [0.0; 3];
            self.set(
                VIEW_FAR,
                if is_unset {
                    [0.0, 0.0, -1.0, 1.0]
                } else {
                    view
                },
            );
            return constant(VIEW_FAR);
        }
        if !self.has_view {
            let point = self.point();
            self.put(VectorOpcode::Add, &[point], to(VIEWED, XYZ));
            self.normalize(VIEWED);
            self.has_view = true;
        }
        temporary(VIEWED)
    }

    /// Where one looks to in the mirror that the vertex is
    fn reflection(&mut self) -> VectorSource {
        if !self.has_reflection {
            let [view, direction] = [self.view(), self.direction()];
            self.dot(view, direction, REFLECTED, 3);
            let sources = [
                negative(direction),
                all(temporary(REFLECTED), Component::W),
                view,
            ];
            let to = to(REFLECTED, XYZ);
            self.put(VectorOpcode::MultiplyTwiceAdd, &sources, to);
            self.has_reflection = true;
        }
        with_one(temporary(REFLECTED))
    }

    /// The place on the picture of a sphere (`GL_SPHERE_MAP`)
    fn sphere(&mut self) -> VectorSource {
        if !self.has_sphere {
            let mut ahead = VectorSource::ZERO;
            ahead.components[2] = Component::One;
            let reflection = self.reflection();
            self.put(VectorOpcode::Add, &[reflection, ahead], to(SPHERE, XYZ));
            let it = temporary(SPHERE);
            self.dot(it, it, SPHERE, 3);
            let root = MathOpcode::ReciprocalRootOrZero;
            self.math(root, &[(SPHERE, Component::W)], one(SPHERE, 3));
            let half = all(constant(NUMBERS), Component::Z);
            let sources = [all(it, Component::W), half];
            self.put(VectorOpcode::Multiply, &sources, one(SPHERE, 3));
            let sources = [reflection, all(it, Component::W), half];
            let place = [true, true, false, false];
            self.put(VectorOpcode::MultiplyAdd, &sources, to(SPHERE, place));
            self.has_sphere = true;
        }
        let mut place = with_one(temporary(SPHERE));
        place.components[2] = Component::Zero;
        place
    }

    /// Where a set of texture coordinates comes from, if not directly from the vertex.
    /// `has_layer` is for sets of three whose third one is not Q.
    pub fn coordinates(&mut self, set: u8, has_layer: bool) -> Option<VectorSource> {
        let control = self.card.register(r::SE_TCL_TEX_PROC_CTL_0) >> set;
        let is_made = control & 1 != 0;
        let is_moved = control >> 8 & 1 != 0;
        if !is_made && !is_moved {
            return None;
        }
        let kind = self.card.register(r::SE_TCL_TEX_PROC_CTL_1) >> (u32::from(set) * 4) & 0xf;
        let from = match kind {
            _ if !is_made => own(set, has_layer),
            0..=5 => own(kind as u8, has_layer),
            8 => input(POSITION),
            9 => self.point(),
            0xa => with_one(self.direction()),
            0xb => self.reflection(),
            0xd => self.sphere(),
            // Refused before, see `unknown_coordinates`
            _ => return None,
        };
        if !is_moved {
            return Some(from);
        }
        let numbers = [r::SE_TCL_MATRIX_SEL_3, r::SE_TCL_MATRIX_SEL_4].map(|register| {
            let value = self.card.register(register);
            value.to_le_bytes()
        });
        let matrix = numbers.as_flattened()[usize::from(set)];
        let first = COORDINATE_ROWS + set * 4;
        for n in 0..4 {
            let row = first + n as u8;
            let vector = MATRICES + usize::from(matrix) * 4 + n;
            self.set(row, self.card.vector(vector));
            let sources = [from, constant(row)];
            self.put(VectorOpcode::DotProduct, &sources, one(MADE, n));
        }
        Some(temporary(MADE))
    }

    /// How much of its own color a vertex keeps in the fog goes to W of `output`, if the
    /// vertex unit calculates that.
    pub fn fog(&mut self, output: u8) -> bool {
        const BY_DISTANCE: u32 = 1 << 10;
        use Component::{W, X, Y, Z};
        let control = self.card.register(r::SE_TCL_UCP_VERT_BLEND_CTL);
        let kind = control >> 8 & 3;
        if kind == 0 {
            return false;
        }
        let [_, summand, factor, _] = self.card.vector(FOG);
        // The program has powers of two.
        let power = factor * std::f32::consts::LOG2_E;
        self.set(FOG_NUMBERS, [summand, factor, power, 0.0]);
        let point = self.point();
        let it = temporary(DISTANCE);
        if control & BY_DISTANCE != 0 {
            self.dot(point, point, DISTANCE, 1);
            let root = MathOpcode::ReciprocalRootOrZero;
            self.math(root, &[(DISTANCE, Y)], one(DISTANCE, 0));
            let sources = [all(it, X), all(it, Y)];
            self.put(VectorOpcode::Multiply, &sources, one(DISTANCE, 0));
        } else {
            let depth = all(point, Z);
            let sources = [depth, negative(depth)];
            self.put(VectorOpcode::Maximum, &sources, one(DISTANCE, 0));
        }
        let numbers = constant(FOG_NUMBERS);
        if kind == LINE {
            let sources = [all(it, X), all(numbers, Y), all(numbers, X)];
            let to = result(output, ALPHA);
            self.put(VectorOpcode::MultiplyAdd, &sources, to);
            return true;
        }
        if kind == SQUARED {
            let sources = [all(it, X); 2];
            self.put(VectorOpcode::Multiply, &sources, one(DISTANCE, 0));
        }
        let sources = [all(it, X), all(numbers, Z)];
        self.put(VectorOpcode::Multiply, &sources, one(DISTANCE, 3));
        self.math(MathOpcode::Exp2, &[(DISTANCE, W)], result(output, ALPHA));
        true
    }
}

/// Kinds of fog; 1 is a power of e.
const SQUARED: u32 = 2;
const LINE: u32 = 3;

/// Whether a set of texture coordinates that is used comes from a place without a name
pub(super) fn unknown_coordinates(card: &R200, set: u8) -> bool {
    let is_made = card.register(r::SE_TCL_TEX_PROC_CTL_0) >> set & 1 != 0;
    let kind = card.register(r::SE_TCL_TEX_PROC_CTL_1) >> (u32::from(set) * 4) & 0xf;
    is_made && matches!(kind, 6 | 7 | 0xc | 0xe | 0xf)
}

/// Coordinates of the vertex. With three parts, the third is in Z and W.
fn own(set: u8, has_layer: bool) -> VectorSource {
    let mut from = input(COORDINATES + set);
    if has_layer {
        from.components[3] = Component::One;
    }
    from
}

pub(super) fn source(file: SourceFile, index: u8) -> VectorSource {
    VectorSource {
        register: SourceRegister {
            file,
            index,
            address: Address::Absolute,
        },
        components: [Component::X, Component::Y, Component::Z, Component::W],
        negate: [false; 4],
    }
}

pub(super) fn input(index: u8) -> VectorSource {
    source(SourceFile::Input, index)
}

pub(super) fn constant(index: u8) -> VectorSource {
    source(SourceFile::Constant, index)
}

pub(super) fn temporary(index: u8) -> VectorSource {
    source(SourceFile::Temporary, index)
}

pub(super) fn all(mut of: VectorSource, component: Component) -> VectorSource {
    of.components = [component; 4];
    of
}

pub(super) fn negative(mut of: VectorSource) -> VectorSource {
    of.negate = of.negate.map(|negate| !negate);
    of
}

fn with_one(mut of: VectorSource) -> VectorSource {
    of.components[3] = Component::One;
    of
}

pub(super) const XYZ: [bool; 4] = [true, true, true, false];
pub(super) const ALPHA: [bool; 4] = [false, false, false, true];

/// A temporary
pub(super) fn to(index: u8, mask: [bool; 4]) -> Destination {
    Destination {
        file: DestinationFile::Temporary,
        index,
        address: Address::Absolute,
        mask,
    }
}

pub(super) fn one(index: u8, component: usize) -> Destination {
    to(index, [0, 1, 2, 3].map(|n| n == component))
}

pub(super) fn result(output: u8, mask: [bool; 4]) -> Destination {
    Destination {
        file: DestinationFile::Output,
        ..to(output, mask)
    }
}
