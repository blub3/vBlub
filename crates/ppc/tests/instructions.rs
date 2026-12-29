//! Single instructions against results worked out from the PEM.

mod support;

use support::{Case, NEXT, Program, run_cases};
use vblub_ppc::{Bus, Cpu, Exception, ProgramCause, Reservation, Xer};

const SO: u32 = Xer::SO;
const OV: u32 = Xer::OV;
const CA: u32 = Xer::CA;
const DATA: u32 = 0x8_0000;
const ILLEGAL: Exception = Exception::Program(ProgramCause::Illegal);
const TRAP: Exception = Exception::Program(ProgramCause::Trap);

/// Text, r4, r5, XER before; r3, XER after, and cr0 if it must change.
type Row = (&'static str, u32, u32, u32, u32, u32, Option<u32>);

fn run_table(name: &str, rows: &[Row]) {
    let case = |&(text, a, b, xer_before, result, xer_after, cr0): &Row| {
        Case::new(
            text,
            |c| {
                (c.gpr[4], c.gpr[5]) = (a, b);
                c.xer = Xer::from_bits(xer_before);
            },
            |c| {
                c.gpr[3] = result;
                c.xer = Xer::from_bits(xer_after);
                if let Some(field) = cr0 {
                    c.cr = c.cr & 0x0fff_ffff | field << 28;
                }
            },
        )
    };
    run_cases(name, rows.iter().map(case).collect());
}

#[test]
#[rustfmt::skip]
fn arithmetic() {
    run_table("arithmetic", &[
        ("add 3,4,5",      0xffff_ffff, 1,           0,       0,           0,            None),
        ("addo 3,4,5",     1,           1,           SO | OV, 2,           SO,           None),
        ("addo. 3,4,5",    0x7fff_ffff, 1,           0,       0x8000_0000, SO | OV,      Some(9)),
        ("addc 3,4,5",     0xffff_ffff, 2,           0,       1,           CA,           None),
        ("addc. 3,4,5",    0,           0,           CA,      0,           0,            Some(2)),
        ("adde 3,4,5",     0xffff_ffff, 0,           CA,      0,           CA,           None),
        ("addeo. 3,4,5",   0x7fff_ffff, 0,           CA,      0x8000_0000, SO | OV,      Some(9)),
        ("addme 3,4",      0,           0,           0,       0xffff_ffff, 0,            None),
        ("addme 3,4",      0,           0,           CA,      0,           CA,           None),
        ("addmeo. 3,4",    0x8000_0000, 0,           0,       0x7fff_ffff, SO | OV | CA, Some(5)),
        ("addze 3,4",      0xffff_ffff, 0,           CA,      0,           CA,           None),
        ("addzeo 3,4",     0x7fff_ffff, 0,           CA,      0x8000_0000, SO | OV,      None),
        ("subf 3,4,5",     1,           0,           0,       0xffff_ffff, 0,            None),
        ("subfo. 3,4,5",   1,           0x8000_0000, 0,       0x7fff_ffff, SO | OV,      Some(5)),
        ("subfc 3,4,5",    1,           1,           0,       0,           CA,           None),
        ("subfc 3,4,5",    2,           1,           CA,      0xffff_ffff, 0,            None),
        ("subfe 3,4,5",    1,           1,           0,       0xffff_ffff, 0,            None),
        ("subfe 3,4,5",    1,           1,           CA,      0,           CA,           None),
        ("subfeo. 3,4,5",  0x8000_0000, 0x7fff_ffff, CA,      0xffff_ffff, SO | OV,      Some(9)),
        ("subfme 3,4",     0,           0,           0,       0xffff_fffe, CA,           None),
        ("subfmeo 3,4",    0x7fff_ffff, 0,           0,       0x7fff_ffff, SO | OV | CA, None),
        ("subfze 3,4",     0,           0,           CA,      0,           CA,           None),
        ("subfze 3,4",     5,           0,           0,       0xffff_fffa, 0,            None),
        ("subfzeo 3,4",    0x8000_0000, 0,           CA,      0x8000_0000, SO | OV,      None),
        ("neg 3,4",        1,           0,           CA,      0xffff_ffff, CA,           None),
        ("nego. 3,4",      0x8000_0000, 0,           0,       0x8000_0000, SO | OV,      Some(9)),
        ("mullw 3,4,5",    0xffff_fffe, 3,           0,       0xffff_fffa, 0,            None),
        ("mullwo 3,4,5",   0xffff_ffff, 0xffff_ffff, SO | OV, 1,           SO,           None),
        ("mullwo. 3,4,5",  0x1_0000,    0x1_0000,    0,       0,           SO | OV,      Some(3)),
        ("mulhw 3,4,5",    0xffff_ffff, 1,           0,       0xffff_ffff, 0,            None),
        ("mulhw 3,4,5",    0x8000_0000, 0x8000_0000, 0,       0x4000_0000, 0,            None),
        ("mulhwu 3,4,5",   0xffff_ffff, 0xffff_ffff, 0,       0xffff_fffe, 0,            None),
        ("mulhwu. 3,4,5",  0x8000_0000, 2,           0,       1,           0,            Some(4)),
        ("divw 3,4,5",     0xffff_fff9, 2,           0,       0xffff_fffd, 0,            None),
        ("divwo. 3,4,5",   0xffff_fff9, 7,           SO | OV, 0xffff_ffff, SO,           Some(9)),
        ("divwu 3,4,5",    0xffff_fff9, 2,           0,       0x7fff_fffc, 0,            None),
        ("mulli 3,4,-3",   5,           0,           0,       0xffff_fff1, 0,            None),
        ("subfic 3,4,5",   5,           0,           0,       0,           CA,           None),
        ("subfic 3,4,5",   6,           0,           CA,      0xffff_ffff, 0,            None),
        ("addic 3,4,-1",   1,           0,           0,       0,           CA,           None),
        ("addic 3,4,-1",   0,           0,           CA,      0xffff_ffff, 0,            None),
        ("addic. 3,4,0",   0,           0,           SO,      0,           SO,           Some(3)),
        ("addi 3,4,-1",    0,           0,           0,       0xffff_ffff, 0,            None),
        ("li 3,-1",        0,           0,           0,       0xffff_ffff, 0,            None),
        ("addis 3,4,-32768", 1,         0,           0,       0x8000_0001, 0,            None),
        ("lis 3,1",        0,           0,           0,       0x0001_0000, 0,            None),
    ]);
}

/// The manual leaves the quotient undefined here, so only XER is checked.
#[test]
fn impossible_division_sets_overflow() {
    let rows = [
        ("divwo 3,4,5", 7, 0),
        ("divwuo 3,4,5", 7, 0),
        ("divwo 3,4,5", 0x8000_0000, u32::MAX),
    ];
    let program = Program::assemble("division", rows.map(|row| row.0));
    let ram = program.load();
    let mut cpu = Cpu {
        pc: program.entry(),
        ..Cpu::default()
    };
    for (text, a, b) in rows {
        (cpu.gpr[4], cpu.gpr[5], cpu.xer) = (a, b, Xer::default());
        cpu.step(&ram).unwrap();
        assert_eq!(cpu.xer.bits(), SO | OV, "{text}");
    }
}

#[test]
#[rustfmt::skip]
fn logic_shifts_and_rotates() {
    const X: u32 = 0xf0f0_f0f0;
    const Y: u32 = 0xff00_ff00;
    run_table("logic", &[
        ("and 3,4,5",    X,           Y,  0,  0xf000_f000, 0,  None),
        ("andc 3,4,5",   X,           Y,  0,  0x00f0_00f0, 0,  None),
        ("or. 3,4,5",    X,           Y,  0,  0xfff0_fff0, 0,  Some(8)),
        ("orc 3,4,5",    X,           Y,  0,  0xf0ff_f0ff, 0,  None),
        ("xor 3,4,5",    X,           Y,  0,  0x0ff0_0ff0, 0,  None),
        ("nor 3,4,5",    X,           Y,  0,  0x000f_000f, 0,  None),
        ("nand 3,4,5",   X,           Y,  0,  0x0fff_0fff, 0,  None),
        ("eqv 3,4,5",    X,           Y,  0,  0xf00f_f00f, 0,  None),
        ("ori 3,4,0x8000",   1,           0, 0, 0x0000_8001, 0, None),
        ("oris 3,4,0x8000",  1,           0, 0, 0x8000_0001, 0, None),
        ("xori 3,4,0xffff",  0x1_0001,    0, 0, 0x0001_fffe, 0, None),
        ("xoris 3,4,0xffff", 0x1_0001,    0, 0, 0xfffe_0001, 0, None),
        ("andi. 3,4,0x8000", 0xffff_ffff, 0, 0, 0x0000_8000, 0, Some(4)),
        ("andis. 3,4,0x8000", 0xffff_ffff, 0, 0, 0x8000_0000, 0, Some(8)),
        ("slw 3,4,5",    1,           31, 0,  0x8000_0000, 0,  None),
        ("slw. 3,4,5",   1,           32, 0,  0,           0,  Some(2)),
        ("slw 3,4,5",    1,           64, 0,  1,           0,  None),
        ("srw 3,4,5",    0xffff_ffff, 31, 0,  1,           0,  None),
        ("srw 3,4,5",    0xffff_ffff, 32, 0,  0,           0,  None),
        ("sraw 3,4,5",   0x8000_0000, 31, CA, 0xffff_ffff, 0,  None),
        ("sraw 3,4,5",   0x8000_0001, 1,  0,  0xc000_0000, CA, None),
        ("sraw 3,4,5",   0x8000_0000, 32, 0,  0xffff_ffff, CA, None),
        ("sraw 3,4,5",   0x7fff_ffff, 40, CA, 0,           0,  None),
        ("srawi. 3,4,4", 0xffff_fff0, 0,  0,  0xffff_ffff, 0,  Some(8)),
        ("srawi 3,4,0",  0x8000_0001, 0,  CA, 0x8000_0001, 0,  None),
        ("cntlzw 3,4",   0,           0,  0,  32,          0,  None),
        ("cntlzw 3,4",   1,           0,  0,  31,          0,  None),
        ("extsb 3,4",    0x1280,      0,  0,  0xffff_ff80, 0,  None),
        ("extsh. 3,4",   0x7fff_8000, 0,  0,  0xffff_8000, 0,  Some(8)),
        ("rlwinm 3,4,8,24,31", 0x1234_5678, 0,  0, 0x0000_0012, 0, None),
        ("rlwinm. 3,4,4,28,3", 0x1234_5678, 0,  0, 0x2000_0001, 0, Some(4)),
        ("rlwnm 3,4,5,0,31",   0x1234_5678, 36, 0, 0x2345_6781, 0, None),
        // Bits outside the mask keep r3's old value, 0xdead0003.
        ("rlwimi 3,4,8,16,23", 0x1234_5678, 0,  0, 0xdead_7803, 0, None),
    ]);
}

#[test]
fn comparisons() {
    let compare = |text, a, b, so, field: u32, result: u32| {
        Case::new(
            text,
            move |c| {
                (c.gpr[4], c.gpr[5], c.xer.so) = (a, b, so);
            },
            move |c| {
                let shift = 28 - 4 * field;
                c.cr = c.cr & !(0xf << shift) | result << shift;
            },
        )
    };
    let cases = vec![
        compare("cmpw 3,4,5", u32::MAX, 1, false, 3, 8),
        compare("cmplw 3,4,5", u32::MAX, 1, false, 3, 4),
        compare("cmpw 0,4,5", 9, 9, true, 0, 3),
        compare("cmpwi 7,4,-1", u32::MAX, 0, false, 7, 2),
        compare("cmplwi 6,4,0xffff", u32::MAX, 0, true, 6, 5),
    ];
    run_cases("comparisons", cases);
}

#[test]
fn condition_register() {
    // The last four digits are the results for (a, b) = 00, 01, 10, 11.
    let operations = [
        ("crand", [0, 0, 0, 1]),
        ("crandc", [0, 0, 1, 0]),
        ("creqv", [1, 0, 0, 1]),
        ("crnand", [1, 1, 1, 0]),
        ("crnor", [1, 0, 0, 0]),
        ("cror", [0, 1, 1, 1]),
        ("crorc", [1, 0, 1, 1]),
        ("crxor", [0, 1, 1, 0]),
    ];
    let mut cases = Vec::new();
    for (name, results) in operations {
        for (inputs, result) in (0u32..).zip(results) {
            // Bits 6 and 20 are the inputs; bit 31 starts as the wrong result.
            let cr = (inputs >> 1) << 25 | (inputs & 1) << 11;
            cases.push(Case::new(
                &format!("{name} 31,6,20"),
                move |c| c.cr = cr | (1 - result),
                move |c| c.cr = cr | result,
            ));
        }
    }
    cases.extend([
        Case::new("mcrf 2,5", |c| c.cr = 0x0000_0d00, |c| c.cr = 0x00d0_0d00),
        Case::new("mfcr 3", |_| {}, |c| c.gpr[3] = 0x1248_1248),
        Case::new(
            "mtcrf 0xa5,4",
            |c| (c.cr, c.gpr[4]) = (0x1111_1111, 0x9876_5432),
            |c| c.cr = 0x9171_1412,
        ),
        // mcrxr 4
        Case::new(
            ".long 0x7e000400",
            |c| c.xer = Xer::from_bits(SO | CA | 5),
            |c| (c.cr, c.xer) = (0x1248_a248, Xer::from_bits(5)),
        ),
    ]);
    run_cases("condition_register", cases);
}

#[test]
fn special_registers() {
    let cases = vec![
        Case::new("mtlr 4", |_| {}, |c| c.lr = c.gpr[4]),
        Case::new("mflr 3", |_| {}, |c| c.gpr[3] = c.lr),
        Case::new("mtctr 4", |_| {}, |c| c.ctr = c.gpr[4]),
        Case::new("mfctr 3", |_| {}, |c| c.gpr[3] = c.ctr),
        // Only the implemented bits of XER can be set.
        Case::new(
            "mtxer 4",
            |c| c.gpr[4] = u32::MAX,
            |c| c.xer = Xer::from_bits(SO | OV | CA | 0x7f),
        ),
        Case::new(
            "mfxer 3",
            |c| c.xer = Xer::from_bits(u32::MAX),
            |c| c.gpr[3] = 0xe000_007f,
        ),
    ];
    run_cases("special_registers", cases);
}

#[test]
fn branches() {
    let eq = |c: &mut Cpu| c.cr = 0x2000_0000;
    let cases = vec![
        Case::new("b .+0x100", |_| {}, |c| c.pc = 0x100),
        Case::new("bl .-8", |_| {}, |c| (c.pc, c.lr) = (0xffff_fff8, NEXT)),
        Case::new("beq .+16", eq, |c| c.pc = 16),
        Case::new("bne .+16", eq, |_| {}),
        // The link register changes even if the branch is not taken.
        Case::new("bnel .+16", eq, |c| c.lr = NEXT),
        Case::new(
            "bdnz .-4",
            |c| c.ctr = 2,
            |c| (c.pc, c.ctr) = (0xffff_fffc, 1),
        ),
        Case::new("bdnz .-4", |c| c.ctr = 1, |c| c.ctr = 0),
        Case::new("bdnz .+8", |c| c.ctr = 0, |c| (c.pc, c.ctr) = (8, u32::MAX)),
        Case::new("bdz .+8", |c| c.ctr = 1, |c| (c.pc, c.ctr) = (8, 0)),
        // Decrement, and branch if CTR is not 0 and EQ is set.
        Case::new(
            "bc 8,2,.+8",
            |c| (c.ctr, c.cr) = (2, 0x2000_0000),
            |c| (c.pc, c.ctr) = (8, 1),
        ),
        Case::new("bc 8,2,.+8", |c| (c.ctr, c.cr) = (2, 0), |c| c.ctr = 1),
    ];
    run_cases("branches", cases);
}

#[test]
fn branches_to_absolute_addresses() {
    let lines = [
        "ba 0x100",
        "bla 0x100",
        "blr",
        "blrl",
        "bctr",
        "bctrl",
        "beqlr",
    ];
    let program = Program::assemble("absolute", lines);
    let ram = program.load();
    let run = |n: u32, cr: u32| {
        let mut cpu = Cpu {
            pc: program.entry() + 4 * n,
            lr: 0x203, // the low two bits must be ignored
            ctr: 0x303,
            cr,
            ..Cpu::default()
        };
        cpu.step(&ram).unwrap();
        let linked = cpu.lr == program.entry() + 4 * n + 4;
        assert!(linked || cpu.lr == 0x203);
        assert_eq!(cpu.ctr, 0x303);
        (cpu.pc, linked)
    };
    assert_eq!(run(0, 0), (0x100, false));
    assert_eq!(run(1, 0), (0x100, true));
    assert_eq!(run(2, 0), (0x200, false));
    assert_eq!(run(3, 0), (0x200, true));
    assert_eq!(run(4, 0), (0x300, false));
    assert_eq!(run(5, 0), (0x300, true));
    assert_eq!(run(6, 0x2000_0000), (0x200, false));
    assert_eq!(run(6, 0), (program.entry() + 28, false));
}

#[test]
fn exceptions() {
    let registers = |a, b| move |c: &mut Cpu| (c.gpr[4], c.gpr[5]) = (a, b);
    let quiet = |text, a, b| Case::new(text, registers(a, b), |_| {});
    let traps = |text, a, b| Case::raises(text, registers(a, b), TRAP);
    let illegal = |text| Case::raises(text, |_| {}, ILLEGAL);
    let end = support::RAM_BYTES as u32;
    let cases = vec![
        Case::raises("sc", |_| {}, Exception::SystemCall),
        traps("trap", 0, 0),
        traps("tw 16,4,5", u32::MAX, 1), // signed less than
        quiet("tw 16,4,5", 1, u32::MAX),
        traps("tw 8,4,5", 1, u32::MAX), // signed greater than
        quiet("tw 8,4,5", u32::MAX, 1),
        traps("tw 4,4,5", 6, 6), // equal
        quiet("tw 4,4,5", 6, 7),
        traps("tw 2,4,5", 1, u32::MAX), // unsigned less than
        quiet("tw 2,4,5", u32::MAX, 1),
        traps("tw 1,4,5", u32::MAX, 1), // unsigned greater than
        quiet("tw 1,4,5", 1, u32::MAX),
        traps("twi 4,4,-1", u32::MAX, 0),
        quiet("twi 4,4,-1", 0xffff, 0),
        illegal(".long 0"),
        illegal(".long 0x84630004"), // lwzu 3,4(3)
        illegal(".long 0x94600004"), // stwu 3,4(0)
        illegal(".long 0x7c60212c"), // stwcx. without its record bit
        illegal(".long 0x4c000420"), // bcctr that decrements CTR
        Case::raises(
            "lwarx 3,0,4",
            registers(2, 0),
            Exception::Alignment { address: 2 },
        ),
        Case::raises(
            "stwcx. 3,0,4",
            registers(2, 0),
            Exception::Alignment { address: 2 },
        ),
        Case::raises(
            "lmw 30,1(4)",
            registers(0, 0),
            Exception::Alignment { address: 1 },
        ),
        Case::raises(
            "stmw 30,1(4)",
            registers(0, 0),
            Exception::Alignment { address: 1 },
        ),
        // Accesses that run off the end of memory change no register.
        Case::raises(
            "lwzu 3,8(4)",
            registers(end, 0),
            Exception::MachineCheck { address: end + 8 },
        ),
        Case::raises(
            "lmw 30,-4(4)",
            registers(end, 0),
            Exception::MachineCheck { address: end },
        ),
        Case::raises(
            "lwz 3,-2(4)",
            registers(end, 0),
            Exception::MachineCheck { address: end },
        ),
    ];
    run_cases("exceptions", cases);
}

/// Puts known bytes at `DATA`, then loads from there.
#[test]
fn loads() {
    let bytes = [0x81, 0x82, 0x83, 0x84, 0x05, 0x06, 0x87, 0x88];
    let program = Program::assemble("loads", LOADS.map(|load| load.0));
    let ram = program.load();
    ram.load(DATA, &bytes).unwrap();
    for (n, (text, expected, updated)) in (0u32..).zip(LOADS) {
        let mut cpu = Cpu {
            pc: program.entry() + 4 * n,
            ..Cpu::default()
        };
        (cpu.gpr[4], cpu.gpr[5]) = (DATA, 1);
        cpu.step(&ram).unwrap();
        assert_eq!(cpu.gpr[3], expected, "{text}: {:#x}", cpu.gpr[3]);
        assert_eq!(cpu.gpr[4], DATA + updated, "{text}");
    }
}

/// Text, r3 afterwards, and how far r4 moved from `DATA`.
const LOADS: [(&str, u32, u32); 18] = [
    ("lwz 3,0(4)", 0x8182_8384, 0),
    ("lwz 3,1(4)", 0x8283_8405, 0),
    ("lwzu 3,4(4)", 0x0506_8788, 4),
    ("lwzx 3,4,5", 0x8283_8405, 0),
    ("lwzux 3,4,5", 0x8283_8405, 1),
    ("lbz 3,1(4)", 0x82, 0),
    ("lbzu 3,2(4)", 0x83, 2),
    ("lbzx 3,4,5", 0x82, 0),
    ("lbzux 3,4,5", 0x82, 1),
    ("lhz 3,6(4)", 0x8788, 0),
    ("lhzu 3,2(4)", 0x8384, 2),
    ("lhzx 3,4,5", 0x8283, 0),
    ("lhzux 3,4,5", 0x8283, 1),
    ("lha 3,2(4)", 0xffff_8384, 0),
    ("lhau 3,4(4)", 0x0506, 4),
    ("lhax 3,4,5", 0xffff_8283, 0),
    ("lwbrx 3,0,4", 0x8483_8281, 0),
    ("lhbrx 3,0,4", 0x8281, 0),
];

/// Every store writes to its own 16 bytes, which start as 0xee.
#[test]
fn stores() {
    // Text, how far r4 moves, and the first eight bytes afterwards.
    let stores: [(&str, u32, u64); 16] = [
        ("stw 3,0(4)", 0, 0x1122_3344_eeee_eeee),
        ("stw 3,1(4)", 0, 0xee11_2233_44ee_eeee),
        ("stwu 3,4(4)", 4, 0xeeee_eeee_1122_3344),
        ("stwx 3,4,5", 0, 0xee11_2233_44ee_eeee),
        ("stwux 3,4,5", 1, 0xee11_2233_44ee_eeee),
        ("stb 3,2(4)", 0, 0xeeee_44ee_eeee_eeee),
        ("stbu 3,2(4)", 2, 0xeeee_44ee_eeee_eeee),
        ("stbx 3,4,5", 0, 0xee44_eeee_eeee_eeee),
        ("stbux 3,4,5", 1, 0xee44_eeee_eeee_eeee),
        ("sth 3,2(4)", 0, 0xeeee_3344_eeee_eeee),
        ("sthu 3,2(4)", 2, 0xeeee_3344_eeee_eeee),
        ("sthx 3,4,5", 0, 0xee33_44ee_eeee_eeee),
        ("sthux 3,4,5", 1, 0xee33_44ee_eeee_eeee),
        ("stwbrx 3,0,4", 0, 0x4433_2211_eeee_eeee),
        ("sthbrx 3,0,4", 0, 0x4433_eeee_eeee_eeee),
        ("dcbz 5,4", 0, 0),
    ];
    let program = Program::assemble("stores", stores.map(|store| store.0));
    let ram = program.load();
    for (n, (text, moved, expected)) in (0u32..).zip(stores) {
        let address = DATA + 64 * n;
        ram.load(address, &[0xee; 40]).unwrap();
        let mut cpu = Cpu {
            pc: program.entry() + 4 * n,
            ..Cpu::default()
        };
        (cpu.gpr[3], cpu.gpr[4], cpu.gpr[5]) = (0x1122_3344, address, 1);
        cpu.step(&ram).unwrap();
        let word = |offset| u64::from(ram.read_u32(address + offset).unwrap());
        let got = word(0) << 32 | word(4);
        assert_eq!(got, expected, "{text}: {got:#x}");
        assert_eq!(cpu.gpr[4], address + moved, "{text}");
        // dcbz clears exactly 32 bytes.
        let last = if text.starts_with("dcbz") {
            0
        } else {
            0xeeee_eeee
        };
        assert_eq!((word(28), word(32)), (last, 0xeeee_eeee), "{text}");
    }
}

#[test]
fn multiple_and_string_accesses() {
    let cases = vec![
        Case::new("stmw 29,0(4)", |c| c.gpr[4] = DATA, |_| {}),
        Case::new(
            "lmw 30,4(4)",
            |c| c.gpr[4] = DATA,
            |c| (c.gpr[30], c.gpr[31]) = (0xdead_001e, 0xdead_001f),
        ),
        // Six bytes: a full register, then two bytes and zeros.
        Case::new(
            "lswi 31,4,6",
            |c| c.gpr[4] = DATA + 1,
            |c| (c.gpr[31], c.gpr[0]) = (0xad00_1dde, 0xad00_0000),
        ),
        Case::new(
            "stswi 31,4,5",
            |c| {
                c.gpr[4] = DATA + 0x41;
                (c.gpr[31], c.gpr[0]) = (0x0102_0304, 0x0506_0708);
            },
            |_| {},
        ),
        // lswx 7,4,5
        Case::new(
            ".long 0x7ce42c2a",
            |c| (c.gpr[4], c.gpr[5], c.xer.count) = (DATA, 0x40, 7),
            |c| (c.gpr[7], c.gpr[8]) = (0x0001_0203, 0x0405_0000),
        ),
        // lswx 7,4,5
        Case::new(
            ".long 0x7ce42c2a",
            |c| (c.gpr[4], c.gpr[5], c.xer.count) = (DATA, 0x40, 0),
            |_| {},
        ),
        // stswx 7,4,5
        Case::new(
            ".long 0x7ce42d2a",
            |c| {
                (c.gpr[4], c.gpr[5], c.xer.count) = (DATA, 0x80, 3);
                c.gpr[7] = 0xa1a2_a3a4;
            },
            |_| {},
        ),
    ];
    let ram = run_cases("multiple", cases);
    assert_eq!(ram.read_u32(DATA + 0x80), Ok(0xa1a2_a300));
}

#[test]
fn reservations() {
    let held = |value| Reservation {
        address: DATA,
        value,
        version: 0,
    };
    let ready = move |c: &mut Cpu| {
        c.gpr[4] = DATA;
        c.reservation = held(0);
    };
    let finish = |eq: u32| {
        move |c: &mut Cpu| {
            c.cr = c.cr & 0x0fff_ffff | eq << 29;
            c.reservation = Reservation::NONE;
        }
    };
    let cases = vec![
        Case::new(
            "lwarx 3,0,4",
            |c| c.gpr[4] = DATA,
            move |c| (c.gpr[3], c.reservation) = (0, held(0)),
        ),
        Case::new("stwcx. 4,0,4", ready, finish(1)),
        // The word is no longer 0.
        Case::new("stwcx. 5,0,4", ready, finish(0)),
        Case::new("stwcx. 5,0,4", |c| c.gpr[4] = DATA, finish(0)),
        // Reserved another address.
        Case::new(
            "stwcx. 5,0,4",
            move |c| {
                c.gpr[4] = DATA + 4;
                c.reservation = held(DATA);
            },
            finish(0),
        ),
    ];
    let ram = run_cases("reservations", cases);
    assert_eq!(ram.read_u32(DATA), Ok(DATA));
    assert_eq!(ram.read_u32(DATA + 4), Ok(0));
}

#[test]
fn barriers_and_cache_hints_change_no_registers() {
    let instructions = [
        "sync",
        "eieio",
        "isync",
        "dcbf 0,4",
        "dcbst 0,4",
        "dcbt 0,4",
        "dcbtst 0,4",
        "icbi 0,4",
    ];
    let quiet = |text: &str| Case::new(text, |c| c.gpr[4] = DATA, |_| {});
    run_cases("barriers", instructions.map(quiet).into());
}
