//! Floating-point instructions.

mod support;

use support::{Case, Program, run_cases};
use vblub_ppc::{Bus, Cpu, Exception, fpscr::*, msr};

const DATA: u32 = 0x8_0000;
const QNAN: u64 = 0x7ff8 << 48;
const SNAN: u64 = 0x7ff << 52 | 1;
const INFINITY: u64 = 0x7ff << 52;
const MINUS_ZERO: u64 = 1 << 63;

fn number(value: f64) -> u64 {
    value.to_bits()
}

/// Results of the arithmetic instructions from data/fp_vectors.py.
#[test]
fn arithmetic_agrees_with_exact_model() {
    let vectors = include_str!("data/fp_vectors.txt");
    let mut names: Vec<_> = vectors
        .lines()
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    names.sort_unstable();
    names.dedup();
    let lines: Vec<_> = names
        .iter()
        .map(|name| match name.trim_end_matches('s') {
            "fadd" | "fsub" | "fdiv" => format!("{name} 1,2,3"),
            "fmul" => format!("{name} 1,2,4"),
            "frsp" | "fctiw" | "fctiwz" => format!("{name} 1,3"),
            _ => format!("{name} 1,2,4,3"),
        })
        .collect();
    let program = Program::assemble("fp_vectors", lines.iter().map(String::as_str));
    let ram = program.load();

    let (mut total, mut failed) = (0, 0);
    for line in vectors.lines() {
        let (name, values) = line.split_once(' ').unwrap();
        let values: Vec<_> = values
            .split(' ')
            .map(|value| u64::from_str_radix(value, 16).unwrap())
            .collect();
        let [before, a, b, c, result, after] = values[..] else {
            panic!("{line}");
        };
        let position = names.iter().position(|n| *n == name).unwrap() as u32;
        let mut cpu = Cpu {
            pc: program.entry() + 4 * position,
            fpscr: before as u32,
            msr: msr::FP,
            ..Cpu::default()
        };
        cpu.fpr[1..5].copy_from_slice(&[0x4141_4141_4141_4141, a, b, c]);
        cpu.step(&ram).unwrap();
        total += 1;
        if (cpu.fpr[1], cpu.fpscr) != (result, after as u32) {
            failed += 1;
            if failed <= 20 {
                println!("{line}\n  got {:016x} {:08x}", cpu.fpr[1], cpu.fpscr);
            }
        }
    }
    assert_eq!(failed, 0, "of {total} vectors");
}

#[test]
fn moves_and_selection() {
    let unary = |text, bits: u64, result: u64| {
        Case::new(text, move |c| c.fpr[4] = bits, move |c| c.fpr[3] = result)
    };
    let select = |a: u64, result: u64| {
        Case::new(
            "fsel 3,4,5,6",
            move |c| (c.fpr[4], c.fpr[5], c.fpr[6]) = (a, 55, 66),
            move |c| c.fpr[3] = result,
        )
    };
    let cases = vec![
        // Moves treat signaling NaNs like any other bits.
        unary("fmr 3,4", SNAN, SNAN),
        unary("fneg 3,4", SNAN, SNAN | MINUS_ZERO),
        unary("fabs 3,4", number(-2.0), number(2.0)),
        unary("fnabs 3,4", number(2.0), number(-2.0)),
        select(number(1.0), 55),
        select(MINUS_ZERO, 55),
        select(number(-1.0), 66),
        select(QNAN, 66),
        // The record bit copies FX, FEX, VX and OX to cr1.
        Case::new(
            "fmr. 3,4",
            |c| c.fpscr = FX | VX | VXSNAN,
            |c| (c.fpr[3], c.cr) = (c.fpr[4], 0x1a48_1248),
        ),
    ];
    run_cases("fp_moves", cases);
}

