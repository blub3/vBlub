//! Checks and runs SPIR-V modules as the crate writes them. It knows only those
//! instructions, and demands of them what `spirv-val` does: known operands of
//! the right types, the order of sections, blocks that begin and end.
//!
//! Where SPIR-V leaves a result undefined, it calculates [`GARBAGE`].

use std::collections::{BTreeMap, BTreeSet};

type Id = u32;

const GARBAGE: f32 = -1.234e33;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    Location(u32),
    BuiltIn(u32),
    Binding(u32),
}

pub const POSITION: Place = Place::BuiltIn(0);
pub const CLIP_DISTANCE: Place = Place::BuiltIn(3);
pub const FRAG_COORD: Place = Place::BuiltIn(15);
pub const FRONT_FACING: Place = Place::BuiltIn(17);
pub const DEPTH: Place = Place::BuiltIn(22);
pub const VERTEX_INDEX: Place = Place::BuiltIn(42);

#[derive(Clone, Debug, PartialEq)]
enum Type {
    Void,
    Bool,
    Int,
    Float,
    Vector(u32),
    Image(u32),
    SampledImage(u32),
    Array(Id, u32),
    Struct(Id),
    Pointer(u32, Id),
    Function,
}

const UNIFORM_CONSTANT: u32 = 0;
const INPUT: u32 = 1;
const UNIFORM: u32 = 2;
const OUTPUT: u32 = 3;
const FUNCTION: u32 = 7;

struct Instruction {
    op: u32,
    words: Vec<u32>,
}

/// Looks up a texture: binding, coordinate, bias
pub type Sample<'a> = dyn FnMut(u32, &[f32], f32) -> [f32; 4] + 'a;

pub struct Machine {
    /// All numbers are below this.
    bound: usize,
    types: BTreeMap<Id, Type>,
    /// Constants, as the bits of their scalars
    constants: BTreeMap<Id, Vec<u32>>,
    /// Types of all results
    results: BTreeMap<Id, Id>,
    /// Variables outside of the function: storage, type, place
    globals: BTreeMap<Id, (u32, Id, Place)>,
    code: Vec<Instruction>,
    labels: BTreeMap<Id, usize>,
}

fn parse(words: &[u32]) -> Vec<Instruction> {
    assert_eq!(words[..3], [0x0723_0203, 0x0001_0000, 0]);
    assert_eq!(words[4], 0);
    let mut rest = &words[5..];
    let mut instructions = Vec::new();
    while let Some(&first) = rest.first() {
        let length = (first >> 16) as usize;
        assert!(length > 0 && length <= rest.len(), "wrong length");
        instructions.push(Instruction {
            op: first & 0xffff,
            words: rest[1..length].to_vec(),
        });
        rest = &rest[length..];
    }
    instructions
}

/// Which part of the module an instruction outside of functions belongs to
fn section(op: u32) -> u32 {
    match op {
        17 => 0,
        11 => 1,
        14 => 2,
        15 => 3,
        16 => 4,
        71 | 72 => 5,
        19..=46 | 59 => 6,
        _ => panic!("instruction {op} outside of a function"),
    }
}

