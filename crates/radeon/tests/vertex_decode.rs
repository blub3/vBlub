//! Vertex programs from instruction words to their readable form. The words of
//! `known_words` were made with the macros in Mesa's `r300_reg.h`.

use vblub_radeon::r300::VertexCode;
use vblub_radeon::shader::vertex::{Instruction, MathOpcode, Step, VectorOpcode, VertexProgram};
use vblub_radeon::shader::{DecodeError, Place, Problem};

const JUMP: u32 = 1;
const LOOP: u32 = 2;
const CALL: u32 = 3;

/// A flow control operation: opcode, the four addresses and the loop's index
type Flow = (u32, [u8; 4], u32);

fn decode_flow(
    memory: &[[u32; 4]],
    first: u32,
    last: u32,
    flow: &[Flow],
) -> Result<VertexProgram, DecodeError> {
    let mut code = VertexCode {
        memory,
        code_control: last << 20 | first,
        flow_opcodes: 0,
        flow_addresses: [0; 16],
        flow_loops: [0; 16],
    };
    for (n, &(opcode, addresses, index)) in flow.iter().enumerate() {
        code.flow_opcodes |= opcode << (2 * n);
        code.flow_addresses[n] = u32::from_le_bytes(addresses);
        code.flow_loops[n] = index;
    }
    code.decode()
}

fn decode(words: [u32; 4]) -> Result<VertexProgram, DecodeError> {
    decode_flow(&[words], 0, 0, &[])
}

fn text(words: [u32; 4]) -> String {
    decode(words).unwrap().to_string()
}

fn problem(words: [u32; 4]) -> Problem {
    let error = decode(words).unwrap_err();
    assert_eq!(error.place, Place::Vertex(0));
    error.problem
}

/// Program memory where instruction n is `flr tn.xyzw, i0.xyzw`
fn numbered(count: u32) -> Vec<[u32; 4]> {
    (0..count)
        .map(|n| [0x00f0_000d | n << 13, 0x00d1_0001, 0, 0])
        .collect()
}

/// The registers that a [`numbered`] program writes, with its loops unrolled
fn order(program: &VertexProgram) -> Vec<u8> {
    fn walk(steps: &[Step], found: &mut Vec<u8>) {
        for step in steps {
            match step {
                Step::Execute(Instruction::Vector(operation)) => {
                    found.push(operation.destination.index);
                }
                Step::Execute(other) => panic!("{other}"),
                Step::Loop(l) => (0..l.count).for_each(|_| walk(&l.body, found)),
            }
        }
    }
    let mut found = Vec::new();
    walk(&program.steps, &mut found);
    found
}

#[test]
fn known_words() {
    let cases = [
        (
            [0x0010_0201, 0x00d1_0082, 0x00d1_0001, 0x0124_8001],
            "dp4 o0.x, c4.xyzw, i0.xyzw\n",
        ),
        // The macro for three different temporaries is a plain multiply-add.
        (
            [0x0070_2080, 0x00d1_0040, 0x00db_6060, 0x1f41_4080],
            "mad t1.xyz, t2.xyzw, t3.wwww, -t4.zyx1\n",
        ),
        (
            [0x0081_2048, 0x1e92_4120, 0x0124_8120, 0x0124_8120],
            "rsq t9.w, -t9.z\n",
        ),
        ([0x0010_010d, 0x0049_2061, 0, 0], "flr a0.x, i3.yyyy\n"),
        (
            [0x00f0_a003, 0x04d1_00f2, 0x0124_80a0, 0],
            "add t5.xyzw, c[a0.x+7].x-yzw, t5.0000\n",
        ),
        (
            [0x00f0_4245, 0x0000_0020, 0x0124_8020, 0x00db_6020],
            "pow o2.xyzw, t1.x, t1.w\n",
        ),
    ];
    for (words, expected) in cases {
        assert_eq!(text(words), expected);
    }
}

