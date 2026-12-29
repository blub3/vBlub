//! The real thread with a made-up machine on one side and a made-up device on the other

use super::*;
use crate::description::BYTES;
use std::{
    collections::VecDeque,
    io::{PipeReader, PipeWriter, Read, Write, pipe},
    os::fd::AsFd,
    sync::{Arc, Mutex, MutexGuard},
};
use vblub_control::usb::read_reply;

type Hook = Box<dyn Fn(&str) + Send>;

/// A device with the description [`BYTES`], in its second configuration:
/// - 0x81 sends as many bytes as it shall, but at most 100
/// - 2 takes everything
/// - 0x84 is silent, and has sent 3 bytes when it is taken back
/// - 6 stalls until it is cleared
/// - requests with the number 0xee stall, with 0xaa are silent, the others are answered
pub struct MadeUp {
    shared: Shared,
    ready: PipeReader,
    hook: Hook,
}

#[derive(Clone)]
pub struct Shared(Arc<Mutex<State>>);

struct State {
    /// `None` when it is pulled out
    says_ready: Option<PipeWriter>,
    under_way: BTreeMap<u32, Transfer>,
    over: VecDeque<Finished>,
    log: Vec<String>,
    is_halted: bool,
    /// Transfers that are taken back do not end.
    hangs: bool,
    /// What `choose` answers
    chosen: Result<(), Problem>,
}

impl State {
    fn end(&mut self, number: u32, result: Result<(), Problem>, data: Vec<u8>) {
        self.over.push_back(Finished {
            number,
            result,
            data,
        });
        let writer = self.says_ready.as_mut();
        writer.expect("it is there").write_all(&[0]).unwrap();
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn pull_out(&self) {
        self.state().says_ready = None;
    }

    fn log(&self) -> Vec<String> {
        std::mem::take(&mut self.state().log)
    }
}

impl MadeUp {
    /// `hook` hears of every call, before anything happens.
    pub fn new(hook: Hook) -> (Self, Shared) {
        let (ready, writer) = pipe().unwrap();
        let state = State {
            says_ready: Some(writer),
            under_way: BTreeMap::new(),
            over: VecDeque::new(),
            log: vec![],
            is_halted: true,
            hangs: false,
            chosen: Ok(()),
        };
        let shared = Shared(Arc::new(Mutex::new(state)));
        let made = Self {
            shared: shared.clone(),
            ready,
            hook,
        };
        (made, shared)
    }

    fn is_there(&self) -> Result<MutexGuard<'_, State>, Problem> {
        let state = self.shared.state();
        match state.says_ready {
            Some(_) => Ok(state),
            None => Err(Problem::Gone),
        }
    }
}

impl Device for MadeUp {
    fn ready(&self) -> (BorrowedFd<'_>, PollFlags) {
        (self.ready.as_fd(), PollFlags::IN)
    }

    fn start(&mut self, number: u32, transfer: Transfer) -> Result<(), Problem> {
        (self.hook)("send");
        let mut state = self.is_there()?;
        match &transfer {
            Transfer::Request { setup, .. } if setup[1] == 0xee => {
                state.end(number, Err(Problem::Stall), vec![]);
            }
            Transfer::Line { line: 6, .. } if state.is_halted => {
                state.end(number, Err(Problem::Stall), vec![]);
            }
            Transfer::Request { setup, .. } if setup[1] == 0xaa => {
                state.under_way.insert(number, transfer);
            }
            Transfer::Line { line: 0x84, .. } => {
                state.under_way.insert(number, transfer);
            }
            Transfer::Request { data, .. } => state.end(number, Ok(()), vec![5; data.len()]),
            Transfer::Line { line, data, .. } => {
                let length = data.len().min(100);
                state.end(number, Ok(()), vec![*line; length]);
            }
        }
        Ok(())
    }

    fn cancel(&mut self, number: u32) {
        (self.hook)("cancel");
        let Ok(mut state) = self.is_there() else {
            return;
        };
        if state.hangs {
            return;
        }
        if let Some(transfer) = state.under_way.remove(&number) {
            let is_line = matches!(transfer, Transfer::Line { .. });
            let data = if is_line { vec![1, 2, 3] } else { vec![] };
            state.end(number, Err(Problem::Silent), data);
        }
    }

    fn collect(&mut self) -> Result<Option<Finished>, Problem> {
        let mut state = self.is_there()?;
        let finished = state.over.pop_front();
        drop(state);
        if finished.is_some() {
            (self.hook)("collect");
            self.ready.read_exact(&mut [0]).unwrap();
        }
        Ok(finished)
    }

