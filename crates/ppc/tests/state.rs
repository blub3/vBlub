//! A restored processor continues like the one that was saved.

mod support;

use support::Program;
use vblub_ppc::{Bus, Cpu, OTHER_SPRS, Ram, Reservation, Xer, hid0, msr};
use vblub_state::testing;

const RFI: u32 = 0x4c00_0064;
/// Where the program keeps its data
const DATA: u32 = 0x2000;

/// Every field has a value of its own.
fn unusual_cpu() -> Cpu {
    Cpu {
        pc: 0x100,
        gpr: std::array::from_fn(|n| 0x7fff_ff00 + n as u32),
        cr: 0x1248_1248,
        xer: Xer::from_bits(Xer::SO | Xer::CA | 77),
        lr: 1,
        ctr: 2,
        fpr: std::array::from_fn(|n| (1.5 + n as f64).to_bits()),
        fpscr: 3,
        vr: std::array::from_fn(|n| 0x7fff_fff0_0123 << 64 | n as u128),
        vscr: 1 << 16,
        reservation: Reservation {
            address: DATA,
            value: 5,
            version: 0,
        },
        msr: msr::EE | msr::FP | msr::VEC,
        srr0: 6,
        srr1: 7,
        dar: 8,
        dsisr: 9,
        sprg: std::array::from_fn(|n| 10 + n as u32),
        sr: std::array::from_fn(|n| 20 + n as u32),
        ibat: std::array::from_fn(|n| [40 + n as u32, 50 + n as u32]),
        dbat: std::array::from_fn(|n| [60 + n as u32, 70 + n as u32]),
        sdr1: 0x8_0000,
        time_base: 0x1_ffff_fff0,
        decrementer: 9,
        decrementer_pending: true,
        external_interrupt: true,
        pvr: 81,
        pir: 82,
        hid0: hid0::NAP,
        other_sprs: std::array::from_fn::<_, { OTHER_SPRS.len() }, _>(|n| 90 + n as u32),
        ..Cpu::default()
    }
}

#[test]
fn every_register_comes_back() {
    let mut copy = Cpu::new(0);
    testing::transfer(&unusual_cpu(), &mut copy);
    assert_eq!(copy, unusual_cpu());
    testing::transfer(&Cpu::new(1), &mut copy);
    assert_eq!(copy, Cpu::new(1));
}

#[test]
fn damaged_data_do_not_cause_panics() {
    let ram = Ram::new(0x4000);
    testing::damage(&unusual_cpu(), Cpu::default, |cpu| {
        for _ in 0..3 {
            if cpu.run_instruction(&ram).is_err() {
                break;
            }
            cpu.advance_time(1);
        }
    });
}

fn data(ram: &Ram) -> [u32; 8] {
    std::array::from_fn(|n| ram.read_u32(DATA + 4 * n as u32).unwrap())
}

/// Runs one instruction as the machine does, with an interrupt now and then.
fn run(cpu: &mut Cpu, ram: &Ram, step: u32) {
    cpu.external_interrupt = step % 37 > 34;
    cpu.run_instruction(ram).unwrap();
    cpu.advance_time(1);
}

