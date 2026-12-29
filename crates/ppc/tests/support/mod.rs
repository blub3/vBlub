//! Builds PowerPC test programs with the Rust compiler and runs them.
//!
//! The pinned toolchain includes the `powerpc-unknown-linux-gnu` target, so
//! the tests need no other assembler or compiler, and no binaries are stored.
#![allow(dead_code)] // each test file uses a part

use std::{
    fs,
    path::{Path, PathBuf},
    process::{self, Command},
    sync::atomic::{AtomicU32, Ordering},
};
use vblub_ppc::{Cpu, Exception, Ram, msr};

pub const RAM_BYTES: usize = 1 << 20;
const IMAGE_BASE: u32 = 0x1_0000;

/// A linked PowerPC program.
pub struct Program {
    elf: Vec<u8>,
}

/// A new file name, because tests that run at the same time may use the same
/// program.
fn temporary_file(name: &str, extension: &str) -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!("{name}_{}_{count}.{extension}", process::id());
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

impl Program {
    /// Compiles one Rust source file.
    pub fn compile(name: &str, source: &Path, options: &[&str]) -> Self {
        let output = temporary_file(name, "elf");
        let result = Command::new("rustc")
            .args(["--edition=2024", "--target=powerpc-unknown-linux-gnu"])
            .args(["-Cpanic=abort", "-Crelocation-model=static"])
            .args(["-Clinker=rust-lld", "-Clinker-flavor=ld.lld"])
            .arg(format!("-Clink-arg=--image-base={IMAGE_BASE}"))
            .args(options)
            .arg("-o")
            .arg(&output)
            .arg(source)
            .output()
            .expect("rustc must be on the path");
        assert!(
            result.status.success(),
            "compiling {name} failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let elf = fs::read(&output).unwrap();
        fs::remove_file(output).unwrap();
        Self { elf }
    }

    /// Assembles instructions; the first is at the entry point.
    pub fn assemble<'a>(name: &str, lines: impl IntoIterator<Item = &'a str>) -> Self {
        let lines: String = lines
            .into_iter()
            .map(|line| format!("{line:?},\n"))
            .collect();
        let source = format!(
            "#![no_std]\n#![no_main]\n\
             core::arch::global_asm!(\".globl _start\", \"_start:\",\n{lines});\n\
             #[panic_handler]\nfn panic(_: &core::panic::PanicInfo) -> ! {{ loop {{}} }}\n"
        );
        let path = temporary_file(name, "rs");
        fs::write(&path, source).unwrap();
        let program = Self::compile(name, &path, &[]);
        fs::remove_file(path).unwrap();
        program
    }

    /// The program as a file.
    pub fn elf(&self) -> &[u8] {
        &self.elf
    }

    fn u16(&self, at: usize) -> usize {
        u16::from_be_bytes(self.elf[at..][..2].try_into().unwrap()).into()
    }

    fn u32(&self, at: usize) -> u32 {
        u32::from_be_bytes(self.elf[at..][..4].try_into().unwrap())
    }

    /// Address of the first instruction.
    pub fn entry(&self) -> u32 {
        self.u32(24)
    }

    /// New memory with the program's loadable segments (ELF32, big-endian).
    pub fn load(&self) -> Ram {
        let ram = Ram::new(RAM_BYTES);
        let (table, size, count) = (self.u32(28) as usize, self.u16(42), self.u16(44));
        for header in (0..count).map(|n| table + n * size) {
            if self.u32(header) == 1 {
                let (offset, bytes) = (self.u32(header + 4), self.u32(header + 16));
                let data = &self.elf[offset as usize..][..bytes as usize];
                ram.load(self.u32(header + 8), data).unwrap();
            }
        }
        ram
    }
}

/// Calls the function at the program's entry point under the PowerPC ELF ABI
/// and returns its result. Panics if it does not return in time.
pub fn call(program: &Program, ram: &Ram, stack: u32, arguments: &[u32]) -> u32 {
    call_with(msr::FP | msr::VEC, program, ram, stack, arguments).unwrap()
}

/// Like `call`, with the given machine state. Returns an exception as an error.
pub fn call_with(
    msr: u32,
    program: &Program,
    ram: &Ram,
    stack: u32,
    arguments: &[u32],
) -> Result<u32, Exception> {
    const RETURN: u32 = 0xffff_fff0;
    let mut cpu = Cpu {
        pc: program.entry(),
        lr: RETURN,
        msr,
        ..Cpu::default()
    };
    cpu.gpr[1] = stack;
    cpu.gpr[3..][..arguments.len()].copy_from_slice(arguments);
    for _ in 0..200_000_000u64 {
        if cpu.pc == RETURN {
            return Ok(cpu.gpr[3]);
        }
        cpu.step(ram)
            .inspect_err(|error| println!("{error:x?} at {:#x}: {cpu:x?}", cpu.pc))?;
    }
    panic!("the program did not return: {cpu:x?}");
}

/// One instruction with the state before it and the state it must produce.
pub struct Case {
    text: String,
    before: Cpu,
    after: Cpu,
    exception: Option<Exception>,
}

/// A processor whose registers all hold different, recognisable values.
pub fn patterned_cpu() -> Cpu {
    Cpu {
        gpr: std::array::from_fn(|n| 0xdead_0000 + n as u32),
        fpr: std::array::from_fn(|n| 0x4010_0000_dead_0000 + n as u64),
        cr: 0x1248_1248,
        msr: msr::FP,
        lr: 0xcafe_0001,
        ctr: 0xcafe_0002,
        ..Cpu::default()
    }
}

impl Case {
    /// `after` starts as a copy of the state before the instruction: it sets
    /// only what must change. Everything else is checked to stay the same.
    pub fn new(text: &str, before: impl FnOnce(&mut Cpu), after: impl FnOnce(&mut Cpu)) -> Self {
        let mut start = patterned_cpu();
        before(&mut start);
        let mut end = start.clone();
        after(&mut end);
        Self {
            text: text.into(),
            before: start,
            after: end,
            exception: None,
        }
    }

    pub fn raises(text: &str, before: impl FnOnce(&mut Cpu), exception: Exception) -> Self {
        Self {
            exception: Some(exception),
            ..Self::new(text, before, |_| {})
        }
    }
}

/// Runs each case and returns the memory they shared. An expected `pc` is
/// relative to the case's own instruction; 0 means the next instruction, or
/// the same one if it raises an exception.
pub fn run_cases(name: &str, cases: Vec<Case>) -> Ram {
    let program = Program::assemble(name, cases.iter().map(|case| case.text.as_str()));
    let ram = program.load();
    let mut failures = String::new();
    for (address, case) in (program.entry()..).step_by(4).zip(cases) {
        let mut cpu = case.before;
        cpu.pc = address;
        let result = cpu.step(&ram);
        let mut expected = case.after;
        let offset = if case.exception.is_some() { 0 } else { 4 };
        expected.pc = match expected.pc {
            0 => address + offset,
            relative => address.wrapping_add(relative),
        };
        if expected.lr == NEXT {
            expected.lr = address + 4;
        }
        if result.err() != case.exception || cpu != expected {
            failures += &format!(
                "{}\n  result   {result:x?}\n  got      {cpu:x?}\n  expected {expected:x?}\n",
                case.text
            );
        }
    }
    assert!(failures.is_empty(), "\n{failures}");
    ram
}

/// As an expected `lr`: the address after the instruction.
pub const NEXT: u32 = 0xffff_fffd;