impl Machine {
    /// Checks a module and gets it ready to run.
    pub fn new(words: &[u32]) -> Self {
        let bound = words[3];
        let mut m = Self {
            bound: bound as usize,
            types: BTreeMap::new(),
            constants: BTreeMap::new(),
            results: BTreeMap::new(),
            globals: BTreeMap::new(),
            code: Vec::new(),
            labels: BTreeMap::new(),
        };
        let mut instructions = parse(words).into_iter().peekable();
        let mut last = 0;
        let mut interface = Vec::new();
        let mut places = BTreeMap::new();
        let mut decorated = BTreeSet::new();
        let mut defined = BTreeSet::new();
        let mut capabilities = Vec::new();
        let mut entry = 0;
        let mut depth_replacing = false;
        let mut seen_globals = BTreeSet::new();
        while let Some(i) = instructions.next_if(|i| i.op != 54) {
            assert!(section(i.op) >= last, "sections out of order");
            last = section(i.op);
            let w = &i.words;
            let mut define = |id: Id| {
                assert!(id < bound && id > 0, "number beyond the bound");
                assert!(defined.insert(id), "{id} defined twice");
            };
            match i.op {
                17 => capabilities.push(w[0]),
                11 => define(w[0]),
                14 => assert_eq!(w[..], [0, 1]),
                15 => {
                    entry = w[1];
                    assert_eq!(w[2..4], [u32::from_le_bytes(*b"main"), 0]);
                    interface = w[4..].to_vec();
                }
                16 => depth_replacing |= w[1] == 12,
                71 => {
                    let place = match w[1] {
                        11 => Some(Place::BuiltIn(w[2])),
                        30 => Some(Place::Location(w[2])),
                        33 => Some(Place::Binding(w[2])),
                        _ => None,
                    };
                    if let Some(place) = place {
                        assert!(places.insert(w[0], place).is_none());
                    }
                    assert!(decorated.insert((w[0], w[1])), "decorated twice");
                }
                72 => assert_eq!(w[1..], [0, 35, 0]),
                59 => {
                    define(w[1]);
                    let Type::Pointer(storage, of) = m.types[&w[0]] else {
                        panic!("variable without a pointer type");
                    };
                    assert_eq!(storage, w[2]);
                    m.results.insert(w[1], w[0]);
                    m.globals.insert(w[1], (storage, of, places[&w[1]]));
                    if matches!(storage, UNIFORM | UNIFORM_CONSTANT) {
                        assert!(decorated.contains(&(w[1], 34)), "no descriptor set");
                    }
                }
                41..=46 => {
                    define(w[1]);
                    let of = m.types[&w[0]].clone();
                    let value = match i.op {
                        41 | 42 => {
                            assert_eq!(of, Type::Bool);
                            vec![u32::from(i.op == 41)]
                        }
                        43 => {
                            assert!(matches!(of, Type::Int | Type::Float));
                            vec![w[2]]
                        }
                        _ => vec![0; m.size(w[0])],
                    };
                    m.results.insert(w[1], w[0]);
                    m.constants.insert(w[1], value);
                    assert!(seen_globals.insert((i.op, w[0], w[2..].to_vec())));
                }
                _ => {
                    define(w[0]);
                    let of = m.new_type(i.op, &w[1..]);
                    m.types.insert(w[0], of);
                    assert!(seen_globals.insert((i.op, 0, w[1..].to_vec())));
                }
            }
        }
        m.check_interface(&interface, &decorated, &capabilities);
        let has_depth = m.globals.values().any(|g| g.2 == DEPTH);
        assert_eq!(depth_replacing, has_depth);

        let function = instructions.next().expect("no function");
        assert_eq!(m.types[&function.words[0]], Type::Void);
        assert_eq!(function.words[1], entry);
        assert_eq!(m.types[&function.words[3]], Type::Function);
        m.code = instructions.collect();
        m.check_code(bound, defined);
        m
    }

    fn new_type(&self, op: u32, w: &[u32]) -> Type {
        let is_float = |id| assert_eq!(self.types[&id], Type::Float);
        match op {
            19 => Type::Void,
            20 => Type::Bool,
            21 => {
                assert_eq!(w, [32, 1]);
                Type::Int
            }
            22 => {
                assert_eq!(w, [32]);
                Type::Float
            }
            23 => {
                is_float(w[0]);
                assert!((2..=4).contains(&w[1]));
                Type::Vector(w[1])
            }
            25 => {
                is_float(w[0]);
                assert_eq!(w[2..], [0, 0, 0, 1, 0]);
                Type::Image(w[1])
            }
            27 => match self.types[&w[0]] {
                Type::Image(dimensions) => Type::SampledImage(dimensions),
                _ => panic!("sampled image of something else"),
            },
            28 => {
                assert!(self.types.contains_key(&w[0]));
                Type::Array(w[0], self.constants[&w[1]][0])
            }
            30 => {
                assert_eq!(w.len(), 1);
                assert!(self.types.contains_key(&w[0]));
                Type::Struct(w[0])
            }
            32 => {
                assert!(self.types.contains_key(&w[1]));
                Type::Pointer(w[0], w[1])
            }
            33 => {
                assert_eq!(self.types[&w[0]], Type::Void);
                Type::Function
            }
            _ => panic!("unknown type {op}"),
        }
    }