#[test]
fn comparisons() {
    // Text, a, b, FPSCR before, cr2 afterwards, FPSCR afterwards
    let less = 8 << FPRF_SHIFT;
    let unordered = 1 << FPRF_SHIFT;
    let rows = [
        ("fcmpu 2,4,5", number(1.0), number(2.0), 0, 8, less),
        (
            "fcmpu 2,4,5",
            number(1.0),
            number(-2.0),
            0,
            4,
            4 << FPRF_SHIFT,
        ),
        ("fcmpu 2,4,5", 0, MINUS_ZERO, 0, 2, 2 << FPRF_SHIFT),
        ("fcmpu 2,4,5", 0, QNAN, 0, 1, unordered),
        ("fcmpu 2,4,5", 0, SNAN, 0, 1, unordered | FX | VX | VXSNAN),
        ("fcmpo 2,4,5", number(1.0), INFINITY, 0, 8, less),
        ("fcmpo 2,4,5", QNAN, 0, 0, 1, unordered | FX | VX | VXVC),
        (
            "fcmpo 2,4,5",
            SNAN,
            0,
            0,
            1,
            unordered | FX | VX | VXSNAN | VXVC,
        ),
        (
            "fcmpo 2,4,5",
            SNAN,
            0,
            VE,
            1,
            unordered | FX | FEX | VX | VXSNAN | VE,
        ),
        // The class bit C, FR and FI stay.
        (
            "fcmpu 2,4,5",
            0,
            0,
            FPRF | FR | FI,
            2,
            0x12 << FPRF_SHIFT | FR | FI,
        ),
    ];
    let case = |(text, a, b, before, cr, after): (_, u64, u64, u32, u32, u32)| {
        Case::new(
            text,
            move |c| (c.fpr[4], c.fpr[5], c.fpscr) = (a, b, before),
            move |c| (c.cr, c.fpscr) = (0x1208_1248 | cr << 20, after),
        )
    };
    run_cases("fp_comparisons", rows.map(case).into());
}

#[test]
fn status_register() {
    let cases = vec![
        Case::new(
            "mffs 3",
            |c| c.fpscr = 0x8200_4001,
            |c| c.fpr[3] = 0xfff8_0000_8200_4001,
        ),
        // FEX and VX follow from the other bits; bit 20 is reserved.
        Case::new(
            "mtfsf 0xff,4",
            |c| c.fpr[4] = 0xffff_ffff,
            |c| c.fpscr = 0xffff_f7ff,
        ),
        Case::new(
            "mtfsf 0xff,4",
            |c| c.fpr[4] = u64::from(FEX | VX | XX | XE),
            |c| c.fpscr = FEX | XX | XE,
        ),
        Case::new(
            "mtfsf 0x01,4",
            |c| (c.fpscr, c.fpr[4]) = (0x8200_4000, 0xffff_fff2),
            |c| c.fpscr = 0x8200_4002,
        ),
        // mtfsfi 7,3
        Case::new(".long 0xff80310c", |c| c.fpscr = XX, |c| c.fpscr = XX | 3),
        Case::new("mtfsb1 31", |_| {}, |c| c.fpscr = 1),
        Case::new("mtfsb1 3", |_| {}, |c| c.fpscr = FX | OX),
        Case::new("mtfsb1 3", |c| c.fpscr = OX, |_| {}),
        Case::new(
            "mtfsb0 7",
            |c| c.fpscr = FX | FEX | VX | VXSNAN | VE,
            |c| c.fpscr = FX | VE,
        ),
        // mcrfs 2,1
        Case::new(
            ".long 0xfd040080",
            |c| c.fpscr = FX | VX | VXSNAN | XX | VXISI,
            |c| (c.cr, c.fpscr) = (0x1238_1248, FX | VX | VXISI),
        ),
        // mcrfs 2,3: only VXVC of this field is an exception
        Case::new(
            ".long 0xfd0c0080",
            |c| c.fpscr = FX | VX | VXVC | FR | FI | 1 << 16,
            |c| (c.cr, c.fpscr) = (0x12f8_1248, FX | FR | FI | 1 << 16),
        ),
    ];
    run_cases("fp_status", cases);
}