/// Numbers and operands from the R5xx guide, 7.5.7 to 7.5.9
#[test]
fn every_vector_opcode() {
    let expected = [
        (1, VectorOpcode::DotProduct, 2),
        (2, VectorOpcode::Multiply, 2),
        (3, VectorOpcode::Add, 2),
        (4, VectorOpcode::MultiplyAdd, 3),
        (5, VectorOpcode::DistanceVector, 2),
        (6, VectorOpcode::Fraction, 1),
        (7, VectorOpcode::Maximum, 2),
        (8, VectorOpcode::Minimum, 2),
        (9, VectorOpcode::SetGreaterOrEqual, 2),
        (10, VectorOpcode::SetLess, 2),
        (11, VectorOpcode::MultiplyTwiceAdd, 3),
        (12, VectorOpcode::MultiplyClamp, 3),
        (13, VectorOpcode::Floor, 1),
        (14, VectorOpcode::Round, 1),
    ];
    assert_eq!(expected.len(), VectorOpcode::ALL.len());
    for (code, opcode, operands) in expected {
        let words = [0x00f0_0000 | code, 0x00d1_0021, 0x00d1_0041, 0x00d1_0061];
        let sources = [", i1.xyzw", ", i2.xyzw", ", i3.xyzw"][..operands].concat();
        let expected = format!("{} t0.xyzw{sources}\n", opcode.name());
        assert_eq!(text(words), expected, "opcode {code}");
        let program = decode(words).unwrap();
        let [Step::Execute(Instruction::Vector(operation))] = program.steps[..] else {
            panic!("{program}");
        };
        assert_eq!(operation.opcode, opcode);
    }
}

#[test]
fn every_math_opcode() {
    let expected = [
        (1, MathOpcode::Exp2Parts, "i1.w"),
        (2, MathOpcode::Log2Parts, "i1.w"),
        (3, MathOpcode::ExpE, "i3.w"),
        (4, MathOpcode::LightCoefficients, "i1.w, i2.w, i3.w"),
        (5, MathOpcode::Power, "i1.w, i3.w"),
        (6, MathOpcode::Reciprocal, "i1.w"),
        (7, MathOpcode::ReciprocalOrZero, "i1.w"),
        (8, MathOpcode::ReciprocalRoot, "i1.w"),
        (9, MathOpcode::ReciprocalRootOrZero, "i1.w"),
        (10, MathOpcode::Multiply, "i1.w, i2.w"),
        (11, MathOpcode::Exp2, "i1.w"),
        (12, MathOpcode::Log2, "i1.w"),
        (13, MathOpcode::PowerClampB, "i1.w, i2.w, i3.w"),
        (14, MathOpcode::PowerClampB1, "i1.w, i2.w, i3.w"),
        (15, MathOpcode::PowerClamp01, "i1.w, i3.w"),
        (16, MathOpcode::Sine, "i1.w"),
        (17, MathOpcode::Cosine, "i1.w"),
    ];
    assert_eq!(expected.len(), MathOpcode::ALL.len());
    for (code, opcode, sources) in expected {
        let words = [0x00f0_0040 | code, 0x00d1_0021, 0x00d1_0041, 0x00d1_0061];
        let expected = format!("{} t0.xyzw, {sources}\n", opcode.name());
        assert_eq!(text(words), expected, "opcode {code}");
        let program = decode(words).unwrap();
        let [Step::Execute(Instruction::Math(operation))] = program.steps[..] else {
            panic!("{program}");
        };
        assert_eq!(operation.opcode, opcode);
    }
}

#[test]
fn register_files_and_addresses() {
    // Operand types 0-3 and address modes 0-2, moved with `add`
    let source = |low: u32| text([0x00f0_0003, 0x00d1_0000 | low, 0x0124_8000, 0]);
    assert_eq!(source(0x1fe0), "add t0.xyzw, t255.xyzw, t0.0000\n");
    assert_eq!(source(0x0021), "add t0.xyzw, i1.xyzw, t0.0000\n");
    assert_eq!(source(0x0022), "add t0.xyzw, c1.xyzw, t0.0000\n");
    assert_eq!(source(0x0023), "add t0.xyzw, s1.xyzw, t0.0000\n");
    assert_eq!(
        source(0x6000_0032),
        "add t0.xyzw, c[a0.w+1].xyzw, t0.0000\n"
    );
    assert_eq!(source(0x8000_0022), "add t0.xyzw, c[aL+1].xyzw, t0.0000\n");

    let destination = |word: u32| text([0x0010_000d | word, 0x00d1_0001, 0, 0]);
    let files = ["t2", "a2", "o2", "ox2", "s2", "i2"];
    for (n, file) in files.into_iter().enumerate() {
        let expected = format!("flr {file}.x, i0.xyzw\n");
        assert_eq!(destination(2 << 13 | (n as u32) << 8), expected);
    }
    // The two address mode bits are the other way round than in operands.
    assert_eq!(destination(0xa000_4200), "flr o[a0.y+2].x, i0.xyzw\n");
    assert_eq!(destination(0x0000_5200), "flr o[aL+2].x, i0.xyzw\n");
}

