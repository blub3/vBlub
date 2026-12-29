//! Two processors that run at the same time. No two runs are the same, so these
//! tests check what has to be true in all of them.

#[path = "support/processors.rs"]
mod support;

use std::{
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use support::*;
use vblub_machine::{Drive, Event, Machine, TIME_BASE_HZ};
use vblub_ppc::{Bus, hid0, msr};

/// More than any test needs, also on a computer that is busy
const LIMIT: Duration = Duration::from_secs(60);
const DATA_STORAGE: u32 = 0x300;
const DECREMENTER: u32 = 0x900;
/// For `run`: 80 instructions pass in each tick.
const MILLISECOND: u32 = 80 * TIME_BASE_HZ / 1000;

/// About two seconds
const LONG: u32 = u32::MAX;
/// What ends early ends before this, also on a busy computer.
const SOON: Duration = Duration::from_millis(1500);

const TLBSYNC: u32 = 0x7c00_046c;
const EIEIO: u32 = 0x7c00_06ac;
/// `mtdec`
const fn mtdec(register: u32) -> u32 {
    31 << 26 | register << 21 | 22 << 16 | 467 << 1
}

fn dcbst(base: u32) -> u32 {
    extended(54, 0, 0, base)
}

fn icbi(base: u32) -> u32 {
    extended(982, 0, 0, base)
}

fn cmpw(a: u32, b: u32) -> u32 {
    extended(0, 0, a, b)
}

fn cmpwi(a: u32, value: u32) -> u32 {
    11 << 26 | a << 16 | value
}

/// Calls the test with the interpreter and with the translator, and panics if it
/// hangs.
fn with_both_engines(test: impl Fn(bool) + Copy + Send + 'static) {
    for translate in [false, true] {
        let (done, finished) = mpsc::channel();
        let thread = thread::spawn(move || {
            test(translate);
            let _ = done.send(());
        });
        // Another error means that it has panicked.
        let result = finished.recv_timeout(LIMIT);
        assert!(
            result != Err(mpsc::RecvTimeoutError::Timeout),
            "it hangs, translate: {translate}"
        );
        if let Err(panic) = thread.join() {
            eprintln!("translate: {translate}");
            std::panic::resume_unwind(panic);
        }
    }
}

/// [`machine`] with a thread for each processor
fn threaded(translate: bool, code: &[u32]) -> Machine {
    let mut machine = machine(translate, code);
    machine.use_threads().unwrap();
    machine
}

/// Another program for the second processor
fn write_second(machine: &Machine, code: &[u32]) {
    const SECOND: u32 = CODE + 0x400;
    write(machine, SECOND, code);
    write(machine, RESET, &[branch(((SECOND - RESET) / 4) as i32)]);
}

/// Runs in short parts until `is_done`. In between, both have the same time.
fn run_until(machine: &mut Machine, is_done: impl Fn(&mut Machine) -> bool) {
    let distance = |machine: &mut Machine| {
        let second = machine.second_cpu().unwrap().time_base;
        machine.cpu.time_base.wrapping_sub(second)
    };
    let before = distance(machine);
    while !is_done(machine) {
        let now = machine.now();
        machine.run(MILLISECOND, |_, _| {}).unwrap();
        assert!(machine.now() >= now);
        if machine.is_idle() {
            machine.advance_time(TIME_BASE_HZ / 1000);
        }
        assert_eq!(distance(machine), before);
    }
}

/// Both add to one number, each time under a lock, and compare the time with
/// what the last one read.
#[test]
fn both_count_under_a_lock_and_time_never_goes_back() {
    with_both_engines(|translate| {
        let rounds = if translate { 200_000 } else { 20_000 };
        let code = [
            // The lock
            addi(22, 22, 1),
            lwarx(5, 4),
            cmpwi(5, 0),
            branch_if(EQUAL, false, -2),
            stwcx(6, 4),
            branch_if(EQUAL, false, -5),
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
            bdnz(-18),
            HERE,
        ];
        let mut machine = threaded(translate, &code);
        set(&mut machine, |_, cpu| {
            (cpu.gpr[4], cpu.gpr[6], cpu.ctr) = (SHARED, 1, rounds);
        });
        start_second(&machine);
        run_until(&mut machine, |machine| {
            let end = CODE + 76;
            machine.cpu.pc == end && machine.second_cpu().unwrap().pc == end
        });
        // One that holds the lock of a reservation can lose its core. Then the
        // other tries in vain, which must stay rare.
        let tries = machine.cpu.gpr[22] + machine.second_cpu().unwrap().gpr[22];
        let failed = tries - 2 * rounds;
        println!("translate: {translate}, {failed} of {tries} stwcx. failed");
        assert!(failed < 100 * rounds, "a storm: {failed} of {tries} failed");
        assert_eq!(read(&machine, SHARED), 0);
        assert_eq!(read(&machine, SHARED + 4), 2 * rounds);
        let late = (machine.cpu.gpr[21], machine.second_cpu().unwrap().gpr[21]);
        assert_eq!(late, (0, 0), "time went back");
    });
}

/// The time is that of the host, also for the caller.
#[test]
fn time_follows_the_host() {
    with_both_engines(|translate| {
        let mut machine = threaded(translate, &[HERE]);
        start_second(&machine);
        let start = Instant::now();
        machine.run(20 * MILLISECOND, |_, _| {}).unwrap();
        let passed = start.elapsed();
        let ticks = machine.now();
        assert_eq!(machine.cpu.time_base, ticks);
        let time = Duration::from_nanos(ticks * 40);
        assert!(time >= Duration::from_millis(20) && time <= passed);
    });
}

/// The host takes the thread of the first processor away during a run. For the
/// guest, that must not look as if a processor had held a lock for so long.
#[test]
fn time_does_not_pass_without_work() {
    with_both_engines(|translate| {
        let code = [memory(34, 7, 0, 25), HERE]; // lbz
        let mut machine = threaded(translate, &code);
        set(&mut machine, |_, cpu| cpu.gpr[25] = 0x8208_0000);
        start_second(&machine);
        let mut gaps = 0;
        let mut on_event = |_, _| {
            thread::sleep(Duration::from_millis(30));
            gaps += 1;
        };
        machine.run(MILLISECOND, &mut on_event).unwrap();
        assert_eq!(gaps, 1);
        let now = machine.now();
        assert_eq!(now, u64::from(TIME_BASE_HZ) / 1000);
        assert_eq!(machine.cpu.time_base, now);
        assert_eq!(machine.second_cpu().unwrap().time_base, now);
    });
}

/// A thread needs longer to wake up than these runs take. Its processor works all
/// the same, because the other one may wait for it. That it was late makes it slow,
/// so all of the time counts.
#[test]
fn both_work_in_every_run() {
    with_both_engines(|translate| {
        const RUN: u32 = 2000;
        let mut machine = threaded(translate, &[addi(3, 3, 1), branch(-1)]);
        start_second(&machine);
        let mut last = [0; 2];
        for _ in 0..200 {
            let (start, before) = (machine.now(), machine.work().unwrap());
            machine.run(RUN, |_, _| {}).unwrap();
            let ticks = machine.work().unwrap().ticks - before.ticks;
            assert_eq!(ticks, 2 * (machine.now() - start));
            let now = [machine.cpu.gpr[3], machine.second_cpu().unwrap().gpr[3]];
            for (now, last) in now.iter().zip(last) {
                assert!(now - last >= RUN / 2 - 1, "{now} after {last}");
            }
            last = now;
        }
    });
}

/// What they did is counted, but not the time in which they sleep.
#[test]
fn work_does_not_include_sleep() {
    with_both_engines(|translate| {
        let mut machine = threaded(translate, &[HERE]);
        assert_eq!(machine.work().unwrap(), Default::default());
        // The second one waits for its start.
        // Sometimes its thread loses its core just before it sleeps.
        let mut runs = 0;
        loop {
            let (start, before) = (machine.now(), machine.work().unwrap());
            machine.run(5 * MILLISECOND, |_, _| {}).unwrap();
            let passed = machine.now() - start;
            let ticks = machine.work().unwrap().ticks - before.ticks;
            if ticks > passed / 2 && ticks <= passed {
                break;
            }
            runs += 1;
            assert!(runs < 100, "{ticks} of {passed}");
        }
        // One run may have had next to no time.
        run_until(&mut machine, |machine| {
            machine.work().unwrap().instructions > 10_000
        });

        // Sometimes both work at the same time, and do more than one could.
        start_second(&machine);
        loop {
            let (start, before) = (machine.now(), machine.work().unwrap());
            machine.run(5 * MILLISECOND, |_, _| {}).unwrap();
            let passed = machine.now() - start;
            let ticks = machine.work().unwrap().ticks - before.ticks;
            assert!(ticks <= 2 * passed);
            if ticks > passed + passed / 4 {
                break;
            }
        }
    });
}

#[test]
fn second_processor_waits_for_its_reset() {
    with_both_engines(|translate| {
        let mut machine = threaded(translate, &[addi(3, 3, 1), branch(-1)]);
        let second = |machine: &mut Machine| machine.second_cpu().unwrap().gpr[3];
        run_until(&mut machine, |machine| machine.cpu.gpr[3] > 1000);
        assert_eq!(second(&mut machine), 0);
        assert!(!machine.is_idle());

        start_second(&machine);
        run_until(&mut machine, |machine| second(machine) > 1000);

        // A reset while it runs
        let cpu = machine.second_cpu().unwrap();
        (cpu.gpr[3], cpu.msr) = (0, msr::EE);
        start_second(&machine);
        // Then it stays at the handler.
        write(&machine, RESET, &[HERE]);
        // The test changed the code, not the guest.
        machine.use_translator().unwrap();
        run_until(&mut machine, |machine| {
            machine.second_cpu().unwrap().pc == RESET
        });
        let cpu = machine.second_cpu().unwrap();
        assert_eq!((cpu.msr, cpu.srr1), (0, msr::EE));

        machine.restart();
        // The first one is in an empty ROM now.
        machine.run(5 * MILLISECOND, |_, _| {}).unwrap();
        assert_eq!(second(&mut machine), 0);
    });
}

/// One processor starts the other while it runs, with a store to the register.
#[test]
fn the_guest_starts_the_second_processor() {
    with_both_engines(|translate| {
        let store_byte = |register| memory(38, register, 0, 14);
        let code = [
            store_byte(4),
            store_byte(0),
            lwz(5, 0, 3),
            cmpwi(5, 7),
            branch_if(EQUAL, false, -2),
            HERE,
        ];
        let mut machine = threaded(translate, &code);
        write_second(&machine, &[stw(6, 0, 3), HERE]);
        set(&mut machine, |_, cpu| {
            (cpu.gpr[3], cpu.gpr[4], cpu.gpr[6]) = (SHARED, 4, 7);
            cpu.gpr[14] = RESET_LINE;
        });
        // All in one run
        machine.run(20 * MILLISECOND, |_, _| {}).unwrap();
        run_until(&mut machine, |machine| machine.cpu.pc == CODE + 20);
    });
}

/// The first processor writes a new function again and again, each time in the
/// way that is necessary, and tells its number. The second one must never call an
/// older one than it was told.
#[test]
fn changed_code_reaches_the_other_processor() {
    with_both_engines(|translate| {
        const FUNCTION: u32 = 0x3000;
        const ROUNDS: u32 = 30_000;
        let first = [
            stw(6, 0, 4), // li r7, number
            dcbst(4),
            SYNC,
            icbi(4),
            SYNC,
            ISYNC,
            stw(5, 0, 3), // tell it
            addi(5, 5, 1),
            addi(6, 6, 1),
            bdnz(-9),
            HERE,
        ];
        let second = [
            lwz(8, 0, 3),
            cmpw(8, 8),
            branch_if(EQUAL, false, 1), // isync comes after the load
            ISYNC,
            18 << 26 | (FUNCTION - CODE - 0x400 - 16) | 1, // bl
            cmpw(7, 8),
            branch_if(LESS, false, 2),
            addi(21, 21, 1),
            addi(22, 22, 1),
            cmpwi(8, ROUNDS),
            branch_if(EQUAL, false, -10),
            HERE,
        ];
        let mut machine = threaded(translate, &first);
        write_second(&machine, &second);
        write(&machine, FUNCTION, &[addi(7, 0, 0), BLR]);
        set(&mut machine, |_, cpu| {
            (cpu.gpr[3], cpu.gpr[4], cpu.ctr) = (SHARED, FUNCTION, ROUNDS);
            (cpu.gpr[5], cpu.gpr[6]) = (1, addi(7, 0, 1));
        });
        start_second(&machine);
        run_until(&mut machine, |machine| {
            machine.second_cpu().unwrap().pc == CODE + 0x400 + 44
        });
        let second = machine.second_cpu().unwrap();
        let (calls, old) = (second.gpr[22], second.gpr[21]);
        assert!(calls > 0);
        assert_eq!(old, 0, "old functions in {calls} calls");
    });
}

/// The first processor moves a page from one place in RAM to another, again and
/// again, while the second one adds to a number in it. Nothing may get lost: after
/// `tlbie`, `tlbsync` and `sync`, nobody writes to the old place any more.
#[test]
fn a_page_moves_while_the_other_processor_writes_to_it() {
    with_both_engines(|translate| move_a_page(translate, false));
}

/// The same, but between its additions, the second one is in another address space.
/// What it knows about the first one has to go then, too.
#[test]
fn a_page_moves_while_the_other_processor_is_in_another_space() {
    with_both_engines(|translate| move_a_page(translate, true));
}

fn move_a_page(translate: bool, changes_space: bool) {
    const TABLE: u32 = 0x1_0000;
    // Page 0 of segment 1 has the number 1 there.
    const ENTRY: u32 = TABLE + 64;
    const PAGE: u32 = 0x1000_0000;
    const PLACES: [u32; 2] = [0x2_0000, 0x2_1000];
    const VALID: u32 = 1 << 31 | 1 << 7;
    // Used, changed, and writable
    const FLAGS: u32 = 0x182;
    const MOVES: u32 = 2000;
    let first = [
        stw(0, 0, 3), // no longer valid
        SYNC,
        extended(306, 0, 0, 4), // tlbie
        EIEIO,
        TLBSYNC,
        SYNC,
        lwz(7, 0, 5), // move it
        stw(7, 0, 6),
        addi(8, 6, FLAGS),
        stw(8, 4, 3),
        EIEIO,
        stw(9, 0, 3),
        SYNC,
        addi(7, 5, 0), // the other way next time
        addi(5, 6, 0),
        addi(6, 7, 0),
        addi(20, 20, 1),
        extended(467, 11, 9, 0), // mtctr: it stays there for a moment
        bdnz(0),
        cmpwi(20, MOVES),
        branch_if(EQUAL, false, -20),
        stw(20, 0, 10), // enough
        HERE,
    ];
    let mut second = vec![lwz(5, 0, 4), addi(5, 5, 1), stw(5, 0, 4), addi(12, 12, 1)];
    if changes_space {
        second.extend([
            extended(210, 13, 1, 0), // mtsr
            ISYNC,
            extended(467, 14, 9, 0), // mtctr: it stays there for a moment
            bdnz(0),
            extended(210, 15, 1, 0), // back
            ISYNC,
        ]);
    }
    second.extend([lwz(6, 0, 10), cmpwi(6, 0)]);
    second.push(branch_if(EQUAL, true, -(second.len() as i32)));
    let second_end = CODE + 0x400 + 4 * second.len() as u32;
    second.push(HERE);
    let mut machine = threaded(translate, &first);
    write_second(&machine, &second);
    // It tries again while the page is on its way.
    write(&machine, DATA_STORAGE, &[RFI]);
    write(&machine, ENTRY, &[VALID, PLACES[0] | FLAGS]);
    set(&mut machine, |n, cpu| {
        (cpu.gpr[3], cpu.gpr[4]) = (ENTRY, PAGE);
        (cpu.gpr[5], cpu.gpr[6]) = (PLACES[0], PLACES[1]);
        (cpu.gpr[9], cpu.gpr[10]) = (VALID, SHARED);
        cpu.sdr1 = TABLE;
        cpu.sr[1] = 1;
        if n == 0 {
            cpu.gpr[11] = if translate { 3000 } else { 30 };
        } else {
            (cpu.gpr[13], cpu.gpr[14], cpu.gpr[15]) = (2, 200, 1);
            // The first megabyte is where it is.
            cpu.dbat[0] = [0x1e, 2];
        }
    });
    // The reset switches translation off.
    write(
        &machine,
        CODE + 0x3f8,
        &[extended(146, 11, 0, 0), ISYNC], // mtmsr
    );
    write(
        &machine,
        RESET,
        &[branch(((CODE + 0x3f8 - RESET) / 4) as i32)],
    );
    machine.second_cpu().unwrap().gpr[11] = msr::DR;
    start_second(&machine);
    run_until(&mut machine, |machine| {
        machine.second_cpu().unwrap().pc == second_end && machine.cpu.pc == CODE + 88
    });
    let additions = machine.second_cpu().unwrap().gpr[12];
    assert!(additions > 0);
    assert_eq!(read(&machine, PLACES[0]), additions);
}

/// The first processor moves the memory of the graphics card away. Then nobody
/// writes there any more, although the second one still tries.
#[test]
fn the_card_moves_while_the_other_processor_writes_to_it() {
    let second = [stw(8, 0, 3), addi(8, 8, 1), branch(-2)];
    move_the_card(second);
}

/// The same with an instruction that first writes below the card's memory, where
/// nothing is, and then into it
#[test]
fn the_card_moves_during_an_instruction_of_the_other_processor() {
    // stmw r30, -4(r3)
    let second = [memory(47, 30, 0xfffc, 3), addi(31, 31, 1), branch(-2)];
    move_the_card(second);
}

fn move_the_card(second: [u32; 3]) {
    with_both_engines(move |translate| {
        const HERE_FIRST: u32 = 0x9000_0000;
        const THEN_THERE: u32 = 0xa000_0000;
        const ROUNDS: u32 = 3000;
        // Its base address register, with the lowest byte first
        let first = [
            lwz(9, 0, 3), // The other has begun.
            cmpwi(9, 0),
            branch_if(EQUAL, true, -2),
            stw(7, 0, 5), // away
            lwz(9, 0, 4), // what is there now
            addi(12, 0, 200),
            extended(467, 12, 9, 0), // mtctr
            bdnz(0),
            lwz(10, 0, 4),
            cmpw(9, 10),
            branch_if(EQUAL, true, 2),
            addi(21, 21, 1),
            stw(6, 0, 5), // and back
            extended(467, 11, 9, 0),
            bdnz(0), // It stays there for a moment.
            addi(20, 20, 1),
            cmpwi(20, ROUNDS),
            branch_if(EQUAL, false, -14),
            HERE,
        ];
        let mut machine = threaded(translate, &first);
        write_second(&machine, &second);
        let place = |register: u32, value| {
            write_device(&machine, 0xf280_0000, 1 << 16 | register);
            write_device(&machine, 0xf2c0_0000, value);
        };
        place(4, 2);
        place(0x10, HERE_FIRST);
        assert!(machine.board.direct_page(HERE_FIRST, true).is_some());
        set(&mut machine, |_, cpu| {
            (cpu.gpr[3], cpu.gpr[4]) = (HERE_FIRST, THEN_THERE);
            (cpu.gpr[5], cpu.gpr[11]) = (0xf2c0_0000, if translate { 3000 } else { 30 });
            (cpu.gpr[6], cpu.gpr[7]) = (HERE_FIRST.swap_bytes(), THEN_THERE.swap_bytes());
        });
        start_second(&machine);
        run_until(&mut machine, |machine| machine.cpu.pc == CODE + 72);
        assert_eq!(machine.cpu.gpr[21], 0, "written after the move");
    });
}

const CONTROLLER: u32 = MAC_IO + 0x4_0000;

/// Lets both processors get messages, with the vectors 64 and 65.
fn allow_messages(machine: &Machine) {
    for n in 0..2 {
        write_device(machine, CONTROLLER + 0x10a0 + 16 * n, 8 << 16 | (64 + n));
        write_device(machine, CONTROLLER + 0x2_0080 + (n << 12), 0);
    }
}

/// `mtmsr r20` with POW, again and again
fn nap() -> [u32; 3] {
    assert_eq!(1 << 22, hid0::NAP);
    [extended(146, 20, 0, 0), ISYNC, branch(-2)]
}

/// Both nap, and wake each other with messages.
#[test]
fn messages_wake_the_other_processor() {
    with_both_engines(|translate| {
        const ROUNDS: u32 = 3000;
        let mut machine = threaded(translate, &nap());
        let handler = [
            extended(534, 13, 0, 14), // lwbrx: which one is it?
            extended(662, 0, 0, 15),  // stwbrx: finished
            addi(12, 12, 1),
            cmpwi(12, ROUNDS),
            branch_if(EQUAL, true, 2),
            extended(662, 16, 0, 17), // stwbrx: a message for the other
            RFI,
        ];
        write(&machine, EXTERNAL, &handler);
        allow_messages(&machine);
        set(&mut machine, |n, cpu| {
            let own = CONTROLLER + 0x2_0000 + (n << 12);
            let other = 1 - n;
            (cpu.gpr[14], cpu.gpr[15]) = (own + 0xa0, own + 0xb0);
            (cpu.gpr[16], cpu.gpr[17]) = (1 << other, own + 0x40 + 16 * other);
            cpu.gpr[20] = msr::EE | msr::POW;
            cpu.hid0 |= hid0::NAP;
        });
        start_second(&machine);
        let start = Instant::now();
        // Nobody has anything to do, so it returns.
        while !machine.is_idle() {
            machine.run(LONG, |_, _| {}).unwrap();
        }
        assert!(start.elapsed() < SOON);
        assert!(machine.cpu.is_napping());
        assert!(machine.second_cpu().unwrap().is_napping());

        // The first message, as if from the first processor
        write_device(&machine, CONTROLLER + 0x2_0050, 2);
        while !machine.is_idle() {
            machine.run(LONG, |_, _| {}).unwrap();
        }
        let second = machine.second_cpu().unwrap();
        // The last one gets no answer.
        assert_eq!((second.gpr[12], second.gpr[13]), (ROUNDS, 65));
        assert_eq!((machine.cpu.gpr[12], machine.cpu.gpr[13]), (ROUNDS - 1, 64));
    });
}

/// Each naps until its own decrementer wakes it, while the other works or naps
/// too.
#[test]
fn decrementers_wake_their_processors() {
    with_both_engines(|translate| {
        let work = [addi(3, 3, 1), branch(-1)];
        let handler = [mtdec(18), addi(12, 12, 1), RFI];
        for (first, second) in [
            (&nap()[..], &work[..]),
            (&work[..], &nap()[..]),
            (&nap()[..], &nap()[..]),
        ] {
            let mut machine = threaded(translate, first);
            write_second(&machine, second);
            write(&machine, DECREMENTER, &handler);
            set(&mut machine, |_, cpu| {
                // One millisecond
                (cpu.gpr[18], cpu.decrementer) = (TIME_BASE_HZ / 1000, 100);
                (cpu.msr, cpu.gpr[20]) = (msr::EE, msr::EE | msr::POW);
                cpu.hid0 |= hid0::NAP;
            });
            // The reset disables interrupts for the one that works.
            let allow = [
                extended(146, 19, 0, 0),
                branch(((CODE + 0x3fc - RESET) / 4) as i32),
            ];
            write(&machine, RESET, &allow);
            machine.second_cpu().unwrap().gpr[19] = msr::EE;
            start_second(&machine);
            let counts = |machine: &mut Machine| {
                [machine.cpu.gpr[12], machine.second_cpu().unwrap().gpr[12]]
            };
            run_until(&mut machine, |machine| {
                counts(machine).iter().all(|count| *count >= 20)
            });
            let most = machine.now() / 25_000 + 1;
            for count in counts(&mut machine) {
                assert!(u64::from(count) <= most, "{count} of {most}");
            }
        }
    });
}

/// The first processor stops both time bases, the second one takes over the
/// value, and then they are equal for ever.
#[test]
fn both_get_the_same_time() {
    with_both_engines(|translate| {
        const TIME_BASE_LINE: u32 = 0x73;
        let store_byte = |register, base| memory(38, register, 0, base);
        // mtspr for the lower and the upper half
        let mttb = |register, half: u32| extended(467, register, (284 + half) & 31, 284 >> 5);
        let read_upper = |register| extended(371, register, 269 & 31, 269 >> 5);
        let decrementer = |register| extended(339, register, 22, 0);
        let wait_for = |offset, value: u32| {
            [
                lwz(9, offset, 3),
                cmpwi(9, value),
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
            bdnz(0),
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
        // In one run, and in many
        for part in [100 * MILLISECOND, 80] {
            let mut machine = threaded(translate, &first);
            write_second(&machine, &second);
            let start = 0x1_ffff_fff0;
            set(&mut machine, |n, cpu| {
                cpu.gpr[3] = SHARED;
                (cpu.gpr[4], cpu.gpr[15], cpu.ctr) = (4, 1, 10_000);
                cpu.gpr[14] = MAC_IO + TIME_BASE_LINE;
                cpu.time_base = start + 0x1234_5678 * u64::from(n);
                cpu.decrementer = 1_000_000_000;
            });
            start_second(&machine);
            while machine.cpu.pc != CODE + 56 {
                machine.run(part, |_, _| {}).unwrap();
            }
            let before = machine.cpu.time_base;
            machine.run(MILLISECOND, |_, _| {}).unwrap();
            let first = machine.cpu.clone();
            assert_eq!(first.time_base, machine.second_cpu().unwrap().time_base);
            assert!(first.time_base >= before + 25_000);
            assert_eq!(first.gpr[6], first.gpr[7], "the time stood still");
            assert_eq!(first.gpr[10], first.gpr[11]);
            // It stood for a while.
            assert!(machine.now() > first.time_base - start);
        }
    });
}

/// Naps for ever without interrupts if r19 is `msr::POW`. When both do, `run`
/// returns.
fn stop() -> [u32; 2] {
    [extended(146, 19, 0, 0), branch(-1)]
}

/// Both work or nap, and stop at the end, all in one run. If one of them sleeps
/// longer than it should, it is not finished at the end of that.
fn run_until_both_stop(machine: &mut Machine) {
    set(machine, |_, cpu| {
        (cpu.gpr[19], cpu.gpr[20]) = (msr::POW, msr::EE | msr::POW);
        cpu.hid0 |= hid0::NAP;
    });
    start_second(machine);
    let start = Instant::now();
    machine.run(LONG, |_, _| {}).unwrap();
    assert!(start.elapsed() < SOON, "somebody was not woken");
    assert_eq!(machine.cpu.msr & msr::POW, msr::POW);
    let second = machine.second_cpu().unwrap();
    assert_eq!(second.msr & msr::POW, msr::POW);
}

/// One processor stops the time bases again and again, while the other one waits
/// for its decrementer.
#[test]
fn time_bases_stop_and_go_on_many_times() {
    with_both_engines(|translate| {
        const NAPS: u32 = 100;
        let store_byte = |register| memory(38, register, 0, 14);
        let mut stops = vec![
            store_byte(4), // stop
            mftb(6),
            addi(12, 0, 100),
            extended(467, 12, 9, 0), // mtctr
            bdnz(0),
            mftb(7),
            cmpw(6, 7),
            branch_if(EQUAL, true, 2),
            addi(21, 21, 1),
            store_byte(0), // go on
            addi(12, 0, 1000),
            extended(467, 12, 9, 0),
            bdnz(0),
            lwz(8, 0, 3),
            cmpwi(8, 0),
            branch_if(EQUAL, true, -15),
        ];
        stops.extend(stop());
        let mut waits = vec![
            mftb(6),
            nap()[0],
            ISYNC,
            mftb(7),
            extended(32, 0, 7, 6), // cmplw
            branch_if(LESS, false, 2),
            addi(21, 21, 1),
            cmpwi(12, NAPS),
            branch_if(LESS, true, -8),
            stw(12, 0, 3),
        ];
        waits.extend(stop());
        for (first, second, waiting) in [(&stops, &waits, 1), (&waits, &stops, 0)] {
            let mut machine = threaded(translate, first);
            write_second(&machine, second);
            write(&machine, DECREMENTER, &[mtdec(18), addi(12, 12, 1), RFI]);
            // A timer that repeats gives the first processor something to do.
            for (register, value) in [(11, 1 << 6), (4, 10), (5, 0)] {
                let address = VIA + register * 512;
                machine.board.write_u8(address, value).unwrap();
            }
            set(&mut machine, |_, cpu| {
                (cpu.gpr[3], cpu.gpr[4]) = (SHARED, 4);
                // 10 microseconds
                (cpu.gpr[18], cpu.decrementer) = (TIME_BASE_HZ / 100_000, 100);
                cpu.gpr[14] = MAC_IO + 0x73;
            });
            run_until_both_stop(&mut machine);
            let cpus = [machine.cpu.clone(), machine.second_cpu().unwrap().clone()];
            assert!(cpus[waiting].gpr[12] >= NAPS);
            assert_eq!(cpus[0].time_base, cpus[1].time_base);
            assert_eq!([0, 1].map(|n: usize| cpus[n].gpr[21]), [0, 0]);
            assert!(machine.now() > cpus[0].time_base);
        }
    });
}

const VIA: u32 = MAC_IO + 0x1_6000;

/// Lets this interrupt go to the first processor.
fn allow_interrupt(machine: &Machine, line: u32) {
    write_device(machine, CONTROLLER + 0x1020, 1 << 29);
    write_device(machine, CONTROLLER + 0x2_0080, 0);
    write_device(machine, CONTROLLER + 0x1_0010 + 32 * line, 1);
    let control = 1 << 22 | 8 << 16 | line;
    write_device(machine, CONTROLLER + 0x1_0000 + 32 * line, control);
}

/// The first processor takes care of the devices, also if it sleeps and the
/// second one starts the timer.
#[test]
fn a_timer_of_the_other_processor_wakes_the_first() {
    with_both_engines(|translate| {
        const ROUNDS: u32 = 50;
        let load_byte = |register, base| memory(34, register, 0, base);
        let store_byte = |register, base| memory(38, register, 0, base);
        let mut second = vec![
            addi(10, 10, 1),
            store_byte(5, 24),
            store_byte(0, 25), // this starts it
            lwz(6, 0, 3),
            cmpw(6, 10),
            branch_if(EQUAL, false, -2),
            cmpwi(10, ROUNDS),
            branch_if(EQUAL, false, -7),
        ];
        second.extend(stop());
        let mut machine = threaded(translate, &nap());
        write_second(&machine, &second);
        let handler = [
            extended(534, 13, 0, 14), // lwbrx: which one is it?
            load_byte(11, 24),        // this ends it
            extended(662, 0, 0, 15),  // stwbrx: finished
            addi(12, 12, 1),
            stw(12, 0, 3),
            RFI,
        ];
        write(&machine, EXTERNAL, &handler);
        allow_interrupt(&machine, 0x19);
        machine.board.write_u8(VIA + 14 * 512, 0xc0).unwrap();
        set(&mut machine, |_, cpu| {
            (cpu.gpr[3], cpu.gpr[5]) = (SHARED, 50);
            (cpu.gpr[24], cpu.gpr[25]) = (VIA + 4 * 512, VIA + 5 * 512);
            let own = CONTROLLER + 0x2_0000;
            (cpu.gpr[14], cpu.gpr[15]) = (own + 0xa0, own + 0xb0);
        });
        run_until_both_stop(&mut machine);
        assert_eq!(read(&machine, SHARED), ROUNDS);
        assert_eq!(machine.cpu.gpr[13], 0x19);
    });
}

/// The first processor sends messages, and does not sleep while it waits for the
/// answers.
#[test]
fn a_message_wakes_the_other_processor_at_once() {
    with_both_engines(|translate| {
        const ROUNDS: u32 = 50;
        let mut first = vec![
            addi(10, 10, 1),
            extended(662, 16, 0, 17), // stwbrx: the message
            lwz(6, 0, 3),
            cmpw(6, 10),
            branch_if(EQUAL, false, -2),
            cmpwi(10, ROUNDS),
            branch_if(EQUAL, false, -6),
        ];
        first.extend(stop());
        let mut machine = threaded(translate, &first);
        write_second(&machine, &nap());
        let handler = [
            extended(534, 13, 0, 14), // lwbrx: which one is it?
            extended(662, 0, 0, 15),  // stwbrx: finished
            addi(12, 12, 1),
            stw(12, 0, 3),
            RFI,
        ];
        write(&machine, EXTERNAL, &handler);
        allow_messages(&machine);
        set(&mut machine, |n, cpu| {
            let own = CONTROLLER + 0x2_0000 + (n << 12);
            (cpu.gpr[3], cpu.gpr[14], cpu.gpr[15]) = (SHARED, own + 0xa0, own + 0xb0);
            (cpu.gpr[16], cpu.gpr[17]) = (2, own + 0x50);
        });
        run_until_both_stop(&mut machine);
        assert_eq!(read(&machine, SHARED), ROUNDS);
        assert_eq!(machine.second_cpu().unwrap().gpr[13], 65);
    });
}

/// An image that needs a while for everything
struct Slow(Cursor<Vec<u8>>);

impl Read for Slow {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        thread::sleep(Duration::from_millis(20));
        self.0.read(buffer)
    }
}

impl Write for Slow {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Slow {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.seek(position)
    }
}

#[test]
fn a_drive_wakes_the_first_processor() {
    with_both_engines(|translate| {
        const DISK: u32 = MAC_IO + 0x2_0000;
        let mut second = vec![lwz(6, 0, 3), cmpwi(6, 0), branch_if(EQUAL, true, -2)];
        second.extend(stop());
        let mut machine = threaded(translate, &nap());
        write_second(&machine, &second);
        let handler = [
            extended(534, 13, 0, 14), // lwbrx: which one is it?
            memory(34, 11, 0, 24),    // lbz: this ends it
            extended(662, 0, 0, 15),  // stwbrx: finished
            stw(13, 0, 3),
            RFI,
        ];
        write(&machine, EXTERNAL, &handler);
        let disk = Drive::HardDisk(Box::new(Slow(Cursor::new(vec![7; 51_200]))));
        machine.board.connect(0, 0, disk).unwrap();
        machine.use_drive_threads().unwrap();
        allow_interrupt(&machine, 0x0d);
        set(&mut machine, |_, cpu| {
            (cpu.gpr[3], cpu.gpr[24]) = (SHARED, DISK + 16 * 7);
            let own = CONTROLLER + 0x2_0000;
            (cpu.gpr[14], cpu.gpr[15]) = (own + 0xa0, own + 0xb0);
        });
        // Reads one sector.
        for (register, value) in [(2, 1), (3, 5), (4, 0), (5, 0), (6, 0xe0), (7, 0x20)] {
            let address = DISK + 16 * register;
            machine.board.write_u8(address, value).unwrap();
        }
        run_until_both_stop(&mut machine);
        assert_eq!(read(&machine, SHARED), 0x0d);
        assert_eq!(machine.board.read_u16(DISK), Ok(0x0707));
    });
}

/// The first processor does nothing with the devices. Their time passes for the
/// second one anyway.
#[test]
fn the_second_processor_sees_the_time_of_the_devices() {
    with_both_engines(|translate| {
        const TICKS: u32 = TIME_BASE_HZ / 250;
        let read_timer = |register| memory(34, register, 0, 25);
        let mut machine = threaded(translate, &[HERE]);
        let second = [
            read_timer(6),
            mftb(5),
            mftb(8),
            extended(40, 9, 5, 8), // subf
            extended(32, 0, 9, 10),
            branch_if(LESS, true, -3),
            read_timer(7),
            mftb(8),
            extended(40, 9, 5, 8),
            extended(32, 0, 9, 11),
            branch_if(LESS, false, -10), // too slow
            stw(10, 0, 3),
            HERE,
        ];
        write_second(&machine, &second);
        for register in [4, 5] {
            machine.board.write_u8(VIA + register * 512, 0xff).unwrap();
        }
        set(&mut machine, |_, cpu| {
            (cpu.gpr[3], cpu.gpr[25]) = (SHARED, VIA + 5 * 512);
            (cpu.gpr[10], cpu.gpr[11]) = (TICKS, 10 * TICKS);
        });
        start_second(&machine);
        run_until(&mut machine, |machine| read(machine, SHARED) == TICKS);
        let second = machine.second_cpu().unwrap();
        // It counts down with 783 kHz, and this is the upper byte.
        let passed = second.gpr[6].wrapping_sub(second.gpr[7]) as u8;
        assert!((12..=130).contains(&passed), "{passed}");
    });
}

/// The second processor reads a timer just when the first one ends the run. The
/// time of the devices passes for it as before.
#[test]
fn the_time_of_the_devices_passes_until_both_stand() {
    with_both_engines(|translate| {
        // In ticks of the time base: 100 microseconds
        const RUN: u32 = 2500;
        let mut machine = threaded(translate, &[HERE]);
        let second = [
            mftb(5),
            extended(32, 0, 5, 10), // cmplw
            branch_if(LESS, true, -2),
            mftb(6),
            memory(34, 7, 0, 25), // lbz: the lower byte of the timer
            mftb(8),
            HERE,
        ];
        write_second(&machine, &second);
        for register in [4, 5] {
            machine.board.write_u8(VIA + register * 512, 0xff).unwrap();
        }
        // It counts down with 783 kHz, and did so for `time` ticks.
        let timer = |time: u32| 0xff - (u64::from(time) * 783_360 / 25_000_000) as u8;
        set(&mut machine, |_, cpu| cpu.gpr[25] = VIA + 4 * 512);
        machine.second_cpu().unwrap().gpr[10] = u32::MAX;
        start_second(&machine);
        run_until(&mut machine, |machine| {
            machine.second_cpu().unwrap().gpr[5] != 0
        });
        // The last slice of the first one takes some microseconds if it is
        // translated.
        let step = if translate { 5 } else { 1 };
        for delay in (0..75).cycle().take(300) {
            let end = machine.now() as u32 + RUN - 40;
            let cpu = machine.second_cpu().unwrap();
            (cpu.pc, cpu.gpr[10]) = (CODE + 0x400, end + step * delay);
            machine.run(80 * RUN, |_, _| {}).unwrap();
            run_until(&mut machine, |machine| {
                machine.second_cpu().unwrap().pc == CODE + 0x400 + 24
            });
            let [before, value, after] = [6, 7, 8].map(|n| machine.second_cpu().unwrap().gpr[n]);
            if after - before > 8000 {
                // Somebody else had the computer, and the byte may be the same
                // again.
                continue;
            }
            // Both round down.
            let (first, last) = (timer(before), timer(after));
            let late = first.wrapping_sub(value as u8);
            let most = first.wrapping_sub(last);
            assert!(late <= most, "{value}, not from {first} to {last}");
        }
    });
}

/// The machine is saved, and goes on in a new one.
fn continued(machine: &mut Machine, translate: bool, has_threads: bool) -> Machine {
    let mut saved = Vec::new();
    machine.save(&mut saved).unwrap();
    let mut new = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
    new.add_processor().unwrap();
    if translate {
        assert!(new.use_translator().unwrap());
    }
    if has_threads {
        new.use_threads().unwrap();
    }
    new.restore(&mut &saved[..]).unwrap()
}

/// After power-on and after a restart, the device tree says that the second
/// processor is "stopped". It is, until its reset line is pulled down: with turns
/// and with threads, also if the machine was saved in between, and with the line
/// that older saved systems know.
#[test]
fn a_stopped_processor_waits_for_either_line() {
    with_both_engines(|translate| {
        const OLD_LINE: u32 = MAC_IO + 0x5c;
        let count = |machine: &mut Machine| machine.second_cpu().unwrap().gpr[3];
        let run = |machine: &mut Machine| machine.run(MILLISECOND / 4, |_, _| {}).unwrap();
        for (line, kinds) in [RESET_LINE, OLD_LINE].into_iter().flat_map(|line| {
            [[true, false], [false, true], [true, true]].map(|kinds| (line, kinds))
        }) {
            let mut machine = machine(translate, &[addi(3, 3, 1), branch(-1)]);
            if kinds[0] {
                machine.use_threads().unwrap();
            }
            for has_restarted in [false, true] {
                if has_restarted {
                    machine.restart();
                    place_mac_io(&machine);
                    (machine.cpu.pc, machine.cpu.msr) = (CODE, 0);
                }
                run(&mut machine);
                machine = continued(&mut machine, translate, kinds[has_restarted as usize]);
                run(&mut machine);
                assert_eq!(count(&mut machine), 0, "it runs, {kinds:?}");

                // A line that is high, or stays low, resets nobody.
                machine.board.write_u8(line, 5).unwrap();
                run(&mut machine);
                assert_eq!(count(&mut machine), 0, "it runs, {kinds:?}");
                machine.board.write_u8(line, 4).unwrap();
                run_until(&mut machine, |machine| count(machine) > 0);
                machine = continued(&mut machine, translate, kinds[1 - has_restarted as usize]);
                let second = machine.second_cpu().unwrap();
                second.srr0 = 1;
                machine.board.write_u8(line, 4).unwrap();
                machine.board.write_u8(line, 0).unwrap();
                run(&mut machine);
                // A reset would have changed it.
                assert_eq!(machine.second_cpu().unwrap().srr0, 1);
            }
        }
    });
}

/// A machine that is saved goes on in another one: with threads, with turns, and
/// with threads again.
#[test]
fn saved_machines_continue_with_threads_or_turns() {
    with_both_engines(|translate| {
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
        let progress = |machine: &mut Machine, n| {
            let cpu = match n {
                0 => &machine.cpu,
                _ => machine.second_cpu().unwrap(),
            };
            cpu.gpr[9]
        };
        let mut machine = threaded(translate, &code);
        set(&mut machine, |_, cpu| cpu.gpr[4] = SHARED);
        let mut last = 0;
        for step in 0..12 {
            let before = [0, 1].map(|n| progress(&mut machine, n));
            // The first of two rounds may have been stored before. On a busy computer
            // a run can end after a few instructions.
            run_until(&mut machine, |machine| {
                (0..2).all(|n| progress(machine, n) > before[n] + 1 || n == 1 && step <= 2)
            });
            if step == 2 {
                // It is saved before the start.
                start_second(&machine);
            }
            let now = machine.now();
            machine = continued(&mut machine, translate, step % 3 != 1);
            assert_eq!(machine.now(), now);

            let done = read(&machine, SHARED);
            let second = machine.second_cpu().unwrap().gpr[9];
            let counted = machine.cpu.gpr[9] + second;
            // Each may have stored and not counted yet.
            assert!((counted..=counted + 2).contains(&done), "{done}, {counted}");
            assert!(done > last, "step {step}");
            assert_eq!(second > 0, step > 2, "step {step}");
            last = done;
        }
    });
}

/// What the second processor does is reported too, with its own address.
#[test]
fn both_report_events() {
    with_both_engines(|translate| {
        const EVENTS: u32 = 2000;
        let mut machine = threaded(translate, &[lwz(5, 0, 3), stw(6, 0, 4), HERE]);
        // The first one is at the end when these come.
        let second = [
            lwz(5, 0, 4),
            cmpwi(5, 0),
            branch_if(EQUAL, true, -2),
            lwz(5, 0, 3),
            addi(3, 3, 0x1000),
            bdnz(-2),
            HERE,
        ];
        write_second(&machine, &second);
        set(&mut machine, |n, cpu| {
            (cpu.gpr[3], cpu.gpr[4]) = (0xb000_0000 + (n << 12), SHARED);
            (cpu.gpr[6], cpu.ctr) = (1, EVENTS);
        });
        start_second(&machine);
        let mut events = vec![];
        run_until_reported(&mut machine, EVENTS as usize + 1, &mut events);
        let expected = (0..=EVENTS).map(|n| {
            let address = 0xb000_0000 + (n << 12);
            let write = false;
            let pc = if n == 0 { CODE } else { CODE + 0x40c };
            (pc, Event::Unmapped { address, write })
        });
        let wrong = events.iter().copied().zip(expected).find(|(a, b)| a != b);
        assert_eq!(wrong, None);
    });
}

fn run_until_reported(machine: &mut Machine, count: usize, events: &mut Vec<(u32, Event)>) {
    while events.len() < count {
        let report = |pc, event| events.push((pc, event));
        machine.run(MILLISECOND, report).unwrap();
    }
}

/// A processor that cannot go on ends the run for both, at once.
#[test]
fn a_checkstop_ends_the_run() {
    with_both_engines(|translate| {
        const NOTHING: u32 = 0xf900_0000;
        let code = [lwz(5, 0, 3), HERE];
        let work = [HERE];
        for (first, second) in [(&code[..], &work[..]), (&work[..], &code[..])] {
            let mut machine = threaded(translate, first);
            write_second(&machine, second);
            set(&mut machine, |_, cpu| cpu.gpr[3] = NOTHING);
            start_second(&machine);
            let start = Instant::now();
            let result = machine.run(LONG, |_, _| {});
            assert_eq!(result.unwrap_err().address, NOTHING);
            assert!(start.elapsed() < SOON);
        }
    });
}

/// If the caller panics during a run, the other thread ends with the machine.
#[test]
fn a_panic_leaves_no_thread_behind() {
    with_both_engines(|translate| {
        let mut machine = threaded(translate, &[lwz(5, 0, 3), HERE]);
        write_second(&machine, &[HERE]);
        set(&mut machine, |_, cpu| cpu.gpr[3] = 0xb000_0000);
        start_second(&machine);
        let result = catch_unwind(AssertUnwindSafe(|| {
            machine.run(LONG, |_, _| panic!("on purpose"))
        }));
        assert!(result.is_err());
        // This waits for the thread.
        drop(machine);
    });
}
