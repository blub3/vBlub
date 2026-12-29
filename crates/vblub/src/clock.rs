//! The guest's clock follows that of the host. Mac OS X wants universal time
//! there, Mac OS 9 the local one.
//!
//! In a Mac, a chip of its own counts the time, whatever the processor does. Here,
//! it counts that of the machine, of which some is lost on a busy host. So it
//! gets what is missing from time to time. It is never set again: the guest may
//! have chosen another time on purpose.

use std::time::{Duration, SystemTime};
use vblub_machine::{Machine, TIME_BASE_HZ};

const SECOND: i64 = 1_000_000_000;
/// Between two comparisons with the host's clock
const TIME_PER_LOOK: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Zone {
    #[default]
    Utc,
    Local,
}

impl Zone {
    /// How many seconds its clocks are ahead of universal time right now. That
    /// changes with daylight saving, and when the host travels.
    fn ahead(self) -> i32 {
        match self {
            Self::Utc => 0,
            Self::Local => local::ahead().unwrap_or(0),
        }
    }
}

pub struct Clock {
    zone: Zone,
    /// What `Zone::ahead` was when the guest's clock was last set
    pub ahead: i32,
    /// Whether it gets the time that the machine loses while it runs
    keeps_pace: bool,
    /// Nanoseconds that it is behind, less than a second after each look
    behind: i64,
    /// The time of the last look, and that of the machine in ticks. None if the
    /// machine stands still.
    last: Option<(SystemTime, u64)>,
}

impl Clock {
    pub fn new(zone: Zone, keeps_pace: bool) -> Self {
        Self {
            zone,
            ahead: zone.ahead(),
            keeps_pace,
            behind: 0,
            last: None,
        }
    }

    pub fn set(&mut self, machine: &Machine) {
        const FROM_1904_TO_1970: u64 = 2_082_844_800;
        let since_1970 = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
        // The Mac's counter wraps around in 2040.
        let time = (since_1970.as_secs() + FROM_1904_TO_1970) as u32;
        machine
            .board
            .set_clock(time.wrapping_add_signed(self.ahead));
        self.behind = since_1970.subsec_nanos().into();
        self.watch(machine);
    }

    /// The machine is now another one, which was saved.
    pub fn restored(&mut self, ahead: i32) {
        self.ahead = ahead;
        self.behind = 0;
        self.last = None;
    }

    fn watch(&mut self, machine: &Machine) {
        let now = SystemTime::now();
        self.last = self.keeps_pace.then(|| (now, machine.now()));
    }

    /// Gives the guest's clock what it lost. To be called often while the
    /// machine runs.
    pub fn keep_pace(&mut self, machine: &Machine) {
        let Some((last, _)) = self.last else {
            return;
        };
        let now = SystemTime::now();
        // An error means that somebody set the host's clock back.
        let is_soon = |passed| passed < TIME_PER_LOOK;
        if !now.duration_since(last).is_ok_and(is_soon) {
            self.look(machine, now);
        }
    }

    /// The machine stands still from now on.
    pub fn stop(&mut self, machine: &Machine) {
        self.look(machine, SystemTime::now());
        self.last = None;
    }

    fn look(&mut self, machine: &Machine, now: SystemTime) {
        let lost = self.lost(now, machine.now());
        if lost != 0 {
            machine.board.advance_clock(lost);
        }
    }

    /// Whole seconds that the machine has lost by now, at `ticks` of its time
    fn lost(&mut self, now: SystemTime, ticks: u64) -> u32 {
        let Some((last, last_ticks)) = self.last.replace((now, ticks)) else {
            self.last = None;
            return 0;
        };
        // If the host's clock was set back, nobody knows how much time passed.
        let Ok(passed) = now.duration_since(last) else {
            return 0;
        };
        let ticks = u128::from(ticks.saturating_sub(last_ticks));
        let counted = ticks * SECOND as u128 / u128::from(TIME_BASE_HZ);
        self.behind += passed.as_nanos() as i64 - counted as i64;
        // It never goes back, and does not have to stand still for long if the
        // host's clock was only set back a little.
        self.behind = self.behind.max(-SECOND);
        self.take_seconds()
    }

    fn take_seconds(&mut self) -> u32 {
        let seconds = (self.behind / SECOND).max(0);
        self.behind -= seconds * SECOND;
        seconds as u32
    }

    /// When the guest's clock was right, if the machine stopped at `paused`
    pub fn right_at(&self, paused: SystemTime) -> SystemTime {
        let behind = Duration::from_nanos(self.behind.max(0) as u64);
        paused.checked_sub(behind).unwrap_or(paused)
    }

    /// Lets the guest's clock go on by the time since the machine stopped to
    /// run, like that of a Mac that sleeps.
    pub fn go_on(&mut self, machine: &Machine, paused: SystemTime) {
        let missed = self.missed(paused, self.zone.ahead());
        machine.board.advance_clock(missed);
        self.watch(machine);
    }

    fn missed(&mut self, paused: SystemTime, ahead: i32) -> u32 {
        // If somebody set the host's clock back, the guest's just goes on.
        let time = paused.elapsed().unwrap_or_default();
        self.behind += i64::from(time.subsec_nanos());
        let seconds = (time.as_secs() as u32).wrapping_add(self.take_seconds());
        let old = std::mem::replace(&mut self.ahead, ahead);
        // Wraps around if the clock has to go back.
        seconds.wrapping_add_signed(ahead - old)
    }
}

