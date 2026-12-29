//! A network that ends at its gateway.

use crate::{
    Addresses, MAX_FRAME_BYTES, Network,
    gateway::{self, Reply, Side},
};
use std::{collections::VecDeque, time::Duration};
use vblub_state::{Reader, State, StateError, Writer};

/// If the guest does not fetch its frames, further ones are lost.
const MAX_WAITING: usize = 64;
/// The state may come from a network that keeps more.
const MAX_RESTORED: usize = 1024;

/// Gives the guest an address and a gateway that answers, but nothing is
/// behind it: every name is unknown. Uses nothing of the host.
pub struct Isolated {
    side: Side,
    /// Frames for the guest
    waiting: VecDeque<Vec<u8>>,
}

impl Isolated {
    pub fn new() -> Self {
        Self::with(&Addresses::default())
    }

    pub fn with(addresses: &Addresses) -> Self {
        Self {
            side: addresses.side(),
            waiting: VecDeque::new(),
        }
    }
}

impl Default for Isolated {
    fn default() -> Self {
        Self::new()
    }
}

impl Network for Isolated {
    fn send(&mut self, frame: &[u8], _: Duration) {
        if frame.len() > MAX_FRAME_BYTES || self.waiting.len() >= MAX_WAITING {
            return;
        }
        match gateway::answer(frame, &self.side) {
            Some(Reply::Frame(frame)) => self.waiting.push_back(frame),
            Some(Reply::Question(question)) => self.waiting.push_back(question.unknown()),
            Some(Reply::Outward(_)) | None => {}
        }
    }

    fn receive(&mut self, _: Duration) -> Option<Vec<u8>> {
        self.waiting.pop_front()
    }

    fn next_event(&self) -> Option<Duration> {
        // Something can wait after a restore.
        (!self.waiting.is_empty()).then_some(Duration::ZERO)
    }
}

impl State for Isolated {
    fn save(&self, to: &mut Writer) {
        let Self {
            waiting,
            // A setting of the machine
            side: _,
        } = self;
        save_frames(waiting.iter(), to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.waiting = restore_frames(from)?;
        Ok(())
    }
}

/// All networks save the same, so that a state does not depend on the choice.
pub fn save_frames<'a>(frames: impl ExactSizeIterator<Item = &'a Vec<u8>>, to: &mut Writer) {
    to.section("isolated-network", 1, |to| {
        to.count(frames.len());
        frames.for_each(|frame| to.bytes(frame));
    });
}

pub fn restore_frames(from: &mut Reader) -> Result<VecDeque<Vec<u8>>, StateError> {
    from.section("isolated-network", 1, |from, _| {
        let count = from.count(MAX_RESTORED)?;
        (0..count).map(|_| from.bytes(MAX_FRAME_BYTES)).collect()
    })
}
