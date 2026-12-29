//! The data between a machine and a device that it got. One thread does all of it: it
//! takes the orders of the machine from their socket, starts transfers, as many at once
//! as there are orders, and sends the replies as the transfers end.
//!
//! The device is behind [`Device`], with one part for each system. The machine may be in
//! the hands of its guest, and nobody knows who built the device: neither is believed.

use crate::description::{Description, Kind};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    net::Shutdown,
    os::{fd::BorrowedFd, unix::net::UnixStream},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vblub_control::usb::{Failure, MAX_OPEN, Order, Reply, write_reply};

/// Why something did not work
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The device refused.
    Stall,
    /// It did not answer, the transfer was taken back, or the system did not want it.
    Silent,
    /// It was pulled out.
    Gone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transfer {
    /// On endpoint 0. The first bit of `setup` tells the way of the data.
    Request { setup: [u8; 8], data: Vec<u8> },
    /// `line` has 0x80 if the device sends. Then `data` is as long as what it may send,
    /// and what is in it does not matter.
    Line { line: u8, kind: Kind, data: Vec<u8> },
}

/// A transfer that is over
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub number: u32,
    pub result: Result<(), Problem>,
    /// What went over, also if it did not all go over
    pub data: Vec<u8>,
}

/// A device, as a system hands it over. It belongs to one thread.
pub trait Device {
    /// What tells that a transfer is over, or that the device is gone: a file, and the
    /// events to wait for. The end of the file, or an error, means that it is gone.
    fn ready(&self) -> (BorrowedFd<'_>, PollFlags);
    /// Does not wait. Afterwards [`Device::collect`] returns it once, unless this fails.
    fn start(&mut self, number: u32, transfer: Transfer) -> Result<(), Problem>;
    /// Takes one back. It ends like any other, maybe with some data.
    fn cancel(&mut self, number: u32);
    /// The next one that is over. Does not wait.
    fn collect(&mut self) -> Result<Option<Finished>, Problem>;
    /// Chooses a setting of an interface. This and the next may wait for the device.
    fn choose(&mut self, interface: u8, setting: u8) -> Result<(), Problem>;
    /// Ends a stall, and lets both sides count from the start.
    fn clear(&mut self, line: u8) -> Result<(), Problem>;

    /// Makes the device as if its configuration was just chosen. Not every system allows
    /// to choose the same one again; the settings and the lines are all that it changes
    /// for this device.
    fn configure(&mut self, description: &Description) -> Result<(), Problem> {
        for setting in description.settings.iter().filter(|one| one.number == 0) {
            match self.choose(setting.interface, 0) {
                // A device may refuse that if there is nothing to choose (9.4.10).
                Err(Problem::Stall) if !description.has_choice(setting.interface) => {}
                result => result?,
            }
            self.clear_all(description, setting.interface, 0)?;
        }
        Ok(())
    }

    fn clear_all(
        &mut self,
        description: &Description,
        interface: u8,
        setting: u8,
    ) -> Result<(), Problem> {
        let setting = description.setting(interface, setting);
        let lines = setting.into_iter().flat_map(|setting| &setting.lines);
        let mut lines = lines.filter(|line| line.kind != Kind::Other);
        lines.try_for_each(|line| self.clear(line.address))
    }
}

/// Why the thread ended
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The machine closed its side, or this side was stopped.
    Closed,
    /// The machine sent what it may not.
    Nonsense,
    PulledOut,
}

/// The thread, while it works
pub struct Data {
    socket: UnixStream,
    thread: Option<JoinHandle<End>>,
}

impl Data {
    /// `socket` leads to the machine. `device` runs in the new thread.
    pub fn start<D: Device>(
        socket: UnixStream,
        description: Description,
        device: impl FnOnce() -> D + Send + 'static,
    ) -> io::Result<Self> {
        let ours = socket.try_clone()?;
        let thread = thread::Builder::new().name("usb".into()).spawn(move || {
            let socket = Closes(socket);
            run(&socket.0, &mut device(), &description)
        })?;
        Ok(Self {
            socket: ours,
            thread: Some(thread),
        })
    }

