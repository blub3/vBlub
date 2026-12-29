//! Two processors that take turns.

#[path = "support/processors.rs"]
mod support;

use support::*;
use vblub_machine::Machine;
use vblub_ppc::{Bus, Cpu, hid0, msr};

/// Both processors, the time, and what they share
fn state(machine: &mut Machine) -> (Cpu, Cpu, u64, Vec<u32>) {
    let shared = (0..8).map(|n| read(machine, SHARED + 4 * n)).collect();
    let second = machine.second_cpu().unwrap().clone();
    (machine.cpu.clone(), second, machine.now(), shared)
}

/// Both add to one number, each time under a lock, and compare the time with
/// what the last one read. Parts of any length must not make a difference, and
/// neither must the translator.
#[test]
fn both_count_under_a_lock_and_time_never_goes_back() {
    const ROUNDS: u32 = 20_000;
    let code = [
        // The lock
        lwarx(5, 4),
        11 << 26 | 5 << 16, // cmpwi r5, 0
        branch_if(EQUAL, false, -2),
        stwcx(6, 4),
        branch_if(EQUAL, false, -4),
        ISYNC,
        lwz(7, 4, 4),
        addi(7, 7, 1),
        stw(7, 4, 4),
        // The time that the last one read
        mftb(8),
        lwz(9, 8, 4),
        extended(32, 0, 8, 9), // cmplw r8, r9
        branch_if(LESS, false, 2),
        addi(21, 21, 1),
        stw(8, 8, 4),
        SYNC,
        stw(0, 0, 4),
        bdnz(-17),
        HERE,
    ];
    let mut results = vec![];
    for (translate, parts) in [
        (false, vec![1_000_000]),
        (true, vec![1_000_000]),
        (true, vec![1, 3999, 17, 12_345, 4000, 803]),
    ] {
        let mut machine = machine(translate, &code);
        set(&mut machine, |_, cpu| {
            (cpu.gpr[4], cpu.gpr[6], cpu.ctr) = (SHARED, 1, ROUNDS);
        });
        start_second(&machine);
        let mut left = 5_000_000;
        for part in parts.iter().cycle() {
            let part = left.min(*part);
            machine.run(part, |_, _| {}).unwrap();
            left -= part;
            if left == 0 {
                break;
            }
        }
        let state = state(&mut machine);
        let (first, second, now, shared) = &state;
        assert_eq!(shared[..2], [0, 2 * ROUNDS]);
        assert_eq!((first.gpr[21], second.gpr[21]), (0, 0), "time went back");
        assert_eq!((first.pc, second.pc), (CODE + 72, CODE + 72));
        // 80 instructions per tick
        assert_eq!(*now, 5_000_000 / 80);
        assert_eq!((first.time_base, second.time_base), (*now, *now));
        results.push(state);
    }
    assert!(results[0] == results[1], "the translator is different");
    assert!(results[0] == results[2], "other parts, another result");
}

#[test]
fn second_processor_waits_for_its_reset() {
    for translate in [false, true] {
        let mut machine = machine(translate, &[addi(3, 3, 1), branch(-1)]);
        // Its turns pass as time.
        let (first, second) = (20_000, 0);
        let second_cpu = |machine: &mut Machine| machine.second_cpu().unwrap().gpr[3];
        machine.run(80_000, |_, _| {}).unwrap();
        assert_eq!(
            (machine.cpu.gpr[3], second_cpu(&mut machine)),
            (first, second)
        );
        assert_eq!(machine.now(), 1000);
        assert!(!machine.is_idle());

        start_second(&machine);
        machine.run(80_000, |_, _| {}).unwrap();
        assert_eq!(machine.cpu.gpr[3], 2 * first);
        // Some instructions for the jump
        let count = second_cpu(&mut machine);
        assert!((first - 1..=first).contains(&count), "{count}");

        // A reset while it runs
        let second = machine.second_cpu().unwrap();
        (second.gpr[3], second.msr) = (0, msr::EE);
        start_second(&machine);
        machine.run(4000, |_, _| {}).unwrap();
        let second = machine.second_cpu().unwrap();
        assert_eq!((second.pc, second.msr), (RESET, 0));
        assert_eq!(second.srr1, msr::EE);

        machine.restart();
        machine.run(80_000, |_, _| {}).unwrap();
        assert_eq!(second_cpu(&mut machine), 0);
    }
}

/// `lwarx`, and `stwcx.` in a later turn: the word has the same value, but in
/// between another processor could have changed it twice.
#[test]
fn reservations_end_with_the_turn() {
    for (delay, stored) in [(100, 1), (4000, 0)] {
        for translate in [false, true] {
            let code = [lwarx(5, 4), bdnz(0), stwcx(6, 4), HERE];
            let mut machine = machine(translate, &code);
            set(&mut machine, |_, cpu| {
                (cpu.gpr[4], cpu.gpr[6], cpu.ctr) = (SHARED, 1, delay);
            });
            machine.run(16_000, |_, _| {}).unwrap();
            assert_eq!(machine.cpu.pc, CODE + 12);
            assert_eq!(read(&machine, SHARED), stored, "{delay}, {translate}");
        }
    }
}