#[test]
fn undocumented_component_selects_are_zero() {
    let words = [0x00f0_0006, 0x01ff_a001, 0, 0];
    // Selects 5, 7, 7 and 7
    assert_eq!(text(words), "frc t0.xyzw, i0.1000\n");
}

#[test]
fn dual_operation() {
    // mul t1 = i2 * i2, and rcp or pow with c3 into s2.z
    let words = |math: u32| [0x10f0_2002, 0x00d1_0041, 0x00d1_0041, math];
    // Type constant, number 3, X = w, Y = -x, destination 2, component z
    let operand = 2 | 3 << 5 | 3 << 13 | 1 << 26 | 2 << 19 | 2 << 27;
    assert_eq!(
        text(words(operand | 6 << 21)),
        "mul t1.xyzw, i2.xyzw, i2.xyzw | rcp s2.z, c3.w\n"
    );
    assert_eq!(
        text(words(operand | 5 << 21)),
        "mul t1.xyzw, i2.xyzw, i2.xyzw | pow s2.z, c3.w, -c3.x\n"
    );
    // Opcode 17 has its highest bit elsewhere.
    assert_eq!(
        text(words(operand | 1 << 21 | 1 << 2)),
        "mul t1.xyzw, i2.xyzw, i2.xyzw | cos s2.z, c3.w\n"
    );
    assert_eq!(text(words(0)), "mul t1.xyzw, i2.xyzw, i2.xyzw\n");
    // Without a vector operation
    assert_eq!(
        text([0x1000_0000, 0, 0, operand | 6 << 21]),
        "rcp s2.z, c3.w\n"
    );
}

#[test]
fn instructions_without_effect_disappear() {
    assert_eq!(text([0, 0, 0, 0]), "");
    assert_eq!(text([0x00f0_0040, 0, 0, 0]), "");
    // No component is written.
    assert_eq!(text([0x0000_0001, 0, 0, 0]), "");
}

#[test]
fn features_of_later_cards_are_ignored() {
    // Saturation and predicate in the first word, absolute value in the second
    assert_eq!(
        text([0x0ff0_0006, 0x00d1_0009, 0, 0]),
        "frc t0.xyzw, i0.xyzw\n"
    );
}

#[test]
fn reserved_values_are_errors() {
    let reserved = |field, value| Problem::Reserved { field, value };
    // The R5xx's first new opcodes
    assert_eq!(
        problem([0x00f0_000f, 0, 0, 0]),
        reserved("vector opcode", 15)
    );
    assert_eq!(problem([0x00f0_0052, 0, 0, 0]), reserved("math opcode", 18));
    assert_eq!(problem([0x00f0_0082, 0, 0, 0]), reserved("macro opcode", 2));
    assert_eq!(
        problem([0x10f0_0002, 0, 0, 2 << 21 | 1 << 2]),
        reserved("dual math opcode", 18)
    );
    assert_eq!(
        problem([0x00f0_0602, 0, 0, 0]),
        reserved("destination type", 6)
    );
    assert_eq!(
        problem([0x00f0_0002, 0x8000_0010, 0, 0]),
        reserved("address mode", 3)
    );
    let invalid = |words| assert!(matches!(problem(words), Problem::Invalid(_)));
    invalid([0x00f0_0103, 0, 0, 0]); // add to the address register
    invalid([0x00f0_0146, 0, 0, 0]); // rcp to the address register
    invalid([0x10f0_0004, 0, 0, 0]); // dual with three operands
    invalid([0x10f0_0080, 0, 0, 0]);
    invalid([0x10f0_0046, 0, 0, 0]); // dual without a vector operation's bit
    // An operand that is not used may hold anything.
    assert_eq!(
        text([0x00f0_0006, 0x00d1_0001, 0xffff_ffff, 0xffff_ffff]),
        "frc t0.xyzw, i0.xyzw\n"
    );
}

#[test]
fn starts_and_ends_where_told() {
    let program = decode_flow(&numbered(8), 2, 5, &[]).unwrap();
    assert_eq!(order(&program), [2, 3, 4, 5]);
    let error = decode_flow(&numbered(8), 6, 8, &[]).unwrap_err();
    assert_eq!(
        error.to_string(),
        "vertex instruction 8: outside of the program memory"
    );
    assert!(decode_flow(&numbered(8), 5, 2, &[]).is_err());
}

#[test]
fn jump() {
    // After 1, go on at 4.
    let program = decode_flow(&numbered(8), 0, 5, &[(JUMP, [1, 4, 0, 0], 0)]).unwrap();
    assert_eq!(order(&program), [0, 1, 4, 5]);
    // The same operation without an opcode does nothing.
    let program = decode_flow(&numbered(8), 0, 2, &[(0, [1, 4, 0, 0], 0)]).unwrap();
    assert_eq!(order(&program), [0, 1, 2]);
}

