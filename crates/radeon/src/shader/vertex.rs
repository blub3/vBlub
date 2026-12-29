//! Readable form of vertex programs (R5xx guide, 7.5).

use std::fmt;

use super::{A, AB, ABC, AC, C};

/// Number of each kind of register that one vertex can use (7.5.1)
pub const INPUTS: usize = 32;
pub const TEMPORARIES: usize = 32;
pub const ALTERNATE_TEMPORARIES: usize = 20;
pub const CONSTANTS: usize = 256;
/// Position, point size, four colors and eight texture coordinates make 14.
/// The next power of two leaves room for a driver that skips some.
pub const OUTPUTS: usize = 16;

opcodes! {
    /// Operations on four components (7.5.7)
    VectorOpcode {
        DotProduct = 1, "dp4", AB;
        Multiply = 2, "mul", AB;
        Add = 3, "add", AB;
        MultiplyAdd = 4, "mad", ABC;
        DistanceVector = 5, "dst", AB;
        Fraction = 6, "frc", A;
        Maximum = 7, "max", AB;
        Minimum = 8, "min", AB;
        SetGreaterOrEqual = 9, "sge", AB;
        SetLess = 10, "slt", AB;
        MultiplyTwiceAdd = 11, "m2a", ABC;
        /// Clamps the size of a point sprite.
        MultiplyClamp = 12, "mulclamp", ABC;
        Floor = 13, "flr", A;
        /// Rounds to the nearest integer, halves upwards.
        Round = 14, "rnd", A;
    }
}

opcodes! {
    /// Operations on single components (7.5.8)
    ///
    /// The guide says that all powers come from operand C. Mesa passes the
    /// power of `Exp2Parts` and `Exp2` only in A and has zeros in C, and that
    /// works on real cards.
    MathOpcode {
        Exp2Parts = 1, "expp", A;
        Log2Parts = 2, "logp", A;
        /// Guess: only the guide says that this one reads C.
        ExpE = 3, "expe", C;
        LightCoefficients = 4, "lit", ABC;
        Power = 5, "pow", AC;
        /// 1/0 is the largest number.
        Reciprocal = 6, "rcp", A;
        /// 1/0 is zero.
        ReciprocalOrZero = 7, "rcp_ff", A;
        ReciprocalRoot = 8, "rsq", A;
        ReciprocalRootOrZero = 9, "rsq_ff", A;
        Multiply = 10, "mul_s", AB;
        Exp2 = 11, "exp", A;
        Log2 = 12, "log", A;
        /// Zero if the base is below B
        PowerClampB = 13, "pow_b", ABC;
        /// Like `PowerClampB`, and one if the base is above one
        PowerClampB1 = 14, "pow_b1", ABC;
        PowerClamp01 = 15, "pow_01", AC;
        Sine = 16, "sin", A;
        Cosine = 17, "cos", A;
    }
}

/// What a component of an operand reads
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Component {
    X,
    Y,
    Z,
    W,
    Zero,
    One,
}

impl Component {
    const fn letter(self) -> char {
        match self {
            Self::X => 'x',
            Self::Y => 'y',
            Self::Z => 'z',
            Self::W => 'w',
            Self::Zero => '0',
            Self::One => '1',
        }
    }
}

/// What is added to a register's number
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Address {
    Absolute,
    /// This component (0-3) of the address register
    Register(u8),
    /// The index of the innermost loop
    LoopIndex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceFile {
    Temporary,
    Input,
    Constant,
    AlternateTemporary,
}

/// A register to read. Its number is not checked: it may be outside of the
/// file, as it may with an address register.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceRegister {
    pub file: SourceFile,
    pub index: u8,
    pub address: Address,
}

impl SourceRegister {
    const UNUSED: Self = Self {
        file: SourceFile::Temporary,
        index: 0,
        address: Address::Absolute,
    };
}

/// The components are selected first, then negated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VectorSource {
    pub register: SourceRegister,
    pub components: [Component; 4],
    pub negate: [bool; 4],
}

