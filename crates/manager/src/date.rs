//! Times for people. Files have them in universal time.

use std::time::SystemTime;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAY: u64 = 86400;

/// When something was, in the local time of this computer. `time` is in seconds
/// since 1970.
pub fn date(time: u64) -> String {
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
    let now = now.as_secs();
    // Summer and winter differ, so it is not the same for all times.
    match (local::ahead(time), local::ahead(now)) {
        (Some(ahead), Some(ahead_now)) => {
            let [time, now] = [(time, ahead), (now, ahead_now)]
                .map(|(time, ahead)| time.saturating_add_signed(ahead.into()));
            words(time, now)
        }
        _ => format!("{} UTC", words(time, now)),
    }
}

/// The same as a part of a file name, which sorts by time
pub fn date_for_files(time: u64) -> String {
    let ahead = local::ahead(time).unwrap_or(0);
    numbers(time.saturating_add_signed(ahead.into()))
}

fn numbers(time: u64) -> String {
    let (year, month, day) = calendar(time / DAY);
    let (hour, minute, second) = (time % DAY / 3600, time / 60 % 60, time % 60);
    let month = month + 1;
    // Windows allows no colons.
    format!("{year}-{month:02}-{day:02} {hour:02}.{minute:02}.{second:02}")
}

/// Both are in the same zone.
fn words(time: u64, now: u64) -> String {
    let (day, today) = (time / DAY, now / DAY);
    let day = if day == today {
        "Today".into()
    } else if day + 1 == today {
        "Yesterday".into()
    } else {
        let (year, month, day) = calendar(day);
        format!("{day} {} {year}", MONTHS[month])
    };
    let (hour, minute) = (time % DAY / 3600, time / 60 % 60);
    format!("{day}, {hour:02}:{minute:02}")
}

/// Year, month from 0, and day from 1, for a number of days since 1970
fn calendar(days: u64) -> (u64, usize, u64) {
    // Years start in March here, so that the leap day is the last one.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let year = year + era * 400;
    if month < 10 {
        (year, month as usize + 2, day)
    } else {
        (year + 1, month as usize - 10, day)
    }
}

#[allow(
    unsafe_code,
    reason = "only the system's interface of C knows the local time"
)]
mod local {
    /// How many seconds local clocks are ahead of universal time at that time
    #[cfg(unix)]
    pub fn ahead(time: u64) -> Option<i32> {
        let time = time.try_into().ok()?;
        // SAFETY: `localtime_r` only reads `time` and writes to `local`, for which
        // zeros are valid, and nothing here changes the environment.
        let local = unsafe {
            let mut local = std::mem::zeroed::<libc::tm>();
            (!libc::localtime_r(&time, &mut local).is_null()).then_some(local)
        }?;
        i32::try_from(local.tm_gmtoff).ok()
    }

    #[cfg(windows)]
    pub fn ahead(time: u64) -> Option<i32> {
        use windows_sys::Win32::{
            Foundation::{FILETIME, SYSTEMTIME},
            System::Time::{
                FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
            },
        };
        const SECOND: u64 = 10_000_000;
        const FROM_1601_TO_1970: u64 = 11_644_473_600;
        let ticks = time.checked_add(FROM_1601_TO_1970)?.checked_mul(SECOND)?;
        let universal = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        // SAFETY: The functions only read what the first pointers lead to, and write
        // to the last ones, for which zeros are valid. Null is the zone of this
        // computer.
        let local = unsafe {
            let mut parts = std::mem::zeroed::<SYSTEMTIME>();
            let mut local_parts = std::mem::zeroed::<SYSTEMTIME>();
            let mut local = std::mem::zeroed::<FILETIME>();
            (FileTimeToSystemTime(&universal, &mut parts) != 0
                && SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &parts, &mut local_parts)
                    != 0
                && SystemTimeToFileTime(&local_parts, &mut local) != 0)
                .then_some(local)
        }?;
        let local = u64::from(local.dwHighDateTime) << 32 | u64::from(local.dwLowDateTime);
        // The parts have no smaller unit than milliseconds, but `time` has none, too.
        i32::try_from(local.checked_signed_diff(ticks)? / SECOND as i64).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_in_file_names() {
        assert_eq!(numbers(0), "1970-01-01 00.00.00");
        assert_eq!(numbers(1_709_251_199), "2024-02-29 23.59.59");
    }

    #[test]
    fn times_are_in_words() {
        // 1 March 2024, 00:00
        let now = 1_709_251_200;
        for (time, expected) in [
            (now + 64_800, "Today, 18:00"),
            (now - 1, "Yesterday, 23:59"),
            (now - DAY, "Yesterday, 00:00"),
            (now - DAY - 1, "28 February 2024, 23:59"),
            // Somebody set the clock back.
            (now + DAY, "2 March 2024, 00:00"),
            (0, "1 January 1970, 00:00"),
            (951_782_400, "29 February 2000, 00:00"),
            (1_798_761_540, "31 December 2026, 23:59"),
        ] {
            assert_eq!(words(time, now), expected);
        }
        // Whatever a file says
        assert!(date(u64::MAX).ends_with("UTC"));
    }

    #[test]
    fn summer_and_winter_have_their_own_time() {
        for time in [1_798_000_000, 1_782_000_000] {
            let ahead = local::ahead(time).unwrap();
            assert!(ahead % 900 == 0 && ahead.abs() <= 14 * 3600, "{ahead}");
            #[cfg(unix)]
            {
                let mut command = std::process::Command::new("date");
                if cfg!(target_os = "linux") {
                    command.arg("-d").arg(format!("@{time}"));
                } else {
                    command.arg("-r").arg(time.to_string());
                }
                let output = command.arg("+%z").output().unwrap();
                // Like +0130
                let text = String::from_utf8(output.stdout).unwrap();
                let number: i32 = text.trim().parse().unwrap();
                assert_eq!(ahead, (number / 100 * 60 + number % 100) * 60);
            }
        }
    }
}
