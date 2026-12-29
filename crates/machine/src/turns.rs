//! Two processors that take turns in one thread.
//!
//! Each turn has the same length, so every run is the same, and every fault can
//! be repeated. There is one clock, and both turns move it on. So the time never
//! goes backwards from one processor to the other: an operating system compares
//! times that different processors read. For each to seem as fast as the only one
//! of a machine, twice as many instructions make a tick.

use crate::{
    Board, Clock, Event, INSTRUCTIONS_PER_TICK, Machine, Seat, repetition::waits_for_interrupt,
};
use std::io;
use vblub_jit::Jit;
use vblub_ppc::{Checkstop, Cpu, Reservation, msr};
use vblub_state::{Reader, State, StateError, Writer};

/// Instructions in a turn. With more of them, processors wait longer for each
/// other; with fewer, they change more often.
const TURN: u32 = 4000;

/// The second processor, and whose turn it is
pub(crate) struct Second {
    pub cpu: Cpu,
    pub translator: Option<Jit>,
    /// It waits for its reset line since power-on.
    pub is_held: bool,
    /// The processor whose turn it is, and what is left of the turn
    pub turn: u32,
    pub left: u32,
}

impl State for Second {
    fn save(&self, to: &mut Writer) {
        let Self {
            cpu,
            // It only remembers what it can find again.
            translator: _,
            is_held,
            turn,
            left,
        } = self;
        cpu.save(to);
        to.bool(*is_held);
        to.u32(*turn);
        to.u32(*left);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.cpu.restore(from)?;
        self.is_held = from.bool()?;
        self.turn = from.u32()?;
        from.check(self.turn < 2, "processor whose turn it is")?;
        self.left = from.u32()?;
        from.check((1..=TURN).contains(&self.left), "rest of the turn")
    }
}

/// The second processor before its start. The firmware of a real Mac has it
/// wait with the vectors in RAM, where the system puts a handler for the reset.
fn waiting(first: &Cpu) -> Cpu {
    Cpu {
        msr: 0,
        pvr: first.pvr,
        time_base: first.time_base,
        ..Cpu::new(1)
    }
}

impl Machine {
    /// Adds a second processor of the same kind. It waits until the guest pulls
    /// its reset line, one of KeyLargo. To be called before the machine starts.
    pub fn add_processor(&mut self) -> io::Result<()> {
        self.board.add_processor();
        self.clock = Clock::new(2 * INSTRUCTIONS_PER_TICK);
        self.second = Some(Box::new(Second {
            cpu: waiting(&self.cpu),
            translator: None,
            is_held: true,
            turn: 0,
            left: TURN,
        }));
        if self.translator.is_some() {
            self.use_translator()?;
        }
        Ok(())
    }

    /// The second processor, if there is one
    pub fn second_cpu(&mut self) -> Option<&mut Cpu> {
        self.second.as_mut().map(|second| &mut second.cpu)
    }

    /// The second processor waits again, as after power-on.
    pub(crate) fn hold_second(&mut self) {
        if let Some(second) = &mut self.second {
            second.cpu = waiting(&self.cpu);
            second.is_held = true;
            (second.turn, second.left) = (0, TURN);
            self.board.take_notices();
            self.board.take_resets();
        }
    }

    /// The processor with this number, which has to exist
    pub(crate) fn seat(&mut self, number: u32) -> Seat<'_> {
        let Self {
            cpu,
            board,
            clock,
            translator,
            second,
            colleague: _,
        } = self;
        let (cpu, other, translator) = match second {
            None => (cpu, None, translator),
            Some(second) => {
                let Second {
                    cpu: other,
                    translator: other_translator,
                    ..
                } = &mut **second;
                if number == 0 {
                    (cpu, Some(other), translator)
                } else {
                    (other, Some(cpu), other_translator)
                }
            }
        };
        Seat {
            number,
            cpu,
            other,
            translator,
            board,
            clock,
        }
    }

    /// Whether the processor has something to do
    fn is_awake(&mut self, number: u32) -> bool {
        if number != 0 && self.second.as_ref().is_none_or(|second| second.is_held) {
            return false;
        }
        let Seat { cpu, board, .. } = self.seat(number);
        !cpu.is_napping() || cpu.msr & msr::EE != 0 && is_interrupted(number, cpu, board)
    }

    /// [`is_idle`](Self::is_idle) for two processors. What one did can wake or
    /// start the other, which only sees it in its own turn.
    pub(crate) fn both_are_idle(&self, second: &Second) -> bool {
        let is_idle = |number, cpu: &Cpu| {
            let is_interrupted = is_interrupted(number, cpu, &self.board);
            if cpu.is_napping() {
                cpu.msr & msr::EE == 0 || !is_interrupted
            } else {
                !is_interrupted && waits_for_interrupt(cpu, &self.board)
            }
        };
        !self.board.has_resets()
            && is_idle(0, &self.cpu)
            && (second.is_held || is_idle(1, &second.cpu))
    }

    /// [`run`](Self::run) for two processors. The turn of one that sleeps passes
    /// too, but only as time. Stops early if both sleep and none is to start.
    pub(crate) fn run_turns(
        &mut self,
        count: u32,
        on_event: &mut impl FnMut(u32, Event),
    ) -> Result<(), Checkstop> {
        let mut left = count;
        while left > 0
            && let Some(second) = &self.second
        {
            let (number, slice) = (second.turn, second.left.min(left));
            let finished = if self.is_awake(number) {
                slice - self.seat(number).run(slice, on_event)?
            } else if self.is_awake(1 - number) || self.board.has_resets() {
                let mut seat = self.seat(number);
                let slice = slice.min(seat.instructions_until_deadline());
                seat.finish_instructions(slice);
                slice
            } else {
                break;
            };
            left -= finished;
            if let Some(second) = &mut self.second {
                second.left -= finished;
                if second.left == 0 {
                    self.end_turn();
                }
            }
        }
        Ok(())
    }

    fn end_turn(&mut self) {
        let Some(second) = &mut self.second else {
            return;
        };
        let notices = self.board.take_notices();
        let (this, other, translator) = if second.turn == 0 {
            (&mut self.cpu, &mut second.cpu, &mut second.translator)
        } else {
            (&mut second.cpu, &mut self.cpu, &mut self.translator)
        };
        // `stwcx.` only compares the value. The other could change it and change
        // it back.
        this.reservation = Reservation::NONE;
        // One that waits for its start has nothing to forget.
        let is_held = second.turn == 0 && second.is_held;
        if !notices.is_empty() && !is_held {
            other.obey(&notices);
            if let Some(translator) = translator {
                translator.obey(&notices);
            }
        }
        (second.turn, second.left) = (1 - second.turn, TURN);

        let resets = self.board.take_resets();
        if resets & 1 != 0 {
            reset(&mut self.cpu, &mut self.translator);
        }
        if resets & 2 != 0 {
            second.is_held = false;
            reset(&mut second.cpu, &mut second.translator);
        }
    }
}

fn is_interrupted(number: u32, cpu: &Cpu, board: &Board) -> bool {
    board.interrupts(number) || cpu.decrementer_pending
}

pub(crate) fn reset(cpu: &mut Cpu, translator: &mut Option<Jit>) {
    cpu.soft_reset();
    cpu.clear_translations();
    if let Some(translator) = translator {
        translator.clear();
    }
}
