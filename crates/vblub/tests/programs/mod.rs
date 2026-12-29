//! Programs for the guest that several tests use.
#![allow(dead_code, reason = "not every test needs all of them")]

#[cfg(target_os = "linux")]
pub mod held;
#[path = "../../../ppc/tests/support/mod.rs"]
mod support;

use std::path::Path;
use support::Program;

fn compile(source: &str, options: &[&str]) -> Program {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(source);
    let name = source.file_stem().unwrap().to_str().unwrap();
    Program::compile(name, &source, options)
}

/// A program in the ROM
pub fn compile_firmware(source: &str) -> Program {
    let options = [
        "-Copt-level=2",
        "-Clink-arg=--image-base=0xfff00000",
        "-Clink-arg=--section-start=.reset=0xfff00100",
        "-Clink-arg=--section-start=.external=0xfff00500",
        "-Clink-arg=-Ttext=0xfff10000",
    ];
    compile(source, &options)
}

/// The program that keeps drives, timers and more busy, and writes a line about
/// it after each round
pub fn compile_busy() -> Program {
    let options = [
        "-Copt-level=2",
        "-Clink-arg=--image-base=0",
        "-Clink-arg=--section-start=.external=0x500",
        "-Clink-arg=--section-start=.decrementer=0x900",
        "-Clink-arg=-Ttext=0x10000",
        "-Clink-arg=--section-start=.rodata=0x20000",
        "-Clink-arg=--section-start=.reset=0xfff00100",
    ];
    compile("../machine/tests/guest/busy.rs", &options)
}