    fn check_interface(
        &self,
        interface: &[Id],
        decorated: &BTreeSet<(Id, u32)>,
        capabilities: &[u32],
    ) {
        let mut listed = interface.to_vec();
        listed.sort_unstable();
        let is_interface = |storage| matches!(storage, INPUT | OUTPUT);
        let mut expected = Vec::new();
        let mut places = BTreeSet::new();
        for (&id, &(storage, of, place)) in &self.globals {
            if is_interface(storage) {
                expected.push(id);
            }
            let kind = if is_interface(storage) { storage } else { 9 };
            assert!(places.insert((kind, place)), "{place:?} used twice");
            if storage == UNIFORM {
                assert!(decorated.contains(&(of, 2)), "no block");
                let Type::Struct(array) = self.types[&of] else {
                    panic!("uniform without a structure");
                };
                assert!(decorated.contains(&(array, 6)), "no stride");
            }
        }
        assert_eq!(listed, expected);
        assert!(capabilities.contains(&1));
        let clips = self.globals.values().any(|g| g.2 == CLIP_DISTANCE);
        assert_eq!(capabilities.contains(&32), clips);
    }

    /// Scalars in a value of this type
    fn size(&self, of: Id) -> usize {
        match self.types[&of] {
            Type::Vector(n) => n as usize,
            Type::Array(element, n) => n as usize * self.size(element),
            Type::Struct(member) => self.size(member),
            _ => 1,
        }
    }

    fn check_code(&mut self, bound: u32, mut defined: BTreeSet<Id>) {
        let code = std::mem::take(&mut self.code);
        let mut open = false;
        let mut variables_allowed = true;
        let mut targets = Vec::new();
        let mut merge_before = false;
        for (n, i) in code.iter().enumerate() {
            let w = &i.words;
            if i.op == 56 {
                assert!(!open && n == code.len() - 1);
                break;
            }
            assert_eq!(open, i.op != 248, "code outside of a block");
            if i.op == 248 {
                open = true;
                assert!(defined.insert(w[0]));
                self.labels.insert(w[0], n);
                continue;
            }
            assert!(variables_allowed || i.op != 59, "variable not at the start");
            variables_allowed &= i.op == 59;
            match i.op {
                246 => targets.extend(&w[..2]),
                247 => targets.push(w[0]),
                249 => targets.push(w[0]),
                250 => {
                    assert!(merge_before || targets.len() > 1);
                    self.check_operands(&[w[0]], &[Type::Bool], &defined);
                    targets.extend(&w[1..3]);
                }
                252 | 253 => {}
                62 => {
                    assert!(defined.contains(&w[0]) && defined.contains(&w[1]));
                    let Type::Pointer(storage, of) = self.types[&self.results[&w[0]]] else {
                        panic!("store without a pointer");
                    };
                    assert!(matches!(storage, FUNCTION | OUTPUT));
                    assert_eq!(self.results[&w[1]], of);
                }
                _ => {
                    self.check_result(i, &defined);
                    assert!(w[1] < bound);
                    assert!(defined.insert(w[1]), "{} defined twice", w[1]);
                    self.results.insert(w[1], w[0]);
                }
            }
            merge_before = matches!(i.op, 246 | 247);
            open = !matches!(i.op, 249 | 250 | 252 | 253);
        }
        for target in targets {
            assert!(self.labels.contains_key(&target), "no block {target}");
        }
        self.code = code;
    }

