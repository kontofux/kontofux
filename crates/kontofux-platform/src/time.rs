/* time.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The local date and time: a moment's calendar day and clock time in the
//! system's time zone (with its daylight saving rules), through the C
//! library: `localtime_r` on Unix, `localtime_s` on Windows. Both read the
//! time zone the system is set to, or the `TZ` environment variable.

use kontofux_model::{Date, Timestamp};

/// A moment as the local clock shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub date: Date,
    /// 0 to 23.
    pub hour: u32,
    /// 0 to 59.
    pub minute: u32,
    /// 0 to 59 (60 for a leap second, where the system counts them).
    pub second: u32,
}

/// Today's local date; the date in UTC if the system can't say the local
/// time.
pub fn today() -> Date {
    let now = Timestamp::now();
    local_time(now).map_or_else(|| utc_date(now), |time| time.date)
}

/// `timestamp` in the local time zone; `None` if the system can't convert
/// it (e.g. a moment before 1970 on Windows) or its day lies outside
/// [`Date::MIN`]..=[`Date::MAX`].
pub fn local_time(timestamp: Timestamp) -> Option<LocalTime> {
    system_local_time(timestamp.0)
}

/// The UTC day of `timestamp`.
fn utc_date(timestamp: Timestamp) -> Date {
    Date::from_day_number(timestamp.0.div_euclid(24 * 60 * 60))
}

/// `seconds` since the Unix epoch on the local clock, from the C library's
/// broken-down time.
#[cfg(any(unix, windows))]
fn system_local_time(seconds: i64) -> Option<LocalTime> {
    let tm = local_tm(seconds)?;
    let year = tm.tm_year.checked_add(1900)?;
    let month = u32::try_from(tm.tm_mon).ok()?.checked_add(1)?;
    Some(LocalTime {
        date: Date::new(year, month, u32::try_from(tm.tm_mday).ok()?)?,
        hour: u32::try_from(tm.tm_hour).ok()?,
        minute: u32::try_from(tm.tm_min).ok()?,
        second: u32::try_from(tm.tm_sec).ok()?,
    })
}

/// A system without an implementation: the local time is unknown.
#[cfg(not(any(unix, windows)))]
fn system_local_time(_seconds: i64) -> Option<LocalTime> {
    None
}

/// The C library's broken-down local time of `seconds` since the Unix epoch.
#[cfg(unix)]
#[allow(unsafe_code)]
fn local_tm(seconds: i64) -> Option<libc::tm> {
    let time = libc::time_t::try_from(seconds).ok()?;
    // SAFETY: `tm` is plain data (integers and, on some systems, a pointer
    // to the zone's name), for which all zeros is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call, and `localtime_r` is the
    // reentrant form: it writes only into `tm` (no shared static buffer), so
    // threads may call it at once.
    let result = unsafe { libc::localtime_r(&time, &mut tm) };
    (!result.is_null()).then_some(tm)
}

/// The C runtime's broken-down local time of `seconds` since the Unix epoch.
#[cfg(windows)]
#[allow(unsafe_code)]
fn local_tm(seconds: i64) -> Option<libc::tm> {
    // `libc` binds `localtime_s` to `_localtime64_s`, which reads a 64-bit
    // time; a target with a narrower `time_t` (32-bit MinGW) must not build.
    const _: () = assert!(std::mem::size_of::<libc::time_t>() == 8);
    let time = libc::time_t::try_from(seconds).ok()?;
    // SAFETY: `tm` holds only integers, for which all zeros is valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call, `time` is 64 bits wide
    // as `_localtime64_s` expects (asserted above), and it writes only into
    // `tm`, so threads may call it at once. It returns an error (0 is
    // success) for times it can't convert.
    let error = unsafe { libc::localtime_s(&mut tm, &time) };
    (error == 0).then_some(tm)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn today_is_the_local_day_of_now() {
        // Read around today(), so a day changing in between is no failure.
        let before = local_time(Timestamp::now()).expect("the local time is known").date;
        let today = today();
        let after = local_time(Timestamp::now()).unwrap().date;
        assert!(today == before || today == after, "{before:?} {today:?} {after:?}");
    }

    #[test]
    fn the_local_time_lies_within_a_day_of_utc() {
        for timestamp in [1_000_000_000, 1_774_746_000, 4_102_444_800] {
            let local = local_time(Timestamp(timestamp)).expect("the local time is known");
            let utc = utc_date(Timestamp(timestamp));
            assert!(utc.days_until(local.date).abs() <= 1, "{timestamp}: {local:?}");
            assert!(local.hour < 24 && local.minute < 60 && local.second <= 60, "{local:?}");
        }
    }

    #[test]
    fn the_utc_date_counts_days_from_1970() {
        assert_eq!(utc_date(Timestamp(0)), d(1970, 1, 1));
        assert_eq!(utc_date(Timestamp(-1)), d(1969, 12, 31));
        assert_eq!(utc_date(Timestamp(1_774_745_999)), d(2026, 3, 29));
    }

    /// The variable that makes a test process the child of
    /// [`time_zone_rules_are_followed`], with `TZ` set.
    #[cfg(unix)]
    const CHILD: &str = "KONTOFUX_PLATFORM_TIME_ZONE_TEST";

    /// (UTC timestamp, local date, hour, minute, second) in each zone.
    #[cfg(unix)]
    type Expected = [(i64, (i32, u32, u32), u32, u32, u32)];

    /// Central European time (POSIX rules, so no time zone database is
    /// needed): the changes to and from summer time, and a new year.
    #[cfg(unix)]
    const BERLIN: (&str, &Expected) = (
        "CET-1CEST,M3.5.0,M10.5.0/3",
        &[
            (1_774_745_999, (2026, 3, 29), 1, 59, 59),
            (1_774_746_000, (2026, 3, 29), 3, 0, 0),
            (1_792_889_999, (2026, 10, 25), 2, 59, 59),
            (1_792_890_000, (2026, 10, 25), 2, 0, 0),
            (1_798_759_800, (2027, 1, 1), 0, 30, 0),
        ],
    );

    /// US Eastern time: behind UTC, so the local day can be the one before.
    #[cfg(unix)]
    const NEW_YORK: (&str, &Expected) = (
        "EST5EDT,M3.2.0,M11.1.0",
        &[
            (1_782_876_600, (2026, 6, 30), 23, 30, 0),
            (1_793_512_800, (2026, 11, 1), 1, 0, 0),
            (-1, (1969, 12, 31), 18, 59, 59),
        ],
    );

    /// The zone rules apply, in a child process of this test binary with
    /// `TZ` set (changing this process's environment would race the other
    /// tests' threads).
    #[cfg(unix)]
    #[test]
    fn time_zone_rules_are_followed() {
        let name = "time::tests::time_zone_rules_are_followed";
        if let Some(zone) = std::env::var_os(CHILD) {
            let (_, expected) = [BERLIN, NEW_YORK].into_iter().find(|(tz, _)| zone == *tz).expect("a known zone");
            for &(timestamp, (year, month, day), hour, minute, second) in expected {
                let wanted = LocalTime { date: d(year, month, day), hour, minute, second };
                assert_eq!(local_time(Timestamp(timestamp)), Some(wanted), "{timestamp} in {zone:?}");
            }
            return;
        }
        for (zone, _) in [BERLIN, NEW_YORK] {
            let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
                .args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(CHILD, zone)
                .env("TZ", zone)
                .output()
                .expect("the test binary runs");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{zone}: {stdout}{}", String::from_utf8_lossy(&output.stderr));
            assert!(stdout.contains("1 passed"), "{zone}: the child ran the test: {stdout}");
        }
    }
}
