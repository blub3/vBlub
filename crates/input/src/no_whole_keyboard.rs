//! What takes the place of `whole_keyboard` where X11 does not exist: nobody can have one.

use std::{convert::Infallible, time::Duration};
use winit::window::Window;

pub const PATIENCE: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Waiting,
    Taken,
    Refused,
    Lost,
}

pub struct WholeKeyboard(Infallible);

impl WholeKeyboard {
    pub fn is_possible(_: &Window) -> bool {
        false
    }

    pub fn take(_: &Window) -> Option<Self> {
        None
    }

    pub fn answer(&self) -> Hold {
        match self.0 {}
    }
}
