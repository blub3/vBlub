//! Two processors that run at the same time, each in a thread of its own.
//!
//! Between two calls of [`Machine::run`], both stand still, and the machine is
//! the same as one whose processors take turns. So it can be saved, stopped and
//! started again in the same way. Inside, the first processor runs in the thread
//! of the caller, and also takes care of the devices when their time comes. The
//! second one goes to its own thread, and comes back at the end.
//!
//! The time follows the host's clock, so no two runs are the same.

use crate::{
    Board, Event, Machine,
    board::Access,
    host_time::HostTime,
    meeting::Meeting,
    ticks_of_decrementer,
    turns::{self, Second},
};
use std::{
    hint, io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, RecvError, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vblub_jit::Jit;
use vblub_ppc::{Bus, BusError, Checkstop, Counters, Cpu, Notices, Reservation, msr};

/// Instructions until a processor looks whether somebody wants something from
/// it. That takes a few microseconds.
const SLICE: u32 = 4000;

/// What the processors share
#[derive(Default)]
pub(crate) struct Company {
    pub meeting: Arc<Meeting>,
    pub time: HostTime,
    pub counters: Arc<Counters>,
}

impl Company {
    /// Lets processors that sleep look again. One bit for each
    pub fn wake(&self, processors: u32) {
        for number in 0..crate::meeting::PROCESSORS {
            if processors >> number & 1 != 0 {
                self.meeting.wake(number);
            }
        }
    }
}

/// What processors with threads have done since the start of the machine
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Of all processors together
    pub instructions: u64,
    /// For how many ticks of the time base each was awake, added up
    pub ticks: u64,
}

impl Work {
    fn add(&mut self, other: Self) {
        self.instructions += other.instructions;
        self.ticks += other.ticks;
    }
}

/// The board as one of the processors sees it. It takes care that nobody waits
/// for a processor that waits itself.
struct Place<'a> {
    board: &'a Board,
    company: &'a Company,
    number: usize,
    /// It is at a device or stands, so it has to go on before the next
    /// instruction. Only its own thread uses this and the next one.
    has_stopped: AtomicBool,
    /// The others may not have learned yet what it told them.
    has_announced: AtomicBool,
}

impl Place<'_> {
    /// To be called before every access. Returns whether nobody waits for this one,
    /// so that the board has to look what is there after it has locked the devices.
    fn visit(&self, address: u32) -> bool {
        if self.has_stopped.load(Relaxed) {
            // Another part of the same instruction was at a device.
            return self.board.can_change(address);
        }
        let is_device = self.board.is_device(address);
        if is_device {
            self.has_stopped.store(true, Relaxed);
            self.company.meeting.visit_device(self.number);
        }
        is_device
    }

    fn announce(&self, add: impl Fn(&mut Notices)) {
        self.has_announced.store(true, Relaxed);
        self.company.meeting.announce(self.number, add);
    }

    fn stand(&self) {
        self.has_stopped.store(true, Relaxed);
        self.company.meeting.stand(self.number);
    }

    /// Goes on if it has stopped. Otherwise, only looks whether somebody wants
    /// something. The processor has to obey the answer.
    fn go_on(&self) -> Option<Notices> {
        let meeting = &self.company.meeting;
        if self.has_stopped.load(Relaxed) {
            self.has_stopped.store(false, Relaxed);
            Some(meeting.go_on(self.number))
        } else {
            meeting.look(self.number)
        }
    }
}

/// Also after a panic: the others would wait for ever.
impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.stand();
    }
}

macro_rules! access {
    ($read:ident, $write:ident, $type:ty) => {
        fn $read(&self, address: u32) -> Result<$type, BusError> {
            if self.visit(address) {
                let mut data = [0; size_of::<$type>()];
                let access = Access::Read(&mut data);
                self.board.access_what_is_there(address, access)?;
                return Ok(<$type>::from_be_bytes(data));
            }
            self.board.$read(address)
        }

        fn $write(&self, address: u32, value: $type) -> Result<(), BusError> {
            if self.visit(address) {
                let data = &value.to_be_bytes();
                return self
                    .board
                    .access_what_is_there(address, Access::Write(data));
            }
            self.board.$write(address, value)
        }
    };
}

