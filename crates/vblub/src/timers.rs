//! How exactly this computer keeps to the times that a machine waits for.

/// Asks the system to end all waits of this process in time. Has to come before the
/// machine starts to run.
///
/// Windows usually looks at its clock 64 times in a second, so a wait of 1 ms can take 16.
/// Everything that a guest does after a short pause would be late: sounds, pictures,
/// answers of its drives. Windows 11 also saves power with programs that have no window,
/// and a machine's process is one.
#[cfg(windows)]
#[allow(unsafe_code, reason = "only the system's interface of C can do it")]
pub fn be_exact() {
    use windows_sys::Win32::{
        Media::timeBeginPeriod,
        System::Threading::{
            GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
            ProcessPowerThrottling, SetProcessInformation,
        },
    };
    let state = |mask| PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: mask,
        // Neither of them, whatever Windows thinks of this process
        StateMask: 0,
    };
    // Older versions know only the first one, and refuse both together.
    for mask in [
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    ] {
        let state = state(mask);
        // SAFETY: only reads `state`, whose size it gets. If it fails, the machine is
        // only less exact.
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const state).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
        }
    }
    // SAFETY: takes a number. It counts until the end of the process.
    unsafe { timeBeginPeriod(1) };
}

/// Linux and macOS end them in time.
#[cfg(not(windows))]
pub fn be_exact() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Condvar, Mutex},
        time::{Duration, Instant},
    };

    /// Many waits, and not each of them, because this computer can be busy.
    #[test]
    fn short_waits_are_short() {
        be_exact();
        let (lock, changed) = (Mutex::new(()), Condvar::new());
        let mut times: Vec<_> = (0..50)
            .map(|_| {
                let start = Instant::now();
                let held = lock.lock().unwrap();
                _ = changed
                    .wait_timeout(held, Duration::from_millis(1))
                    .unwrap();
                start.elapsed()
            })
            .collect();
        times.sort_unstable();
        assert!(times[10] < Duration::from_millis(8), "{times:?}");
    }
}
