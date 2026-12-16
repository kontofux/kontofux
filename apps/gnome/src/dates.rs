/* dates.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Dates from and to GLib's `GDateTime`, for `GtkCalendar`. Everything else
// about dates in the user interface (formatting, reading typed dates) is
// `kontofux_app::dates`.

use gtk::glib;
use kontofux_core::Date;

/// The calendar day of a GLib date-time (`None` outside the range of
/// [`Date`]).
pub(crate) fn from_glib(time: &glib::DateTime) -> Option<Date> {
    Date::new(time.year(), u32::try_from(time.month()).ok()?, u32::try_from(time.day_of_month()).ok()?)
}

/// Local midnight of `date`, for a `GtkCalendar`.
pub(crate) fn to_glib(date: Date) -> Option<glib::DateTime> {
    glib::DateTime::from_local(date.year(), date.month() as i32, date.day() as i32, 0, 0, 0.0).ok()
}

#[cfg(test)]
mod tests {
    use kontofux_app::dates::{format_date, format_timestamp, today};
    use kontofux_core::Timestamp;

    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn glib_dates_convert_both_ways() {
        let date = d(2024, 2, 29);
        assert_eq!(to_glib(date).as_ref().and_then(from_glib), Some(date));
    }

    /// A timestamp's text as it was made with GLib's local time, before
    /// `kontofux_platform::time` replaced it.
    fn glib_timestamp_text(timestamp: i64) -> String {
        let Some(time) = glib::DateTime::from_unix_local(timestamp).ok() else {
            return String::new();
        };
        let Some(date) = from_glib(&time) else {
            return String::new();
        };
        let clock = time.format("%H:%M").map(|text| text.to_string()).unwrap_or_default();
        format!("{} {clock}", format_date(date))
    }

    /// The variable that makes a test process the child of
    /// [`local_times_are_shown_as_glib_showed_them`], with `TZ` set.
    const ZONE_CHILD: &str = "KONTOFUX_GLIB_TIME_ZONE_TEST";

    /// Zones by POSIX rules (no time zone database needed), and one from
    /// the database.
    const POSIX_ZONES: [&str; 3] = ["CET-1CEST,M3.5.0,M10.5.0/3", "EST5EDT,M3.2.0,M11.1.0", "UTC0"];
    const DATABASE_ZONE: &str = "Europe/Berlin";

    /// Today and timestamps are shown as with GLib: every half hour of two
    /// years and the second before it (so every change to and from summer
    /// time), and, by the POSIX rules, the ends of the range of dates. Each
    /// zone in a child process of this test binary with `TZ` set (changing
    /// this process's environment would race the other tests' threads).
    #[test]
    fn local_times_are_shown_as_glib_showed_them() {
        let name = "dates::tests::local_times_are_shown_as_glib_showed_them";
        if let Some(zone) = std::env::var_os(ZONE_CHILD) {
            const START: i64 = 1_735_689_600; // 2025-01-01 00:00 UTC
            let mut timestamps: Vec<i64> =
                (0..2 * 366 * 48).flat_map(|step| [START + step * 1800 - 1, START + step * 1800]).collect();
            if zone != DATABASE_ZONE {
                // 1900-01-01 and 9999-12-31 at the edges of the day in UTC.
                timestamps.extend([-2_208_988_801, -2_208_988_800, 253_402_300_799, 253_402_300_800]);
            }
            for timestamp in timestamps {
                assert_eq!(
                    format_timestamp(Timestamp(timestamp)),
                    glib_timestamp_text(timestamp),
                    "{timestamp} in {zone:?}"
                );
            }
            let glib_today = || glib::DateTime::now_local().ok().and_then(|now| from_glib(&now));
            let (before, today, after) = (glib_today(), today(), glib_today());
            assert!(Some(today) == before || Some(today) == after, "{before:?} {today:?} {after:?} in {zone:?}");
            return;
        }
        for zone in POSIX_ZONES.into_iter().chain([DATABASE_ZONE]) {
            let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
                .args(["--exact", name, "--nocapture", "--test-threads=1"])
                .env(ZONE_CHILD, zone)
                .env("TZ", zone)
                .output()
                .expect("the test binary runs");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{zone}: {stdout}{}", String::from_utf8_lossy(&output.stderr));
            assert!(stdout.contains("1 passed"), "{zone}: the child ran the test: {stdout}");
        }
    }
}
