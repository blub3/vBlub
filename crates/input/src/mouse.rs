use crate::raw_mouse::RawMouse;
use std::time::Instant;
use winit::{
    dpi::PhysicalPosition,
    event::{MouseButton, MouseScrollDelta},
    keyboard::ModifiersState,
    window::{CursorGrabMode, Window},
};

/// How far a touchpad moves for one step of a mouse wheel
const PIXELS_PER_STEP: f64 = 10.0;

/// Movements that are smaller than what a guest can be told add up here.
#[derive(Debug, Default)]
pub struct Movements {
    wheel: f64,
    way: [f64; 2],
}

fn take_whole(value: &mut f64) -> f64 {
    let whole = value.trunc();
    *value -= whole;
    whole
}

impl Movements {
    /// Returns the steps for the guest, upwards if they are positive.
    pub fn turn_wheel(&mut self, delta: MouseScrollDelta) -> i8 {
        self.wheel += match delta {
            MouseScrollDelta::LineDelta(_, lines) => lines.into(),
            MouseScrollDelta::PixelDelta(pixels) => pixels.y / PIXELS_PER_STEP,
        };
        take_whole(&mut self.wheel) as i8
    }

    /// Returns how far the guest's mouse moves to the right and down.
    pub fn move_by(&mut self, (x, y): (f64, f64)) -> [i16; 2] {
        self.way = [self.way[0] + x, self.way[1] + y];
        self.way.each_mut().map(|way| take_whole(way) as i16)
    }

    /// Forgets parts of a movement that ended.
    pub fn stop(&mut self) {
        self.way = [0.0; 2];
    }
}

/// The number that the guest knows, if it does
pub fn button(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Right => Some(1),
        MouseButton::Middle => Some(2),
        _ => None,
    }
}

/// Control and Alt together give the host's mouse and keyboard back.
pub fn is_release(modifiers: ModifiersState) -> bool {
    modifiers.contains(ModifiersState::CONTROL | ModifiersState::ALT)
}

/// The host's mouse, which can stay in the window for guests that only
/// understand movements
#[derive(Debug, Default)]
pub struct HostMouse {
    is_held: bool,
    /// Set while the window has it, where winit tells too little of its movements
    raw: Option<RawMouse>,
}

impl HostMouse {
    pub fn is_held(&self) -> bool {
        self.is_held
    }

    /// Keeps the mouse in the window, or gives it back. Returns whether the
    /// window has it now.
    pub fn hold(&mut self, window: &Window, take: bool) -> bool {
        self.is_held = take
            && window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
                .is_ok();
        // The old one first: it ends for the whole thread on Windows.
        self.raw = None;
        if self.is_held {
            self.raw = RawMouse::listen(window);
        }
        if !self.is_held {
            // Fails only if the system does not know it, and then it was never taken.
            _ = window.set_cursor_grab(CursorGrabMode::None);
        }
        self.is_held
    }

    /// To be called for each movement that the host tells. Returns it if the
    /// guest should get it.
    pub fn move_by(&mut self, window: &Window, way: (f64, f64)) -> Option<(f64, f64)> {
        if !self.is_held {
            return None;
        }
        let Some(raw) = &mut self.raw else {
            return Some(way);
        };
        let way = raw.move_by(way)?;
        if RawMouse::LETS_IT_WANDER {
            // At the edge, it could be over the frame, and clicks would be lost.
            // X11 tells no movement for this. If it fails, the next one tries again.
            let size = window.inner_size();
            let middle = PhysicalPosition::new(size.width / 2, size.height / 2);
            _ = window.set_cursor_position(middle);
        }
        Some(way)
    }

    /// To be called after all events, and at the time that it returns. A mouse can rest
    /// at the edge of the screen, and the guest's one has to move on. Returns how far.
    pub fn go_on(&mut self, window: &Window) -> (Option<(f64, f64)>, Option<Instant>) {
        match &mut self.raw {
            Some(raw) => raw.go_on(window),
            None => (None, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_movements_add_up() {
        let mut movements = Movements::default();
        let moved = [(0.6, -0.6), (0.6, -0.6), (3.0, 1e9)].map(|way| movements.move_by(way));
        assert_eq!(moved, [[0, 0], [1, -1], [3, i16::MAX]]);
        let mut turn = |y| {
            let pixels = PhysicalPosition::new(0.0, y);
            movements.turn_wheel(MouseScrollDelta::PixelDelta(pixels))
        };
        assert_eq!([4.0, 4.0, 4.0, -30.0].map(&mut turn), [0, 0, 1, -2]);
        assert_eq!(
            movements.turn_wheel(MouseScrollDelta::LineDelta(0.0, 1.0)),
            0
        );
    }

    #[test]
    fn only_both_keys_together_release() {
        let [control, alt] = [ModifiersState::CONTROL, ModifiersState::ALT];
        assert!(!is_release(control) && !is_release(alt));
        assert!(is_release(control | alt) && is_release(control | alt | ModifiersState::SHIFT));
    }
}
