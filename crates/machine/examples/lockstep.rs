//! Boots the same machine with the interpreter and the translator, side by
//! side, and stops at the first difference. With one engine it measures the
//! speed.
//!
//!     cargo run --release -p vblub-machine --example lockstep -- \
//!         both roms/openbios-ppc 60 [leopard.cdr [STEP]]
//!
//! In place of the DVD, `disk:FIRST.img,SECOND.img` starts from a hard disk.
//! The guest changes the images, so each machine needs its own copy. Settings
//! come from FIRST.nvram and SECOND.nvram if these files exist.
//!
//! These options come last: `--restore FILE` continues a saved machine, for
//! which the images have to be as they were then. `--save FILE` saves the
//! machine at the end, and `--screenshot FILE.ppm` writes its screen; both need
//! a single engine, which stops early after `--millions N` instructions. So the translator can start a system quickly, and the
//! comparison begin where it becomes interesting. `--processor 7400` starts with
//! the first G4, for Mac OS 9.1; a saved machine keeps its own processor.
//!
//! The registers, the events, the serial output and the result are compared
//! every STEP instructions (100000), the RAM every 10000 steps and at the end.

use std::{
    collections::HashSet,
    env,
    error::Error,
    fs::{self, File},
    path::Path,
    process::ExitCode,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};
use vblub_machine::{Drive, Machine, PVR_7400, PVR_7455, Picture, Port};
use vblub_ppc::{Bus, Cpu};

const RAM_BYTES: u32 = 512 << 20;
const STEPS_PER_MEMORY_COMPARISON: u64 = 10_000;
/// Time that passes for a processor that naps, in ticks of 40 ns
const NAP: u32 = 1000;

fn machine(
    firmware: &[u8],
    processor: u32,
    saved: Option<&str>,
    drive: Option<&str>,
    translate: bool,
) -> Result<Machine, Box<dyn Error>> {
    let mut machine = Machine::new(RAM_BYTES, firmware)?;
    machine.cpu.pvr = processor;
    let board = &machine.board;
    let disks = drive.and_then(|drive| drive.strip_prefix("disk:"));
    // The translator uses the last image, which is the only one if it runs alone.
    let disk = disks.and_then(|disks| {
        let mut disks = disks.split(',');
        if translate {
            disks.next_back()
        } else {
            disks.next()
        }
    });
    if let Some(path) = disk {
        let settings = Path::new(path).with_extension("nvram");
        if settings.exists() && !board.set_nvram(fs::read(settings)?) {
            return Err("the settings are damaged".into());
        }
        let image = File::options().read(true).write(true).open(path)?;
        board.connect(0, 0, Drive::HardDisk(Box::new(image)))?;
    }
    board.set_boot_arguments("-v debug=0x8 serial=1");
    // The same in all runs, so that they can be compared
    board.set_clock(3_600_000_000);
    board.use_screen();
    if let Some(path) = drive.filter(|_| disk.is_none()) {
        board.connect(1, 0, Drive::Disc(Box::new(File::open(path)?)))?;
    }
    if translate && !machine.use_translator()? {
        return Err("this processor cannot run translated code".into());
    }
    if let Some(path) = saved {
        machine = machine.restore(&mut File::open(path)?)?;
    }
    Ok(machine)
}

fn write_screen(machine: &Machine, path: &str) -> Result<(), Box<dyn Error>> {
    let mut picture = Picture::default();
    if !machine.board.read_screen(&mut picture) {
        return Err("the screen is off".into());
    }
    let mut image = format!("P6 {} {} 255\n", picture.width, picture.height).into_bytes();
    for pixel in &picture.pixels {
        image.extend(&pixel.to_be_bytes()[1..]);
    }
    fs::write(path, image)?;
    Ok(())
}

/// Takes an option and its value from the end of the arguments.
fn take_option(arguments: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let Some(at) = arguments.iter().position(|argument| argument == name) else {
        return Ok(None);
    };
    if at + 1 >= arguments.len() {
        return Err(format!("{name} needs a value"));
    }
    let value = arguments.remove(at + 1);
    arguments.remove(at);
    Ok(Some(value))
}