impl Bus for Place<'_> {
    access!(read_u8, write_u8, u8);
    access!(read_u16, write_u16, u16);
    access!(read_u32, write_u32, u32);
    access!(read_u64, write_u64, u64);

    fn compare_exchange_u32(
        &self,
        address: u32,
        expected: u32,
        new: u32,
    ) -> Result<bool, BusError> {
        self.visit(address);
        self.board.compare_exchange_u32(address, expected, new)
    }

    fn reservation_version(&self, address: u32) -> u64 {
        self.company.counters.version(address)
    }

    fn store_reserved(&self, held: Reservation, new: u32) -> Result<bool, BusError> {
        self.visit(held.address);
        let exchange = || {
            self.board
                .compare_exchange_u32(held.address, held.value, new)
        };
        self.company.counters.store(held, exchange)
    }

    fn direct_page(&self, address: u32, store: bool) -> Option<&[AtomicU64]> {
        self.board.direct_page(address, store)
    }

    fn has_reservations(&self, address: u32) -> bool {
        self.board.has_reservations(address)
    }

    fn direct_pages_version(&self) -> u32 {
        self.board.direct_pages_version()
    }

    fn is_called(&self) -> bool {
        self.company.meeting.is_called(self.number)
    }

    fn announce_translation(&self, address: u32) {
        self.announce(|notices| notices.add_translation(address));
    }

    fn announce_code(&self, physical: u32) {
        self.announce(|notices| notices.add_code(physical));
    }

    fn wait_for_others(&self) {
        // Most of them follow no announcement.
        if self.has_announced.load(Relaxed) {
            self.has_announced.store(false, Relaxed);
            self.has_stopped.store(true, Relaxed);
            self.company.meeting.wait_for_others(self.number);
        }
    }
}

/// One of the processors while it runs
struct Runner<'a> {
    place: Place<'a>,
    cpu: &'a mut Cpu,
    translator: &'a mut Option<Jit>,
    /// It waits for its reset line since power-on.
    is_held: &'a mut bool,
    /// What the time bases had counted when that of this processor was right
    counted: u64,
    work: Work,
}

impl<'a> Runner<'a> {
    fn new(
        number: usize,
        board: &'a Board,
        cpu: &'a mut Cpu,
        translator: &'a mut Option<Jit>,
        is_held: &'a mut bool,
        counted: u64,
    ) -> Self {
        let place = Place {
            board,
            company: board.company().expect("there are threads"),
            number,
            // Nobody runs at the beginning.
            has_stopped: AtomicBool::new(true),
            has_announced: AtomicBool::new(false),
        };
        Self {
            place,
            cpu,
            translator,
            is_held,
            counted,
            work: Work::default(),
        }
    }

    /// Runs from now on, and learns what the others changed.
    fn go_on(&mut self) {
        if let Some(notices) = self.place.go_on()
            && !notices.is_empty()
        {
            self.cpu.obey(&notices);
            if let Some(translator) = self.translator {
                translator.obey(&notices);
            }
        }
    }

    /// Brings the time base and the decrementer up to date, and returns the time
    /// of the machine.
    fn follow_time(&mut self) -> u64 {
        // While this processor runs, nobody stops the time bases, or lets them go
        // on.
        let now = self.place.company.time.now();
        self.follow_time_to(now);
        now
    }

    fn follow_time_to(&mut self, now: u64) {
        let count = self.place.company.time.time_base(now);
        let mut ticks = count - self.counted;
        self.counted = count;
        while ticks != 0 {
            let part = ticks.min(u32::MAX.into());
            self.cpu.advance_time(part as u32);
            ticks -= part;
        }
    }

    /// Runs until the end of the meeting, or until `end` if it is the first one.
    /// That one also stops when nobody has anything to do. One that has work does
    /// at least `least` instructions, even if the host gave its thread no time
    /// until the end: others may wait for it.
    fn run(
        &mut self,
        end: u64,
        least: u32,
        on_event: &mut impl FnMut(u32, Event),
    ) -> Result<(), Checkstop> {
        // The time bases begin each run with the time of the machine. This thread
        // may come late, and then the processor was slow.
        let start = self.counted;
        let slept = self.work_until(start, end, least, on_event)?;
        let passed = self.place.company.time.now() - start;
        self.work.ticks += passed.saturating_sub(slept);
        Ok(())
    }

