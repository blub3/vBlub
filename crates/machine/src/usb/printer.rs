//! A made-up printer that is handed over, for tests. It keeps what it gets.

use super::handed::{Failure, Order, Remote, Reply};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub const PAPER: u8 = 1;
/// What the guest hears of the state: online without an error, or out of paper
pub const READY: u8 = 0x18;
pub const NO_PAPER: u8 = 0x30;
pub const NAME: &[u8] = b"MFG:vBlub;MDL:Made-up printer;CMD:TEXT;";
pub const DEVICE: [u8; 18] = [
    18, 1, 0x10, 1, 0, 0, 0, 64, 0x09, 0x12, 1, 0, 0, 1, 0, 0, 0, 1,
];
#[rustfmt::skip]
pub const CONFIGURATION: [u8; 25] = [
    9, 2, 25, 0, 1, 1, 0, 0xc0, 0,
    9, 4, 0, 0, 1, 7, 1, 1, 0,
    7, 5, PAPER, 2, 64, 0, 0,
];
/// How often it is asked for an answer before it has one
const DELAY: u32 = 5;

#[derive(Default)]
struct Inside {
    printed: Vec<u8>,
    /// How many transfers the paper lasts, if not for ever
    paper: Option<u32>,
    is_halted: bool,
    is_configured: bool,
    answers: VecDeque<(u32, Reply)>,
    delay: u32,
}

#[derive(Clone, Default)]
pub struct Printer(Arc<Mutex<Inside>>);

impl Printer {
    pub fn printed(&self) -> Vec<u8> {
        self.0.lock().unwrap().printed.clone()
    }

    pub fn set_paper(&self, transfers: Option<u32>) {
        self.0.lock().unwrap().paper = transfers;
    }
}

impl Inside {
    fn describe(&self, setup: [u8; 8]) -> Reply {
        let length = u16::from_le_bytes([setup[6], setup[7]]).into();
        let mut data = match setup {
            [0x80, 6, 0, 1, ..] => DEVICE.to_vec(),
            [0x80, 6, 0, 2, ..] => CONFIGURATION.to_vec(),
            // The class of printers: its name, behind the length, and its state
            [0xa1, 0, ..] => {
                let all = NAME.len() as u16 + 2;
                [&all.to_be_bytes(), NAME].concat()
            }
            [0xa1, 1, ..] if self.paper == Some(0) => vec![NO_PAPER],
            [0xa1, 1, ..] => vec![READY],
            _ => return Err(Failure::Stall),
        };
        data.truncate(length);
        Ok(data)
    }

    fn print(&mut self, data: &[u8]) -> Reply {
        if self.paper == Some(0) {
            self.is_halted = true;
        }
        if self.is_halted || !self.is_configured {
            return Err(Failure::Stall);
        }
        self.paper = self.paper.map(|transfers| transfers - 1);
        self.printed.extend(data);
        Ok(vec![])
    }
}

impl Remote for Printer {
    fn order(&mut self, number: u32, order: Order) {
        let mut inside = self.0.lock().unwrap();
        let reply = match order {
            Order::Request { setup, .. } => inside.describe(setup),
            Order::Configure(value) => {
                inside.is_configured = value == 1;
                Ok(vec![])
            }
            Order::ClearHalt { endpoint: PAPER } => {
                inside.is_halted = false;
                Ok(vec![])
            }
            Order::Send {
                endpoint: PAPER,
                data,
            } => inside.print(&data),
            other => panic!("no order for a printer: {other:?}"),
        };
        inside.answers.push_back((number, reply));
        inside.delay = DELAY;
    }

    fn reply(&mut self) -> Option<(u32, Reply)> {
        let mut inside = self.0.lock().unwrap();
        if inside.delay > 0 {
            inside.delay -= 1;
            return None;
        }
        inside.answers.pop_front()
    }
}