    /// Whether it ended by itself
    pub fn is_over(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Takes everything back that is under way, and waits for that. Afterwards the device
    /// can be given back. `None` if the thread panicked.
    pub fn stop(mut self) -> Option<End> {
        self.end()
    }

    fn end(&mut self) -> Option<End> {
        // Also wakes the thread if it waits for the machine in the middle of a message.
        _ = self.socket.shutdown(Shutdown::Both);
        self.thread.take()?.join().ok()
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        self.end();
    }
}

/// The machine notices the end of the thread, also that by a panic.
struct Closes(UnixStream);

impl Drop for Closes {
    fn drop(&mut self) {
        _ = self.0.shutdown(Shutdown::Both);
    }
}

/// So long transfers may take to end after they were taken back
const LONGEST_END: Duration = match cfg!(test) {
    true => Duration::from_millis(300),
    false => Duration::from_secs(5),
};

fn run(socket: &UnixStream, device: &mut impl Device, description: &Description) -> End {
    let mut session = Session {
        socket,
        device,
        description,
        chosen: BTreeMap::new(),
        open: BTreeMap::new(),
    };
    let end = loop {
        if let Err(end) = session.step() {
            break end;
        }
    };
    // First, so that the machine does not wait for anything any more
    _ = socket.shutdown(Shutdown::Both);
    session.take_all_back();
    end
}

struct Open {
    /// Whether its reply has data
    wants_data: bool,
    is_cancelled: bool,
}

struct Session<'a, D> {
    socket: &'a UnixStream,
    device: &'a mut D,
    description: &'a Description,
    /// The setting of each interface. Before the machine has configured the device,
    /// nobody knows it.
    chosen: BTreeMap<u8, u8>,
    /// Transfers under way, by the number of their order
    open: BTreeMap<u32, Open>,
}

const IS_GONE: PollFlags = PollFlags::ERR.union(PollFlags::HUP).union(PollFlags::NVAL);

