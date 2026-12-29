//! Runs a machine without a window, for finding out what a guest does: prints
//! the serial output, everything that is not implemented, and every ten
//! seconds where the guest is, with the return addresses on its stack.
//!
//!     cargo run --release -p vblub-machine --example trace -- \
//!         --firmware roms/openbios-ppc --dvd leopard.cdr --seconds 200 \
//!         --screenshot screen.ppm --commands commands.txt
//!
//! `--commands` names a file that need not exist yet. Whenever it appears, its
//! lines are carried out and the file is removed, so write it under another
//! name and rename it:
//!
//!     move X Y        pointer, in pixels of the screen
//!     down / up       first mouse button
//!     press / release HEX    key, as a USB usage number
//!     type TEXT       serial input, with a return at the end
//!     run N           N million instructions before the next command

use std::{
    collections::HashMap,
    env,
    error::Error,
    fs::{self, File},
    io::{self, Write},
    process::ExitCode,
    time::{Duration, Instant},
};
use vblub_machine::{Drive, Machine, Picture, Port};
use vblub_ppc::Bus;

const USAGE: &str = "\
usage: trace --firmware FILE [--memory MB] [--disk FILE] [--dvd FILE]
             [--boot-args TEXT] [--seconds N] [--screenshot FILE.ppm]
             [--commands FILE] [--interpreter]
--disk opens the image for writing.";

/// Instructions between looks at the guest
const STEP: u32 = 10_000;
/// Time that passes for a processor that naps, in ticks of 40 ns
const NAP: u32 = 250;
const REPORT: Duration = Duration::from_secs(10);
const MOST_EVENTS: usize = 300;

struct Tracer {
    machine: Machine,
    instructions: u64,
    events: usize,
    /// How often a step ended in each block of 64 bytes
    places: HashMap<u32, u32>,
    screenshot: Option<String>,
    picture: Picture,
}

impl Tracer {
    /// One step. An error says that the processor stopped.
    fn step(&mut self) -> Result<(), Box<dyn Error>> {
        let events = &mut self.events;
        let result = self.machine.run(STEP, |pc, event| {
            *events += 1;
            if *events <= MOST_EVENTS {
                println!("\n[{pc:08x} {event:x?}]");
            }
        });
        result.map_err(|checkstop| format!("the processor stopped: {checkstop:?}"))?;
        if self.machine.cpu.is_napping() {
            self.machine.advance_time(NAP);
        } else {
            self.instructions += u64::from(STEP);
        }
        *self.places.entry(self.machine.cpu.pc & !63).or_default() += 1;
        for port in [Port::A, Port::B] {
            let output = self.machine.board.take_serial_output(port);
            if !output.is_empty() {
                print!("{}", String::from_utf8_lossy(&output).replace('\r', ""));
                io::stdout().flush()?;
            }
        }
        Ok(())
    }

    fn command(&mut self, line: &str) -> Result<(), Box<dyn Error>> {
        println!("\n* {line}");
        let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
        let board = self.machine.board.clone();
        let key = || u8::from_str_radix(rest, 16);
        match name {
            "move" => {
                board.read_screen(&mut self.picture);
                let (x, y) = rest.split_once(' ').ok_or("move needs X and Y")?;
                let scale = |value: &str, size: usize| -> Result<u16, Box<dyn Error>> {
                    let last = size.saturating_sub(1).max(1);
                    Ok((value.parse::<usize>()?.min(last) * 0x7fff / last) as u16)
                };
                let x = scale(x, self.picture.width)?;
                let y = scale(y, self.picture.height)?;
                board.use_pointer(|pointer| pointer.move_to(x, y));
            }
            "down" => board.use_pointer(|pointer| pointer.set_button(0, true)),
            "up" => board.use_pointer(|pointer| pointer.set_button(0, false)),
            "press" => {
                let key = key()?;
                board.use_keyboard(|keyboard| keyboard.set_key(key, true));
            }
            "release" => {
                let key = key()?;
                board.use_keyboard(|keyboard| keyboard.set_key(key, false));
            }
            "type" => board.send_serial_input(Port::A, format!("{rest}\r").as_bytes()),
            "run" => {
                for _ in 0..rest.parse::<u64>()? * 1_000_000 / u64::from(STEP) {
                    self.step()?;
                }
            }
            _ => println!("unknown command"),
        }
        Ok(())
    }

    /// A word at a guest address, if it is in plain memory
    fn word(&self, address: u32) -> Option<u32> {
        let board = &*self.machine.board;
        let physical = self.machine.cpu.data_address(board, address & !3, false)?;
        board.direct_page(physical, false)?;
        board.read_u32(physical).ok()
    }

