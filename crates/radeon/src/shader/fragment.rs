//! Readable form of fragment programs (R3xx guide, 1.9; R5xx guide, 8.4).

use std::fmt;

use super::{A, AB, ABC, NONE};

pub const TEMPORARIES: usize = 32;
pub const CONSTANTS: usize = 32;
/// Render targets
pub const TARGETS: usize = 4;

opcodes! {
    /// Operations on red, green and blue
    ColorOpcode {
        MultiplyAdd = 0, "mad", ABC;
        Dot3 = 1, "dp3", AB;
        /// Takes its fourth components from the alpha operation's operands.
        Dot4 = 2, "dp4", AB;
        Dot2Add = 3, "d2a", ABC;
        Minimum = 4, "min", AB;
        Maximum = 5, "max", AB;
        /// A if C is above one half, otherwise B
        SelectAboveHalf = 7, "cnd", ABC;
        /// A if C is not negative, otherwise B
        SelectNotNegative = 8, "cmp", ABC;
        Fraction = 9, "frc", A;
        /// The result of the alpha operation in all components
        FromAlpha = 10, "sop", NONE;
    }
}

opcodes! {
    /// Operations on alpha
    AlphaOpcode {
        MultiplyAdd = 0, "mad", ABC;
        /// The dot product that the color operation calculates
        FromColor = 1, "dp", NONE;
        Minimum = 2, "min", AB;
        Maximum = 3, "max", AB;
        SelectAboveHalf = 5, "cnd", ABC;
        SelectNotNegative = 6, "cmp", ABC;
        Fraction = 7, "frc", A;
        Exp2 = 8, "ex2", A;
        Log2 = 9, "ln2", A;
        Reciprocal = 10, "rcp", A;
        ReciprocalRoot = 11, "rsq", A;
    }
}

opcodes! {
    TextureOpcode {
        Load = 1, "tex", A;
        /// Drops the pixel if a component of the coordinate is negative.
        Kill = 2, "kil", A;
        /// Divides the coordinate by its fourth component first.
        LoadProjected = 3, "txp", A;
        /// Adds the fourth component to the level of detail.
        LoadBiased = 4, "txb", A;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Register {
    Temporary(u8),
    Constant(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    Red,
    Green,
    Blue,
    Alpha,
}

/// What a component of an operand reads
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Component {
    Register(Register, Channel),
    /// The instruction's `color_presubtract`, or `alpha_presubtract` for alpha
    Presubtract(Channel),
    Zero,
    Half,
    One,
}

/// A calculation on registers before the instruction itself
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Presubtract {
    /// 1 - 2 * register
    OneMinusTwice(Register),
    /// First minus second
    Difference(Register, Register),
    Sum(Register, Register),
    OneMinus(Register),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Argument<const N: usize> {
    pub components: [Component; N],
    /// Take the absolute value, before `negate`.
    pub absolute: bool,
    pub negate: bool,
}

impl<const N: usize> Argument<N> {
    /// What unused operands hold
    pub const ZERO: Self = Self {
        components: [Component::Zero; N],
        absolute: false,
        negate: false,
    };
}

/// What happens to a result before it is written
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifier {
    /// Multiply by two to the power of this, -3 to 3.
    pub shift: i8,
    /// Clamp to the range from 0 to 1, after the multiplication.
    pub clamp: bool,
}

/// A temporary register or render target and which of its red, green and blue
/// components are written
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorDestination {
    pub index: u8,
    pub mask: [bool; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorOperation {
    pub opcode: ColorOpcode,
    pub arguments: [Argument<3>; 3],
    pub modifier: Modifier,
    pub temporary: Option<ColorDestination>,
    pub target: Option<ColorDestination>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AlphaOperation {
    pub opcode: AlphaOpcode,
    /// A and B are also set if only the color operation's `Dot4` needs them.
    pub arguments: [Argument<1>; 3],
    pub modifier: Modifier,
    pub temporary: Option<u8>,
    pub target: Option<u8>,
    /// Write the pixel's depth.
    pub depth: bool,
}

/// Both operations read their operands before either writes its result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AluInstruction {
    pub color_presubtract: Option<Presubtract>,
    pub alpha_presubtract: Option<Presubtract>,
    pub color: ColorOperation,
    pub alpha: AlphaOperation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureInstruction {
    pub opcode: TextureOpcode,
    /// Temporary register with the coordinate
    pub coordinate: u8,
    /// Temporary register for the result; unused by `Kill`
    pub destination: u8,
    /// Texture unit; unused by `Kill`
    pub texture: u8,
}

/// Texture instructions, then the ALU instructions that can use their results.
/// The guide calls this an indirection level.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Node {
    pub textures: Vec<TextureInstruction>,
    pub alu: Vec<AluInstruction>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FragmentProgram {
    /// One to four, in the order in which they run
    pub nodes: Vec<Node>,
}

impl Channel {
    const fn letter(self) -> char {
        match self {
            Self::Red => 'r',
            Self::Green => 'g',
            Self::Blue => 'b',
            Self::Alpha => 'a',
        }
    }
}

impl fmt::Display for Register {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Temporary(n) => write!(f, "t{n}"),
            Self::Constant(n) => write!(f, "c{n}"),
        }
    }
}

impl fmt::Display for Component {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Register(register, channel) => write!(f, "{register}.{}", channel.letter()),
            Self::Presubtract(channel) => write!(f, "pre.{}", channel.letter()),
            Self::Zero => f.write_str("0"),
            Self::Half => f.write_str("0.5"),
            Self::One => f.write_str("1"),
        }
    }
}

impl fmt::Display for Presubtract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OneMinusTwice(a) => write!(f, "1-2*{a}"),
            Self::Difference(a, b) => write!(f, "{a}-{b}"),
            Self::Sum(a, b) => write!(f, "{a}+{b}"),
            Self::OneMinus(a) => write!(f, "1-{a}"),
        }
    }
}