impl<D: Device> Session<'_, D> {
    fn step(&mut self) -> Result<(), End> {
        let (file, events) = self.device.ready();
        let mut files = [
            PollFd::new(self.socket, PollFlags::IN),
            PollFd::from_borrowed_fd(file, events),
        ];
        match poll(&mut files, None) {
            Err(rustix::io::Errno::INTR) => return Ok(()),
            result => result.map_err(|_| End::Closed)?,
        };
        let [from_machine, from_device] = files.map(|file| file.revents());
        if !from_device.is_empty() {
            while let Some(finished) = self.device.collect().map_err(|_| End::PulledOut)? {
                self.finish(finished)?;
            }
        }
        if from_device.intersects(IS_GONE) {
            return Err(End::PulledOut);
        }
        if !from_machine.is_empty() {
            let order = Order::read(&mut { self.socket });
            let order = order.map_err(|error| match error.kind() {
                ErrorKind::InvalidData => End::Nonsense,
                _ => End::Closed,
            })?;
            let (number, order) = order.ok_or(End::Closed)?;
            self.order(number, order)?;
        }
        Ok(())
    }

    /// Tells the machine how it ended.
    fn answer(&self, number: u32, result: Result<Vec<u8>, Problem>) -> Result<(), End> {
        let is_gone = result == Err(Problem::Gone);
        let reply: Reply = result.map_err(|problem| match problem {
            Problem::Stall => Failure::Stall,
            Problem::Silent | Problem::Gone => Failure::Silent,
        });
        write_reply(number, &reply, &mut { self.socket }).map_err(|_| End::Closed)?;
        match is_gone {
            true => Err(End::PulledOut),
            false => Ok(()),
        }
    }

    fn finish(&mut self, finished: Finished) -> Result<(), End> {
        let Finished {
            number,
            result,
            data,
        } = finished;
        let Some(open) = self.open.remove(&number) else {
            return Ok(());
        };
        let result = match result {
            Ok(()) if open.wants_data => Ok(data),
            Ok(()) => Ok(vec![]),
            // What came until then belongs to the machine.
            Err(Problem::Silent) if open.is_cancelled && open.wants_data && !data.is_empty() => {
                Ok(data)
            }
            Err(problem) => Err(problem),
        };
        self.answer(number, result)
    }

    fn order(&mut self, number: u32, order: Order) -> Result<(), End> {
        if let Order::Cancel(old) = order {
            // Otherwise its reply is under way already.
            if let Some(open) = self.open.get_mut(&old) {
                open.is_cancelled = true;
                self.device.cancel(old);
            }
            return Ok(());
        }
        if self.open.contains_key(&number) || self.open.len() >= MAX_OPEN {
            return Err(End::Nonsense);
        }
        let wants_data = order.reply_limit() > 0;
        let transfer = match order {
            Order::Configure(value) => {
                let done = self.configure(value);
                return self.answer(number, done.map(|()| vec![]));
            }
            Order::Interface {
                number: interface,
                setting,
            } => {
                let done = self.choose(interface, setting);
                return self.answer(number, done.map(|()| vec![]));
            }
            Order::ClearHalt { endpoint } => {
                let done = match self.kind(endpoint) {
                    Some(_) => self.device.clear(endpoint),
                    None => Err(Problem::Stall),
                };
                return self.answer(number, done.map(|()| vec![]));
            }
            Order::Request { setup, .. } if is_for_the_system(setup) => Err(Problem::Stall),
            Order::Request { setup, data } => {
                let is_from_device = setup[0] & 0x80 != 0;
                let length = usize::from(u16::from_le_bytes([setup[6], setup[7]]));
                let data = if is_from_device {
                    vec![0; length]
                } else {
                    data
                };
                Ok(Transfer::Request { setup, data })
            }
            Order::Send { endpoint, data } => self.transfer(endpoint, data),
            Order::Receive { endpoint, length } => self.transfer(endpoint | 0x80, vec![0; length]),
            Order::Cancel(_) => return Ok(()),
        };
        match transfer.and_then(|transfer| self.device.start(number, transfer)) {
            Ok(()) => {
                let open = Open {
                    wants_data,
                    is_cancelled: false,
                };
                self.open.insert(number, open);
                Ok(())
            }
            Err(problem) => self.answer(number, Err(problem)),
        }
    }

    /// Nobody answers on a line that is not there. Those for sound and pictures need a
    /// kind of transfer that vBlub does not have.
    fn transfer(&self, line: u8, data: Vec<u8>) -> Result<Transfer, Problem> {
        let kind = self.kind(line).filter(|kind| *kind != Kind::Other);
        let kind = kind.ok_or(Problem::Silent)?;
        Ok(Transfer::Line { line, kind, data })
    }

    fn kind(&self, line: u8) -> Option<Kind> {
        let mut chosen = self.chosen.iter();
        chosen.find_map(|(interface, number)| {
            let setting = self.description.setting(*interface, *number)?;
            let mut lines = setting.lines.iter();
            Some(lines.find(|one| one.address == line)?.kind)
        })
    }

    fn configure(&mut self, value: u8) -> Result<(), Problem> {
        if value != self.description.configuration {
            return Err(Problem::Stall);
        }
        self.cancel_all();
        self.chosen.clear();
        self.device.configure(self.description)?;
        let settings = self.description.settings.iter();
        let first = settings.filter(|one| one.number == 0);
        self.chosen = first.map(|one| (one.interface, 0)).collect();
        Ok(())
    }

    fn choose(&mut self, interface: u8, setting: u8) -> Result<(), Problem> {
        let is_there = self.description.setting(interface, setting).is_some();
        if !is_there || !self.chosen.contains_key(&interface) {
            return Err(Problem::Stall);
        }
        self.device.choose(interface, setting)?;
        self.chosen.insert(interface, setting);
        self.device.clear_all(self.description, interface, setting)
    }

    fn cancel_all(&mut self) {
        for (number, open) in &mut self.open {
            open.is_cancelled = true;
            self.device.cancel(*number);
        }
    }

    /// Nobody waits for a reply any more, but as long as a transfer is under way, the
    /// device must not be given back.
    fn take_all_back(&mut self) {
        self.cancel_all();
        let end = Instant::now() + LONGEST_END;
        while !self.open.is_empty() && Instant::now() < end {
            match self.device.collect() {
                Ok(Some(finished)) => drop(self.open.remove(&finished.number)),
                Ok(None) => {
                    let (file, events) = self.device.ready();
                    let mut files = [PollFd::from_borrowed_fd(file, events)];
                    let pause = Timespec {
                        tv_sec: 0,
                        tv_nsec: 100_000_000,
                    };
                    _ = poll(&mut files, Some(&pause));
                }
                // It was pulled out, and nothing comes any more.
                Err(_) => return,
            }
        }
    }
}

/// Requests of which this computer's system has to know, and a test mode that only ends
/// without power (USB specification 2.0, 9.4). The machine has orders of its own for the
/// first, and never sends any of them so.
fn is_for_the_system(setup: [u8; 8]) -> bool {
    const ADDRESS: u8 = 5;
    const CONFIGURATION: u8 = 9;
    const INTERFACE: u8 = 11;
    const CLEAR: u8 = 1;
    const SET: u8 = 3;
    let value = u16::from_le_bytes([setup[2], setup[3]]);
    match (setup[0] & 0x7f, setup[1]) {
        (0, ADDRESS | CONFIGURATION) | (1, INTERFACE) => true,
        (2, CLEAR) => value == 0,
        (0, SET) => value == 2,
        _ => false,
    }
}

#[cfg(test)]
pub(crate) mod tests;
