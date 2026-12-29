//! The interrupt controller keeps which processors it asks for. Whatever the
//! processors do, that is what a new search finds.

use super::{
    order::{CONTROLLER, DISK, DISK_LINE, board_with_disk},
    *,
};

const STEPS: u32 = 20_000;
/// How often processors saw each of the four answers
type Seen = [u32; 4];

/// Does something with the controller or the disk, whose line changes by itself.
fn step(bus: &impl Bus, random: &mut impl FnMut(u32) -> u32) {
    let write = |register: u32, value: u32| {
        bus.write_u32(CONTROLLER + register, value.swap_bytes())
            .unwrap();
    };
    // The disk, a line without a device, and messages, for either processor
    let source = [DISK_LINE, 60][random(2) as usize];
    let cpu = random(2) << 12;
    match random(14) {
        // Its status, which withdraws the interrupt, and its name
        0..=1 => _ = bus.read_u8(DISK + 0x70).unwrap(),
        2..=3 => bus.write_u8(DISK + 0x70, 0xec).unwrap(),
        4 => write(0x1_0010 + source * 32, random(4)),
        5 => {
            let flags = [0, 1 << 22, 1 << 22, 1 << 31][random(4) as usize];
            write(0x1_0000 + source * 32, flags | random(16) << 16 | source);
        }
        6 => write(0x10a0 + random(4) * 16, random(16) << 16 | 64),
        7 => write(0x2_0040 + cpu + random(4) * 16, random(4)),
        8 => write(0x2_0080 + cpu, random(8)),
        9..=10 => _ = bus.read_u32(CONTROLLER + 0x2_00a0 + cpu).unwrap(),
        11..=12 => write(0x2_00b0 + cpu, 0),
        _ if random(100) == 0 => write(0x1020, 1 << 31),
        _ => {}
    }
}

fn check(board: &Board, count: &mut Seen, n: u32) {
    let [seen, found] = board.seen_and_found_interrupts();
    assert_eq!(seen, found, "step {n}");
    count[seen as usize] += 1;
}

/// Numbers below the one that is asked for, always the same for a seed
fn random(seed: u32) -> impl FnMut(u32) -> u32 {
    let mut state = seed;
    move |below| {
        // xorshift
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state % below
    }
}

#[test]
fn kept_requests_are_right_with_turns() {
    let board = board_with_disk();
    let (mut random, mut count) = (random(1), Seen::default());
    for n in 0..STEPS {
        step(&board, &mut random);
        check(&board, &mut count, n);
    }
    assert!(count.iter().all(|&count| count > 100), "{count:?}");
}

#[test]
fn kept_requests_are_right_with_threads() {
    let board = &board_with_disk();
    board.use_company(Company::default());
    board.company().unwrap().time.set(0, u64::MAX, true);
    let work = |number| {
        let place = Place {
            board,
            company: board.company().unwrap(),
            number,
            has_stopped: AtomicBool::new(true),
            has_announced: AtomicBool::new(false),
        };
        let (mut random, mut count) = (random(number as u32 + 1), Seen::default());
        for n in 0..STEPS {
            place.go_on();
            step(&place, &mut random);
            check(board, &mut count, n);
        }
        count
    };
    let counts = thread::scope(|scope| {
        let threads = [0, 1].map(|number| scope.spawn(move || work(number)));
        threads.map(|thread| thread.join().unwrap())
    });
    for count in counts {
        assert!(count.iter().all(|&count| count > 100), "{counts:?}");
    }
}
