//! Compiled programs: the emulated processor must agree with the host.

mod support;
#[path = "guest/workload.rs"]
mod workload;

use std::{path::Path, thread};
use support::{Program, RAM_BYTES, call, call_with};
use vblub_ppc::{Bus, Exception, msr};

fn guest(name: &str, options: &[&str]) -> Program {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guest/program.rs");
    Program::compile(name, &source, options)
}

fn agrees_with_host(name: &str, options: &[&str]) {
    let program = guest(name, options);
    for stage in 0..workload::STAGES {
        for seed in [1, 0x8000_0001, 0x1234_5678] {
            let result = call(
                &program,
                &program.load(),
                RAM_BYTES as u32 - 64,
                &[stage, seed],
            );
            assert_eq!(
                result,
                workload::stage(stage, seed),
                "stage {stage}, seed {seed}"
            );
        }
    }
}

#[test]
fn unoptimized_program_agrees_with_host() {
    agrees_with_host("workload-0", &["-Copt-level=0"]);
}

#[test]
fn optimized_program_agrees_with_host() {
    agrees_with_host("workload-3", &["-Copt-level=3"]);
}

const VECTOR: [&str; 2] = ["-Copt-level=3", "-Ctarget-feature=+altivec"];

#[test]
fn vectorized_program_agrees_with_host() {
    agrees_with_host("workload-vector", &VECTOR);
}

/// Otherwise the test above would prove nothing about AltiVec.
#[test]
fn compiler_uses_vector_instructions() {
    let program = guest("uses-vector", &VECTOR);
    let ram = program.load();
    for stage in workload::STAGES - 2..workload::STAGES {
        let stack = RAM_BYTES as u32 - 64;
        let result = call_with(msr::FP, &program, &ram, stack, &[stage, 1]);
        assert_eq!(result, Err(Exception::AltiVecUnavailable), "stage {stage}");
    }
}

#[test]
fn two_processors_share_a_lock() {
    const SHARED: u32 = 0x8_0000;
    const ROUNDS: u32 = 50_000;
    let program = guest("lock", &["-Copt-level=3"]);
    let ram = program.load();
    thread::scope(|scope| {
        for stack in [RAM_BYTES as u32 - 64, RAM_BYTES as u32 / 4 * 3] {
            let (program, ram) = (&program, &ram);
            scope.spawn(move || call(program, ram, stack, &[workload::STAGES, ROUNDS, SHARED]));
        }
    });
    assert_eq!(ram.read_u32(SHARED + 4), Ok(2 * ROUNDS));
}
