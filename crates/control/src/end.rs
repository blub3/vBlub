//! Until when a request counts, on the clock that all processes of a computer share.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// A moment that both sides understand, as an [`Instant`] can only be within one process.
/// The milliseconds count from some moment, mostly the start of the computer. Nobody can
/// set this clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct End(u64);

impl End {
    pub fn at(moment: Instant) -> Self {
        Self::after(moment.saturating_duration_since(Instant::now()))
    }

    pub fn after(time: Duration) -> Self {
        let time = u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        Self(milliseconds().saturating_add(time))
    }

    pub fn is_over(self) -> bool {
        milliseconds() >= self.0
    }
}

#[cfg(unix)]
fn milliseconds() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let part = |number| u64::try_from(number).unwrap_or(0);
    part(now.tv_sec) * 1000 + part(now.tv_nsec) / 1_000_000
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "only the system's interface of C has it")]
fn milliseconds() -> u64 {
    // SAFETY: takes nothing, and only returns a number.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moment_comes_and_stays() {
        assert!(End::after(Duration::ZERO).is_over());
        assert!(End::at(Instant::now()).is_over());
        assert!(!End::after(Duration::MAX).is_over());
        let end = End::at(Instant::now() + Duration::from_millis(100));
        assert!(!end.is_over());
        // Windows counts in steps of up to 16 ms.
        std::thread::sleep(Duration::from_millis(150));
        assert!(end.is_over());
    }
}
