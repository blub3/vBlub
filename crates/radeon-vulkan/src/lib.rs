//! Draws with Vulkan what the Radeon 9700 of `vblub-radeon` is told to draw.
//!
//! Vulkan is loaded while the program runs. Without it, [`Gpu::new`] returns
//! `None` and the machine works without 3D pictures.
//!
//! Pictures in the card's own memory stay on the device from one draw to the
//! next. Whoever else uses that memory must ask first ([`Cells::hold`],
//! [`Renderer::settle`]). For all others, the memory always has the truth: before
//! each draw a [`Renderer`] takes what is in the targets from there, and puts the
//! result back. That is slow, but simple, so tests compare the two ways.

#![allow(unsafe_code, reason = "Vulkan is an interface of C")]

mod batch;
mod bounds;
mod buffer;
mod count;
mod gpu;
mod image;
mod kept;
mod limits;
mod pipeline;
mod renderer;
mod surface;
mod texture;

pub use gpu::{Error, Gpu, libraries};
pub use renderer::{Cells, Memory, Renderer};