    fn check_operands(&self, operands: &[Id], types: &[Type], defined: &BTreeSet<Id>) {
        assert_eq!(operands.len(), types.len());
        for (operand, of) in operands.iter().zip(types) {
            assert!(defined.contains(operand), "{operand} used before");
            assert_eq!(&self.types[&self.results[operand]], of);
        }
    }

    fn check_result(&self, i: &Instruction, defined: &BTreeSet<Id>) {
        use Type::{Bool, Float, Int};
        let w = &i.words;
        let result = self.types[&w[0]].clone();
        let operands = &w[2..];
        let expect = |of: Type, types: &[Type]| {
            assert_eq!(result, of, "instruction {}", i.op);
            self.check_operands(operands, types, defined);
        };
        match i.op {
            12 => {
                assert_eq!(result, Float);
                assert!(defined.contains(&operands[0]));
                let count = if operands[1] == 26 { 2 } else { 1 };
                self.check_operands(&operands[2..], &vec![Float; count], defined);
            }
            59 => {
                assert_eq!(operands[0], FUNCTION);
                let Type::Pointer(FUNCTION, of) = result else {
                    panic!("wrong type of a variable");
                };
                assert_eq!(self.results[&operands[1]], of);
                assert!(self.constants.contains_key(&operands[1]));
            }
            61 => {
                assert!(defined.contains(&operands[0]));
                let Type::Pointer(_, of) = self.types[&self.results[&operands[0]]] else {
                    panic!("load without a pointer");
                };
                assert_eq!(of, w[0]);
            }
            65 => {
                assert!(defined.contains(&operands[0]));
                let Type::Pointer(storage, mut of) = self.types[&self.results[&operands[0]]] else {
                    panic!("no pointer");
                };
                self.check_operands(&operands[1..], &vec![Int; operands.len() - 1], defined);
                let mut element = self.types[&of].clone();
                for index in &operands[1..] {
                    element = match element {
                        Type::Array(inner, _) | Type::Struct(inner) => {
                            if let Type::Struct(_) = element {
                                assert_eq!(self.constants[index], [0]);
                            }
                            of = inner;
                            self.types[&of].clone()
                        }
                        Type::Vector(_) => Float,
                        _ => panic!("index into a scalar"),
                    };
                }
                let Type::Pointer(result, to) = result else {
                    panic!("no pointer");
                };
                assert_eq!((result, &self.types[&to]), (storage, &element));
            }
            80 => {
                let Type::Vector(n) = result else {
                    panic!("no vector");
                };
                self.check_operands(operands, &vec![Float; n as usize], defined);
            }
            81 => {
                assert_eq!(result, Float);
                let Type::Vector(n) = self.types[&self.results[&operands[0]]] else {
                    panic!("no vector");
                };
                assert!(operands[1] < n);
            }
            87 => {
                assert_eq!(result, Type::Vector(4));
                let Type::SampledImage(dimensions) = self.types[&self.results[&operands[0]]] else {
                    panic!("no texture");
                };
                let coordinate = Type::Vector(if dimensions == 1 { 2 } else { 3 });
                self.check_operands(&operands[1..2], &[coordinate], defined);
                if operands.len() > 2 {
                    assert_eq!(operands[2], 1);
                    self.check_operands(&operands[3..], &[Float], defined);
                }
            }
            169 => expect(result.clone(), &[Bool, result.clone(), result.clone()]),
            110 => expect(Int, &[Float]),
            111 => expect(Float, &[Int]),
            124 if result == Int => expect(Int, &[Float]),
            124 => expect(Float, &[Int]),
            127 => expect(Float, &[Float]),
            129 | 131 | 133 | 136 => expect(Float, &[Float, Float]),
            128 | 194 | 197 | 199 => expect(Int, &[Int, Int]),
            166 | 167 => expect(Bool, &[Bool, Bool]),
            168 => expect(Bool, &[Bool]),
            176 | 177 => expect(Bool, &[Int, Int]),
            180..=191 => expect(Bool, &[Float, Float]),
            op => panic!("unknown instruction {op}"),
        }
    }

