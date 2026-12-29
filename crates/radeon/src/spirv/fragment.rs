use super::module::{BuiltIn, Decoration, Dimensions, Function, Id, Module, Op, Stage, Storage};
use super::{
    Compare, FRAGMENT_ALPHA, FRAGMENT_BINDING, FRAGMENT_BLOCK, FRAGMENT_BORDERS, FRAGMENT_FOG,
    FRAGMENT_FOG_SCALE, FRAGMENT_KEYS, FRAGMENT_OLD, FRAGMENT_POINT, Fog, FragmentInterface, Host,
    Initial, KEY_DISTANCE, Output, Place, TEXTURE_BINDING, TextureKind,
};
use crate::shader::fragment::{
    AlphaOpcode, AluInstruction, Argument, CONSTANTS, Channel, ColorDestination, ColorOpcode,
    Component, FragmentProgram, Modifier, Presubtract, Register, TARGETS, TEMPORARIES,
    TextureInstruction, TextureOpcode,
};

/// Translates a fragment program. Compare with `shader::fragment_interpret`.
pub fn fragment(program: &FragmentProgram, interface: &FragmentInterface, host: Host) -> Vec<u32> {
    let mut module = Module::new(Stage::Fragment, host);
    let zero = module.float(0.0);
    let block = module.uniform_block(FRAGMENT_BLOCK, FRAGMENT_BINDING);
    let mut pixel = Pixel {
        block,
        interface,
        textures: [None; super::TEXTURE_UNITS],
        temporaries: [[zero; 4]; TEMPORARIES],
        targets: [[zero; 4]; TARGETS],
        depth: None,
        killed: None,
        fog: None,
        place: None,
        module,
    };
    pixel.set_registers();
    for node in &program.nodes {
        for texture in &node.textures {
            pixel.texture(texture);
        }
        for instruction in &node.alu {
            pixel.execute(instruction);
        }
    }
    pixel.finish()
}

/// Programs have no branches, so each register is simply the value that was
/// written last.
struct Pixel<'a> {
    module: Module,
    interface: &'a FragmentInterface,
    block: Id,
    textures: [Option<Id>; super::TEXTURE_UNITS],
    temporaries: [[Id; 4]; TEMPORARIES],
    targets: [[Id; 4]; TARGETS],
    depth: Option<Id>,
    killed: Option<Id>,
    /// What [`Fog::Linear`] starts with
    fog: Option<Id>,
    /// The place in the window. There may be only one variable with it.
    place: Option<[Id; 2]>,
}

