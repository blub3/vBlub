//! What is at the other end of the guest's network cable.
//!
//! This crate knows nothing of the card, only Ethernet frames. Whatever comes
//! from the guest may be damaged or malicious.

mod addresses;
mod between;
mod forward;
mod gateway;
mod home;
mod isolated;
mod line;
mod names;
mod nat;
mod outside;
mod packet;
mod service;
mod tcp;
#[cfg(test)]
mod test_guest;

pub use addresses::Addresses;
pub use between::{Between, MAX_MEMBERS, create_folder as create_meeting_folder};
pub use home::{HomeNetwork, Near, home_networks};
pub use isolated::Isolated;
pub use line::{Line, Quality};
pub use nat::{Nat, SharedNat};
pub use service::{Service, WithService};
use std::time::Duration;
pub use tcp::Stream;
use vblub_state::State;

/// Hardware address of a network card
pub type MacAddress = [u8; 6];

/// The longest frame without its checksum: 1500 bytes of data, two addresses,
/// a type and the tag of a virtual network
pub const MAX_FRAME_BYTES: usize = 1518;

/// A network with one guest. Frames start with the address of the receiver and
/// have no checksum. They can be shorter than Ethernet demands.
///
/// `now` is the time since the guest's machine started. It stands still while
/// the machine does.
///
/// No function may wait for anything. A network that uses the host's does so
/// with sockets that do not wait, and lets `next_event` say when to look at them.
pub trait Network: State + Send {
    /// Takes a frame from the guest. Those that make no sense are lost, as in
    /// a real network.
    fn send(&mut self, frame: &[u8], now: Duration);

    /// The next frame for the guest, if one is there
    fn receive(&mut self, now: Duration) -> Option<Vec<u8>>;

    /// When `receive` may have something new although nothing was sent. After
    /// `receive` returned nothing, this has to be later than its `now`.
    fn next_event(&self) -> Option<Duration>;
}
