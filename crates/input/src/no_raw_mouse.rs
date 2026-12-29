//! What takes the place of `raw_mouse` where neither X11 nor Windows is: nobody can have one.

use std::{convert::Infallible, time::Instant};
use winit::{event_loop::EventLoopBuilder, window::Window};

/// Only Windows needs it.
pub fn watch_mouse<T>(_: &mut EventLoopBuilder<T>) {}

pub fn describe_mouse() -> Option<&'static str> {
    None
}

#[derive(Debug)]
pub struct RawMouse(Infallible);

impl RawMouse {
    pub const LETS_IT_WANDER: bool = false;

    pub fn listen(_: &Window) -> Option<Self> {
        None
    }

    pub fn go_on(&mut self, _: &Window) -> (Option<(f64, f64)>, Option<Instant>) {
        match self.0 {}
    }

    pub fn move_by(&mut self, _: (f64, f64)) -> Option<(f64, f64)> {
        match self.0 {}
    }
}