    fn choose(&mut self, interface: u8, setting: u8) -> Result<(), Problem> {
        (self.hook)("choose");
        let mut state = self.is_there()?;
        state.log.push(format!("choose {interface} {setting}"));
        state.chosen
    }

    fn clear(&mut self, line: u8) -> Result<(), Problem> {
        (self.hook)("clear");
        let mut state = self.is_there()?;
        state.log.push(format!("clear {line:#x}"));
        state.is_halted &= line != 6;
        Ok(())
    }
}

struct Machine {
    socket: UnixStream,
    data: Data,
    device: Shared,
    number: u32,
}

impl Machine {
    fn new() -> Self {
        let (socket, theirs) = UnixStream::pair().unwrap();
        // Nothing here waits as long, unless it is wrong.
        let longest = Some(Duration::from_secs(60));
        socket.set_read_timeout(longest).unwrap();
        let (made, device) = MadeUp::new(Box::new(|_| {}));
        let description = Description::read(BYTES, 2).unwrap();
        let data = Data::start(theirs, description, move || made).unwrap();
        Self {
            socket,
            data,
            device,
            number: 0,
        }
    }

    fn configured() -> Self {
        let mut machine = Self::new();
        assert_eq!(machine.ask(Order::Configure(2)), Ok(vec![]));
        machine.device.log();
        machine
    }

    fn order(&mut self, order: Order) -> u32 {
        self.number += 1;
        order.write(self.number, &mut self.socket).unwrap();
        self.number
    }

    fn reply(&mut self) -> Option<(u32, Reply)> {
        read_reply(&mut self.socket).unwrap()
    }

    fn ask(&mut self, order: Order) -> Reply {
        let number = self.order(order);
        let (is_it, reply) = self.reply().unwrap();
        assert_eq!(is_it, number);
        reply
    }

    /// The thread ends by itself, and the machine sees that.
    #[track_caller]
    fn ends(mut self, expected: End) {
        while self.reply().is_some() {}
        assert_eq!(self.data.stop(), Some(expected));
    }
}

fn receive(endpoint: u8, length: usize) -> Order {
    Order::Receive { endpoint, length }
}

fn send(endpoint: u8, length: usize) -> Order {
    let data = vec![9; length];
    Order::Send { endpoint, data }
}

fn request(kind: u8, request: u8, value: u8, data: Vec<u8>) -> Order {
    let length = if kind & 0x80 != 0 {
        18
    } else {
        data.len() as u8
    };
    let setup = [kind, request, value, 0, 0, 0, length, 0];
    Order::Request { setup, data }
}

#[test]
fn a_device_is_configured_again() {
    let mut machine = Machine::new();
    // Before that, nobody knows its lines.
    assert_eq!(machine.ask(receive(1, 8)), Err(Failure::Silent));
    let choice = |number, setting| Order::Interface { number, setting };
    assert_eq!(machine.ask(choice(0, 0)), Err(Failure::Stall));
    assert_eq!(machine.ask(Order::Configure(1)), Err(Failure::Stall));
    assert_eq!(machine.ask(Order::Configure(0)), Err(Failure::Stall));
    assert!(machine.device.log().is_empty());

    assert_eq!(machine.ask(Order::Configure(2)), Ok(vec![]));
    // Not the line for sound
    let expected = [
        "choose 0 0",
        "clear 0x81",
        "clear 0x2",
        "choose 1 0",
        "clear 0x84",
        "clear 0x6",
    ];
    assert_eq!(machine.device.log(), expected);
    assert_eq!(machine.ask(receive(1, 8)), Ok(vec![0x81; 8]));
    assert_eq!(machine.ask(receive(3, 8)), Err(Failure::Silent));

    // Another setting has other lines.
    assert_eq!(machine.ask(choice(0, 1)), Ok(vec![]));
    assert_eq!(machine.device.log(), ["choose 0 1", "clear 0x83"]);
    assert_eq!(machine.ask(receive(1, 8)), Err(Failure::Silent));
    assert_eq!(machine.ask(receive(3, 8)), Ok(vec![0x83; 8]));
    for (interface, setting) in [(0, 2), (1, 1), (7, 0)] {
        let answer = machine.ask(choice(interface, setting));
        assert_eq!(answer, Err(Failure::Stall));
    }
    let halt = |endpoint| Order::ClearHalt { endpoint };
    assert_eq!(machine.ask(halt(0x84)), Ok(vec![]));
    assert_eq!(machine.ask(halt(0x81)), Err(Failure::Stall));
    assert_eq!(machine.device.log(), ["clear 0x84"]);

    // Only an interface with one setting may refuse the choice.
    machine.device.state().chosen = Err(Problem::Stall);
    assert_eq!(machine.ask(Order::Configure(2)), Err(Failure::Stall));
    assert_eq!(machine.device.log(), ["choose 0 0"]);
    assert_eq!(machine.ask(receive(3, 8)), Err(Failure::Silent));
    machine.device.state().chosen = Err(Problem::Silent);
    assert_eq!(machine.ask(Order::Configure(2)), Err(Failure::Silent));
}

