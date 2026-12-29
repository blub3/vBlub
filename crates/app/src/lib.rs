//! The interface for several machines.
//!
//! [`model`] is what is known and possible, [`views`] draws it and returns what
//! somebody wants, [`app`] does that on other threads, and [`window`] connects
//! all with the system. [`picture`] and [`guest`] are the screen of a machine and
//! the way back, keyboard, mouse and controller. Machines run in processes of their own, which the crate
//! `vblub-manager` starts.

pub mod app;
mod controller;
pub mod failure;
pub mod full;
pub mod guest;
mod logo;
pub mod model;
pub mod picture;
mod report;
pub mod shortcut;
mod shot;
mod style;
pub mod views;
mod waker;
pub mod window;

pub use style::apply as apply_style;