/// The first processor changes a function that the second one calls.
#[test]
fn changed_code_reaches_the_other_processor() {
    const FUNCTION: u32 = 0x3000;
    let mut results = vec![];
    for translate in [false, true] {
        let code = [
            // The first one waits for a while, and changes the function.
            bdnz(0),
            stw(6, 0, 4),
            extended(86, 0, 0, 4), // dcbst
            SYNC,
            extended(982, 0, 0, 4), // icbi
            SYNC,
            HERE,
            // The second one
            18 << 26 | (FUNCTION - CODE - 28) | 1, // bl
            branch(-1),
        ];
        let mut machine = machine(translate, &code);
        write(&machine, RESET, &[branch(((CODE + 28 - RESET) / 4) as i32)]);
        write(&machine, FUNCTION, &[addi(7, 7, 1), BLR]);
        set(&mut machine, |_, cpu| {
            (cpu.gpr[4], cpu.gpr[6], cpu.ctr) = (FUNCTION, addi(8, 8, 1), 20_000);
        });
        start_second(&machine);
        machine.run(100_000, |_, _| {}).unwrap();
        let second = machine.second_cpu().unwrap();
        let counts = (second.gpr[7], second.gpr[8]);
        assert!(counts.0 > 4000 && counts.1 > 4000, "{counts:?}");
        results.push(state(&mut machine));
    }
    assert!(results[0] == results[1], "the translator is different");
}

/// Both nap, and wake each other with messages.
#[test]
fn messages_wake_the_other_processor() {
    const CONTROLLER: u32 = MAC_IO + 0x4_0000;
    const NAP: u32 = 1 << 22;
    let mut results = vec![];
    for translate in [false, true] {
        let nap = [extended(146, 20, 0, 0), ISYNC, branch(-2)];
        let mut machine = machine(translate, &nap);
        let handler = [
            extended(534, 13, 0, 14), // lwbrx: which one is it?
            extended(662, 0, 0, 15),  // stwbrx: finished
            addi(12, 12, 1),
            extended(662, 16, 0, 17), // stwbrx: a message for the other
            RFI,
        ];
        write(&machine, EXTERNAL, &handler);
        let device = |address, value| write_device(&machine, address, value);
        for n in 0..2 {
            device(CONTROLLER + 0x10a0 + 16 * n, 8 << 16 | (64 + n));
            device(CONTROLLER + 0x2_0080 + (n << 12), 0);
        }
        set(&mut machine, |n, cpu| {
            let own = CONTROLLER + 0x2_0000 + (n << 12);
            let other = 1 - n;
            (cpu.gpr[14], cpu.gpr[15]) = (own + 0xa0, own + 0xb0);
            (cpu.gpr[16], cpu.gpr[17]) = (1 << other, own + 0x40 + 16 * other);
            cpu.gpr[20] = msr::EE | msr::POW;
            cpu.hid0 |= NAP;
        });
        assert_eq!(NAP, hid0::NAP);
        start_second(&machine);
        machine.run(3, |_, _| {}).unwrap();
        assert!(machine.cpu.is_napping());
        assert!(!machine.is_idle(), "the second one is about to start");
        machine.run(20_000, |_, _| {}).unwrap();
        assert!(machine.is_idle());
        let before = machine.now();
        machine.run(20_000, |_, _| {}).unwrap();
        assert_eq!(machine.now(), before, "nobody is awake");

        // The first message, as if from the first processor
        let first = CONTROLLER + 0x2_0050;
        let message = machine.board.write_u32(first, 2u32.swap_bytes());
        message.unwrap();
        for _ in 0..4000 {
            // One of them always has a message, even if it was not its turn yet.
            assert!(!machine.is_idle());
            machine.run(100, |_, _| {}).unwrap();
        }
        let (first, second, ..) = state(&mut machine);
        assert_eq!((first.gpr[13], second.gpr[13]), (64, 65));
        let counts = (first.gpr[12], second.gpr[12]);
        assert!(
            counts.0 >= 45 && counts.0.abs_diff(counts.1) <= 1,
            "{counts:?}"
        );
        results.push(state(&mut machine));
    }
    assert!(results[0] == results[1], "the translator is different");
}