#[test]
fn an_interface_without_a_choice_may_refuse_it() {
    let (mut device, shared) = MadeUp::new(Box::new(|_| {}));
    shared.state().chosen = Err(Problem::Stall);
    let description = Description::read(BYTES, 1).unwrap();
    assert_eq!(device.configure(&description), Ok(()));
    assert_eq!(shared.log(), ["choose 0 0", "clear 0x81"]);
}

#[test]
fn data_go_both_ways() {
    let mut machine = Machine::configured();
    assert_eq!(machine.ask(receive(1, 1000)), Ok(vec![0x81; 100]));
    assert_eq!(machine.ask(receive(1, 0)), Ok(vec![]));
    assert_eq!(machine.ask(send(2, 60_000)), Ok(vec![]));
    assert_eq!(machine.ask(request(0x80, 6, 0, vec![])), Ok(vec![5; 18]));
    assert_eq!(machine.ask(request(0x21, 9, 0, vec![1, 2])), Ok(vec![]));
    // That for sound, one of the other direction, and none at all
    for order in [send(5, 8), send(1, 8), receive(2, 8), receive(9, 8)] {
        assert_eq!(machine.ask(order), Err(Failure::Silent));
    }
    assert_eq!(machine.data.stop(), Some(End::Closed));
}

/// The machine has orders of its own for those, or keeps them from its guest.
#[test]
fn requests_for_the_system_do_not_reach_the_device() {
    let mut machine = Machine::configured();
    for (kind, number, value) in [
        (0, 5, 1),
        (0, 9, 1),
        (0, 9, 2),
        (0x80, 9, 2),
        (1, 11, 1),
        (2, 1, 0),
        (0, 3, 2),
    ] {
        let mut order = request(kind, number, value, vec![]);
        if let Order::Request { setup, .. } = &mut order {
            setup[6] = 0;
        }
        assert_eq!(machine.ask(order), Err(Failure::Stall), "{kind} {number}");
    }
    assert!(machine.device.log().is_empty());
}

#[test]
fn a_device_that_stalls_goes_on_after_that() {
    let mut machine = Machine::configured();
    machine.device.state().is_halted = true;
    assert_eq!(machine.ask(send(6, 8)), Err(Failure::Stall));
    assert_eq!(
        machine.ask(request(0x80, 0xee, 0, vec![])),
        Err(Failure::Stall)
    );
    assert_eq!(machine.ask(send(6, 8)), Err(Failure::Stall));
    assert_eq!(machine.ask(Order::ClearHalt { endpoint: 6 }), Ok(vec![]));
    assert_eq!(machine.ask(send(6, 8)), Ok(vec![]));
}

#[test]
fn a_silent_device_stops_nobody() {
    let mut machine = Machine::configured();
    let first = machine.order(receive(4, 8));
    let second = machine.order(request(0x80, 0xaa, 0, vec![]));
    let third = machine.order(receive(4, 8));
    // The others go on.
    assert_eq!(machine.ask(receive(1, 8)), Ok(vec![0x81; 8]));
    machine.order(Order::Cancel(second));
    assert_eq!(machine.reply(), Some((second, Err(Failure::Silent))));
    // With what came until then
    machine.order(Order::Cancel(first));
    assert_eq!(machine.reply(), Some((first, Ok(vec![1, 2, 3]))));
    // One that is over, and one that never was
    machine.order(Order::Cancel(first));
    machine.order(Order::Cancel(999));
    assert_eq!(machine.ask(send(2, 8)), Ok(vec![]));
    // A new start ends what is under way.
    let fourth = machine.order(Order::Configure(2));
    let mut replies = [machine.reply().unwrap(), machine.reply().unwrap()];
    replies.sort_by_key(|(number, _)| *number);
    assert_eq!(replies, [(third, Ok(vec![1, 2, 3])), (fourth, Ok(vec![]))]);
}