#[test]
fn estimates() {
    let positive = 4 << FPRF_SHIFT;
    let infinite = 5 << FPRF_SHIFT;
    let nan = 0x11 << FPRF_SHIFT;
    let rows = [
        ("fres 3,4", number(4.0), number(0.25), positive),
        // Rounded to single, but not reported as inexact
        ("fres 3,4", number(3.0), 0x3fd5_5555_6000_0000, positive),
        ("fres 3,4", 0, INFINITY, infinite | FX | ZX),
        ("fres 3,4", number(1e-300), INFINITY, infinite | FX | OX),
        ("fres 3,4", SNAN, SNAN | QNAN, nan | FX | VX | VXSNAN),
        ("frsqrte 3,4", number(4.0), number(0.5), positive),
        ("frsqrte 3,4", INFINITY, 0, 2 << FPRF_SHIFT),
        (
            "frsqrte 3,4",
            MINUS_ZERO,
            INFINITY | MINUS_ZERO,
            9 << FPRF_SHIFT | FX | ZX,
        ),
        ("frsqrte 3,4", number(-1.0), QNAN, nan | FX | VX | VXSQRT),
    ];
    let case = |(text, operand, result, fpscr)| {
        Case::new(
            text,
            move |c| c.fpr[4] = operand,
            move |c| (c.fpr[3], c.fpscr) = (result, fpscr),
        )
    };
    run_cases("fp_estimates", rows.map(case).into());
}

/// With FPSCR[NI], denormalized results become zeros. The rules beyond that are
/// guesses, see the comment in src/interpreter/floating_point.rs.
#[test]
fn non_ieee_mode() {
    const TINY: u64 = 1; // smallest denormalized double
    const LEAST: u64 = 1 << 52; // smallest normalized double
    let least_single = number(f32::MIN_POSITIVE.into());
    let tiny_single = number(f32::from_bits(1).into());
    let zero = 2 << FPRF_SHIFT;
    let minus_zero = 0x12 << FPRF_SHIFT;
    let positive = 4 << FPRF_SHIFT;
    let underflow = FX | UX | XX | FI;
    // Text, f4, f5, f6, FPSCR before, f3 and FPSCR afterwards, without NI
    let rows = [
        // An exact result, which reports nothing.
        ("fadd 3,4,5", TINY, TINY, 0, 0, 0, zero),
        ("fsub 3,4,5", TINY, LEAST, 0, 0, MINUS_ZERO, minus_zero),
        ("fadds 3,4,5", tiny_single, 0, 0, 0, 0, zero),
        // Denormalized in single format only
        ("fadd 3,4,5", tiny_single, 0, 0, 0, tiny_single, positive),
        // The smallest normalized numbers stay.
        ("fadd 3,4,5", LEAST, 0, 0, 0, LEAST, positive),
        ("fadds 3,4,5", least_single, 0, 0, 0, least_single, positive),
        // An inexact result reports what it does in the IEEE mode.
        (
            "fmul 3,4,6",
            LEAST | 1,
            0,
            number(0.5),
            0,
            0,
            zero | underflow,
        ),
        // Rounding away from zero does not make it the smallest number.
        (
            "fmul 3,4,6",
            LEAST,
            0,
            LEAST,
            2,
            0,
            zero | underflow | FR | 2,
        ),
        // Rounding makes it normalized: the largest fraction below one times
        // the smallest normalized number.
        (
            "fmuls 3,4,6",
            least_single,
            0,
            number(1.0) - (1 << 28),
            2,
            least_single,
            positive | underflow | FR | 2,
        ),
        // The sign is that of the negated result.
        (
            "fnmadd 3,4,6,5",
            TINY,
            0,
            number(1.0),
            0,
            MINUS_ZERO,
            minus_zero,
        ),
        // An enabled exception gives the adjusted number.
        (
            "fadd 3,4,5",
            TINY,
            0,
            0,
            UE,
            number(2f64.powi(-1074 + 1536)),
            positive | FX | FEX | UX | UE,
        ),
        // Operands keep their values.
        (
            "fmul 3,4,6",
            TINY,
            0,
            number(2f64.powi(1000)),
            0,
            number(2f64.powi(-74)),
            positive,
        ),
        ("fdiv 3,4,5", TINY, TINY, 0, 0, number(1.0), positive),
        ("fsel 3,4,5,6", TINY | MINUS_ZERO, 1, 2, 0, 2, 0),
        ("fmr 3,5", 0, TINY, 0, 0, TINY, 0),
        ("fneg 3,5", 0, TINY, 0, 0, TINY | MINUS_ZERO, 0),
        ("frsp 3,5", 0, tiny_single, 0, 0, 0, zero),
        (
            "frsp 3,5",
            0,
            TINY | MINUS_ZERO,
            0,
            0,
            MINUS_ZERO,
            minus_zero | underflow,
        ),
        // 2^127, whose reciprocal is denormalized in single format
        ("fres 3,5", 0, number(2f64.powi(127)), 0, 0, 0, zero),
        (
            "frsqrte 3,5",
            0,
            number(2f64.powi(-1074)),
            0,
            0,
            number(2f64.powi(537)),
            positive,
        ),
        // Rounded up: a denormalized operand is not taken as zero.
        (
            "fctiw 3,5",
            0,
            TINY,
            0,
            2,
            0xfff8_0000_0000_0001,
            FX | XX | FI | FR | 2,
        ),
    ];
    let case = |(text, a, b, c, before, result, after): (_, u64, u64, u64, u32, u64, u32)| {
        Case::new(
            text,
            move |cpu| {
                (cpu.fpr[4], cpu.fpr[5], cpu.fpr[6]) = (a, b, c);
                cpu.fpscr = NI | before;
            },
            move |cpu| (cpu.fpr[3], cpu.fpscr) = (result, NI | after),
        )
    };
    run_cases("fp_non_ieee", rows.map(case).into());
    // A denormalized comparison and both stores
    let cases = vec![
        Case::new(
            "fcmpu 2,4,5",
            |c| (c.fpr[4], c.fpr[5], c.fpscr) = (TINY, 0, NI),
            |c| (c.cr, c.fpscr) = (0x1248_1248, NI | 4 << FPRF_SHIFT),
        ),
        Case::new(
            "stfd 3,0(4)",
            |c| (c.fpr[3], c.gpr[4], c.fpscr) = (TINY, DATA, NI),
            |_| {},
        ),
        Case::new(
            "stfs 3,8(4)",
            move |c| (c.fpr[3], c.gpr[4], c.fpscr) = (tiny_single, DATA, NI),
            |_| {},
        ),
        Case::new(
            "lfs 3,8(4)",
            |c| (c.gpr[4], c.fpscr) = (DATA, NI),
            move |c| c.fpr[3] = tiny_single,
        ),
    ];
    let ram = run_cases("fp_non_ieee_memory", cases);
    assert_eq!(ram.read_u32(DATA + 4), Ok(1));
    assert_eq!(ram.read_u32(DATA + 8), Ok(1));
}

