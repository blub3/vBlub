//! Supervisor registers, exceptions and interrupts.

mod support;

use support::{Case, Program, patterned_cpu, run_cases};
use vblub_ppc::{
    Checkstop, Cpu, Exception, PVR_7400, PVR_7455, ProgramCause, Ram, fpscr, hid0, msr,
};

const PRIVILEGED: Exception = Exception::Program(ProgramCause::Privileged);
const ILLEGAL: Exception = Exception::Program(ProgramCause::Illegal);

#[test]
fn special_registers_can_be_written_and_read() {
    // Every supervisor register that keeps a full 32-bit value
    let numbers = [18, 19, 22, 25, 26, 27, 256, 282]
        .into_iter()
        .chain(272..=279)
        .chain(528..=543)
        .chain(560..=575)
        .chain([944, 945, 946, 951, 952, 953, 954, 955, 956, 957, 958, 959])
        .chain([980, 981, 982, 983, 984])
        .chain([1009, 1010, 1011, 1012, 1013, 1015, 1016, 1019, 1023]);
    let numbers: Vec<u32> = numbers.collect();
    let lines: Vec<String> = numbers
        .iter()
        .map(|n| format!("mtspr {n}, 4"))
        .chain(numbers.iter().map(|n| format!("mfspr 3, {n}")))
        .collect();
    let program = Program::assemble("spr_all", lines.iter().map(String::as_str));
    let ram = program.load();
    let mut cpu = Cpu {
        pc: program.entry(),
        ..Cpu::default()
    };
    // All are written before the first is read, so no two share their storage.
    let value = |number: u32| 0x0100_0000 + number;
    for &number in &numbers {
        cpu.gpr[4] = value(number);
        cpu.step(&ram).unwrap();
    }
    for &number in &numbers {
        cpu.step(&ram).unwrap();
        assert_eq!(cpu.gpr[3], value(number), "SPR {number}");
    }
}

#[test]
fn system_registers() {
    let cases = vec![
        Case::new("mfmsr 3", |_| {}, |c| c.gpr[3] = msr::FP),
        // Reserved bits do not stick.
        Case::new("mtmsr 4", |c| c.gpr[4] = u32::MAX, |c| c.msr = 0x0205_ff77),
        Case::new("mtsr 5, 4", |_| {}, |c| c.sr[5] = c.gpr[4]),
        Case::new("mfsr 3, 5", |c| c.sr[5] = 77, |c| c.gpr[3] = 77),
        Case::new(
            "mtsrin 4, 5",
            |c| c.gpr[5] = 0xafff_ffff,
            |c| c.sr[10] = c.gpr[4],
        ),
        Case::new(
            "mfsrin 3, 5",
            |c| (c.gpr[5], c.sr[15]) = (0xf000_0000, 88),
            |c| c.gpr[3] = 88,
        ),
        Case::new(
            "mfspr 3, 287",
            |c| c.pvr = 0x8003_0102,
            |c| c.gpr[3] = c.pvr,
        ),
        // Invalidating the caches is finished at once.
        Case::new(
            "mtspr 1008, 4",
            |c| c.gpr[4] = 0x8000_cc00,
            |c| c.hid0 = 0x8000_c000,
        ),
        Case::new(
            ".long 0x7c6c42e6",
            |c| c.time_base = 0x1_0000_0002,
            |c| c.gpr[3] = 2,
        ),
        Case::new(
            ".long 0x7c6d42e6",
            |c| c.time_base = 0x1_0000_0002,
            |c| c.gpr[3] = 1,
        ),
        // A 7400 makes no difference between mftb and mfspr, a 7455 does.
        Case::new(
            "mfspr 3, 268",
            |c| (c.pvr, c.time_base, c.msr) = (PVR_7400, 0x1_0000_0002, msr::PR),
            |c| c.gpr[3] = 2,
        ),
        Case::new(
            "mfspr 3, 269",
            |c| (c.pvr, c.time_base, c.msr) = (PVR_7400, 0x1_0000_0002, msr::PR),
            |c| c.gpr[3] = 1,
        ),
        Case::raises("mfspr 3, 268", |c| c.pvr = PVR_7455, ILLEGAL),
        Case::raises("mfspr 3, 269", |c| c.pvr = PVR_7455, ILLEGAL),
        Case::raises("mfspr 3, 284", |c| c.pvr = PVR_7400, ILLEGAL),
        Case::new(
            "mtspr 284, 4",
            |c| (c.gpr[4], c.time_base) = (9, 0x1_0000_0002),
            |c| c.time_base = 0x1_0000_0009,
        ),
        Case::new(
            "mtspr 285, 4",
            |c| (c.gpr[4], c.time_base) = (9, 0x1_0000_0002),
            |c| c.time_base = 0x9_0000_0002,
        ),
        // Setting the decrementer's sign requests its interrupt.
        Case::new(
            "mtspr 22, 4",
            |c| c.gpr[4] = u32::MAX,
            |c| (c.decrementer, c.decrementer_pending) = (u32::MAX, true),
        ),
        // The thermometer always says: finished, cooler than the limit.
        Case::new("mfspr 3, 1020", |_| {}, |c| c.gpr[3] = 1 << 30),
        Case::new("mfspr 3, 1021", |_| {}, |c| c.gpr[3] = 1 << 30),
        Case::new("mfspr 3, 1022", |c| c.gpr[3] = 5, |c| c.gpr[3] = 0),
        Case::new("mtspr 1020, 4", |c| c.gpr[4] = u32::MAX, |_| {}),
        Case::new("mtspr 1021, 4", |c| c.gpr[4] = u32::MAX, |_| {}),
        Case::new("mtspr 1022, 4", |c| c.gpr[4] = u32::MAX, |_| {}),
        Case::raises("mfspr 3, 1000", |_| {}, ILLEGAL),
        // The PVR is read-only.
        Case::raises("mtspr 287, 4", |_| {}, ILLEGAL),
    ];
    run_cases("system_registers", cases);
}