#[test]
fn nested_loops_that_end_together() {
    let flow = [
        (LOOP, [0, 2, 3, 1], 0xff05), // 1 to 3 twice, index from 5 down
        (LOOP, [1, 3, 3, 2], 0x0200),
    ];
    let program = decode_flow(&numbered(8), 0, 4, &flow).unwrap();
    assert_eq!(
        program.to_string(),
        "flr t0.xyzw, i0.xyzw\n\
         loop 2 from 5 step -1\n\
         \x20 flr t1.xyzw, i0.xyzw\n\
         \x20 loop 3 from 0 step 2\n\
         \x20   flr t2.xyzw, i0.xyzw\n\
         \x20   flr t3.xyzw, i0.xyzw\n\
         flr t4.xyzw, i0.xyzw\n"
    );
    let once = [1, 2, 3, 2, 3, 2, 3];
    assert_eq!(order(&program), [&[0][..], &once, &once, &[4]].concat());
}

#[test]
fn subroutine_called_twice() {
    // 6 and 7 are the subroutine, behind the end of the program.
    let flow = [(CALL, [0, 6, 7, 1], 0), (CALL, [2, 6, 7, 3], 0)];
    let program = decode_flow(&numbered(8), 0, 3, &flow).unwrap();
    assert_eq!(order(&program), [0, 6, 7, 1, 2, 6, 7, 3]);
}

#[test]
fn endless_or_unclear_flow_is_an_error() {
    let fails = |flow: &[Flow]| decode_flow(&numbered(8), 0, 5, flow).unwrap_err();
    let cases: [&[Flow]; 7] = [
        &[(JUMP, [3, 1, 0, 0], 0)],
        &[(JUMP, [3, 7, 0, 0], 0)], // past the end
        &[(LOOP, [3, 0, 4, 4], 0)], // no rounds
        &[(LOOP, [3, 2, 4, 3], 0)], // the loop contains its own start
        &[(CALL, [3, 6, 7, 2], 0)],
        &[(CALL, [3, 3, 7, 4], 0)], // the subroutine calls itself
        &[(LOOP, [3, 2, 4, 4], 0), (LOOP, [3, 2, 4, 4], 0)],
    ];
    for flow in cases {
        assert!(matches!(fails(flow).problem, Problem::Invalid(_)));
    }
}

#[test]
fn loops_have_a_limit() {
    // Instruction n starts the loop that begins at n + 1, and all end at the last one.
    let loops = |depth: u8, rounds| -> Vec<Flow> {
        let one = |n| (LOOP, [n, rounds, depth, n + 1], 0);
        (0..depth).map(one).collect()
    };
    let decode =
        |depth: u8, rounds| decode_flow(&numbered(256), 0, depth.into(), &loops(depth, rounds));
    // Each loop has an instruction before the next one: 1 + 40 * (1 + 1 + 40 * (1 + 1)).
    assert_eq!(decode(2, 40).unwrap().executed(), 3281);
    for (depth, rounds) in [(8, 255), (3, 255), (4, 16), (8, 4)] {
        let problem = decode(depth, rounds).unwrap_err().problem;
        assert_eq!(problem, Problem::Invalid("loops with too many rounds"));
    }
    // The whole memory of an R300 in one loop
    let whole = decode_flow(&numbered(256), 0, 255, &[(LOOP, [0, 255, 255, 1], 0)]);
    assert_eq!(whole.unwrap().executed(), 1 + 255 * 256);
    // Without an instruction in it
    let mut empty = vec![[0; 4]; 256];
    empty[0] = numbered(1)[0];
    let error = decode_flow(&empty, 0, 4, &loops(4, 255)).unwrap_err();
    assert_eq!(
        error.problem,
        Problem::Invalid("loops with too many rounds")
    );
}

#[test]
fn nested_calls_do_not_fill_the_memory() {
    // Each of seven subroutines calls the next one twice, the last is long.
    let mut flow = Vec::new();
    for n in 0..7u8 {
        let next = 3 * (n + 1);
        let last = if n == 6 { 255 } else { next + 2 };
        flow.push((CALL, [3 * n, next, last, 3 * n + 1], 0));
        flow.push((CALL, [3 * n + 1, next, last, 3 * n + 2], 0));
    }
    let error = decode_flow(&numbered(256), 0, 2, &flow).unwrap_err();
    assert_eq!(error.problem, Problem::Invalid("program too long"));
}