    /// Runs the module and returns its outputs, or nothing if it dropped the
    /// pixel. `input` supplies the bits of inputs and uniform blocks, `sample`
    /// looks up textures.
    pub fn run(
        &self,
        input: &dyn Fn(Place) -> Vec<u32>,
        sample: &mut Sample,
    ) -> Option<BTreeMap<Place, Vec<f32>>> {
        let mut memory: Vec<Option<Vec<u32>>> = vec![None; self.bound];
        for (&id, &(storage, of, place)) in &self.globals {
            let value = match storage {
                INPUT | UNIFORM => input(place),
                UNIFORM_CONSTANT => continue,
                _ => vec![GARBAGE.to_bits(); self.size(of)],
            };
            assert_eq!(value.len(), self.size(of), "{place:?}");
            memory[id as usize] = Some(value);
        }
        // Values, and for pointers the variable and the scalar in it
        let mut values: Vec<Vec<u32>> = vec![Vec::new(); self.bound];
        for (&id, value) in &self.constants {
            values[id as usize].clone_from(value);
        }
        for &id in self.globals.keys() {
            values[id as usize] = vec![id, 0];
        }
        let mut at = 0;
        let mut steps = 0;
        loop {
            steps += 1;
            assert!(steps < 10_000_000, "endless loop");
            let i = &self.code[at];
            let w = &i.words;
            at += 1;
            match i.op {
                246..=248 => {}
                249 => at = self.labels[&w[0]],
                250 => {
                    let holds = values[w[0] as usize][0] != 0;
                    at = self.labels[&w[if holds { 1 } else { 2 }]];
                }
                252 => return None,
                253 => break,
                59 => {
                    memory[w[1] as usize] = Some(values[w[3] as usize].clone());
                    values[w[1] as usize] = vec![w[1], 0];
                }
                62 => {
                    let [variable, offset] = values[w[0] as usize][..] else {
                        panic!("no pointer");
                    };
                    let value = values[w[1] as usize].clone();
                    let offset = offset as usize;
                    memory[variable as usize].as_mut().unwrap()[offset..offset + value.len()]
                        .copy_from_slice(&value);
                }
                61 => {
                    let pointer = &values[w[2] as usize];
                    let value = match &memory[pointer[0] as usize] {
                        Some(variable) => {
                            let start = pointer[1] as usize;
                            variable[start..start + self.size(w[0])].to_vec()
                        }
                        // A texture is represented by its variable.
                        None => vec![pointer[0]],
                    };
                    values[w[1] as usize] = value;
                }
                65 => {
                    let mut pointer = values[w[2] as usize].clone();
                    let Type::Pointer(_, mut of) = self.types[&self.results[&w[2]]] else {
                        panic!("no pointer");
                    };
                    for index in &w[3..] {
                        let index = values[*index as usize][0];
                        let (length, size) = match self.types[&of] {
                            Type::Array(element, length) => {
                                of = element;
                                (length, self.size(element))
                            }
                            Type::Struct(member) => {
                                of = member;
                                (1, 0)
                            }
                            Type::Vector(length) => (length, 1),
                            _ => panic!("index into a scalar"),
                        };
                        assert!(index < length, "index {index} of {length}");
                        pointer[1] += index * size as u32;
                    }
                    values[w[1] as usize] = pointer;
                }
                87 => {
                    let floats = |id: &Id| -> Vec<f32> {
                        let bits: &Vec<u32> = &values[*id as usize];
                        bits.iter().map(|&b| f32::from_bits(b)).collect()
                    };
                    let Place::Binding(binding) = self.globals[&values[w[2] as usize][0]].2 else {
                        panic!("texture without a binding");
                    };
                    let bias = w.get(5).map_or(0.0, |id| floats(id)[0]);
                    let color = sample(binding, &floats(&w[3]), bias);
                    values[w[1] as usize] = color.map(f32::to_bits).to_vec();
                }
                80 => {
                    let value = w[2..]
                        .iter()
                        .flat_map(|id| values[*id as usize].clone())
                        .collect();
                    values[w[1] as usize] = value;
                }
                81 => {
                    let value = values[w[2] as usize][w[3] as usize];
                    values[w[1] as usize] = vec![value];
                }
                12 => {
                    let operands: Vec<u32> =
                        w[4..].iter().map(|id| values[*id as usize][0]).collect();
                    values[w[1] as usize] = vec![function(w[3], &operands)];
                }
                op => {
                    let operands: Vec<u32> =
                        w[2..].iter().map(|id| values[*id as usize][0]).collect();
                    values[w[1] as usize] = vec![calculate(op, &operands)];
                }
            }
        }
        let outputs = self.globals.iter().filter(|(_, g)| g.0 == OUTPUT);
        let outputs = outputs.map(|(id, g)| {
            let value = memory[*id as usize]
                .iter()
                .flatten()
                .map(|&bits| f32::from_bits(bits));
            (g.2, value.collect())
        });
        Some(outputs.collect())
    }
}