/// The first processor stops both time bases, the second one takes over the
/// value, and then they are equal for ever.
#[test]
fn both_get_the_same_time() {
    const TIME_BASE_LINE: u32 = 0x73;
    let store_byte = |register, base| memory(38, register, 0, base);
    // mtspr for the lower and the upper half
    let mttb = |register, half: u32| extended(467, register, (284 + half) & 31, 284 >> 5);
    let read_upper = |register| extended(371, register, 269 & 31, 269 >> 5);
    let decrementer = |register| extended(339, register, 22, 0);
    let wait_for = |offset, value: u32| {
        [
            lwz(9, offset, 3),
            11 << 26 | 9 << 16 | value, // cmpwi
            branch_if(EQUAL, false, -2),
        ]
    };
    let mut first = vec![
        store_byte(4, 14), // stop
        mftb(6),
        read_upper(5),
        decrementer(10),
        stw(5, 4, 3),
        stw(6, 8, 3),
        stw(15, 0, 3), // the value is there
    ];
    first.extend(wait_for(0, 2));
    first.extend([
        bdnz(0), // long enough for some ticks within this turn
        mftb(7), // still the same
        decrementer(11),
        store_byte(0, 14), // go on
        HERE,
    ]);
    let mut second = wait_for(0, 1).to_vec();
    second.extend([
        lwz(5, 4, 3),
        lwz(6, 8, 3),
        mttb(0, 0),
        mttb(5, 1),
        mttb(6, 0),
        addi(8, 0, 2),
        stw(8, 0, 3),
        HERE,
    ]);

    let mut results = vec![];
    for (translate, part) in [(false, 1), (false, 200_000), (true, 200_000), (true, 777)] {
        let mut machine = machine(translate, &first);
        write(&machine, CODE + 0x400, &second);
        write(
            &machine,
            RESET,
            &[branch(((CODE + 0x400 - RESET) / 4) as i32)],
        );
        set(&mut machine, |n, cpu| {
            cpu.gpr[3] = SHARED;
            (cpu.gpr[4], cpu.gpr[15], cpu.ctr) = (4, 1, 1000);
            cpu.gpr[14] = MAC_IO + TIME_BASE_LINE;
            cpu.time_base = 0x1_ffff_fff0 + 0x1234_5678 * u64::from(n);
            cpu.decrementer = 1_000_000;
        });
        start_second(&machine);
        let mut left = 200_000;
        while left > 0 {
            let count = part.min(left);
            machine.run(count, |_, _| {}).unwrap();
            left -= count;
        }
        let (first, second, now, _) = state(&mut machine);
        assert_eq!(first.time_base, second.time_base);
        assert_eq!(first.gpr[6], first.gpr[7], "the time stood still");
        assert_eq!(first.gpr[10], first.gpr[11]);
        let stopped = now - (first.time_base - 0x1_ffff_fff0);
        // It takes about two turns, of 50 ticks each.
        assert!((50..200).contains(&stopped), "{stopped}");
        results.push(state(&mut machine));
    }
    assert!(results.iter().all(|result| *result == results[0]));
}

/// Saves the machine and returns a new one that goes on from there.
fn moved(machine: &mut Machine, translate: bool) -> Machine {
    let saved = saved(machine);
    let mut new = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
    new.add_processor().unwrap();
    if translate {
        assert!(new.use_translator().unwrap());
    }
    new.restore(&mut &saved[..]).unwrap()
}

fn saved(machine: &mut Machine) -> Vec<u8> {
    let mut saved = Vec::new();
    machine.save(&mut saved).unwrap();
    saved
}

/// A machine that is saved inside turns, while the second processor waits, is
/// about to start, or works, does the same as one that is not.
#[test]
fn both_continue_in_new_machines() {
    // They count what they do under `lwarx` and `stwcx.`.
    let code = [
        lwarx(5, 4),
        addi(5, 5, 1),
        stwcx(5, 4),
        branch_if(EQUAL, false, -3),
        mftb(8),
        addi(9, 9, 1),
        branch(-6),
    ];
    for translate in [false, true] {
        let new = || {
            let mut machine = machine(translate, &code);
            set(&mut machine, |_, cpu| cpu.gpr[4] = SHARED);
            machine
        };
        let (mut straight, mut machine) = (new(), new());
        for (step, count) in [1, 3999, 1000, 3001, 5, 4000, 12_345].iter().enumerate() {
            for machine in [&mut straight, &mut machine] {
                machine.run(*count, |_, _| {}).unwrap();
                if step == 2 {
                    start_second(machine);
                }
            }
            // In step 2, the reset is not done yet.
            machine = moved(&mut machine, translate);
            assert!(state(&mut straight) == state(&mut machine), "step {step}");
        }
        let (first, second, ..) = state(&mut machine);
        assert!(first.gpr[9] > 1000 && second.gpr[9] > 1000);
        assert!(saved(&mut straight) == saved(&mut machine));
    }
}

#[test]
fn the_number_of_processors_must_be_the_same() {
    let mut two = machine(false, &[HERE]);
    let mut one = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
    let new = |has_second: bool| {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        if has_second {
            machine.add_processor().unwrap();
        }
        machine
    };
    for (saved, has_second) in [(saved(&mut two), false), (saved(&mut one), true)] {
        let error = new(has_second).restore(&mut &saved[..]).err().unwrap();
        let error = error.to_string();
        assert!(error.contains("number of processors"), "{error}");
        assert!(new(!has_second).restore(&mut &saved[..]).is_ok());
    }
}