impl<const N: usize> fmt::Display for Argument<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bars = if self.absolute { "|" } else { "" };
        write!(f, "{}{bars}", if self.negate { "-" } else { "" })?;
        let mut previous = None;
        for &component in &self.components {
            match (previous, component) {
                // Channels of one register follow each other: t0.rgb
                (Some(Component::Register(a, _)), Component::Register(b, channel)) if a == b => {
                    write!(f, "{}", channel.letter())?;
                }
                (Some(Component::Presubtract(_)), Component::Presubtract(channel)) => {
                    write!(f, "{}", channel.letter())?;
                }
                // The same number in all components is written once.
                (Some(previous), _) if previous == component => {}
                (Some(_), _) => write!(f, ":{component}")?,
                (None, _) => write!(f, "{component}")?,
            }
            previous = Some(component);
        }
        f.write_str(bars)
    }
}

impl fmt::Display for Modifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.shift {
            0 => {}
            shift @ 1.. => write!(f, "*{}", 1 << shift)?,
            shift => write!(f, "/{}", 1 << -shift)?,
        }
        f.write_str(if self.clamp { "_sat" } else { "" })
    }
}

impl fmt::Display for ColorDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.", self.index)?;
        for (letter, write) in "rgb".chars().zip(self.mask) {
            if write {
                write!(f, "{letter}")?;
            }
        }
        Ok(())
    }
}

fn write_arguments<const N: usize>(
    f: &mut fmt::Formatter<'_>,
    arguments: &[Argument<N>; 3],
    uses: [bool; 3],
) -> fmt::Result {
    let used = arguments.iter().zip(uses).filter(|(_, used)| *used);
    for (n, (argument, _)) in used.enumerate() {
        write!(f, "{} {argument}", if n == 0 { "" } else { "," })?;
    }
    Ok(())
}

impl fmt::Display for AluInstruction {
    /// Two lines: operation, operands and, after the arrow, what is written
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (color, alpha) = (&self.color, &self.alpha);
        write!(f, "rgb {}{}", color.opcode.name(), color.modifier)?;
        write_arguments(f, &color.arguments, color.opcode.uses())?;
        if color.opcode == ColorOpcode::Dot4 {
            let [a, b, _] = &alpha.arguments;
            write!(f, ", alpha {a}, {b}")?;
        }
        f.write_str(" ->")?;
        if let Some(temporary) = &color.temporary {
            write!(f, " t{temporary}")?;
        }
        if let Some(target) = &color.target {
            write!(f, " o{target}")?;
        }
        if let Some(presubtract) = &self.color_presubtract {
            write!(f, " (pre.rgb = {presubtract})")?;
        }
        write!(f, "\n  a {}{}", alpha.opcode.name(), alpha.modifier)?;
        write_arguments(f, &alpha.arguments, alpha.opcode.uses())?;
        f.write_str(" ->")?;
        if let Some(n) = alpha.temporary {
            write!(f, " t{n}.a")?;
        }
        if let Some(n) = alpha.target {
            write!(f, " o{n}.a")?;
        }
        if alpha.depth {
            f.write_str(" depth")?;
        }
        if let Some(presubtract) = &self.alpha_presubtract {
            write!(f, " (pre.a = {presubtract})")?;
        }
        Ok(())
    }
}

impl fmt::Display for TextureInstruction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} t{}", self.opcode.name(), self.coordinate)?;
        if self.opcode != TextureOpcode::Kill {
            write!(f, ", texture {} -> t{}", self.texture, self.destination)?;
        }
        Ok(())
    }
}

impl fmt::Display for FragmentProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, node) in self.nodes.iter().enumerate() {
            writeln!(f, "node {n}")?;
            for texture in &node.textures {
                writeln!(f, "{texture}")?;
            }
            for instruction in &node.alu {
                writeln!(f, "{instruction}")?;
            }
        }
        Ok(())
    }
}
