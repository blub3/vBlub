//! Wakes the window up, from a thread of its own.
//!
//! The window must not use winit's `ControlFlow::WaitUntil` on macOS: winit's
//! timer there repeats every 0.1 microseconds, and when it is late, the system
//! counts all the times that it missed, one by one, with the lock of the event
//! loop held. This takes about 6 ms of processor time for each second. A window
//! in the background on a busy computer gets so little that this takes many
//! seconds, after which the timer is late again. Everybody who sends the window
//! something waits for that lock, so only this thread does.

use crate::window::Wake;
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Instant,
};

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    has_news: bool,
    time: Option<Instant>,
}

#[derive(Clone)]
pub(crate) struct Waker(Arc<Shared>);

impl Waker {
    /// `send` can take long, and returns whether the window still exists.
    pub fn new(send: impl Fn(Wake) -> bool + Send + 'static) -> std::io::Result<Self> {
        let shared = Arc::<Shared>::default();
        let waker = Self(shared.clone());
        thread::Builder::new()
            .name("waker".into())
            .spawn(move || while send(shared.next()) {})?;
        Ok(waker)
    }

    /// Never waits for the window. It hears only once of news that come
    /// before it was woken.
    pub fn tell_news(&self) {
        self.0.lock().has_news = true;
        self.0.changed.notify_one();
    }

    /// Wakes the window at `time`, once, and not at the time set before.
    pub fn set_time(&self, time: Option<Instant>) {
        let mut state = self.0.lock();
        if state.time != time {
            state.time = time;
            self.0.changed.notify_one();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next(&self) -> Wake {
        let mut state = self.lock();
        loop {
            if state.has_news {
                state.has_news = false;
                return Wake::News;
            }
            state = if let Some(time) = state.time {
                let left = time.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    state.time = None;
                    return Wake::Time;
                }
                let woken = self.changed.wait_timeout(state, left);
                woken.unwrap_or_else(PoisonError::into_inner).0
            } else {
                let woken = self.changed.wait(state);
                woken.unwrap_or_else(PoisonError::into_inner)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::mpsc::{Receiver, channel},
        time::Duration,
    };

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(50);

    fn waker() -> (Waker, Receiver<(Wake, Instant)>) {
        let (sender, wakes) = channel();
        let send = move |wake| sender.send((wake, Instant::now())).is_ok();
        (Waker::new(send).unwrap(), wakes)
    }

    #[test]
    fn nobody_waits_for_the_window() {
        let (entered, entries) = channel();
        let (go_on, gate) = channel::<()>();
        let waker = Waker::new(move |wake| {
            entered.send(wake).unwrap();
            // Like a window that stands still
            gate.recv().is_ok()
        })
        .unwrap();
        waker.tell_news();
        assert!(matches!(entries.recv_timeout(LONG), Ok(Wake::News)));
        // The window stands still until `go_on`, so these return only if they
        // do not wait for it.
        let (done, is_done) = channel();
        let other = waker.clone();
        thread::spawn(move || {
            for _ in 0..1000 {
                other.tell_news();
            }
            other.set_time(Some(Instant::now()));
            done.send(()).unwrap();
        });
        is_done.recv_timeout(LONG).expect("somebody waits");
        assert!(entries.try_recv().is_err());
        go_on.send(()).unwrap();
        assert!(matches!(entries.recv_timeout(LONG), Ok(Wake::News)));
        go_on.send(()).unwrap();
        assert!(matches!(entries.recv_timeout(LONG), Ok(Wake::Time)));
        go_on.send(()).unwrap();
        assert!(entries.recv_timeout(SHORT).is_err(), "each only once");
    }

    #[test]
    fn times_come_once_and_not_early() {
        let (waker, wakes) = waker();
        let time = Instant::now() + SHORT;
        waker.set_time(Some(time));
        let (wake, came) = wakes.recv_timeout(LONG).unwrap();
        assert!(matches!(wake, Wake::Time));
        assert!(came >= time);
        assert!(wakes.recv_timeout(SHORT * 2).is_err());
    }

    #[test]
    fn the_last_time_counts() {
        let (waker, wakes) = waker();
        waker.set_time(Some(Instant::now() + LONG * 60));
        waker.set_time(Some(Instant::now()));
        assert!(matches!(wakes.recv_timeout(LONG), Ok((Wake::Time, _))));
        waker.set_time(Some(Instant::now() + SHORT * 4));
        waker.set_time(None);
        assert!(wakes.recv_timeout(SHORT * 8).is_err());
    }
}
