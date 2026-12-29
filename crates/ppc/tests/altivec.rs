//! AltiVec instructions.

mod support;

use support::{Case, Program, run_cases};
use vblub_ppc::{Bus, Cpu, Exception, ProgramCause, Ram, msr};

const DATA: u32 = 0x8_0000;
const NJ: u32 = 1 << 16;
/// Bytes 0 to 15
const COUNT_UP: u128 = 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f;
const PATTERN: u128 = 0xa0a1_a2a3_a4a5_a6a7_a8a9_aaab_acad_aeaf;

/// Results from data/vector_vectors.py. The assembler provides the encodings.
#[test]
fn instructions_agree_with_model() {
    let vectors = include_str!("data/vector_vectors.txt");
    let text = |line: &'static str| line.split('|').next().unwrap();
    let mut names: Vec<_> = vectors.lines().map(text).collect();
    names.dedup();
    let program = Program::assemble("vector_vectors", names.iter().copied());
    let ram = program.load();

    let (mut total, mut failed, mut position) = (0, 0, 0);
    for line in vectors.lines() {
        if text(line) != names[position] {
            position += 1;
        }
        let values: Vec<_> = line
            .split('|')
            .skip(1)
            .map(|value| u128::from_str_radix(value, 16).unwrap())
            .collect();
        let [a, b, c, vscr, result, vscr_after, cr6] = values[..] else {
            panic!("{line}");
        };
        let before = Cpu {
            pc: program.entry() + 4 * position as u32,
            msr: msr::VEC,
            vr: std::array::from_fn(|n| [PATTERN, PATTERN, a, b, c][n.min(4)]),
            vscr: vscr as u32,
            cr: 0x5555_5555,
            ..Cpu::default()
        };
        let mut expected = before.clone();
        expected.pc += 4;
        expected.vr[1] = result;
        expected.vscr = vscr_after as u32;
        expected.cr = 0x5555_5505 | (cr6 as u32) << 4;
        let mut cpu = before;
        let outcome = cpu.step(&ram);
        total += 1;
        if outcome.is_err() || cpu != expected {
            failed += 1;
            if failed <= 20 {
                println!(
                    "{line}\n  {outcome:?} {:x} {:x} {:x}",
                    cpu.vr[1], cpu.vscr, cpu.cr
                );
            }
        }
    }
    assert_eq!(failed, 0, "of {total} vectors");
}

fn vector_on(c: &mut Cpu) {
    c.msr |= msr::VEC;
    c.vr[1] = PATTERN;
}

#[test]
fn loads_stores_and_status() {
    let at = |address: u32| {
        move |c: &mut Cpu| {
            vector_on(c);
            (c.gpr[4], c.gpr[5]) = (DATA, address - DATA);
        }
    };
    let load =
        |text, offset, result: u128| Case::new(text, at(DATA + offset), move |c| c.vr[1] = result);
    let store = |text, offset| Case::new(text, at(DATA + offset), |_| {});
    let cases = vec![
        // Addresses are rounded down to the size of the data.
        Case::new(
            "stvx 2,4,5",
            |c| {
                at(DATA + 7)(c);
                c.vr[2] = COUNT_UP;
            },
            |_| {},
        ),
        load("lvx 1,4,5", 0, COUNT_UP),
        load("lvxl 1,4,5", 15, COUNT_UP),
        // Elements stay at their place in the register.
        load("lvebx 1,4,5", 3, 0xa0a1_a203_a4a5_a6a7_a8a9_aaab_acad_aeaf),
        load("lvehx 1,4,5", 7, 0xa0a1_a2a3_a4a5_0607_a8a9_aaab_acad_aeaf),
        load("lvewx 1,4,5", 14, 0xa0a1_a2a3_a4a5_a6a7_a8a9_aaab_0c0d_0e0f),
        load("lvsl 1,4,5", 3, 0x0304_0506_0708_090a_0b0c_0d0e_0f10_1112),
        load("lvsr 1,4,5", 3, 0x0d0e_0f10_1112_1314_1516_1718_191a_1b1c),
        load("lvsr 1,4,5", 0, 0x1011_1213_1415_1617_1819_1a1b_1c1d_1e1f),
        store("stvxl 1,4,5", 16),
        store("stvebx 1,4,5", 33),
        store("stvehx 1,4,5", 37),
        store("stvewx 1,4,5", 43),
        Case::new(
            "mtvscr 2",
            |c| {
                vector_on(c);
                c.vr[2] = u128::MAX;
            },
            |c| c.vscr = NJ | 1,
        ),
        Case::new(
            "mfvscr 1",
            |c| {
                vector_on(c);
                c.vscr = NJ;
            },
            |c| c.vr[1] = NJ.into(),
        ),
        // Hints need neither a valid address nor the vector unit.
        Case::new("dst 4,5,0", |_| {}, |_| {}),
        Case::new("dstst 4,5,1", |_| {}, |_| {}),
        Case::new("dss 0", |_| {}, |_| {}),
        Case::raises("vaddubm 1,2,3", |_| {}, Exception::AltiVecUnavailable),
        Case::raises("lvx 1,4,5", |_| {}, Exception::AltiVecUnavailable),
        Case::raises("stvewx 1,4,5", |_| {}, Exception::AltiVecUnavailable),
        // vsldoi with a count above 15, and an unknown operation
        Case::raises(".long 0x10221c2c", vector_on, ILLEGAL),
        Case::raises(".long 0x10221fff", vector_on, ILLEGAL),
    ];
    let ram = run_cases("vector_memory", cases);
    let word = |offset| ram.read_u32(DATA + offset).unwrap();
    assert_eq!(
        [word(16), word(20), word(24), word(28)],
        [0xa0a1_a2a3, 0xa4a5_a6a7, 0xa8a9_aaab, 0xacad_aeaf]
    );
    assert_eq!(
        [word(32), word(36), word(40), word(44)],
        [0x00a1_0000, 0xa4a5_0000, 0xa8a9_aaab, 0]
    );
}

