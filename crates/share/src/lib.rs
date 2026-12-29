//! A folder of the host for the guest.
//!
//! The guest is not trusted. It never names a file of the host: it sees names
//! that are made here, and says which of them it means.

pub mod disk;
mod double;
pub mod folder;
pub mod memory;
pub mod names;
mod server;
mod session;

pub use server::{PORT, Server};