impl Pixel<'_> {
    fn set_registers(&mut self) {
        let interface = self.interface;
        let m = &mut self.module;
        let vector = m.vector_type(4);
        let mut varyings = Vec::new();
        for n in 0..interface.varyings {
            let mut decorations = vec![Decoration::Location(n.into())];
            if interface.flat >> n & 1 != 0 {
                decorations.push(Decoration::Flat);
            } else if interface.linear {
                decorations.push(Decoration::NoPerspective);
            }
            let variable = m.variable(Storage::Input, vector, &decorations);
            let value = m.load(vector, variable);
            varyings.push(m.components::<4>(value));
        }

        if let Fog::Linear(n) = interface.fog {
            self.fog = varyings.get(usize::from(n)).map(|v| v[3]);
        }

        let mut front = None;
        let mut point = None;
        let mut window = None;
        for (register, components) in &interface.registers {
            for (n, initial) in components.iter().enumerate() {
                let m = &mut self.module;
                let value = match *initial {
                    Initial::Zero => m.float(0.0),
                    Initial::One => m.float(1.0),
                    Initial::Varying {
                        index,
                        component,
                        back,
                    } => {
                        let component = usize::from(component) % 4;
                        let of = |n: u8| varyings.get(usize::from(n)).map(|v| v[component]);
                        let value = of(index).unwrap_or_else(|| m.float(0.0));
                        if let Some(back) = back.and_then(of) {
                            let front = *front.get_or_insert_with(|| {
                                let bool = m.bool_type();
                                let built_in = Decoration::BuiltIn(BuiltIn::FrontFacing);
                                let variable = m.variable(Storage::Input, bool, &[built_in]);
                                m.load(bool, variable)
                            });
                            m.select(front, value, back)
                        } else {
                            value
                        }
                    }
                    Initial::PointS | Initial::PointT => {
                        let block = self.block;
                        let point = *point.get_or_insert_with(|| {
                            point_coordinate(m, block, interface.varyings.into())
                        });
                        point[usize::from(*initial == Initial::PointT)]
                    }
                    Initial::WindowX | Initial::WindowY => {
                        let block = self.block;
                        let window: [Id; 2] = *window.get_or_insert_with(|| {
                            let place = *self.place.get_or_insert_with(|| place(m));
                            [0, 1].map(|n| {
                                let start = uniform(m, block, FRAGMENT_ALPHA, n + 1);
                                m.op(Op::Add, &[place[n], start])
                            })
                        });
                        window[usize::from(*initial == Initial::WindowY)]
                    }
                };
                self.temporaries[usize::from(*register) % TEMPORARIES][n] = value;
            }
        }
    }

    fn texture(&mut self, instruction: &TextureInstruction) {
        let m = &mut self.module;
        let [s, t, r, q] = self.temporaries[usize::from(instruction.coordinate) % TEMPORARIES];
        if instruction.opcode == TextureOpcode::Kill {
            let zero = m.float(0.0);
            for component in [s, t, r, q] {
                let negative = m.op(Op::Less, &[component, zero]);
                self.killed = Some(match self.killed {
                    Some(killed) => m.op(Op::Or, &[killed, negative]),
                    None => negative,
                });
            }
            return;
        }
        let destination = usize::from(instruction.destination) % TEMPORARIES;
        let unit = usize::from(instruction.texture) % super::TEXTURE_UNITS;
        let Some(kind) = self.interface.textures[unit] else {
            let (zero, one) = (m.float(0.0), m.float(1.0));
            self.temporaries[destination] = [zero, zero, zero, one];
            return;
        };
        let (dimensions, components) = match kind {
            TextureKind::Plane => (Dimensions::Two, 2),
            TextureKind::Volume => (Dimensions::Three, 3),
            TextureKind::Cube => (Dimensions::Cube, 3),
        };
        let binding = TEXTURE_BINDING + unit as u32;
        let texture = *self.textures[unit].get_or_insert_with(|| m.texture(dimensions, binding));
        let mut coordinate = [s, t, r];
        if instruction.opcode == TextureOpcode::LoadProjected {
            for component in &mut coordinate[..components] {
                *component = m.op(Op::Divide, &[*component, q]);
            }
        }
        let lookup = self.interface.lookups[unit];
        for (component, place) in coordinate[..components].iter_mut().zip(lookup.places) {
            *component = match place {
                Place::Same => *component,
                Place::Limited => {
                    let (zero, one) = (m.float(0.0), m.float(1.0));
                    let component = m.maximum(*component, zero);
                    m.minimum(component, one)
                }
                Place::Mirrored => m.call(Function::Absolute, &[*component]),
            };
        }
        let coordinate = m.vector(&coordinate[..components]);
        let mut bias = (instruction.opcode == TextureOpcode::LoadBiased).then_some(q);
        if self.interface.biased >> unit & 1 != 0 {
            let fixed = uniform(m, self.block, super::FRAGMENT_BIASES + unit / 4, unit % 4);
            bias = Some(match bias {
                Some(bias) => m.op(Op::Add, &[bias, fixed]),
                None => fixed,
            });
        }
        let color = m.sample(texture, dimensions, coordinate, bias);
        let mut color: [Id; 4] = m.components(color);
        if let Some(white) = lookup.white {
            let white = usize::from(white) % super::TEXTURE_UNITS;
            let binding = TEXTURE_BINDING + white as u32;
            let texture =
                *self.textures[white].get_or_insert_with(|| m.texture(dimensions, binding));
            let with_white = m.sample(texture, dimensions, coordinate, bias);
            let with_white: [Id; 4] = m.components(with_white);
            for (n, color) in color.iter_mut().enumerate() {
                let part = m.op(Op::Subtract, &[with_white[n], *color]);
                let border = uniform(m, self.block, FRAGMENT_BORDERS + unit, n);
                *color = m.multiply_add(part, border, *color);
            }
        }
        if self.interface.keyed >> unit & 1 != 0 {
            let mut farthest = m.float(0.0);
            for (n, color) in color.into_iter().enumerate() {
                let key = uniform(m, self.block, FRAGMENT_KEYS + unit, n);
                let difference = m.op(Op::Subtract, &[color, key]);
                let difference = m.call(Function::Absolute, &[difference]);
                farthest = m.maximum(farthest, difference);
            }
            let limit = m.float(KEY_DISTANCE);
            let same = m.op(Op::Less, &[farthest, limit]);
            self.killed = Some(match self.killed {
                Some(killed) => m.op(Op::Or, &[killed, same]),
                None => same,
            });
        }
        self.temporaries[destination] = color;
    }

    fn register(&mut self, register: Register, channel: Channel) -> Id {
        match register {
            Register::Temporary(n) => {
                self.temporaries[usize::from(n) % TEMPORARIES][channel as usize]
            }
            Register::Constant(n) => {
                let index = usize::from(n) % CONSTANTS;
                uniform(&mut self.module, self.block, index, channel as usize)
            }
        }
    }

    fn presubtract(&mut self, operation: Option<Presubtract>, channel: Channel) -> Id {
        match operation {
            Some(Presubtract::OneMinusTwice(a)) => {
                let a = self.register(a, channel);
                let (one, two) = (self.module.float(1.0), self.module.float(2.0));
                let twice = self.module.op(Op::Multiply, &[two, a]);
                self.module.op(Op::Subtract, &[one, twice])
            }
            Some(Presubtract::Difference(a, b)) => {
                let operands = [self.register(a, channel), self.register(b, channel)];
                self.module.op(Op::Subtract, &operands)
            }
            Some(Presubtract::Sum(a, b)) => {
                let operands = [self.register(a, channel), self.register(b, channel)];
                self.module.op(Op::Add, &operands)
            }
            Some(Presubtract::OneMinus(a)) => {
                let a = self.register(a, channel);
                let one = self.module.float(1.0);
                self.module.op(Op::Subtract, &[one, a])
            }
            None => self.module.float(0.0),
        }
    }

    fn argument<const N: usize>(
        &mut self,
        argument: &Argument<N>,
        instruction: &AluInstruction,
    ) -> [Id; N] {
        argument.components.map(|component| {
            let mut value = match component {
                Component::Register(register, channel) => self.register(register, channel),
                Component::Presubtract(channel) => {
                    let operation = match channel {
                        Channel::Alpha => instruction.alpha_presubtract,
                        _ => instruction.color_presubtract,
                    };
                    self.presubtract(operation, channel)
                }
                Component::Zero => self.module.float(0.0),
                Component::Half => self.module.float(0.5),
                Component::One => self.module.float(1.0),
            };
            if argument.absolute {
                value = self.module.call(Function::Absolute, &[value]);
            }
            if argument.negate {
                value = self.module.op(Op::Negate, &[value]);
            }
            value
        })
    }

    fn execute(&mut self, instruction: &AluInstruction) {
        let (color, alpha) = (&instruction.color, &instruction.alpha);
        let [a, b, c] = color
            .arguments
            .each_ref()
            .map(|argument| self.argument(argument, instruction));
        let [aa, ab, ac] = alpha
            .arguments
            .each_ref()
            .map(|argument| self.argument(argument, instruction)[0]);
        let m = &mut self.module;

        let dot = match color.opcode {
            ColorOpcode::Dot3 => dot(m, &[(a[0], b[0]), (a[1], b[1]), (a[2], b[2])]),
            ColorOpcode::Dot4 => dot(m, &[(a[0], b[0]), (a[1], b[1]), (a[2], b[2]), (aa, ab)]),
            ColorOpcode::Dot2Add => {
                let dot = dot(m, &[(a[0], b[0]), (a[1], b[1])]);
                m.op(Op::Add, &[dot, c[2]])
            }
            _ => m.float(0.0),
        };
        let alpha_result = alpha_operation(m, alpha.opcode, [aa, ab, ac], dot);
        let color_result = match color.opcode {
            ColorOpcode::Dot3 | ColorOpcode::Dot4 | ColorOpcode::Dot2Add => [dot; 3],
            ColorOpcode::FromAlpha => [alpha_result; 3],
            opcode => [0, 1, 2].map(|n| match opcode {
                ColorOpcode::Minimum => m.minimum(a[n], b[n]),
                ColorOpcode::Maximum => m.maximum(a[n], b[n]),
                ColorOpcode::SelectAboveHalf => above_half(m, a[n], b[n], c[n]),
                ColorOpcode::SelectNotNegative => not_negative(m, a[n], b[n], c[n]),
                ColorOpcode::Fraction => m.fraction(a[n]),
                _ => m.multiply_add(a[n], b[n], c[n]),
            }),
        };

        let color_result = color_result.map(|value| modify(m, value, color.modifier));
        let alpha_result = modify(m, alpha_result, alpha.modifier);
        if let Some(destination) = &color.temporary {
            let register = &mut self.temporaries[usize::from(destination.index) % TEMPORARIES];
            write_color(register, color_result, destination);
        }
        if let Some(destination) = &color.target {
            let target = &mut self.targets[usize::from(destination.index) % TARGETS];
            write_color(target, color_result, destination);
        }
        if let Some(index) = alpha.temporary {
            self.temporaries[usize::from(index) % TEMPORARIES][3] = alpha_result;
        }
        if let Some(index) = alpha.target {
            self.targets[usize::from(index) % TARGETS][3] = alpha_result;
        }
        if alpha.depth {
            self.depth = Some(alpha_result);
        }
    }

    /// After all texture lookups, which need the neighbors of dropped pixels
    fn finish(mut self) -> Vec<u32> {
        let m = &mut self.module;
        if let Some(failed) =
            alpha_test(m, self.interface.alpha_test, self.targets[0][3], self.block)
        {
            self.killed = Some(match self.killed {
                Some(killed) => m.op(Op::Or, &[killed, failed]),
                None => failed,
            });
        }
        if let Some(killed) = self.killed {
            m.kill_if(killed);
        }
        let vector = m.vector_type(4);
        let fog = fog(m, self.interface.fog, self.fog, self.block);
        for (n, value) in self.targets.iter().enumerate() {
            if self.interface.targets[n] {
                let location = Decoration::Location(n as u32);
                let variable = m.variable(Storage::Output, vector, &[location]);
                let mut value = *value;
                if !self.interface.float_targets[n] {
                    let (zero, one) = (m.float(0.0), m.float(1.0));
                    value = value.map(|value| {
                        let value = m.maximum(value, zero);
                        m.minimum(value, one)
                    });
                    if let Some((fog, part)) = fog {
                        for (value, fog) in value.iter_mut().zip(fog) {
                            let more = m.op(Op::Subtract, &[fog, *value]);
                            *value = m.multiply_add(more, part, *value);
                        }
                    }
                    value = value.map(|value| match self.interface.output {
                        Output::Color => value,
                        Output::Inverted => m.op(Op::Subtract, &[one, value]),
                        Output::White => one,
                    });
                    if let Some(logic) = self.interface.logic
                        && let Some((unit, widths)) = logic.old[n]
                    {
                        let place = *self.place.get_or_insert_with(|| place(m));
                        let old = old_pixel(m, self.block, unit, place);
                        for ((value, old), width) in value.iter_mut().zip(old).zip(widths) {
                            if width > 0 {
                                *value = logic_operation(m, logic.code, width, *value, old);
                            }
                        }
                    }
                    for (value, width) in value.iter_mut().zip(self.interface.rounded[n]) {
                        if width > 0 {
                            *value = round(m, width, *value);
                        }
                    }
                }
                let value = m.vector(&value);
                m.store(variable, value);
            }
        }
        if let Some(depth) = self.depth.filter(|_| self.interface.depth) {
            let float = m.float_type();
            let built_in = Decoration::BuiltIn(BuiltIn::FragDepth);
            let variable = m.variable(Storage::Output, float, &[built_in]);
            m.store(variable, depth);
        }
        self.module.finish()
    }
}

