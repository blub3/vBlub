//! A Power Mac with a G4: the board around the processor from `vblub-ppc`.

mod ata;
mod board;
mod dbdma;
mod disc;
mod disk_wait;
mod display;
mod firmware_config;
mod gmac;
mod graphics;
mod host_time;
mod image;
mod macio;
mod meeting;
mod nvram;
mod openpic;
mod pci;
mod phy;
mod pmu;
mod pmu_lengths;
mod repetition;
mod saved;
mod screamer;
mod serial;
mod storage;
mod together;
mod turns;
mod uninorth;
mod usb;
mod via;

pub use ata::{Drive, Image};
pub use board::{Board, Event, NVRAM_BYTES};
pub use disk_wait::DiskWait;
pub use display::{Picture, WatchedScreen};
pub use graphics::{CardMemory, CardProblem, CardRom, CardRomError, Painter};
pub use image::ImageError;
pub use saved::RestoreError;
pub use screamer::Speaker;
pub use serial::Port;
pub use together::Work;
pub use usb::{Failure, Gamepad, Handed, Keyboard, Order, PadState, Pointer, Remote, Reply, Speed};
pub use vblub_ppc::{PVR_7400, PVR_7455};
pub use vblub_radeon::{
    device::{Memory as CardCells, PixelCopy},
    draw::Draw,
    recording::Recording,
};

use std::{io, iter, num::NonZeroU32, sync::Arc, thread, time::Duration};
use together::Colleague;
use turns::Second;
use vblub_jit::Jit;
use vblub_ppc::{Checkstop, Cpu, msr};

/// Ticks of the time base per second: a quarter of a 100 MHz bus clock
pub const TIME_BASE_HZ: u32 = 25_000_000;

/// The time of so many instructions is one tick: the processor seems to run at
/// 1 GHz and to finish one instruction with each cycle.
const INSTRUCTIONS_PER_TICK: u32 = 1_000_000_000 / TIME_BASE_HZ;

/// The processor and its board.
///
/// Time passes with the instructions that the processor executes, not with the
/// clock of the host. Darwin counts instructions during a known time to find
/// the processor's speed, and an interpreter is too slow for that. It also
/// makes every run the same. Whoever wants the guest's time to follow the host's
/// clock adds what is missing with [`Machine::advance_time`]. Only processors with
/// [threads](Machine::use_threads) follow it by themselves.
pub struct Machine {
    pub cpu: Cpu,
    /// Other threads use it too, for example to show the screen.
    pub board: Arc<Board>,
    clock: Clock,
    /// Runs the processor faster than the interpreter, with the same results
    translator: Option<Jit>,
    /// None only while it runs in its own thread
    second: Option<Box<Second>>,
    colleague: Option<Colleague>,
}

/// The time of the whole machine
struct Clock {
    /// Ticks of the time base since the start
    now: u64,
    /// Instructions since the last tick
    instructions: u32,
    instructions_per_tick: NonZeroU32,
}

impl Clock {
    fn new(instructions_per_tick: u32) -> Self {
        Self {
            now: 0,
            instructions: 0,
            instructions_per_tick: NonZeroU32::new(instructions_per_tick)
                .expect("there are instructions in every tick"),
        }
    }

    /// Lets the time of some instructions pass and returns the ticks in it.
    fn finish_instructions(&mut self, count: u32) -> u32 {
        self.instructions += count;
        // Often there is only one instruction, and a division takes long.
        if self.instructions < self.instructions_per_tick.get() {
            return 0;
        }
        let ticks = self.instructions / self.instructions_per_tick;
        self.instructions %= self.instructions_per_tick;
        ticks
    }

    /// Instructions until so many ticks are over
    fn instructions_until(&self, ticks: u64) -> u32 {
        let instructions = ticks.saturating_mul(self.instructions_per_tick.get().into());
        let instructions = instructions.saturating_sub(self.instructions.into());
        instructions.try_into().unwrap_or(u32::MAX)
    }
}

/// Ticks until the decrementer of a processor passes zero
fn ticks_of_decrementer(cpu: &Cpu) -> u64 {
    if cpu.decrementer >> 31 == 0 {
        u64::from(cpu.decrementer) + 1
    } else {
        u64::MAX
    }
}