#[test]
fn many_transfers_are_under_way_at_once() {
    let mut machine = Machine::configured();
    let numbers: Vec<_> = (1..MAX_OPEN)
        .map(|_| machine.order(receive(4, 8)))
        .collect();
    assert_eq!(machine.ask(receive(1, 8)), Ok(vec![0x81; 8]));
    assert_eq!(machine.device.state().under_way.len(), MAX_OPEN - 1);
    for &number in numbers.iter().rev() {
        machine.order(Order::Cancel(number));
        assert_eq!(machine.reply(), Some((number, Ok(vec![1, 2, 3]))));
    }
}

#[test]
fn a_device_that_is_pulled_out_ends_it() {
    // While it is silent, and while nothing is under way
    for count in [3, 0] {
        let mut machine = Machine::configured();
        for _ in 0..count {
            machine.order(receive(4, 8));
        }
        assert_eq!(machine.ask(receive(1, 8)), Ok(vec![0x81; 8]));
        assert!(!machine.data.is_over());
        machine.device.pull_out();
        machine.ends(End::PulledOut);
    }
    // An order may notice it before the thread hears of it.
    for order in [Order::Configure(2), receive(1, 8)] {
        let (mut device, shared) = MadeUp::new(Box::new(|_| {}));
        let description = Description::read(BYTES, 2).unwrap();
        let (mut machine, socket) = UnixStream::pair().unwrap();
        let mut session = Session {
            socket: &socket,
            device: &mut device,
            description: &description,
            chosen: [(0, 0)].into(),
            open: BTreeMap::new(),
        };
        shared.pull_out();
        assert_eq!(session.order(1, order), Err(End::PulledOut));
        let reply = read_reply(&mut machine).unwrap();
        assert_eq!(reply, Some((1, Err(Failure::Silent))));
    }
}

#[test]
fn nonsense_of_the_machine_ends_it() {
    let mut machine = Machine::configured();
    machine.socket.write_all(&[0xff; 12]).unwrap();
    machine.ends(End::Nonsense);
    // Too many, and one number twice
    let mut machine = Machine::configured();
    for _ in 0..=MAX_OPEN {
        machine.order(receive(4, 8));
    }
    machine.ends(End::Nonsense);
    let mut machine = Machine::configured();
    for _ in 0..2 {
        receive(4, 8).write(77, &mut machine.socket).unwrap();
    }
    machine.ends(End::Nonsense);
}

#[test]
fn at_the_end_nothing_is_under_way() {
    type Way = fn(&mut Machine);
    let ways: [Way; 3] = [
        |_| {},
        |machine| machine.socket.shutdown(Shutdown::Both).unwrap(),
        // In the middle of a message
        |machine| machine.socket.write_all(&[6, 4, 0]).unwrap(),
    ];
    for way in ways {
        let mut machine = Machine::configured();
        for _ in 0..5 {
            machine.order(receive(4, 8));
        }
        assert_eq!(machine.ask(receive(1, 8)), Ok(vec![0x81; 8]));
        way(&mut machine);
        assert_eq!(machine.data.stop(), Some(End::Closed));
        let state = machine.device.state();
        assert!(state.under_way.is_empty() && state.over.is_empty());
    }
    // Without a word, as after a panic in the manager
    let mut machine = Machine::configured();
    machine.order(receive(4, 8));
    assert_eq!(machine.ask(receive(1, 8)), Ok(vec![0x81; 8]));
    drop(machine.data);
    assert!(machine.device.state().under_way.is_empty());
}

/// It is given up after a while, and the machine does not wait for that.
#[test]
fn a_transfer_that_never_ends_holds_nobody() {
    let mut machine = Machine::configured();
    machine.device.state().hangs = true;
    machine.order(receive(4, 8));
    assert_eq!(machine.ask(receive(1, 8)), Ok(vec![0x81; 8]));
    let start = Instant::now();
    assert_eq!(machine.data.stop(), Some(End::Closed));
    assert!(start.elapsed() >= LONGEST_END);
    assert_eq!(machine.device.state().under_way.len(), 1);
}

/// The machine sees that its device is gone, also after a mistake here.
#[test]
fn a_panic_closes_the_way() {
    let (mut machine, theirs) = UnixStream::pair().unwrap();
    let description = Description::read(BYTES, 2).unwrap();
    let hook = |_: &str| std::panic::resume_unwind(Box::new("a mistake"));
    let device = move || MadeUp::new(Box::new(hook)).0;
    let data = Data::start(theirs, description, device).unwrap();
    Order::Configure(2).write(1, &mut machine).unwrap();
    assert_eq!(read_reply(&mut machine).unwrap(), None);
    assert_eq!(data.stop(), None);
}