fn uniform(m: &mut Module, block: Id, index: usize, component: usize) -> Id {
    let indices = [0, index, component].map(|n| m.int(n as i32));
    m.load_element(Storage::Uniform, block, &indices)
}

/// S and T on a point. The vertex module says where on it the pixel is.
fn point_coordinate(m: &mut Module, block: Id, location: u32) -> [Id; 2] {
    let vector = m.vector_type(4);
    let variable = m.variable(Storage::Input, vector, &[Decoration::Location(location)]);
    let value = m.load(vector, variable);
    let [right, up, ..] = m.components::<4>(value);
    [(0, right), (1, up)].map(|(n, position)| {
        let start = uniform(m, block, FRAGMENT_POINT, n);
        let end = uniform(m, block, FRAGMENT_POINT, n + 2);
        let size = m.op(Op::Subtract, &[end, start]);
        m.multiply_add(position, size, start)
    })
}

/// The color of the fog, and the part that it has
fn fog(m: &mut Module, fog: Fog, value: Option<Id>, block: Id) -> Option<([Id; 3], Id)> {
    let part = match fog {
        Fog::None => return None,
        Fog::Constant => uniform(m, block, FRAGMENT_FOG, 3),
        Fog::Linear(_) => {
            let value = value.unwrap_or_else(|| m.float(0.0));
            let [scale, offset] = [0, 1].map(|n| uniform(m, block, FRAGMENT_FOG_SCALE, n));
            let (zero, one) = (m.float(0.0), m.float(1.0));
            let part = m.multiply_add(value, scale, offset);
            let part = m.maximum(part, zero);
            m.minimum(part, one)
        }
    };
    Some(([0, 1, 2].map(|n| uniform(m, block, FRAGMENT_FOG, n)), part))
}