/// Ticks until the time matters: a device has something to do, or a decrementer
/// passes zero
fn ticks_until_deadline<'a>(
    board: &Board,
    clock: &Clock,
    processors: impl Iterator<Item = &'a Cpu>,
) -> u64 {
    let device = board.deadline().saturating_sub(clock.now).max(1);
    if board.time_base_runs() {
        processors.map(ticks_of_decrementer).fold(device, u64::min)
    } else {
        device
    }
}

/// One processor with everything it needs to run
struct Seat<'a> {
    number: u32,
    cpu: &'a mut Cpu,
    /// The other processor, whose time passes as well
    other: Option<&'a mut Cpu>,
    translator: &'a mut Option<Jit>,
    board: &'a Board,
    clock: &'a mut Clock,
}

impl Machine {
    /// A machine just after power-on. `firmware` is an ELF file or the plain
    /// contents of the ROM.
    pub fn new(ram_bytes: u32, firmware: &[u8]) -> Result<Self, ImageError> {
        Self::with_board(Board::new(ram_bytes), firmware)
    }

    /// A machine with the Radeon of this ROM instead of the simple graphics card
    pub fn with_radeon(
        ram_bytes: u32,
        firmware: &[u8],
        card_rom: CardRom,
    ) -> Result<Self, ImageError> {
        Self::with_board(Board::with_radeon(ram_bytes, card_rom), firmware)
    }

    fn with_board(board: Board, firmware: &[u8]) -> Result<Self, ImageError> {
        image::load_firmware(&board, firmware)?;
        Ok(Self {
            cpu: Cpu::new(0),
            board: Arc::new(board),
            clock: Clock::new(INSTRUCTIONS_PER_TICK),
            translator: None,
            second: None,
            colleague: None,
        })
    }

    /// Translates the guest's code from now on, if this computer can run the
    /// result. Returns whether it can. Afterwards, only the guest may change
    /// code, the page table, and registers that translate addresses.
    pub fn use_translator(&mut self) -> io::Result<bool> {
        if Jit::is_supported() {
            let translator = || match self.board.company() {
                Some(company) => Jit::in_company(company.counters.clone()),
                None => Jit::new(self.clock.instructions_per_tick),
            };
            self.translator = Some(translator()?);
            if let Some(second) = &mut self.second {
                second.translator = Some(translator()?);
            }
        }
        Ok(self.translator.is_some())
    }

    /// Starts the machine again, as its reset button would. To be called after
    /// [`Event::Restart`]. Drives, clock and settings memory keep their
    /// contents.
    pub fn restart(&mut self) {
        self.board.restart();
        self.reset_processor();
        self.hold_second();
    }

    fn reset_processor(&mut self) {
        self.cpu = Cpu {
            time_base: self.cpu.time_base,
            pvr: self.cpu.pvr,
            ..Cpu::new(0)
        };
        if let Some(translator) = &mut self.translator {
            translator.clear();
        }
    }

    /// Ends the sleep of the machine if somebody pressed a key or a button. The
    /// processor had no power. Its firmware sees that RAM still holds a system
    /// and goes on there. OpenBIOS cannot do that, so this does it.
    fn wake(&mut self) {
        if let Some(address) = self.board.take_wake() {
            self.reset_processor();
            self.hold_second();
            self.cpu.pc = address & !3;
            self.cpu.msr = 0;
        }
    }

    /// Whether nothing happens until the next interrupt: the processor naps, or
    /// goes through a loop without any effect.
    pub fn is_idle(&self) -> bool {
        if let Some(second) = &self.second {
            return self.both_are_idle(second);
        }
        self.cpu.is_napping() || repetition::waits_for_interrupt(&self.cpu, &self.board)
    }

    /// Ticks of the time base since the start. The guest cannot change them, as
    /// it can the time base itself.
    pub fn now(&self) -> u64 {
        self.clock.now
    }

    /// How many instructions make a tick of the time base. With two processors,
    /// those of both count.
    pub fn instructions_per_tick(&self) -> u32 {
        self.clock.instructions_per_tick.get()
    }

    /// Ticks until a device has something to do, or a timer of a processor ends.
    /// Until then, nothing wakes an idle guest except what comes from outside.
    pub fn ticks_until_deadline(&self) -> u64 {
        let second = self.second.as_ref().map(|second| &second.cpu);
        let processors = iter::once(&self.cpu).chain(second);
        ticks_until_deadline(&self.board, &self.clock, processors)
    }