    /// Returns for how many ticks the processor slept since `start`.
    fn work_until(
        &mut self,
        start: u64,
        end: u64,
        least: u32,
        on_event: &mut impl FnMut(u32, Event),
    ) -> Result<u64, Checkstop> {
        let mut slept = 0;
        let done = self.work.instructions;
        let least = done + u64::from(least);
        let mut has_slept = false;
        let Place {
            board,
            company,
            number,
            ..
        } = self.place;
        let is_first = number == 0;
        loop {
            self.go_on();
            let is_enough = has_slept || self.work.instructions >= least;
            if company.meeting.is_over() && is_enough {
                return Ok(slept);
            }
            if is_first && board.has_work(company.time.now()) {
                self.place.stand();
                board.do_work();
                self.go_on();
            }
            let now = self.follow_time();
            if board.take_reset(number) {
                *self.is_held = false;
                turns::reset(self.cpu, self.translator);
            }
            self.cpu.external_interrupt = board.interrupts(number as u32);
            let is_wanted = self.cpu.external_interrupt || self.cpu.decrementer_pending;
            let takes_interrupt = self.cpu.msr & msr::EE != 0 && is_wanted;
            let sleeps = *self.is_held || self.cpu.is_napping() && !takes_interrupt;
            if !sleeps {
                self.run_slice(takes_interrupt, on_event)?;
            } else if self.work.instructions == done && !has_slept {
                // It had nothing to do before, either.
                slept += now - start;
            }
            has_slept |= sleeps;
            let is_enough = has_slept || self.work.instructions >= least;
            if is_first && (now >= end && is_enough || sleeps && self.second_sleeps()) {
                return Ok(slept);
            }
            if sleeps {
                self.sleep(now, end);
                slept += company.time.now() - now;
            }
        }
    }

    /// Whether the second processor sleeps, and nothing was there to wake it
    fn second_sleeps(&self) -> bool {
        let Place { board, company, .. } = &self.place;
        let is_wanted = board.interrupts(1) || board.resets() & 2 != 0;
        company.meeting.is_asleep(1) && !is_wanted
    }

    /// Sleeps until there is something to do.
    fn sleep(&self, now: u64, end: u64) {
        let Place {
            board,
            company,
            number,
            ..
        } = self.place;
        let is_first = number == 0;
        let takes_interrupts = !*self.is_held && self.cpu.msr & msr::EE != 0;
        // These two change only while nobody runs, or wake this one.
        let time_base_runs = board.time_base_runs();
        let deadline = board.deadline();
        let mut until = u64::MAX;
        if takes_interrupts && time_base_runs {
            until = now.saturating_add(ticks_of_decrementer(self.cpu));
        }
        if is_first {
            until = until.min(deadline).min(end);
        }
        let is_wanted = || {
            takes_interrupts && board.interrupts(number as u32)
                || board.resets() >> number & 1 != 0
                || board.time_base_runs() != time_base_runs
                || is_first && (board.deadline() < deadline || board.has_work(now))
                || is_first && self.second_sleeps()
        };
        self.place.has_stopped.store(true, Relaxed);
        let until = company.time.moment(until);
        company.meeting.sleep(number, until, is_wanted);
    }

    fn run_slice(
        &mut self,
        takes_interrupt: bool,
        on_event: &mut impl FnMut(u32, Event),
    ) -> Result<(), Checkstop> {
        if let Some(translator) = self.translator
            && !takes_interrupt
        {
            let finished = translator.run(self.cpu, &self.place, SLICE, 0)?;
            self.work.instructions += u64::from(finished);
            if finished == SLICE || self.place.is_called() {
                return Ok(());
            }
            // The next instruction may ask for the time. If it changes the page
            // table by itself, the guest has put that into a device.
            if self.place.has_stopped.load(Relaxed) {
                self.go_on();
            }
            self.follow_time();
        }
        let pc = self.cpu.pc;
        let result = match self.translator {
            Some(translator) => {
                let result = translator.interpret(self.cpu, &self.place);
                translator.set_announced(self.place.has_announced.load(Relaxed));
                result
            }
            None => self.cpu.run_instruction(&self.place),
        };
        self.work.instructions += 1;
        // Another processor would report them with the wrong address.
        let board = self.place.board;
        if self.place.has_stopped.load(Relaxed) && board.has_events() {
            for event in board.take_events() {
                on_event(pc, event);
            }
        }
        result
    }
}

/// Ends the meeting, also after a panic: the other thread would run for ever.
struct End<'a>(&'a Meeting);

impl Drop for End<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// The second processor on its way to the other thread, and what the time bases
/// had counted
struct Errand {
    second: Box<Second>,
    counted: u64,
    least: u32,
}

