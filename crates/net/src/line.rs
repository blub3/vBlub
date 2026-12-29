//! Makes a network as slow and unreliable as the connections of its time.

use crate::{MAX_FRAME_BYTES, Network, isolated::save_frames, service::Frames};
use std::{collections::VecDeque, time::Duration};
use vblub_state::{Reader, State, StateError, Writer};

/// So much may wait before a line, measured in the time that it needs for it.
const MOST_TIME: Duration = Duration::from_secs(2);
const MAX_FRAMES: usize = 256;

/// Which connection the guest seems to have
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Dsl,
    Isdn,
    Modem,
    BadWifi,
}

/// One direction of a line. Frames follow one another, and all need the same
/// time to the other end.
struct Way {
    bits_per_second: u32,
    delay: Duration,
    /// Of 100 frames
    lost: u64,
    /// When the last frame has left. The next one has to wait until then.
    free: Duration,
    /// Frames and when they arrive
    under_way: VecDeque<(Duration, Vec<u8>)>,
}

impl Way {
    fn new(bits_per_second: u32, delay: u64, lost: u64) -> Self {
        Self {
            bits_per_second,
            delay: Duration::from_millis(delay),
            lost,
            free: Duration::ZERO,
            under_way: VecDeque::new(),
        }
    }

    fn clear(&mut self) {
        self.free = Duration::ZERO;
        self.under_way.clear();
    }

    /// When there is room for one more, if not only after another one arrived
    fn room(&self) -> Option<Duration> {
        (self.under_way.len() < MAX_FRAMES).then(|| self.free.saturating_sub(MOST_TIME))
    }

    fn has_room(&self, now: Duration) -> bool {
        self.room().is_some_and(|room| room <= now)
    }

    fn send(&mut self, frame: Vec<u8>, now: Duration, random: &mut Random) {
        let time = frame.len() as u64 * 8 * 1_000_000_000 / u64::from(self.bits_per_second);
        self.free = self.free.max(now) + Duration::from_nanos(time);
        // It needs its time, whether it arrives or not.
        if random.next() % 100 >= self.lost {
            self.under_way.push_back((self.free + self.delay, frame));
        }
    }

    fn next(&self) -> Option<Duration> {
        self.under_way.front().map(|(arrival, _)| *arrival)
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        self.next().filter(|arrival| *arrival <= now)?;
        self.under_way.pop_front().map(|(_, frame)| frame)
    }
}

/// The same numbers every time, so that a test can repeat what happened. Not for
/// secrets
struct Random(u64);

impl Random {
    const START: u64 = 0x9e37_79b9_7f4a_7c15;

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 8
    }
}

/// Another network at the end of a line. All time is that of the guest.
pub struct Line<N> {
    network: N,
    to_guest: Way,
    from_guest: Way,
    random: Random,
}

impl<N: Network> Line<N> {
    pub fn new(network: N, quality: Quality) -> Self {
        let (to_guest, from_guest) = match quality {
            Quality::Dsl => (Way::new(1_500_000, 20, 0), Way::new(256_000, 20, 0)),
            Quality::Isdn => (Way::new(64_000, 15, 0), Way::new(64_000, 15, 0)),
            // It is digital only on the way from the provider.
            Quality::Modem => (Way::new(48_000, 75, 0), Way::new(33_600, 75, 0)),
            // A radio repeats most of what gets lost by itself. With 5 instead of 2,
            // our own TCP would keep only a fifteenth of the speed.
            Quality::BadWifi => (Way::new(2_000_000, 20, 2), Way::new(2_000_000, 20, 2)),
        };
        Self {
            network,
            to_guest,
            from_guest,
            random: Random(Random::START),
        }
    }
}

impl<N: Network> Network for Line<N> {
    fn send(&mut self, frame: &[u8], now: Duration) {
        // As before a real modem, what comes too fast is lost.
        if frame.len() <= MAX_FRAME_BYTES && self.from_guest.has_room(now) {
            self.from_guest.send(frame.to_vec(), now, &mut self.random);
        }
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        while let Some(frame) = self.from_guest.receive(now) {
            self.network.send(&frame, now);
        }
        // The rest waits in the network, which makes others wait.
        while self.to_guest.has_room(now)
            && let Some(frame) = self.network.receive(now)
        {
            self.to_guest.send(frame, now, &mut self.random);
        }
        self.to_guest.receive(now)
    }

    fn next_event(&self) -> Option<Duration> {
        let room = self.to_guest.room();
        let from_network = room.and_then(|room| Some(self.network.next_event()?.max(room)));
        let all = [self.from_guest.next(), self.to_guest.next(), from_network];
        all.into_iter().flatten().min()
    }
}

/// Saves what the network alone would, with the frames for the guest that are
/// under way. After a restore, they begin again. Those from the guest are lost,
/// as if the line had been interrupted.
impl<N: Network> State for Line<N> {
    fn save(&self, to: &mut Writer) {
        let others = Frames::of(&self.network);
        let own = self.to_guest.under_way.iter().map(|(_, frame)| frame);
        let frames: Vec<_> = own.chain(&others.0).collect();
        save_frames(frames.into_iter(), to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.network.restore(from)?;
        self.to_guest.clear();
        self.from_guest.clear();
        self.random = Random(Random::START);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