/// X and Y of the pixel's center in the window
fn place(m: &mut Module) -> [Id; 2] {
    let vector = m.vector_type(4);
    let built_in = Decoration::BuiltIn(BuiltIn::FragCoord);
    let variable = m.variable(Storage::Input, vector, &[built_in]);
    let value = m.load(vector, variable);
    m.components(value)
}

/// What a target had here before the draw
fn old_pixel(m: &mut Module, block: Id, unit: u8, place: [Id; 2]) -> [Id; 4] {
    let place = [0, 1].map(|n| {
        let scale = uniform(m, block, FRAGMENT_OLD, n);
        m.op(Op::Multiply, &[place[n], scale])
    });
    let place = m.vector(&place);
    let texture = m.texture(Dimensions::Two, TEXTURE_BINDING + u32::from(unit));
    let pixel = m.sample(texture, Dimensions::Two, place, None);
    m.components(pixel)
}

/// The nearest number from 0 to 1 with so many bits
fn round(m: &mut Module, width: u8, value: Id) -> Id {
    let (most, half) = (m.float(((1 << width) - 1) as f32), m.float(0.5));
    let value = m.multiply_add(value, most, half);
    let value = m.call(Function::Floor, &[value]);
    m.op(Op::Divide, &[value, most])
}

/// The operation on numbers from 0 to 1 with so many bits
fn logic_operation(m: &mut Module, code: u8, width: u8, new: Id, old: Id) -> Id {
    let most = (1 << width) - 1;
    let (scale, half) = (m.float(most as f32), m.float(0.5));
    let [new, old] = [new, old].map(|value| {
        let value = m.multiply_add(value, scale, half);
        m.op(Op::FloatToInt, &[value])
    });
    let [no_new, no_old] = [new, old].map(|value| m.op(Op::BitNot, &[value]));
    let cases = [(no_new, no_old), (no_new, old), (new, no_old), (new, old)];
    let mut bits = m.int(0);
    for (n, (new, old)) in cases.into_iter().enumerate() {
        if code >> n & 1 != 0 {
            let case = m.op(Op::BitAnd, &[new, old]);
            bits = m.op(Op::BitOr, &[bits, case]);
        }
    }
    let most = m.int(most);
    let bits = m.op(Op::BitAnd, &[bits, most]);
    let value = m.op(Op::IntToFloat, &[bits]);
    m.op(Op::Divide, &[value, scale])
}