#[test]
fn user_mode_is_restricted() {
    let user = |c: &mut Cpu| c.msr |= msr::PR;
    let refused = [
        "mfmsr 3",
        "mtmsr 3",
        "rfi",
        "mtsr 1, 3",
        "mfsr 3, 1",
        "mtsrin 3, 3",
        "mfsrin 3, 3",
        "tlbie 3",
        "tlbsync",
        "dcbi 0, 3",
        "mfspr 3, 26",
        "mtspr 26, 3",
        "mfspr 3, 1008",
        "mtspr 284, 3",
        "mfspr 3, 1020",
        "mfspr 3, 1021",
        "mfspr 3, 1022",
        "mtspr 1020, 3",
        "mtspr 1021, 3",
        "mtspr 1022, 3",
    ];
    let mut cases: Vec<_> = refused
        .into_iter()
        .map(|text| Case::raises(text, user, PRIVILEGED))
        .collect();
    let allowed = |text| Case::new(text, user, |c| c.gpr[3] = 0);
    cases.extend(["mfspr 3, 256", ".long 0x7c6c42e6", "mfspr 3, 937"].map(allowed));
    // The user copies of the performance registers cannot be written.
    cases.push(Case::raises("mtspr 937, 3", user, ILLEGAL));
    run_cases("user_mode", cases);
}

/// Runs one instruction with `run_instruction` and returns the state after it
/// and the instruction's address.
fn run(text: &str, prepare: impl FnOnce(&mut Cpu)) -> (Cpu, u32) {
    let name: String = text.chars().filter(char::is_ascii_alphanumeric).collect();
    let program = Program::assemble(&format!("run_{name}"), [text]);
    let mut cpu = patterned_cpu();
    cpu.pc = program.entry();
    prepare(&mut cpu);
    cpu.run_instruction(&program.load()).unwrap();
    (cpu, program.entry())
}