#[allow(
    unsafe_code,
    reason = "only the system's interface of C knows the local time"
)]
mod local {
    #[cfg(unix)]
    pub fn ahead() -> Option<i32> {
        // SAFETY: Null is allowed. `localtime_r` only writes to `local`, for
        // which zeros are valid, and nothing here changes the environment.
        let local = unsafe {
            let now = libc::time(std::ptr::null_mut());
            let mut local = std::mem::zeroed::<libc::tm>();
            (!libc::localtime_r(&now, &mut local).is_null()).then_some(local)
        }?;
        i32::try_from(local.tm_gmtoff).ok()
    }

    #[cfg(windows)]
    pub fn ahead() -> Option<i32> {
        use windows_sys::Win32::System::{
            SystemServices::{TIME_ZONE_ID_DAYLIGHT, TIME_ZONE_ID_STANDARD},
            Time::{GetTimeZoneInformation, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION},
        };
        // SAFETY: The function only writes to `zone`, for which zeros are valid.
        let (zone, kind) = unsafe {
            let mut zone = std::mem::zeroed::<TIME_ZONE_INFORMATION>();
            let kind = GetTimeZoneInformation(&mut zone);
            (zone, kind)
        };
        // In minutes that universal time is ahead
        let minutes = match kind {
            TIME_ZONE_ID_INVALID => return None,
            TIME_ZONE_ID_STANDARD => zone.Bias + zone.StandardBias,
            TIME_ZONE_ID_DAYLIGHT => zone.Bias + zone.DaylightBias,
            _ => zone.Bias,
        };
        Some(-60 * minutes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn local_time_is_that_of_the_host() {
        let output = std::process::Command::new("date").arg("+%z").output();
        let text = String::from_utf8(output.unwrap().stdout).unwrap();
        // Like +0130
        let number: i32 = text.trim().parse().unwrap();
        let seconds = (number / 100 * 60 + number % 100) * 60;
        assert_eq!(Zone::Local.ahead(), seconds);
        assert_eq!(Zone::Utc.ahead(), 0);
    }

    #[test]
    fn missed_time_has_changes_of_the_zone() {
        let mut clock = Clock::new(Zone::Local, false);
        clock.ahead = 3600;
        let paused = SystemTime::now() - Duration::from_secs(10_000);
        for (ahead, expected) in [(3600, 10_000), (7200, 13_600), (-3600, -800)] {
            let missed = clock.missed(paused, ahead) as i32;
            // The test may take a moment.
            assert!((expected..expected + 60).contains(&missed), "{missed}");
            assert_eq!(clock.ahead, ahead);
        }
        // The host's clock was set back.
        let later = SystemTime::now() + Duration::from_secs(1000);
        assert_eq!(clock.missed(later, -3600), 0);
    }

    /// Whole seconds that a clock gets after each step of the host's time and of
    /// the machine's, both in milliseconds
    fn given(steps: &[(i64, u64)]) -> Vec<u32> {
        let mut clock = Clock::new(Zone::Utc, true);
        let (mut now, mut ticks) = (SystemTime::UNIX_EPOCH + Duration::from_secs(1 << 30), 0);
        clock.last = Some((now, ticks));
        let step = |(host, machine): &(i64, u64)| {
            let time = Duration::from_millis(host.unsigned_abs());
            now = if *host < 0 { now - time } else { now + time };
            ticks += machine * u64::from(TIME_BASE_HZ) / 1000;
            clock.lost(now, ticks)
        };
        steps.iter().map(step).collect()
    }

    #[test]
    fn clocks_get_what_the_machine_lost() {
        assert_eq!(given(&[(1000, 1000), (1001, 1001), (5000, 5000)]), [0; 3]);
        // Bit by bit
        let slow = given(&[(1000, 300); 100]);
        assert_eq!(slow[..4], [0, 1, 1, 0]);
        // A tick has no whole number of nanoseconds.
        assert!((69..=70).contains(&slow.iter().sum::<u32>()));
        // The host slept.
        assert_eq!(given(&[(1000, 1000), (3_600_000, 100)]), [0, 3599]);
    }

    #[test]
    fn clocks_never_go_back() {
        // What the machine did not get yet, it can still get afterwards.
        assert_eq!(given(&[(1000, 900), (1000, 1100), (1000, 100)]), [0; 3]);
        // Neither faster machines, nor a host whose clock is set back
        assert_eq!(
            given(&[(1000, 60_000), (1000, 1000), (3500, 1000)]),
            [0, 0, 1]
        );
        assert_eq!(
            given(&[(-3_600_000, 1000), (1000, 1000), (2500, 1000)]),
            [0, 0, 1]
        );
    }

    #[test]
    fn clocks_that_stand_still_get_nothing() {
        let mut clock = Clock::new(Zone::Utc, false);
        let start = SystemTime::now();
        for hour in 1..4 {
            assert_eq!(clock.lost(start + Duration::from_secs(3600 * hour), 0), 0);
        }
    }

    /// Automatic snapshots stop a machine each hour.
    #[test]
    fn short_pauses_add_up() {
        let mut clock = Clock::new(Zone::Utc, true);
        let pause = Duration::from_millis(700);
        let missed = |_| clock.missed(SystemTime::now() - pause, 0);
        let missed: u32 = (0..100).map(missed).sum();
        assert!((69..=80).contains(&missed), "{missed}");
        // What is left counts for a machine that is saved.
        clock.behind = SECOND / 2;
        let paused = SystemTime::now();
        assert_eq!(
            paused.duration_since(clock.right_at(paused)).unwrap(),
            pause * 5 / 7
        );
    }
}