/// Random operands in both modes: only denormalized results differ.
#[test]
fn non_ieee_mode_changes_only_denormalized_results() {
    let names = [
        "fadd 1,2,3",
        "fadds 1,2,3",
        "fsub 1,2,3",
        "fsubs 1,2,3",
        "fmul 1,2,4",
        "fmuls 1,2,4",
        "fdiv 1,2,3",
        "fdivs 1,2,3",
        "fmadd 1,2,4,3",
        "fmadds 1,2,4,3",
        "fnmsub 1,2,4,3",
        "fnmsubs 1,2,4,3",
        "fres 1,3",
        "frsqrte 1,3",
        "frsp 1,3",
        "fctiw 1,3",
        "fctiwz 1,3",
    ];
    let program = Program::assemble("fp_modes", names);
    let ram = program.load();
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    let mut flushed = [0; 17];
    for round in 0..200_000 {
        let which = round % names.len();
        let mut operands = [0; 3].map(|_| {
            let bits = random();
            // Exponents near the lower limits of both formats and near one
            let exponent = [0, 1, 2, 511, 896, 897, 960, 1023, 1024, 1150, 2046];
            let exponent = exponent[(random() % 11) as usize] + random() % 3;
            bits & !(0x7ff << 52) | exponent.min(0x7ff) << 52
        });
        if round % 5 == 0 {
            operands[0] &= !0x1fff_ffff;
        }
        // Rounding mode and, sometimes, enabled exceptions
        let enabled = if random() % 4 == 0 { 0xfb } else { 3 };
        let fpscr = random() as u32 & enabled;
        let run = |fpscr| {
            let mut cpu = Cpu {
                pc: program.entry() + 4 * which as u32,
                fpscr,
                msr: msr::FP,
                ..Cpu::default()
            };
            cpu.fpr[1..5].copy_from_slice(&[
                0x4141_4141_4141_4141,
                operands[0],
                operands[1],
                operands[2],
            ]);
            cpu.step(&ram).unwrap();
            cpu
        };
        let mut expected = run(fpscr);
        let single = names[which].starts_with("fres ")
            || names[which].starts_with("frsp ")
            || names[which].split(' ').next().unwrap().ends_with('s');
        let class = expected.fpscr >> FPRF_SHIFT & 0x1f;
        let written = expected.fpr[1] != 0x4141_4141_4141_4141;
        // The classes of denormalized numbers
        if written && matches!(class, 0x14 | 0x18) {
            let limit = if single { 897 } else { 1 };
            assert!(expected.fpr[1] >> 52 & 0x7ff < limit);
            expected.fpr[1] &= MINUS_ZERO;
            let zero = if class == 0x18 { 0x12 } else { 2 };
            expected.fpscr = expected.fpscr & !FPRF | zero << FPRF_SHIFT;
            flushed[which] += 1;
        }
        expected.fpscr |= NI;
        let got = run(fpscr | NI);
        assert_eq!(
            (got.fpr[1], got.fpscr, got.cr),
            (expected.fpr[1], expected.fpscr, expected.cr),
            "{} {operands:016x?} {fpscr:08x}",
            names[which]
        );
    }
    // Every instruction that can have a denormalized result had some.
    let few: Vec<_> = (0..13).chain([14]).filter(|n| flushed[*n] < 20).collect();
    assert!(few.is_empty(), "{few:?} of {flushed:?}");
    assert_eq!((flushed[13], flushed[15], flushed[16]), (0, 0, 0));
}