/// Vector, SRR0 relative to the instruction, and the cause bits in SRR1.
fn entry_state((cpu, address): &(Cpu, u32), before: u32) -> (u32, u32, u32) {
    let cause = cpu.srr1 ^ before & 0x87c0_ffff;
    (cpu.pc, cpu.srr0.wrapping_sub(*address), cause)
}

#[test]
fn exceptions_enter_their_handlers() {
    let cause = |text, prepare: fn(&mut Cpu)| {
        let mut before = patterned_cpu();
        prepare(&mut before);
        entry_state(&run(text, prepare), before.msr)
    };
    assert_eq!(cause("sc", |_| {}), (0xc00, 4, 0));
    assert_eq!(cause("trap", |_| {}), (0x700, 0, 1 << 17));
    assert_eq!(cause("mtsdr1 3", |c| c.msr |= msr::PR), (0x700, 0, 1 << 18));
    assert_eq!(cause(".long 0", |_| {}), (0x700, 0, 1 << 19));
    assert_eq!(cause("fadd 1,2,3", |c| c.msr = 0), (0x800, 0, 0));
    assert_eq!(cause("lfs 1,0(0)", |c| c.msr = 0), (0x800, 0, 0));
    assert_eq!(cause("stfiwx 1,0,3", |c| c.msr = 0), (0x800, 0, 0));
    assert_eq!(cause("vaddubm 1,2,3", |_| {}), (0xf20, 0, 0));
    let invalid_operation = |c: &mut Cpu| {
        (c.fpr[2], c.fpscr) = (1 | 0x7ff << 52, fpscr::VE);
        c.msr |= msr::FE0 | msr::FE1;
    };
    assert_eq!(cause("fadd 3,2,4", invalid_operation), (0x700, 0, 1 << 20));
    // Without FE0 and FE1 only FPSCR shows it.
    let ignored = |c: &mut Cpu| (c.fpr[2], c.fpscr) = (1 | 0x7ff << 52, fpscr::VE);
    let (cpu, address) = run("fadd 5,2,4", ignored);
    assert_eq!(cpu.pc, address + 4);
}

#[test]
fn entering_a_handler_changes_the_machine_state() {
    let all = 0x0205_ff72 & !msr::POW & !msr::ILE & !msr::IP & !msr::SE & !msr::BE;
    let real = all & !(msr::IR | msr::DR); // the test has no page tables
    let (cpu, _) = run("sc", |c| c.msr = real);
    assert_eq!((cpu.msr, cpu.srr1), (msr::ME, real));
    // IP moves the handlers into the ROM's address range.
    let (cpu, _) = run("sc", |c| c.msr = msr::IP);
    assert_eq!((cpu.pc, cpu.msr), (0xfff0_0c00, msr::IP));
    let (cpu, address) = run("sc", |c| c.msr = msr::ILE);
    assert_eq!((cpu.pc, cpu.msr), (0xc00, msr::ILE | msr::LE));
    assert_eq!(cpu.srr0, address + 4);
}

#[test]
fn rfi_returns_to_the_interrupted_program() {
    let (cpu, _) = run("rfi", |c| {
        (c.srr0, c.srr1) = (0x2003, 0x1234_d032);
        c.msr = msr::ILE | msr::ME | msr::VEC;
    });
    // VEC is one of the restored bits. Of SRR1's upper half only the bits that
    // belong to the MSR return.
    assert_eq!(cpu.pc, 0x2000);
    assert_eq!(cpu.msr, msr::ILE | msr::VEC | 0xd032);
}

#[test]
fn alignment_exceptions_describe_the_instruction() {
    // DSISR bits 15-21 as the PEM lists them: two bits, one bit, four bits.
    // Then rD (3) and rA (4).
    let registers = 3 << 5 | 4;
    for (text, operation) in [
        ("lwarx 3,4,5", 0b0000000),
        ("lmw 3,0(4)", 0b0000111),
        ("stmw 3,0(4)", 0b0010111),
        ("lfd 3,0(4)", 0b0001001),
        ("stfd 3,0(4)", 0b0001011),
        ("lfsux 3,4,5", 0b1111000),
        ("stfiwx 3,4,5", 0b1101111),
    ] {
        let (cpu, address) = run(text, |c| (c.gpr[4], c.gpr[5]) = (0x8_0001, 0));
        assert_eq!(
            (cpu.pc, cpu.srr0, cpu.dar),
            (0x600, address, 0x8_0001),
            "{text}"
        );
        assert_eq!(
            cpu.dsisr,
            operation << 10 | registers,
            "{text}: {:#x}",
            cpu.dsisr
        );
    }
}

