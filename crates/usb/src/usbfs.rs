//! A device through the open file that the helper passed on.

use crate::{
    data::{Device, Finished, Problem, Transfer},
    description::Kind,
    kernel::{self, TransferKind, Transfers},
};
use rustix::event::PollFlags;
use std::{
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

pub struct Usbfs(Transfers);

impl Usbfs {
    /// Only this process may send transfers with this file or a copy of it.
    pub fn new(file: OwnedFd) -> Self {
        Self(Transfers::new(file))
    }
}

const SETUP: usize = 8;

fn problem(error: &io::Error) -> Problem {
    match error.raw_os_error() {
        Some(libc::EPIPE) => Problem::Stall,
        Some(libc::ENODEV | libc::ESHUTDOWN) => Problem::Gone,
        _ => Problem::Silent,
    }
}

impl Device for Usbfs {
    fn ready(&self) -> (BorrowedFd<'_>, PollFlags) {
        // To write, although it is about reading: so the kernel tells that a transfer
        // is over.
        (self.0.file().as_fd(), PollFlags::OUT)
    }

    fn start(&mut self, number: u32, transfer: Transfer) -> Result<(), Problem> {
        let (line, kind, bytes) = match transfer {
            Transfer::Request { setup, data } => {
                (0, TransferKind::Request, [&setup[..], &data].concat())
            }
            Transfer::Line { line, kind, data } => {
                let kind = match kind {
                    Kind::Bulk => TransferKind::Bulk,
                    Kind::Interrupt => TransferKind::Interrupt,
                    Kind::Other => return Err(Problem::Silent),
                };
                (line, kind, data)
            }
        };
        let is_sent = self.0.send(number, line, kind, bytes);
        is_sent.map_err(|error| problem(&error))
    }

    fn cancel(&mut self, number: u32) {
        self.0.discard(number);
    }

    fn collect(&mut self) -> Result<Option<Finished>, Problem> {
        let ended = match self.0.reap() {
            Ok(ended) => ended,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            // Without its answer, nobody knows what became of the rest.
            Err(_) => return Err(Problem::Gone),
        };
        let mut data = ended.bytes;
        if ended.kind == TransferKind::Request {
            data.drain(..SETUP.min(data.len()));
        }
        data.truncate(ended.done);
        let result = match ended.status {
            0 => Ok(()),
            // Also every transfer that ends because an interface gets another setting.
            // Whether the device is gone, its file tells.
            status => Err(match problem(&io::Error::from_raw_os_error(-status)) {
                Problem::Gone => Problem::Silent,
                problem => problem,
            }),
        };
        Ok(Some(Finished {
            number: ended.number,
            result,
            data,
        }))
    }

    fn choose(&mut self, interface: u8, setting: u8) -> Result<(), Problem> {
        let is_chosen = kernel::choose_setting(self.0.file(), interface, setting);
        is_chosen.map_err(|error| problem(&error))
    }

    fn clear(&mut self, line: u8) -> Result<(), Problem> {
        kernel::clear(self.0.file(), line).map_err(|error| problem(&error))
    }
}
