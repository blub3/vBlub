//! A small operating system on the emulated processor.

mod support;

use std::path::Path;
use support::Program;
use vblub_ppc::{Bus, Cpu, Ram, msr};

include!("guest/report.rs");

fn read_report(ram: &Ram) -> Report {
    let mut words = (0x5000..)
        .step_by(4)
        .map(|address| ram.read_u32(address).unwrap());
    let mut next = || words.next().unwrap();
    Report {
        status: next(),
        result: next(),
        data_faults: next(),
        fetch_faults: next(),
        pages: next(),
        mapped: next(),
        upgrades: next(),
        privileged: next(),
        traps: next(),
        float_unavailable: next(),
        ticks: next(),
    }
}

/// Entries of the guest's page table for its data, as second words.
fn data_pages(ram: &Ram) -> Vec<u32> {
    (0x8_0000..0x9_0000)
        .step_by(8)
        .map(|entry| {
            (
                ram.read_u32(entry).unwrap(),
                ram.read_u32(entry + 4).unwrap(),
            )
        })
        .filter(|(upper, lower)| upper >> 31 == 1 && lower >> 12 >= 0x90)
        .map(|(_, lower)| lower)
        .collect()
}

#[test]
fn runs_a_user_program_with_demand_paging() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guest/kernel.rs");
    let program = Program::compile("kernel", &source, &["-Copt-level=2"]);
    let ram = program.load();
    let mut cpu = Cpu {
        pc: program.entry(),
        msr: msr::ME,
        ..Cpu::default()
    };
    cpu.gpr[1] = 0x7ff0;
    let finished = (0..10_000_000).any(|n| {
        cpu.run_instruction(&ram).unwrap();
        cpu.advance_time(1);
        n % 1000 == 0 && ram.read_u32(0x5000).unwrap() != 0
    });
    let report = read_report(&ram);
    assert!(finished, "{report:x?} {cpu:x?}");
    assert_eq!(report.status, FINISHED, "{report:x?}");

    // The sum of 1 to 20, the word stored across two pages, 1000, and half of
    // all that again
    let sum = 210 + 0x0102_0304 + 1000;
    assert_eq!(report.result, sum + sum / 2);
    // The store across two pages adds two, and the stack one.
    let written = WRITTEN_PAGES + 2 + 1;
    assert_eq!(report.pages, written + READ_PAGES);
    assert_eq!(report.upgrades, 1);
    assert_eq!((report.privileged, report.traps), (1, 1));
    assert_eq!(report.float_unavailable, 1);
    assert!(report.ticks >= 3 && report.fetch_faults >= 1);
    assert_eq!(
        report.data_faults + report.fetch_faults,
        report.mapped + report.upgrades
    );

    // The processor marked what was read and written.
    let pages = data_pages(&ram);
    let count = |bits| pages.iter().filter(|lower| **lower & 0x180 == bits).count() as u32;
    assert_eq!(count(0x180), written + 1);
    assert_eq!(count(0x100), READ_PAGES - 1);
}