    fn report(&mut self, elapsed: Duration) -> io::Result<()> {
        let cpu = &self.machine.cpu;
        print!(
            "\n@{}s {}M instructions, pc {:08x} lr {:08x} msr {:08x}, called from",
            elapsed.as_secs(),
            self.instructions / 1_000_000,
            cpu.pc,
            cpu.lr,
            cpu.msr
        );
        let mut frame = cpu.gpr[1];
        for _ in 0..12 {
            // Every frame begins with the address of the one before. The
            // return address is stored in the caller's.
            let Some(next) = self.word(frame).filter(|next| *next > frame) else {
                break;
            };
            print!(" {:08x}", self.word(next.wrapping_add(8)).unwrap_or(0));
            frame = next;
        }
        println!();
        if let Some(path) = &self.screenshot
            && self.machine.board.read_screen(&mut self.picture)
        {
            let picture = &self.picture;
            let mut image = format!("P6 {} {} 255\n", picture.width, picture.height).into_bytes();
            for pixel in &picture.pixels {
                image.extend(&pixel.to_be_bytes()[1..]);
            }
            // Never leaves a half-written file for whoever is watching
            let unfinished = format!("{path}.new");
            fs::write(&unfinished, image)?;
            fs::rename(unfinished, path)?;
        }
        Ok(())
    }

    fn finish(&self) {
        println!("\n{:x?}\n{} events", self.machine.cpu, self.events);
        let mut places: Vec<_> = self.places.iter().collect();
        places.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        print!("most often at");
        for (place, count) in places.iter().take(12) {
            print!(" {place:08x} ({count})");
        }
        println!();
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut options: HashMap<String, String> = HashMap::new();
    let mut arguments = env::args().skip(1);
    while let Some(name) = arguments.next() {
        let value = match name.as_str() {
            "--interpreter" => String::new(),
            "--firmware" | "--memory" | "--disk" | "--dvd" | "--boot-args" | "--seconds"
            | "--screenshot" | "--commands" => arguments.next().ok_or(USAGE)?,
            _ => return Err(USAGE.into()),
        };
        options.insert(name, value);
    }
    let option = |name: &str| options.get(name).map(String::as_str);

    let megabytes: u32 = option("--memory").unwrap_or("512").parse()?;
    let seconds = Duration::from_secs(option("--seconds").unwrap_or("60").parse()?);
    let firmware = fs::read(option("--firmware").ok_or(USAGE)?)?;
    let bytes = megabytes.checked_mul(1 << 20).ok_or("too much memory")?;
    let mut machine = Machine::new(bytes, &firmware)?;
    machine.board.set_clock(3_600_000_000);
    if let Some(path) = option("--disk") {
        let file = File::options().read(true).write(true).open(path)?;
        machine
            .board
            .connect(0, 0, Drive::HardDisk(Box::new(file)))?;
    }
    if let Some(path) = option("--dvd") {
        machine
            .board
            .connect(1, 0, Drive::Disc(Box::new(File::open(path)?)))?;
    }
    let boot_arguments = option("--boot-args").unwrap_or("-v debug=0x8 serial=1");
    if !machine.board.set_boot_arguments(boot_arguments) {
        return Err("the boot arguments are too long".into());
    }
    if option("--screenshot").is_some() {
        machine.board.use_screen();
    }
    if option("--interpreter").is_none() && !machine.use_translator()? {
        println!("this processor cannot run translated code; interpreting");
    }

    let mut tracer = Tracer {
        machine,
        instructions: 0,
        events: 0,
        places: HashMap::new(),
        screenshot: option("--screenshot").map(str::to_owned),
        picture: Picture::default(),
    };
    let commands = option("--commands");
    let start = Instant::now();
    let mut next_report = REPORT;
    while start.elapsed() < seconds {
        for _ in 0..10 {
            if let Err(error) = tracer.step() {
                tracer.finish();
                return Err(error);
            }
        }
        if let Some(path) = commands
            && let Ok(text) = fs::read_to_string(path)
        {
            fs::remove_file(path)?;
            for line in text.lines().filter(|line| !line.is_empty()) {
                if let Err(error) = tracer.command(line) {
                    println!("{error}");
                }
            }
        }
        if start.elapsed() >= next_report {
            next_report += REPORT;
            tracer.report(start.elapsed())?;
        }
    }
    tracer.report(start.elapsed())?;
    tracer.finish();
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