fn function(number: u32, operands: &[u32]) -> u32 {
    let a = f32::from_bits(operands[0]);
    let result = match number {
        4 => a.abs(),
        8 => a.floor(),
        13 => a.sin(),
        14 => a.cos(),
        26 if a <= 0.0 => GARBAGE,
        // As Vulkan defines its precision, which makes 1^inf no number
        26 => (f32::from_bits(operands[1]) * a.log2()).exp2(),
        27 => a.exp(),
        29 => a.exp2(),
        30 if a <= 0.0 => GARBAGE,
        30 => a.log2(),
        32 if a <= 0.0 => GARBAGE,
        32 => 1.0 / a.sqrt(),
        _ => panic!("unknown function {number}"),
    };
    result.to_bits()
}

fn calculate(op: u32, operands: &[u32]) -> u32 {
    let [x, y, z] = [0, 1, 2].map(|n| operands.get(n).copied().unwrap_or(0));
    let (a, b) = (f32::from_bits(x), f32::from_bits(y));
    match op {
        110 => {
            assert!((-2147483648.0..2147483648.0).contains(&a));
            a as i32 as u32
        }
        111 => (x as i32 as f32).to_bits(),
        124 => x,
        127 => (-a).to_bits(),
        128 => x.wrapping_add(y),
        129 => (a + b).to_bits(),
        131 => (a - b).to_bits(),
        133 => (a * b).to_bits(),
        136 if b == 0.0 => GARBAGE.to_bits(),
        136 => (a / b).to_bits(),
        166 => x | y,
        167 => x & y,
        168 => u32::from(x == 0),
        169 => [z, y][usize::from(x != 0)],
        176 => u32::from(x < y),
        177 => u32::from((x as i32) < y as i32),
        180 => u32::from(a == b),
        // Ordered: false for NaN
        182 => u32::from(!a.is_nan() && !b.is_nan() && a != b),
        184 => u32::from(a < b),
        185 => u32::from(a.is_nan() || b.is_nan() || a < b),
        186 => u32::from(a > b),
        188 => u32::from(a <= b),
        190 => u32::from(a >= b),
        191 => u32::from(a.is_nan() || b.is_nan() || a >= b),
        194 => x >> y,
        197 => x | y,
        199 => x & y,
        _ => panic!("unknown instruction {op}"),
    }
}