/// The cases run in order: the loads read what the stores wrote.
#[test]
fn loads_and_stores() {
    const VALUE: u64 = 0x4009_21fb_5444_2d18; // pi
    let store = |text, address: u32, moves: bool| {
        Case::new(
            text,
            move |c| (c.fpr[3], c.gpr[4], c.gpr[5]) = (VALUE, address, 8),
            move |c| c.gpr[4] += if moves { 8 } else { 0 },
        )
    };
    let load = |text, address: u32, moves: bool, result: u64| {
        Case::new(
            text,
            move |c| (c.gpr[4], c.gpr[5]) = (address, 8),
            move |c| {
                c.fpr[3] = result;
                c.gpr[4] += if moves { 8 } else { 0 };
            },
        )
    };
    let misaligned = |text| {
        Case::raises(
            text,
            |c| (c.gpr[4], c.gpr[5]) = (DATA + 2, 0),
            Exception::Alignment { address: DATA + 2 },
        )
    };
    // Storing in single format cuts bits off; rounding would give ...db.
    const SINGLE: u32 = 0x4049_0fda;
    let widened = number(f32::from_bits(SINGLE).into());
    let at = |n: u32| DATA + 16 * n;
    let cases = vec![
        store("stfd 3,0(4)", at(0), false),
        store("stfdu 3,8(4)", at(1), true),
        store("stfdx 3,4,5", at(2) + 4, false),
        store("stfdux 3,4,5", at(3), true),
        store("stfs 3,0(4)", at(4), false),
        store("stfsu 3,8(4)", at(4), true),
        store("stfsx 3,4,5", at(5), false),
        store("stfsux 3,4,5", at(6), true),
        store("stfiwx 3,4,5", at(7), false),
        load("lfd 3,0(4)", at(0), false, VALUE),
        load("lfdu 3,8(4)", at(1), true, VALUE),
        load("lfdx 3,4,5", at(2) + 4, false, VALUE),
        load("lfdux 3,4,5", at(3), true, VALUE),
        load("lfs 3,0(4)", at(4), false, widened),
        load("lfsu 3,8(4)", at(4), true, widened),
        load("lfsx 3,4,5", at(5), false, widened),
        load("lfsux 3,4,5", at(6), true, widened),
        misaligned("lfd 3,0(4)"),
        misaligned("lfsx 3,4,5"),
        misaligned("stfd 3,0(4)"),
        misaligned("stfiwx 3,4,5"),
    ];
    let ram = run_cases("fp_load_store", cases);
    assert_eq!(ram.read_u32(at(0)), Ok((VALUE >> 32) as u32));
    assert_eq!(ram.read_u32(at(4)), Ok(SINGLE));
    assert_eq!(ram.read_u32(at(7) + 8), Ok(VALUE as u32));
}