    /// Lets time pass without instructions, for a processor that is idle or
    /// slower than it should be.
    pub fn advance_time(&mut self, ticks: u32) {
        self.seat(0).advance_time(ticks);
    }

    /// Lets the guest go on while a hard disk is slow, as a real one does. Then no
    /// two runs are the same. To be called when the drives are connected.
    pub fn use_drive_threads(&mut self) -> io::Result<()> {
        self.board.use_drive_threads()
    }

    /// For a guest that has nothing to do: waits until a drive has finished, or
    /// until `time` is over. Returns false at once if no drive is at work.
    pub fn wait_for_drives(&self, time: Duration) -> bool {
        self.board.wait_for_drives(time)
    }

    /// For a machine that does not run: goes on with what its drives do, for about
    /// this long. Returns whether they have finished everything. Unlike saving, this
    /// comes back even if an image waits for something.
    pub fn finish_drives(&self, time: Duration) -> bool {
        let is_waiting = self.wait_for_drives(time);
        self.board.check_drives();
        let is_finished = !self.board.drives_are_working();
        if !is_finished && !is_waiting {
            thread::sleep(time);
        }
        is_finished
    }

    /// Runs up to `count` instructions. Calls `on_event` for everything the
    /// guest did that the board does not implement, with the address of the
    /// instruction. Stops early if the processor naps. With
    /// [threads](Self::use_threads), it runs as long as these instructions take at
    /// full speed.
    pub fn run(
        &mut self,
        count: u32,
        mut on_event: impl FnMut(u32, Event),
    ) -> Result<(), Checkstop> {
        // Nothing else ends a nap without interrupts.
        if self.cpu.is_napping() && self.cpu.msr & msr::EE == 0 {
            self.wake();
        }
        self.board.watch_disks();
        if self.colleague.is_some() {
            return self.run_together(count, &mut on_event);
        }
        if self.second.is_some() {
            return self.run_turns(count, &mut on_event);
        }
        self.seat(0).run(count, &mut on_event)?;
        Ok(())
    }
}

impl Seat<'_> {
    fn advance_time(&mut self, ticks: u32) {
        self.clock.now += u64::from(ticks);
        if self.board.time_base_runs() {
            self.cpu.advance_time(ticks);
            if let Some(other) = &mut self.other {
                other.advance_time(ticks);
            }
        }
        self.board.set_time(self.clock.now);
    }

    /// Lets the time of some instructions pass.
    fn finish_instructions(&mut self, count: u32) {
        let ticks = self.clock.finish_instructions(count);
        if ticks != 0 {
            self.advance_time(ticks);
        }
    }

    /// Instructions until the time matters
    fn instructions_until_deadline(&self) -> u32 {
        let processors = iter::once(&*self.cpu).chain(self.other.as_deref());
        let ticks = ticks_until_deadline(self.board, self.clock, processors);
        self.clock.instructions_until(ticks)
    }

    fn interrupt_is_pending(&self) -> bool {
        self.cpu.msr & msr::EE != 0 && (self.cpu.external_interrupt || self.cpu.decrementer_pending)
    }

    /// Runs up to `count` instructions and returns how many are left because the
    /// processor naps.
    fn run(&mut self, count: u32, on_event: &mut impl FnMut(u32, Event)) -> Result<u32, Checkstop> {
        let mut left = count;
        while left > 0 {
            self.board.check_drives();
            self.cpu.external_interrupt = self.board.interrupts(self.number);
            let pending = self.interrupt_is_pending();
            let slice = left.min(self.instructions_until_deadline());
            if let Some(translator) = self.translator
                && !pending
                && !self.cpu.is_napping()
                // Translated code expects a time base that runs.
                && self.board.time_base_runs()
            {
                let finished =
                    translator.run(self.cpu, self.board, slice, self.clock.instructions)?;
                self.finish_instructions(finished);
                left -= finished;
                if finished == slice {
                    continue;
                }
            }
            let pc = self.cpu.pc;
            let result = match self.translator {
                Some(translator) => translator.interpret(self.cpu, self.board),
                None => self.cpu.run_instruction(self.board),
            };
            if self.board.has_events() {
                for event in self.board.take_events() {
                    on_event(pc, event);
                }
            }
            result?;
            if self.cpu.is_napping() {
                break;
            }
            left -= 1;
            self.finish_instructions(1);
        }
        Ok(left)
    }
}