struct Return {
    second: Box<Second>,
    counted: u64,
    result: Result<(), Checkstop>,
    /// With the addresses of the instructions
    events: Vec<(u32, Event)>,
    work: Work,
}

/// The thread of the second processor
pub(crate) struct Colleague {
    /// None only at the end
    errands: Option<Sender<Errand>>,
    returns: Receiver<Return>,
    thread: Option<JoinHandle<()>>,
    /// What both have done until now
    work: Work,
}

/// How long a thread that works looks for what comes next before it sleeps.
/// Waking it can take as long.
const PATIENCE: Duration = Duration::from_micros(50);

/// Waits for the next one. Fails if there will not be any more.
fn receive<T>(from: &Receiver<T>, comes_soon: bool) -> Result<T, RecvError> {
    let start = Instant::now();
    while comes_soon && start.elapsed() < PATIENCE {
        match from.try_recv() {
            Ok(thing) => return Ok(thing),
            Err(TryRecvError::Disconnected) => return Err(RecvError),
            Err(TryRecvError::Empty) => hint::spin_loop(),
        }
    }
    from.recv()
}

impl Colleague {
    fn new(board: Arc<Board>) -> io::Result<Self> {
        let (errands, new_errands) = mpsc::channel();
        let (sender, returns) = mpsc::channel();
        let work = move || {
            let mut is_awake = false;
            while let Ok(errand) = receive(&new_errands, is_awake) {
                let back = run_second(&board, errand);
                is_awake = !back.second.is_held && !back.second.cpu.is_napping();
                // Nobody wants it if the machine is gone.
                let _ = sender.send(back);
            }
        };
        let thread = thread::Builder::new().name("processor".into());
        Ok(Self {
            errands: Some(errands),
            returns,
            thread: Some(thread.spawn(work)?),
            work: Work::default(),
        })
    }
}

impl Drop for Colleague {
    fn drop(&mut self) {
        self.errands = None;
        if let Some(thread) = self.thread.take() {
            // If it panicked, `run` has told that already.
            let _ = thread.join();
        }
    }
}

fn run_second(board: &Board, errand: Errand) -> Return {
    let Errand {
        mut second,
        counted,
        least,
    } = errand;
    let mut events = Vec::new();
    let Second {
        cpu,
        translator,
        is_held,
        ..
    } = &mut *second;
    let mut runner = Runner::new(1, board, cpu, translator, is_held, counted);
    let result = runner.run(u64::MAX, least, &mut |pc, event| events.push((pc, event)));
    let (counted, work) = (runner.counted, runner.work);
    drop(runner);
    if result.is_err() {
        board.company().expect("there are threads").meeting.end();
    }
    Return {
        second,
        counted,
        result,
        events,
        work,
    }
}

impl Machine {
    /// Lets both processors run at the same time, each in a thread of its own.
    /// Then the time follows the clock of the host, and no two runs are the same.
    /// Without a second processor, nothing changes. To be called at most once.
    ///
    /// Not possible yet together with a Radeon, except for
    /// [trials](Self::try_threads_with_radeon).
    pub fn use_threads(&mut self) -> io::Result<()> {
        if self.second.is_some() && self.board.has_radeon() {
            let error = "the Radeon does not go together with threads for the processors yet";
            return Err(io::Error::new(io::ErrorKind::Unsupported, error));
        }
        self.try_threads_with_radeon()
    }

    /// The same, but also with a Radeon. Only for trials: nobody knows yet whether
    /// that works for long.
    pub fn try_threads_with_radeon(&mut self) -> io::Result<()> {
        if self.second.is_none() {
            return Ok(());
        }
        self.board.use_company(Company::default());
        self.colleague = Some(Colleague::new(self.board.clone())?);
        if self.translator.is_some() {
            self.use_translator()?;
        }
        Ok(())
    }

    /// What the processors have done since the start, if they have threads.
    /// Otherwise the time tells that, because it follows the instructions.
    pub fn work(&self) -> Option<Work> {
        self.colleague.as_ref().map(|colleague| colleague.work)
    }

