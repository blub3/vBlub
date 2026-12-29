//! Fragment programs from register values to their readable form. The words of
//! `known_words` were made with the macros in Mesa's `r300_reg.h`.

use vblub_radeon::r300::FragmentCode;
use vblub_radeon::shader::fragment::{AlphaOpcode, ColorOpcode, FragmentProgram, TextureOpcode};
use vblub_radeon::shader::{DecodeError, Place, Problem};

/// Color address, alpha address, color instruction, alpha instruction
type Alu = [u32; 4];

/// Sources t0, t1, t2 for color and c0, c1, c2 for alpha
const COLOR_SOURCES: u32 = 1 << 6 | 2 << 12;
const ALPHA_SOURCES: u32 = 1 << 5 | 0x21 << 6 | 0x22 << 12;

fn decode_nodes(
    config: u32,
    offset: u32,
    nodes: [u32; 4],
    textures: &[u32],
    alu: &[Alu],
) -> Result<FragmentProgram, DecodeError> {
    let column = |n: usize| {
        let mut words = [0; 64];
        for (word, instruction) in words.iter_mut().zip(alu) {
            *word = instruction[n];
        }
        words
    };
    let mut texture_words = [0; 32];
    texture_words[..textures.len()].copy_from_slice(textures);
    FragmentCode {
        config,
        code_offset: offset,
        code_addresses: nodes,
        textures: &texture_words,
        color_addresses: &column(0),
        alpha_addresses: &column(1),
        color_instructions: &column(2),
        alpha_instructions: &column(3),
    }
    .decode()
}

/// One node without textures
fn decode(alu: Alu) -> Result<FragmentProgram, DecodeError> {
    decode_nodes(0, 0, [0; 4], &[], &[alu])
}

/// The two lines of a single instruction
fn lines(alu: Alu) -> [String; 2] {
    let text = decode(alu).unwrap().to_string();
    let mut lines = text.lines().map(str::to_owned);
    assert_eq!(lines.next().as_deref(), Some("node 0"));
    [lines.next().unwrap(), lines.next().unwrap()]
}

fn color(instruction: u32) -> String {
    let [color, _] = lines([COLOR_SOURCES, ALPHA_SOURCES, instruction, 0]);
    color
}

fn alpha(instruction: u32) -> String {
    let [_, alpha] = lines([COLOR_SOURCES, ALPHA_SOURCES, 0, instruction]);
    alpha
}

#[test]
fn known_words() {
    assert_eq!(
        lines([0x3d8c_2101, 0x0d8c_0906, 0xc81a_8680, 0x3500_0f8a]),
        [
            "rgb mad*2_sat t1.rgb, c4.aaa, -|t2.ggg| -> t3.rg o1.rgb",
            "  a rcp/8 c4.a -> t3.a o2.a depth",
        ]
    );
    assert_eq!(
        lines([0x0000_0985, 0x00a4_0207, 0x0120_0e8f, 0x0080_190f]),
        [
            "rgb dp4 pre.rgb, t7.a:t5.bg, alpha pre.a, -0.5 -> (pre.rgb = c6-t5)",
            "  a dp -> t9.a (pre.a = 1-2*t7)",
        ]
    );
}

/// Numbers from the R3xx guide, 1.9, `US_ALU_RGB_INST`
#[test]
fn every_color_opcode() {
    let abc = " t0.rgb, t1.rgb, t2.rgb ->";
    let ab = " t0.rgb, t1.rgb ->";
    let expected = [
        (0, ColorOpcode::MultiplyAdd, abc),
        (1, ColorOpcode::Dot3, ab),
        (2, ColorOpcode::Dot4, " t0.rgb, t1.rgb, alpha t0.r, t0.r ->"),
        (3, ColorOpcode::Dot2Add, abc),
        (4, ColorOpcode::Minimum, ab),
        (5, ColorOpcode::Maximum, ab),
        (7, ColorOpcode::SelectAboveHalf, abc),
        (8, ColorOpcode::SelectNotNegative, abc),
        (9, ColorOpcode::Fraction, " t0.rgb ->"),
        (10, ColorOpcode::FromAlpha, " ->"),
    ];
    assert_eq!(expected.len(), ColorOpcode::ALL.len());
    for (code, opcode, rest) in expected {
        let instruction = code << 23 | 4 << 7 | 8 << 14;
        let program = decode([COLOR_SOURCES, ALPHA_SOURCES, instruction, 0]).unwrap();
        assert_eq!(program.nodes[0].alu[0].color.opcode, opcode);
        assert_eq!(color(instruction), format!("rgb {}{rest}", opcode.name()));
    }
}