/// Whether the pixel fails the test; nothing if none can
fn alpha_test(m: &mut Module, compare: Compare, alpha: Id, block: Id) -> Option<Id> {
    let op = match compare {
        Compare::Always => return None,
        Compare::Never => return Some(m.bool(true)),
        Compare::Less => Op::Less,
        Compare::Equal => Op::Equal,
        Compare::LessOrEqual => Op::LessOrEqual,
        Compare::Greater => Op::Greater,
        Compare::NotEqual => Op::NotEqual,
        Compare::GreaterOrEqual => Op::GreaterOrEqual,
    };
    // Guess: the card compares with 8 bits, as the reference has no more.
    let (zero, half, one, most) = (m.float(0.0), m.float(0.5), m.float(1.0), m.float(255.0));
    let alpha = m.maximum(alpha, zero);
    let alpha = m.minimum(alpha, one);
    let alpha = m.multiply_add(alpha, most, half);
    let alpha = m.call(Function::Floor, &[alpha]);
    let reference = uniform(m, block, FRAGMENT_ALPHA, 0);
    let passed = m.op(op, &[alpha, reference]);
    Some(m.op(Op::Not, &[passed]))
}

fn dot(m: &mut Module, pairs: &[(Id, Id)]) -> Id {
    let products: Vec<Id> = pairs
        .iter()
        .map(|&(a, b)| m.op(Op::Multiply, &[a, b]))
        .collect();
    let mut sum = products[0];
    for &product in &products[1..] {
        sum = m.op(Op::Add, &[sum, product]);
    }
    sum
}

