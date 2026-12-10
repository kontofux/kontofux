/* depot/retention.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Which snapshots of one depot are kept, so that the history stays small
// (the whole database is written on every save): every day of the last
// 92 days, then one per ISO week for two years, then one per calendar
// month, and never more than `MAX_SNAPSHOTS_PER_ACCOUNT`. Each period
// keeps its newest snapshot. Counted back from the newest snapshot, not
// from today, so the result depends only on the snapshots themselves.

use crate::Date;

/// Most snapshots kept per depot: a guard against absurd dates (ten years
/// of daily syncs keep about 280).
pub const MAX_SNAPSHOTS_PER_ACCOUNT: usize = 1_000;

/// Days, counted back from the newest snapshot and including its day, of
/// which every snapshot is kept.
pub const DAILY_DAYS: i64 = 92;

/// Years, counted back from the newest snapshot, in which one snapshot
/// per ISO week is kept; before that, one per calendar month.
const WEEKLY_YEARS: i32 = 2;

/// The bucket an older snapshot shares with the others it is thinned
/// against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Day(Date),
    Week(Date),
    Month(i32, u32),
}

/// For snapshot dates sorted ascending, whether each is kept (of the same
/// day only the last).
pub(crate) fn kept(dates: &[Date]) -> Vec<bool> {
    let Some(&newest) = dates.last() else {
        return Vec::new();
    };
    let daily_from = newest.add_days(1 - DAILY_DAYS);
    let weekly_from = years_before(newest, WEEKLY_YEARS);
    let bucket = |date: Date| {
        if date >= daily_from {
            Bucket::Day(date)
        } else if date >= weekly_from {
            Bucket::Week(date.week_start())
        } else {
            Bucket::Month(date.year(), date.month())
        }
    };
    // Ascending: a date is the newest of its bucket if the next one is in
    // another bucket.
    let mut keep: Vec<bool> = dates
        .iter()
        .enumerate()
        .map(|(i, &date)| dates.get(i + 1).is_none_or(|&next| bucket(next) != bucket(date)))
        .collect();
    let mut excess = keep.iter().filter(|&&k| k).count().saturating_sub(MAX_SNAPSHOTS_PER_ACCOUNT);
    for flag in keep.iter_mut().filter(|flag| **flag) {
        if excess == 0 {
            break;
        }
        *flag = false;
        excess -= 1;
    }
    keep
}

/// The same day `years` calendar years earlier (28 February for 29
/// February); `Date::MIN` if that is out of range.
fn years_before(date: Date, years: i32) -> Date {
    let year = date.year() - years;
    Date::new(year, date.month(), date.day())
        .or_else(|| Date::new(year, date.month(), date.day() - 1))
        .unwrap_or(Date::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn kept_dates(dates: &[Date]) -> Vec<Date> {
        dates.iter().zip(kept(dates)).filter(|(_, keep)| *keep).map(|(date, _)| *date).collect()
    }

    fn daily(from: Date, days: i64) -> Vec<Date> {
        (0..days).map(|offset| from.add_days(offset)).collect()
    }

    #[test]
    fn nothing_to_keep_of_nothing() {
        assert!(kept(&[]).is_empty());
    }

    #[test]
    fn of_the_same_day_only_the_last_is_kept() {
        let day = date(2026, 12, 10);
        assert_eq!(kept(&[day, day, day.add_days(1)]), [false, true, true]);
    }

    #[test]
    fn every_day_of_the_last_92_days_is_kept() {
        let newest = date(2026, 12, 10);
        let dates = daily(newest.add_days(-91), 92);
        assert_eq!(kept_dates(&dates), dates);
    }

    #[test]
    fn older_days_keep_the_newest_snapshot_of_each_iso_week() {
        let newest = date(2026, 12, 10);
        assert_eq!(newest.add_days(1 - DAILY_DAYS), date(2026, 9, 10));
        let dates = daily(date(2026, 8, 31), 102); // Mon 31 Aug to 10 Dec
        let kept = kept_dates(&dates);
        // Week of 31 Aug: Sunday 6 Sep; week of 7 Sep: only Wednesday 9
        // Sep is older than the window, so it is that week's newest.
        assert_eq!(&kept[..3], &[date(2026, 9, 6), date(2026, 9, 9), date(2026, 9, 10)]);
        assert_eq!(kept.len(), 2 + 92);
    }

    #[test]
    fn beyond_two_years_one_snapshot_per_calendar_month_is_kept() {
        let newest = date(2026, 12, 10);
        let mut dates = daily(date(2024, 10, 1), 61); // 1 Oct to 30 Nov 2024
        dates.push(newest);
        let kept = kept_dates(&dates);
        // Before 10 Dec 2024 (two years back): October's and November's
        // newest days.
        assert_eq!(kept, [date(2024, 10, 31), date(2024, 11, 30), newest]);
    }

    #[test]
    fn the_two_year_boundary_counts_calendar_years() {
        let newest = date(2026, 12, 10);
        let dates = [date(2024, 12, 9), date(2024, 12, 10), date(2024, 12, 11), newest];
        // 9 Dec 2024 is monthly (December 2024), 10 and 11 Dec are in the
        // same ISO week (Mon 9 Dec 2024): the 11th is kept for it.
        assert_eq!(kept_dates(&dates), [date(2024, 12, 9), date(2024, 12, 11), newest]);
        assert_eq!(years_before(date(2028, 2, 29), 2), date(2026, 2, 28));
    }

    #[test]
    fn ten_years_of_daily_snapshots_stay_small() {
        let newest = date(2026, 12, 10);
        let dates = daily(newest.add_days(-3_652), 3_653);
        let kept = kept_dates(&dates);
        // 92 days + about 92 weeks + about 96 months.
        assert!((270..=290).contains(&kept.len()), "{}", kept.len());
        assert_eq!(*kept.last().unwrap(), newest);
        assert_eq!(kept_dates(&kept), kept, "thinning again changes nothing");
    }

    #[test]
    fn the_cap_drops_the_oldest() {
        // One snapshot a month for 1,100 years: one per bucket, over the cap.
        let dates: Vec<Date> =
            (0..1_100 * 12).map(|month: i32| date(1900 + month / 12, (month % 12) as u32 + 1, 1)).collect();
        let kept = kept_dates(&dates);
        assert_eq!(kept.len(), MAX_SNAPSHOTS_PER_ACCOUNT);
        assert_eq!(kept.last(), dates.last());
        assert_eq!(kept.first(), dates.get(dates.len() - MAX_SNAPSHOTS_PER_ACCOUNT));
    }
}
