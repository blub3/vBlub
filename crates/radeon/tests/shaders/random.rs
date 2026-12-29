//! Random programs

use vblub_radeon::shader::fragment::{
    AlphaOpcode, AluInstruction, Channel, ColorDestination, ColorOpcode, Component as Pick,
    FragmentProgram, Modifier, Node, Presubtract, Register, TextureInstruction, TextureOpcode,
};
use vblub_radeon::shader::vertex::{
    Address, Component, Destination, DestinationFile, Instruction, Loop, MathOpcode, MathOperation,
    ScalarSource, SourceFile, SourceRegister, Step, VectorOpcode, VectorOperation, VectorSource,
    VertexProgram,
};

use super::alu;

type Vector = [f32; 4];

/// Xorshift, so that failures can be repeated
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % below
    }

    pub fn chance(&mut self) -> bool {
        self.next(2) == 0
    }

    pub fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.next(from.len())]
    }

    pub fn value(&mut self) -> f32 {
        self.pick(&[0.0, 1.0, -1.0, 0.5, 2.0, -2.5, 3.25, 7.0, -0.75, 40.0])
    }

    pub fn values<const N: usize>(&mut self) -> [Vector; N] {
        std::array::from_fn(|_| [0; 4].map(|_| self.value()))
    }

    pub fn address(&mut self) -> Address {
        match self.next(6) {
            0 => Address::Register(self.next(4) as u8),
            1 => Address::LoopIndex,
            _ => Address::Absolute,
        }
    }

    pub fn register(&mut self) -> SourceRegister {
        SourceRegister {
            file: self.pick(&[
                SourceFile::Temporary,
                SourceFile::Input,
                SourceFile::Constant,
                SourceFile::AlternateTemporary,
            ]),
            index: self.next(40) as u8 / 4,
            address: self.address(),
        }
    }

    pub fn component(&mut self) -> Component {
        self.pick(&[
            Component::X,
            Component::Y,
            Component::Z,
            Component::W,
            Component::Zero,
            Component::One,
        ])
    }

    pub fn destination(&mut self) -> Destination {
        Destination {
            file: self.pick(&[
                DestinationFile::Temporary,
                DestinationFile::Address,
                DestinationFile::Output,
                DestinationFile::OutputReplicateX,
                DestinationFile::AlternateTemporary,
                DestinationFile::Input,
            ]),
            index: self.next(12) as u8,
            address: self.address(),
            mask: [0; 4].map(|_| self.chance()),
        }
    }

    pub fn instruction(&mut self) -> Instruction {
        let vector = VectorOperation {
            opcode: self.pick(VectorOpcode::ALL),
            sources: [0; 3].map(|_| VectorSource {
                register: self.register(),
                components: [0; 4].map(|_| self.component()),
                negate: [0; 4].map(|_| self.chance()),
            }),
            destination: self.destination(),
        };
        let math = MathOperation {
            opcode: self.pick(MathOpcode::ALL),
            sources: [0; 3].map(|_| ScalarSource {
                register: self.register(),
                component: self.component(),
                negate: self.chance(),
            }),
            destination: self.destination(),
        };
        match self.next(3) {
            0 => Instruction::Vector(vector),
            1 => Instruction::Math(math),
            _ => Instruction::Dual(vector, math),
        }
    }

    pub fn steps(&mut self, depth: usize) -> Vec<Step> {
        (0..1 + self.next(8))
            .map(|_| {
                if depth < 3 && self.next(5) == 0 {
                    Step::Loop(Loop {
                        count: self.next(4) as u8,
                        initial: self.next(6) as u8,
                        step: self.pick(&[-128, -1, 0, 1, 2, 127]),
                        body: self.steps(depth + 1),
                    })
                } else {
                    Step::Execute(self.instruction())
                }
            })
            .collect()
    }

    pub fn alu(&mut self) -> AluInstruction {
        let mut i = alu(self.pick(ColorOpcode::ALL), self.pick(AlphaOpcode::ALL));
        let mut presubtract = || {
            let (a, b) = (
                Register::Temporary(self.next(6) as u8),
                Register::Constant(self.next(6) as u8),
            );
            self.pick(&[
                None,
                Some(Presubtract::OneMinusTwice(a)),
                Some(Presubtract::Difference(a, b)),
                Some(Presubtract::Sum(a, b)),
                Some(Presubtract::OneMinus(b)),
            ])
        };
        (i.color_presubtract, i.alpha_presubtract) = (presubtract(), presubtract());
        for n in 0..3 {
            i.color.arguments[n].components = [0; 3].map(|_| self.pick_component());
            i.alpha.arguments[n].components = [self.pick_component()];
            (i.color.arguments[n].absolute, i.alpha.arguments[n].negate) =
                (self.chance(), self.chance());
            (i.color.arguments[n].negate, i.alpha.arguments[n].absolute) =
                (self.chance(), self.chance());
        }
        let mut modifier = || Modifier {
            shift: self.next(7) as i8 - 3,
            clamp: self.chance(),
        };
        (i.color.modifier, i.alpha.modifier) = (modifier(), modifier());
        let mut destination = |count| {
            let mask = [0; 3].map(|_| self.chance());
            let index = self.next(count) as u8;
            self.chance().then_some(ColorDestination { index, mask })
        };
        (i.color.temporary, i.color.target) = (destination(6), destination(4));
        i.alpha.temporary = self.chance().then(|| self.next(6) as u8);
        i.alpha.target = self.chance().then(|| self.next(4) as u8);
        i.alpha.depth = self.next(8) == 0;
        i
    }

    pub fn pick_component(&mut self) -> Pick {
        let channel = self.pick(&[Channel::Red, Channel::Green, Channel::Blue, Channel::Alpha]);
        let n = self.next(6) as u8;
        self.pick(&[
            Pick::Register(Register::Temporary(n), channel),
            Pick::Register(Register::Constant(n), channel),
            Pick::Presubtract(channel),
            Pick::Zero,
            Pick::Half,
            Pick::One,
        ])
    }

    pub fn vertex_program(&mut self) -> VertexProgram {
        VertexProgram {
            steps: self.steps(0),
        }
    }

    pub fn fragment_program(&mut self) -> FragmentProgram {
        let mut nodes = Vec::new();
        for _ in 0..1 + self.next(4) {
            let textures = (0..self.next(3)).map(|_| TextureInstruction {
                opcode: self.pick(&[
                    TextureOpcode::Load,
                    TextureOpcode::LoadBiased,
                    TextureOpcode::Load,
                    TextureOpcode::Kill,
                ]),
                coordinate: self.next(6) as u8,
                destination: self.next(6) as u8,
                texture: self.next(5) as u8,
            });
            let textures = textures.collect();
            let alu = (0..1 + self.next(6)).map(|_| self.alu()).collect();
            nodes.push(Node { textures, alu });
        }
        FragmentProgram { nodes }
    }
}