/// SPIR-V leaves some results undefined for which the card has a rule, so these
/// are chosen explicitly.
fn alpha_operation(m: &mut Module, opcode: AlphaOpcode, [a, b, c]: [Id; 3], dot: Id) -> Id {
    match opcode {
        AlphaOpcode::MultiplyAdd => m.multiply_add(a, b, c),
        AlphaOpcode::FromColor => dot,
        AlphaOpcode::Minimum => m.minimum(a, b),
        AlphaOpcode::Maximum => m.maximum(a, b),
        AlphaOpcode::SelectAboveHalf => above_half(m, a, b, c),
        AlphaOpcode::SelectNotNegative => not_negative(m, a, b, c),
        AlphaOpcode::Fraction => m.fraction(a),
        AlphaOpcode::Exp2 => m.call(Function::Exp2, &[a]),
        AlphaOpcode::Log2 => {
            let result = m.call(Function::Log2, &[a]);
            positive_only(m, a, result, f32::NEG_INFINITY)
        }
        AlphaOpcode::ReciprocalRoot => {
            let result = m.call(Function::ReciprocalRoot, &[a]);
            positive_only(m, a, result, f32::INFINITY)
        }
        AlphaOpcode::Reciprocal => {
            let (zero, one) = (m.float(0.0), m.float(1.0));
            let result = m.op(Op::Divide, &[one, a]);
            // Infinity with the sign of the zero
            let bits = m.bits(a);
            let infinity = m.int(0x7f80_0000);
            let infinity = m.op(Op::BitOr, &[bits, infinity]);
            let infinity = m.op(Op::Bitcast, &[infinity]);
            let is_zero = m.op(Op::Equal, &[a, zero]);
            m.select(is_zero, infinity, result)
        }
    }
}

fn positive_only(m: &mut Module, operand: Id, result: Id, at_zero: f32) -> Id {
    let (zero, nan, at_zero) = (m.float(0.0), m.float(f32::NAN), m.float(at_zero));
    let negative = m.op(Op::Less, &[operand, zero]);
    let result = m.select(negative, nan, result);
    let is_zero = m.op(Op::Equal, &[operand, zero]);
    m.select(is_zero, at_zero, result)
}

fn above_half(m: &mut Module, a: Id, b: Id, c: Id) -> Id {
    let half = m.float(0.5);
    let above = m.op(Op::Greater, &[c, half]);
    m.select(above, a, b)
}

fn not_negative(m: &mut Module, a: Id, b: Id, c: Id) -> Id {
    let zero = m.float(0.0);
    let not_negative = m.op(Op::GreaterOrEqual, &[c, zero]);
    m.select(not_negative, a, b)
}

fn modify(m: &mut Module, mut value: Id, modifier: Modifier) -> Id {
    if modifier.shift != 0 {
        let factor = m.float(f32::from(modifier.shift).exp2());
        value = m.op(Op::Multiply, &[value, factor]);
    }
    if modifier.clamp {
        let (zero, one) = (m.float(0.0), m.float(1.0));
        value = m.maximum(value, zero);
        value = m.minimum(value, one);
    }
    value
}

fn write_color(register: &mut [Id; 4], value: [Id; 3], destination: &ColorDestination) {
    for n in 0..3 {
        if destination.mask[n] {
            register[n] = value[n];
        }
    }
}