#[test]
fn every_alpha_opcode() {
    let abc = " c0.a, c1.a, c2.a ->";
    let ab = " c0.a, c1.a ->";
    let a = " c0.a ->";
    let expected = [
        (0, AlphaOpcode::MultiplyAdd, abc),
        (1, AlphaOpcode::FromColor, " ->"),
        (2, AlphaOpcode::Minimum, ab),
        (3, AlphaOpcode::Maximum, ab),
        (5, AlphaOpcode::SelectAboveHalf, abc),
        (6, AlphaOpcode::SelectNotNegative, abc),
        (7, AlphaOpcode::Fraction, a),
        (8, AlphaOpcode::Exp2, a),
        (9, AlphaOpcode::Log2, a),
        (10, AlphaOpcode::Reciprocal, a),
        (11, AlphaOpcode::ReciprocalRoot, a),
    ];
    assert_eq!(expected.len(), AlphaOpcode::ALL.len());
    for (code, opcode, rest) in expected {
        let instruction = code << 23 | 9 | 10 << 7 | 11 << 14;
        let program = decode([COLOR_SOURCES, ALPHA_SOURCES, 0, instruction]).unwrap();
        assert_eq!(program.nodes[0].alu[0].alpha.opcode, opcode);
        assert_eq!(alpha(instruction), format!("  a {}{rest}", opcode.name()));
    }
}

#[test]
fn every_color_operand() {
    let expected = [
        "t0.rgb",
        "t0.rrr",
        "t0.ggg",
        "t0.bbb",
        "t1.rgb",
        "t1.rrr",
        "t1.ggg",
        "t1.bbb",
        "t2.rgb",
        "t2.rrr",
        "t2.ggg",
        "t2.bbb",
        "c0.aaa",
        "c1.aaa",
        "c2.aaa",
        "pre.rgb",
        "pre.rrr",
        "pre.ggg",
        "pre.bbb",
        "pre.aaa",
        "0",
        "1",
        "0.5",
        "t0.gbr",
        "t1.gbr",
        "t2.gbr",
        "t0.brg",
        "t1.brg",
        "t2.brg",
        "c0.a:t0.bg",
        "c1.a:t1.bg",
        "c2.a:t2.bg",
    ];
    assert_eq!(expected.len(), 32);
    for (select, expected) in expected.into_iter().enumerate() {
        // As the only operand of `frc`
        let line = color(9 << 23 | select as u32);
        let operand = line.strip_prefix("rgb frc ").unwrap();
        let operand = operand.split(" ->").next().unwrap();
        assert_eq!(operand, expected, "select {select}");
    }
}

#[test]
fn every_alpha_operand() {
    let expected = [
        "t0.r", "t0.g", "t0.b", "t1.r", "t1.g", "t1.b", "t2.r", "t2.g", "t2.b", "c0.a", "c1.a",
        "c2.a", "pre.r", "pre.g", "pre.b", "pre.a", "0", "1", "0.5",
    ];
    for (select, expected) in expected.into_iter().enumerate() {
        let line = alpha(7 << 23 | select as u32);
        let operand = line.strip_prefix("  a frc ").unwrap();
        let operand = operand.split(" ->").next().unwrap();
        assert_eq!(operand, expected, "select {select}");
    }
}

#[test]
fn operand_modifiers() {
    let frc = |modifier: u32| color(9 << 23 | modifier << 5);
    assert_eq!(frc(0), "rgb frc t0.rgb ->");
    assert_eq!(frc(1), "rgb frc -t0.rgb ->");
    assert_eq!(frc(2), "rgb frc |t0.rgb| ->");
    assert_eq!(frc(3), "rgb frc -|t0.rgb| ->");
}

#[test]
fn presubtract() {
    // Both operations read the value of the other one, too.
    let line = |operation: u32| {
        lines([
            COLOR_SOURCES,
            ALPHA_SOURCES,
            9 << 23 | operation << 21 | 19,
            7 << 23 | operation << 21 | 12,
        ])
    };
    let expected = [
        ("1-2*t0", "1-2*c0"),
        ("t1-t0", "c1-c0"),
        ("t1+t0", "c1+c0"),
        ("1-t0", "1-c0"),
    ];
    for (operation, (color, alpha)) in expected.into_iter().enumerate() {
        assert_eq!(
            line(operation as u32),
            [
                format!("rgb frc pre.aaa -> (pre.rgb = {color})"),
                format!("  a frc pre.r -> (pre.a = {alpha})"),
            ]
        );
    }
}

#[test]
fn output_modifiers() {
    let names = ["", "*2", "*4", "*8", "/2", "/4", "/8"];
    for (n, name) in names.into_iter().enumerate() {
        let modifier = (n as u32) << 27;
        assert_eq!(color(10 << 23 | modifier), format!("rgb sop{name} ->"));
        assert_eq!(alpha(1 << 23 | modifier), format!("  a dp{name} ->"));
        let clamped = modifier | 1 << 30;
        assert_eq!(color(10 << 23 | clamped), format!("rgb sop{name}_sat ->"));
        assert_eq!(alpha(1 << 23 | clamped), format!("  a dp{name}_sat ->"));
    }
}