const ILLEGAL: Exception = Exception::Program(ProgramCause::Illegal);

/// The estimates may differ from the exact value by the manual's limits. Ours
/// must be much closer than that.
#[test]
fn estimates_are_close() {
    let program = Program::assemble(
        "vector_estimates",
        ["vrefp 1,2", "vrsqrtefp 1,2", "vexptefp 1,2", "vlogefp 1,2"],
    );
    let ram = Ram::new(support::RAM_BYTES);
    for n in 0..4 {
        let address = program.entry() + 4 * n;
        let instruction = program.load().read_u32(address).unwrap();
        ram.write_u32(address, instruction).unwrap();
    }
    let estimate = |n: u32, x: f32, vscr: u32| {
        let mut cpu = Cpu {
            pc: program.entry() + 4 * n,
            msr: msr::VEC,
            vscr,
            ..Cpu::default()
        };
        cpu.vr[2] = u128::from(x.to_bits()) * 0x1_0000_0001_0000_0001_0000_0001;
        cpu.step(&ram).unwrap();
        f32::from_bits(cpu.vr[1] as u32)
    };
    let close = |result: f32, exact: f64, name: &str, x: f32| {
        let error = (f64::from(result) - exact).abs();
        assert!(
            error <= exact.abs() * 1e-7 + 1e-12,
            "{name}({x}) = {result}"
        );
    };
    for step in 1..4000u32 {
        // From 2^-60 to 2^60 in uneven steps
        let x = f32::from_bits(0x2180_0000 + step * 251_653);
        let wide = f64::from(x);
        close(estimate(0, x, 0), 1.0 / wide, "vrefp", x);
        close(estimate(0, -x, 0), -1.0 / wide, "vrefp", -x);
        close(estimate(1, x, 0), wide.sqrt().recip(), "vrsqrtefp", x);
        close(estimate(3, x, 0), wide.log2(), "vlogefp", x);
        let power = step as f32 * 0.0601 - 120.0;
        close(
            estimate(2, power, 0),
            f64::from(power).exp2(),
            "vexptefp",
            power,
        );
    }

    let infinity = f32::INFINITY;
    let nan = f32::NAN;
    let special = [
        // x and the results in the order of the program
        (0.0, [infinity, infinity, 1.0, -infinity]),
        (-0.0, [-infinity, -infinity, 1.0, -infinity]),
        (infinity, [0.0, 0.0, infinity, infinity]),
        (-infinity, [-0.0, nan, 0.0, nan]),
        (4.0, [0.25, 0.5, 16.0, 2.0]),
        (-2.0, [-0.5, nan, 0.25, nan]),
        (nan, [nan; 4]),
    ];
    for (x, results) in special {
        for (n, expected) in (0..).zip(results) {
            let result = estimate(n, x, 0);
            assert_eq!(
                result.to_bits(),
                expected.to_bits(),
                "{n}: {x} gives {result}"
            );
        }
    }
    // Denormalized operands and results count as zero in non-Java mode.
    let small = f32::from_bits(0x40_0000);
    assert_eq!(estimate(0, small, 0), 2f32.powi(127));
    assert_eq!(estimate(0, small, NJ), infinity);
    assert_eq!(estimate(2, -130.0, 0), 2f32.powi(-130));
    assert_eq!(estimate(2, -130.0, NJ).to_bits(), 0);
}