#[test]
fn interrupts_wait_for_permission() {
    let both = |c: &mut Cpu| (c.external_interrupt, c.decrementer_pending) = (true, true);
    let (cpu, address) = run("nop", both);
    assert_eq!(cpu.pc, address + 4);

    let (mut cpu, address) = run("nop", |c| {
        both(c);
        c.msr |= msr::EE;
    });
    // The device comes first, and its request stays until the machine drops it.
    assert_eq!(
        (cpu.pc, cpu.srr0, cpu.srr1),
        (0x500, address, msr::EE | msr::FP)
    );
    assert!(cpu.external_interrupt && cpu.decrementer_pending);
    cpu.external_interrupt = false;
    cpu.msr |= msr::EE;
    cpu.run_instruction(&Ram::new(0x1000)).unwrap();
    assert_eq!((cpu.pc, cpu.srr0), (0x900, 0x500));
    assert!(!cpu.decrementer_pending);
}

#[test]
fn decrementer_interrupts_when_it_passes_zero() {
    let mut cpu = Cpu {
        decrementer: 10,
        time_base: 0xffff_ffff,
        ..Cpu::default()
    };
    cpu.advance_time(10);
    assert_eq!((cpu.decrementer, cpu.decrementer_pending), (0, false));
    cpu.advance_time(1);
    assert_eq!((cpu.decrementer, cpu.decrementer_pending), (u32::MAX, true));
    assert_eq!(cpu.time_base, 0x1_0000_000a);
    cpu.decrementer_pending = false;
    cpu.advance_time(1000);
    assert!(!cpu.decrementer_pending);
}

#[test]
fn napping_ends_with_an_interrupt() {
    let (mut cpu, address) = run("mtmsr 3", |c| {
        c.gpr[3] = msr::POW | msr::EE;
        c.hid0 = hid0::NAP;
    });
    assert!(cpu.is_napping());
    let ram = Ram::new(0x1000);
    cpu.run_instruction(&ram).unwrap();
    assert_eq!(cpu.pc, address + 4);
    cpu.decrementer_pending = true;
    cpu.run_instruction(&ram).unwrap();
    assert_eq!((cpu.pc, cpu.srr0), (0x900, address + 4));
    assert!(!cpu.is_napping());
}

#[test]
fn tracing_stops_after_instructions_and_branches() {
    let (cpu, address) = run("li 3,7", |c| c.msr |= msr::SE);
    assert_eq!((cpu.pc, cpu.srr0, cpu.gpr[3]), (0xd00, address + 4, 7));
    let (cpu, address) = run("b .+64", |c| c.msr |= msr::BE);
    assert_eq!((cpu.pc, cpu.srr0), (0xd00, address + 64));
    let (cpu, address) = run("li 4,7", |c| c.msr |= msr::BE);
    assert_eq!(cpu.pc, address + 4);
}

#[test]
fn machine_check_without_permission_stops_the_processor() {
    let program = Program::assemble("checkstop", ["lwz 3,0(4)"]);
    let ram = program.load();
    let mut cpu = Cpu {
        pc: program.entry(),
        ..Cpu::default()
    };
    cpu.gpr[4] = 0x8000_0000;
    let address = 0x8000_0000;
    assert_eq!(cpu.run_instruction(&ram), Err(Checkstop { address }));
    cpu.msr = msr::ME;
    cpu.run_instruction(&ram).unwrap();
    assert_eq!((cpu.pc, cpu.srr0), (0x200, program.entry()));
    assert_eq!((cpu.msr, cpu.srr1), (0, msr::ME | 1 << 18));
}