#[test]
fn every_texture_opcode() {
    let textures = [
        0x0000_a881,                    // Mesa's TEX
        0x0001_0003 | 7 << 6 | 9 << 11, // KIL ignores destination and texture
        0x0001_ffde,                    // TXP with the highest numbers
        4 << 15 | 2 << 11 | 1 << 6 | 4,
        0x0000_7fff, // NOP
    ];
    // Five texture instructions from 0, one ALU instruction
    let program = decode_nodes(1 << 3, 0, [0, 0, 0, 4 << 17], &textures, &[]).unwrap();
    let opcodes: Vec<_> = program.nodes[0].textures.iter().map(|t| t.opcode).collect();
    assert_eq!(
        opcodes,
        [
            TextureOpcode::Load,
            TextureOpcode::Kill,
            TextureOpcode::LoadProjected,
            TextureOpcode::LoadBiased,
        ]
    );
    assert_eq!(opcodes.len(), TextureOpcode::ALL.len());
    let text = program.to_string();
    let lines: Vec<_> = text.lines().skip(1).take(4).collect();
    assert_eq!(
        lines,
        [
            "tex t1, texture 5 -> t2",
            "kil t3",
            "txp t30, texture 15 -> t31",
            "txb t4, texture 2 -> t1",
        ]
    );
}

/// An instruction that only writes temporary n
fn numbered(count: u32) -> Vec<Alu> {
    (0..count).map(|n| [n << 18 | 1 << 23, 0, 0, 0]).collect()
}

/// For each node its texture destinations and the results of [`numbered`]
fn order(program: &FragmentProgram) -> Vec<(Vec<u8>, Vec<u8>)> {
    let nodes = program.nodes.iter().map(|node| {
        let textures = node.textures.iter().map(|t| t.destination).collect();
        let alu = node.alu.iter().map(|i| i.color.temporary.unwrap().index);
        (textures, alu.collect())
    });
    nodes.collect()
}

#[test]
fn nodes_fill_the_registers_from_the_end() {
    let textures: Vec<u32> = (0..8).map(|n| 1 << 15 | n << 6).collect();
    let node = |alu: u32, alu_size: u32, texture: u32, texture_size: u32| {
        alu | (alu_size - 1) << 6 | texture << 12 | (texture_size - 1) << 17
    };
    let unused = u32::MAX;
    let nodes = [unused, unused, node(0, 2, 0, 1), node(2, 1, 1, 3)];
    // The first node's textures are off, then on.
    let program = decode_nodes(1, 0, nodes, &textures, &numbered(8)).unwrap();
    assert_eq!(
        order(&program),
        [(vec![], vec![0, 1]), (vec![1, 2, 3], vec![2])]
    );
    let program = decode_nodes(1 | 1 << 3, 0, nodes, &textures, &numbered(8)).unwrap();
    assert_eq!(
        order(&program),
        [(vec![0], vec![0, 1]), (vec![1, 2, 3], vec![2])]
    );
    // US_CODE_OFFSET moves all nodes.
    let program = decode_nodes(1, 4 | 3 << 13, nodes, &textures, &numbered(8)).unwrap();
    assert_eq!(
        order(&program),
        [(vec![], vec![4, 5]), (vec![4, 5, 6], vec![6])]
    );
    let nodes = [node(0, 1, 0, 1); 4];
    let program = decode_nodes(3, 0, nodes, &textures, &numbered(1)).unwrap();
    assert_eq!(program.nodes.len(), 4);
}

#[test]
fn reserved_values_are_errors() {
    let error = |alu| decode(alu).unwrap_err();
    let reserved = |field, value| DecodeError {
        place: Place::Alu(0),
        problem: Problem::Reserved { field, value },
    };
    for code in [6, 11, 12, 13, 14, 15] {
        assert_eq!(error([0, 0, code << 23, 0]), reserved("color opcode", code));
    }
    for code in [4, 12, 13, 14, 15] {
        assert_eq!(error([0, 0, 0, code << 23]), reserved("alpha opcode", code));
    }
    assert_eq!(error([0, 0, 0, 19]), reserved("alpha operand", 19));
    assert_eq!(error([0, 0, 7 << 27, 0]), reserved("output modifier", 7));
    assert_eq!(error([0, 0, 0, 7 << 27]), reserved("output modifier", 7));
    // Operand B of `rcp` is not used, but `dp4` for the color reads it.
    assert!(decode([0, 0, 0, 10 << 23 | 31 << 7]).is_ok());
    assert_eq!(
        error([0, 0, 2 << 23, 10 << 23 | 31 << 7]),
        reserved("alpha operand", 31)
    );

    let error = decode_nodes(4, 0, [0; 4], &[], &[]).unwrap_err();
    assert_eq!(error.to_string(), "US_CONFIG: reserved level 4");
    let error = decode_nodes(8, 0, [0; 4], &[5 << 15], &[]).unwrap_err();
    assert_eq!(
        error.to_string(),
        "texture instruction 0: reserved opcode 5"
    );
}