impl VectorSource {
    /// What unused operands hold
    pub const ZERO: Self = Self {
        register: SourceRegister::UNUSED,
        components: [Component::Zero; 4],
        negate: [false; 4],
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScalarSource {
    pub register: SourceRegister,
    pub component: Component,
    pub negate: bool,
}

impl ScalarSource {
    /// What unused operands hold
    pub const ZERO: Self = Self {
        register: SourceRegister::UNUSED,
        component: Component::Zero,
        negate: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DestinationFile {
    Temporary,
    /// The address register; there is only one.
    Address,
    Output,
    /// An output that gets the result's X in all its components
    OutputReplicateX,
    AlternateTemporary,
    Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Destination {
    pub file: DestinationFile,
    pub index: u8,
    pub address: Address,
    /// Components to write
    pub mask: [bool; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VectorOperation {
    pub opcode: VectorOpcode,
    pub sources: [VectorSource; 3],
    pub destination: Destination,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MathOperation {
    pub opcode: MathOpcode,
    pub sources: [ScalarSource; 3],
    pub destination: Destination,
}

/// One instruction. Both operations of a [`Dual`](Self::Dual) read their
/// operands before either writes its result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Instruction {
    Vector(VectorOperation),
    Math(MathOperation),
    Dual(VectorOperation, MathOperation),
}

/// Runs its body `count` times. The loop index starts at `initial` and grows
/// by `step`, within -256 to 255.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Loop {
    pub count: u8,
    pub initial: u8,
    pub step: i8,
    pub body: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    Execute(Instruction),
    Loop(Loop),
}

/// A program as it runs. Jumps are followed and subroutines inserted, because
/// the R300 decides neither while it runs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VertexProgram {
    pub steps: Vec<Step>,
}

impl VertexProgram {
    /// How many instructions run for a vertex. Each round of a loop counts as one more,
    /// so that one with an empty body is not free.
    pub fn executed(&self) -> u64 {
        fn all(steps: &[Step]) -> u64 {
            let each = steps.iter().map(|step| match step {
                Step::Execute(_) => 1,
                Step::Loop(l) => (1 + all(&l.body)).saturating_mul(l.count.into()),
            });
            each.fold(0, u64::saturating_add)
        }
        all(&self.steps)
    }
}

fn write_register(
    f: &mut fmt::Formatter<'_>,
    file: &str,
    index: u8,
    address: Address,
) -> fmt::Result {
    match address {
        Address::Absolute => write!(f, "{file}{index}"),
        Address::Register(component) => {
            let letter = ['x', 'y', 'z', 'w'][usize::from(component & 3)];
            write!(f, "{file}[a0.{letter}+{index}]")
        }
        Address::LoopIndex => write!(f, "{file}[aL+{index}]"),
    }
}

impl fmt::Display for SourceRegister {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = match self.file {
            SourceFile::Temporary => "t",
            SourceFile::Input => "i",
            SourceFile::Constant => "c",
            SourceFile::AlternateTemporary => "s",
        };
        write_register(f, file, self.index, self.address)
    }
}

impl fmt::Display for VectorSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let all = self.negate == [true; 4];
        write!(f, "{}{}.", if all { "-" } else { "" }, self.register)?;
        for (component, negate) in self.components.iter().zip(self.negate) {
            let sign = if negate && !all { "-" } else { "" };
            write!(f, "{sign}{}", component.letter())?;
        }
        Ok(())
    }
}

impl fmt::Display for ScalarSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.negate { "-" } else { "" };
        write!(f, "{sign}{}.{}", self.register, self.component.letter())
    }
}

impl fmt::Display for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = match self.file {
            DestinationFile::Temporary => "t",
            DestinationFile::Address => "a",
            DestinationFile::Output => "o",
            DestinationFile::OutputReplicateX => "ox",
            DestinationFile::AlternateTemporary => "s",
            DestinationFile::Input => "i",
        };
        write_register(f, file, self.index, self.address)?;
        f.write_str(".")?;
        for (letter, write) in "xyzw".chars().zip(self.mask) {
            if write {
                write!(f, "{letter}")?;
            }
        }
        Ok(())
    }
}

fn write_operation(
    f: &mut fmt::Formatter<'_>,
    name: &str,
    destination: &Destination,
    sources: &[impl fmt::Display; 3],
    uses: [bool; 3],
) -> fmt::Result {
    write!(f, "{name} {destination}")?;
    for (source, _) in sources.iter().zip(uses).filter(|(_, used)| *used) {
        write!(f, ", {source}")?;
    }
    Ok(())
}

impl fmt::Display for VectorOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let opcode = self.opcode;
        write_operation(
            f,
            opcode.name(),
            &self.destination,
            &self.sources,
            opcode.uses(),
        )
    }
}

impl fmt::Display for MathOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let opcode = self.opcode;
        write_operation(
            f,
            opcode.name(),
            &self.destination,
            &self.sources,
            opcode.uses(),
        )
    }
}

impl fmt::Display for Instruction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Vector(operation) => operation.fmt(f),
            Self::Math(operation) => operation.fmt(f),
            Self::Dual(vector, math) => write!(f, "{vector} | {math}"),
        }
    }
}

fn write_steps(f: &mut fmt::Formatter<'_>, steps: &[Step], depth: usize) -> fmt::Result {
    let indent = "  ".repeat(depth);
    for step in steps {
        match step {
            Step::Execute(instruction) => writeln!(f, "{indent}{instruction}")?,
            Step::Loop(l) => {
                writeln!(
                    f,
                    "{indent}loop {} from {} step {}",
                    l.count, l.initial, l.step
                )?;
                write_steps(f, &l.body, depth + 1)?;
            }
        }
    }
    Ok(())
}

impl fmt::Display for VertexProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_steps(f, &self.steps, 0)
    }
}