    /// [`run`](Self::run) for two processors with threads: runs as long as that
    /// many instructions take at full speed.
    ///
    /// # Panics
    /// If the thread of the second processor panicked, now or before.
    pub(crate) fn run_together(
        &mut self,
        count: u32,
        on_event: &mut impl FnMut(u32, Event),
    ) -> Result<(), Checkstop> {
        const GONE: &str = "the thread of the second processor has stopped";
        let start = self.clock.now;
        let company = self.board.company().expect("there are threads");
        let colleague = self.colleague.as_mut().expect("there are threads");
        let second = self.second.take().expect("there is a second processor");

        let ticks = u64::from(count / self.clock.instructions_per_tick).max(1);
        let (end_of_run, least) = (start + ticks, count.min(SLICE));
        company
            .time
            .set(start, end_of_run, self.board.time_base_runs());
        company.meeting.begin();
        let end = End(&company.meeting);
        let errand = Errand {
            second,
            counted: start,
            least,
        };
        let errands = colleague.errands.as_ref().expect(GONE);
        errands.send(errand).expect(GONE);
        let mut is_held = false;
        let (cpu, translator) = (&mut self.cpu, &mut self.translator);
        let mut first = Runner::new(0, &self.board, cpu, translator, &mut is_held, start);
        let result = first.run(end_of_run, least, on_event);
        first.place.stand();
        drop(end);

        let Return {
            mut second,
            counted,
            result: second_result,
            events,
            work,
        } = receive(&colleague.returns, true).expect(GONE);
        // Both have the same time again, and know everything.
        let now = company.time.now();
        first.go_on();
        first.follow_time_to(now);
        colleague.work.add(first.work);
        colleague.work.add(work);
        drop(first);
        let Second {
            cpu,
            translator,
            is_held,
            ..
        } = &mut *second;
        let mut runner = Runner::new(1, &self.board, cpu, translator, is_held, counted);
        runner.go_on();
        runner.follow_time_to(now);
        drop(runner);
        self.second = Some(second);
        company.time.stop();
        self.clock.now = now;
        self.board.set_time(now);
        for (pc, event) in events {
            on_event(pc, event);
        }
        // What did not come from an access to a device
        for event in self.board.take_events() {
            on_event(self.cpu.pc, event);
        }
        result.and(second_result)
    }
}

#[cfg(test)]
mod order;
#[cfg(test)]
mod pages;
#[cfg(test)]
mod requests;

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: u32 = 0x9000_0000;
    const THERE: u32 = 0xa000_0000;
    /// Nothing is there, so the board has to look for a device.
    const NOWHERE: u32 = HERE - 4;

    /// A board for processors with threads, with the card's memory at `HERE`
    fn board() -> Board {
        let board = Board::new(1 << 20);
        board.use_company(Company::default());
        board.move_picture(HERE, || (), || ());
        board
    }

    /// The second processor, which runs
    fn second(board: &Board) -> Place<'_> {
        let place = Place {
            board,
            company: board.company().unwrap(),
            number: 1,
            has_stopped: AtomicBool::new(true),
            has_announced: AtomicBool::new(false),
        };
        place.go_on();
        place
    }

    /// One instruction can access a device and then the card's memory. Nobody
    /// waits for its processor any more when the card's memory moves.
    #[test]
    fn nobody_writes_to_the_card_while_it_moves() {
        let board = &board();
        let (stopped, has_stopped) = mpsc::channel();
        let (go, may_go) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                let place = second(board);
                place.read_u32(NOWHERE).unwrap();
                stopped.send(()).unwrap();
                may_go.recv().unwrap();
                place.write_u32(HERE, 1).unwrap();
            });
            has_stopped.recv().unwrap();
            let halted = || {
                go.send(()).unwrap();
                thread::sleep(Duration::from_millis(50));
                assert_eq!(board.read_u32(HERE), Ok(0));
            };
            board.move_picture(THERE, || (), halted);
        });
        assert_eq!(board.read_u32(THERE), Ok(0), "written after the move");
    }

    /// While a processor waits for the lock of the devices, the card's memory
    /// comes to the address that it wants.
    #[test]
    fn an_access_finds_what_is_there_when_its_turn_comes() {
        let board = &board();
        let (running, is_running) = mpsc::channel();
        let (go, may_go) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                let place = second(board);
                running.send(()).unwrap();
                may_go.recv().unwrap();
                place.write_u32(THERE, 0x1234_5678).unwrap();
                // Another part of the same instruction
                assert_eq!(place.read_u16(THERE + 2), Ok(0x5678));
            });
            is_running.recv().unwrap();
            let locked = || go.send(()).unwrap();
            // It is at a device, and has time to come to the lock.
            let halted = || thread::sleep(Duration::from_millis(50));
            board.move_picture(THERE, locked, halted);
        });
        assert_eq!(board.read_u32(THERE), Ok(0x1234_5678));
        assert!(board.take_events().is_empty());
    }
}