/// Tells whether a comparison still covers anything new. A guest that waits, or
/// has crashed, could run for hours without a difference.
#[derive(Default)]
struct Coverage {
    /// Pages of code and address spaces at the ends of steps, since the last
    /// report
    pages: HashSet<u32>,
    spaces: HashSet<[u32; 16]>,
    /// The same for `is_waiting`, with the steps they cover
    recent_pages: HashSet<u32>,
    steps: u64,
    naps: u64,
}

impl Coverage {
    /// Steps, or naps, after which the guest must have run code in at least so
    /// many pages. Its time base says nothing, because it can set that. The
    /// firmware loads Leopard's kernel in 3,000 million instructions with fewer.
    const STEPS: u64 = 60_000;
    /// A minute if all of them last as long as possible
    const NAPS: u64 = 60 * 25_000_000 / NAP as u64;
    const PAGES: usize = 20;

    /// Notes where the guest is after a step. Returns whether it only waits.
    fn is_waiting(&mut self, cpu: &Cpu) -> bool {
        let page = cpu.pc >> 12;
        self.pages.insert(page);
        self.spaces.insert(cpu.sr);
        self.recent_pages.insert(page);
        if cpu.is_napping() {
            self.naps += 1;
        } else {
            self.steps += 1;
        }
        if self.steps < Self::STEPS && self.naps < Self::NAPS {
            return false;
        }
        let waiting = self.recent_pages.len() < Self::PAGES;
        self.recent_pages.clear();
        (self.steps, self.naps) = (0, 0);
        waiting
    }

    fn report(&mut self) -> String {
        let text = format!(
            "{} pages of code, {} address spaces",
            self.pages.len(),
            self.spaces.len()
        );
        self.pages.clear();
        self.spaces.clear();
        text
    }
}

/// Runs some instructions. The result describes what could be observed.
fn step(machine: &mut Machine, count: u32) -> (String, Vec<u8>, bool) {
    let mut events = String::new();
    let result = machine.run(count, |pc, event| {
        events += &format!("{pc:08x} {event:x?}\n")
    });
    let stopped = result.is_err();
    if let Err(checkstop) = result {
        events += &format!("{checkstop:?}\n");
    }
    if machine.cpu.is_napping() {
        // Not beyond the moment when the decrementer wakes the processor
        machine.advance_time(NAP.min(machine.cpu.decrementer.saturating_add(1)));
    }
    (events, machine.board.take_serial_output(Port::A), stopped)
}

/// The first page where the memories differ
fn memory_difference(machines: &[Machine; 2]) -> Option<u32> {
    (0..RAM_BYTES).step_by(4096).find(|&address| {
        let [a, b] = machines.each_ref().map(|machine| {
            let page = machine.board.direct_page(address, false).unwrap();
            page.iter().map(|cell| cell.load(Relaxed))
        });
        !a.eq(b)
    })
}

fn compare(machines: &mut [Machine; 2], seconds: u64, count: u32) -> Result<(), String> {
    let start = Instant::now();
    let (mut steps, mut naps) = (0u64, 0u64);
    let mut report = 0;
    let mut coverage = Coverage::default();
    loop {
        let before = machines[0].cpu.pc;
        let [expected, actual] = machines.each_mut().map(|machine| step(machine, count));
        let [interpreter, translator] = &*machines;
        if expected != actual || interpreter.cpu != translator.cpu {
            return Err(format!(
                "different in the step after {steps} steps and {naps} naps, from pc {before:08x}\n\
                 interpreter: {}\n{:x?}\ntranslator: {}\n{:x?}",
                expected.0, interpreter.cpu, actual.0, translator.cpu
            ));
        }
        print!("{}{}", expected.0, String::from_utf8_lossy(&expected.1));
        if interpreter.cpu.is_napping() {
            naps += 1;
        } else {
            steps += 1;
        }
        let waiting = coverage.is_waiting(&interpreter.cpu);
        let finished = waiting || expected.2 || start.elapsed() >= Duration::from_secs(seconds);
        if (finished || (steps + naps).is_multiple_of(STEPS_PER_MEMORY_COMPARISON))
            && let Some(address) = memory_difference(machines)
        {
            return Err(format!(
                "after {steps} steps and {naps} naps, the memory differs in the page at {address:08x}"
            ));
        }
        let elapsed = start.elapsed().as_secs();
        if elapsed / 10 > report || finished {
            report = elapsed / 10;
            let pc = machines[0].cpu.pc;
            let millions = steps * u64::from(count) / 1_000_000;
            println!(
                "\n@{elapsed}s {millions}M instructions, {naps} naps, pc {pc:08x}, {}: no difference",
                coverage.report()
            );
        }
        if waiting {
            return Err("stopped: the guest only waits, or has crashed".into());
        }
        if finished {
            return Ok(());
        }
    }
}

