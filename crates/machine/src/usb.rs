//! USB: the controller and what is plugged into it.

mod darwin;
mod handed;
mod hid;
mod ohci;
#[cfg(test)]
mod printer;

pub use handed::{Failure, Handed, HandedPorts, Order, Remote, Reply, Speed};
pub use hid::{Gamepad, Keyboard, PadState, Pointer};
pub use ohci::{Controller, Own, REGISTER_BYTES};

use darwin::MouseDriver;

/// What a device answers to a packet
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The data of an IN packet, or nothing for the others
    Data(Vec<u8>),
    /// Nothing to send now
    NotReady,
    /// The device does not support the request.
    Stall,
    /// The device does not answer at all.
    Silent,
}

/// A device with its packets, as the USB specification 1.1 describes them.
/// Endpoints have their number without the direction.
pub trait Device: Send {
    /// A reset by the hub: back to address 0, not configured
    fn reset(&mut self);
    fn address(&self) -> u8;
    /// SETUP to endpoint 0
    fn setup(&mut self, request: [u8; 8]) -> Answer;
    /// The system is about to switch the device on. Asking for its driver takes a
    /// moment.
    fn before_configuration(&mut self, _: &dyn Fn() -> MouseDriver) {}
    /// IN, with at most `limit` bytes
    fn input(&mut self, endpoint: u8, limit: usize) -> Answer;
    /// OUT
    fn output(&mut self, endpoint: u8, data: &[u8]) -> Answer;
    /// Whether `input` and `output` are about a whole transfer instead of a
    /// packet. After "not ready", the same one comes again.
    fn takes_transfers(&self) -> bool {
        false
    }
}

/// What is plugged into the ports of a controller
pub trait Plugged: Default {
    fn device(&mut self, port: usize) -> Option<&mut dyn Device>;
    /// Whether the device there is one of low speed, 1.5 Mbit/s
    fn is_slow(&self, port: usize) -> bool;
    fn end_frame(&mut self);
    /// Power-on, but a person may hold keys all the time.
    fn restart(&mut self);
}