#[test]
fn a_program_continues_from_every_instruction() {
    let program = Program::assemble(
        "state_program",
        [
            "addi 3, 3, 1",
            "addco. 4, 4, 3",
            "adde 5, 5, 4",
            "mulhwu 6, 4, 5",
            "lwarx 7, 0, 31",
            "add 7, 7, 6",
            "stwcx. 7, 0, 31",
            "mfcr 8",
            "fadd 1, 1, 2",
            "fdiv 3, 1, 2",
            "mffs 4",
            "lvx 1, 0, 30",
            "vaddsws 2, 1, 2",
            "mfvscr 3",
            "stvx 2, 0, 30",
            "mtspr 274, 4",
            "mfspr 9, 22",
            "mtctr 9",
            "li 10, 7",
            "mtspr 22, 10", // the decrementer
            "b _start",
        ],
    );
    let load = || {
        let ram = program.load();
        // The handlers only return.
        for vector in [0x500, 0x900] {
            ram.write_u32(vector, RFI).unwrap();
        }
        ram
    };
    let ram = load();
    let mut cpu = Cpu {
        pc: program.entry(),
        hid0: 0,
        decrementer_pending: false,
        fpscr: 0,
        ..unusual_cpu()
    };
    (cpu.gpr[30], cpu.gpr[31]) = (DATA + 16, DATA);

    const SAVED: u32 = 150;
    const LATER: u32 = 100;
    let mut copies = Vec::new();
    let mut original = Vec::new();
    let mut interrupted = 0;
    for step in 0..SAVED + LATER {
        original.push((cpu.clone(), data(&ram)));
        if step < SAVED {
            let mut copy = Cpu::new(0);
            testing::transfer(&cpu, &mut copy);
            copies.push(copy);
        }
        run(&mut cpu, &ram, step);
        interrupted += u32::from(cpu.pc == 0x504 || cpu.pc < 0x1000);
    }
    assert!(interrupted > 5);
    for (first, mut copy) in (0..).zip(copies) {
        let ram = load();
        for (address, word) in (DATA..).step_by(4).zip(original[first as usize].1) {
            ram.write_u32(address, word).unwrap();
        }
        for step in first..first + LATER {
            let (cpu, data_then) = &original[step as usize];
            assert_eq!((&copy, data(&ram)), (cpu, *data_then), "{first}, {step}");
            run(&mut copy, &ram, step);
        }
    }
}

#[test]
fn a_napping_processor_wakes_up_later() {
    let ram = Ram::new(0x1000);
    ram.write_u32(0x900, RFI).unwrap();
    let mut cpu = Cpu {
        msr: msr::POW | msr::EE,
        decrementer: 3,
        decrementer_pending: false,
        external_interrupt: false,
        ..unusual_cpu()
    };
    let mut copy = Cpu::new(0);
    testing::transfer(&cpu, &mut copy);
    for ticks in [1, 2, 1] {
        for cpu in [&mut cpu, &mut copy] {
            assert!(cpu.is_napping());
            cpu.run_instruction(&ram).unwrap();
            cpu.advance_time(ticks);
        }
        assert_eq!(cpu, copy);
    }
    for cpu in [&mut cpu, &mut copy] {
        cpu.run_instruction(&ram).unwrap();
        assert!(!cpu.is_napping());
    }
    assert_eq!(cpu, copy);
}

/// If only the original still had the page in its TLB, only the copy would
/// mark the page as referenced again.
#[test]
fn both_walk_the_page_table_again() {
    const LWZ_R3_0_R4: u32 = 0x8064_0000;
    const REFERENCED: u32 = 0x100;
    // Page 5 leads to page 6 (segment 0, group 5 of the table).
    const ENTRY: u32 = 0x8_0000 + 5 * 64;
    let load = || {
        let ram = Ram::new(1 << 20);
        ram.write_u32(0x100, LWZ_R3_0_R4).unwrap();
        ram.write_u32(0x104, LWZ_R3_0_R4).unwrap();
        ram.write_u32(0x6000, 0x1234_5678).unwrap();
        ram.write_u32(ENTRY, 1 << 31).unwrap();
        ram.write_u32(ENTRY + 4, 0x6000 | 2).unwrap();
        ram
    };
    let ram = load();
    let mut cpu = Cpu {
        pc: 0x100,
        msr: msr::DR,
        sdr1: 0x8_0000,
        ..Cpu::default()
    };
    cpu.gpr[4] = 0x5000;
    cpu.run_instruction(&ram).unwrap();
    assert_eq!(cpu.gpr[3], 0x1234_5678);
    assert_ne!(ram.read_u32(ENTRY + 4).unwrap() & REFERENCED, 0);
    ram.write_u32(ENTRY + 4, 0x6000 | 2).unwrap();

    let mut copy = Cpu::default();
    testing::transfer(&cpu, &mut copy);
    for (cpu, ram) in [(&mut cpu, ram), (&mut copy, load())] {
        cpu.run_instruction(&ram).unwrap();
        assert_eq!(cpu.gpr[3], 0x1234_5678);
        assert_ne!(ram.read_u32(ENTRY + 4).unwrap() & REFERENCED, 0);
    }
    assert_eq!(cpu, copy);
}