fn measure(machine: &mut Machine, seconds: u64, count: u32, limit: u64) {
    let start = Instant::now();
    let (mut steps, mut naps) = (0u64, 0u64);
    let mut last = (0, 0);
    while start.elapsed() < Duration::from_secs(seconds)
        && steps * u64::from(count) < limit.saturating_mul(1_000_000)
    {
        let (events, output, stopped) = step(machine, count);
        print!("{events}{}", String::from_utf8_lossy(&output));
        if machine.cpu.is_napping() {
            naps += 1;
        } else {
            steps += 1;
        }
        let elapsed = start.elapsed().as_secs();
        if elapsed >= last.0 + 10 || stopped {
            let millions = steps * u64::from(count) / 1_000_000;
            let speed = (millions - last.1) / (elapsed - last.0).max(1);
            last = (elapsed, millions);
            println!("\n@{elapsed}s {millions}M instructions, now {speed} MIPS, {naps} naps");
        }
        if stopped {
            break;
        }
    }
    let instructions = (steps * u64::from(count)) as f64;
    let speed = instructions / start.elapsed().as_secs_f64() / 1e6;
    println!("\n{:.0}M instructions, {speed:.0} MIPS", instructions / 1e6);
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut arguments: Vec<String> = env::args().skip(1).collect();
    let limit = take_option(&mut arguments, "--millions")?;
    let limit = limit.map_or(Ok(u64::MAX), |limit| limit.parse())?;
    let processor = match take_option(&mut arguments, "--processor")?.as_deref() {
        None | Some("7455") => PVR_7455,
        Some("7400") => PVR_7400,
        Some(_) => return Err("--processor must be 7455 or 7400".into()),
    };
    let [restore, save, screenshot] =
        ["--restore", "--save", "--screenshot"].map(|name| take_option(&mut arguments, name));
    let (restore, save, screenshot) = (restore?, save?, screenshot?);
    let restore = restore.as_deref();
    let [mode, firmware, seconds, rest @ ..] = arguments.as_slice() else {
        return Err(
            "usage: lockstep both|interpreter|translator FIRMWARE SECONDS [DVD|disk:IMAGE,IMAGE [STEP]] \
             [--restore FILE] [--save FILE] [--screenshot FILE.ppm] [--millions N] [--processor 7400]".into(),
        );
    };
    let firmware = fs::read(firmware)?;
    let seconds = seconds.parse()?;
    let drive = rest.first().map(String::as_str);
    if mode == "both"
        && let Some(disks) = drive.and_then(|drive| drive.strip_prefix("disk:"))
        && !matches!(disks.split_once(','), Some((a, b)) if a != b)
    {
        return Err("each machine needs its own disk image".into());
    }
    let count = rest.get(1).map_or(Ok(100_000), |step| step.parse())?;
    match mode.as_str() {
        "both" => {
            let mut machines = [
                machine(&firmware, processor, restore, drive, false)?,
                machine(&firmware, processor, restore, drive, true)?,
            ];
            compare(&mut machines, seconds, count)?;
        }
        "interpreter" | "translator" => {
            let mut machine = machine(&firmware, processor, restore, drive, mode == "translator")?;
            measure(&mut machine, seconds, count, limit);
            if let Some(path) = screenshot {
                write_screen(&machine, &path)?;
            }
            if let Some(path) = save {
                machine.save(&mut File::create(path)?)?;
            }
        }
        _ => return Err(format!("unknown mode {mode}").into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
