/* usual.rs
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

// What is usual: from the figures of earlier periods, what the next ones
// will probably bring (design: docs/architecture.md, "Reports engine").
//
// A bonus, a holiday or money passing through once must not move it, and a
// pay rise or a new rent must, soon. So it is the median of up to
// `MAX_PERIODS` complete periods, or of those since a lasting change: the
// latest three or more, all but one in four above (or all below) the periods
// before them, at least 5 % away and about alike (`is_new_level`), unless
// the same periods a year before were like them (a season). Payments that come only every
// few months or once a year are left out of the periods and added as their
// share of each (the callers do that: `Analysis::usual`), else a median
// would drop an insurance that still has to be paid.
//
// The tests compare it with other methods on typical histories.

use super::stats::median;

/// Fewest complete periods that show what is usual: of two, one odd
/// period is half.
pub const MIN_USUAL_PERIODS: usize = 3;
/// Most complete periods looked at: about a year, so a yearly payment is
/// in an average exactly once.
pub const MAX_USUAL_PERIODS: usize = 12;
/// A lasting change is measured against this many periods before it.
const LEVEL_PERIODS: usize = 6;
/// A smaller change of the level, in percent of the old one, is none.
const MIN_CHANGE_PERCENT: i128 = 5;
/// Periods a year back looked at besides [`MAX_USUAL_PERIODS`], to tell a
/// season from a change: three and those before them.
pub const SEASON_PERIODS: usize = MIN_USUAL_PERIODS + LEVEL_PERIODS;

/// The usual one of some figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Typical {
    pub value: i128,
    /// How many of the latest figures it is the median of.
    pub periods: usize,
    /// They are those since a lasting change.
    pub since_change: bool,
}

/// The usual one of `values` (one per complete period, the oldest first, at
/// most the latest [`MAX_USUAL_PERIODS`] count; up to [`SEASON_PERIODS`]
/// more before them tell a season from a change); `None` with fewer than
/// [`MIN_USUAL_PERIODS`].
pub(super) fn typical(values: &[i128]) -> Option<Typical> {
    let values = &values[values.len().saturating_sub(MAX_USUAL_PERIODS + SEASON_PERIODS)..];
    let year_before = &values[..values.len().saturating_sub(MAX_USUAL_PERIODS)];
    let recent = &values[year_before.len()..];
    if recent.len() < MIN_USUAL_PERIODS {
        return None;
    }
    let change = lasting_change(recent, year_before);
    let periods = change.unwrap_or(recent.len());
    let value = median(&mut recent[recent.len() - periods..].to_vec())?;
    Some(Typical { value, periods, since_change: change.is_some() })
}

/// How many of the latest `values` follow the latest lasting change, if
/// there is one. `year_before` holds the periods before `values`: where the
/// same periods a year earlier were on the new level too, it is a season
/// (dear winter months), not a change.
fn lasting_change(values: &[i128], year_before: &[i128]) -> Option<usize> {
    let most = values.len().checked_sub(MIN_USUAL_PERIODS)?;
    (MIN_USUAL_PERIODS..=most).find(|&since| {
        let (before, recent) = values.split_at(values.len() - since);
        let before = &before[before.len().saturating_sub(LEVEL_PERIODS)..];
        is_new_level(before, recent) && !seasonal(values, year_before, since)
    })
}

/// Whether the latest `since` of `values` took about the same step a year
/// before (twelve periods earlier, partly in `year_before`).
fn seasonal(values: &[i128], year_before: &[i128], since: usize) -> bool {
    let all: Vec<i128> = year_before.iter().chain(values).copied().collect();
    let Some(end) = all.len().checked_sub(MAX_USUAL_PERIODS) else { return false };
    let Some(start) = end.checked_sub(since) else { return false };
    let before = &values[values.len().saturating_sub(since + LEVEL_PERIODS)..values.len() - since];
    let (Some(old), Some(new), Some(then), Some(before_then)) = (
        median(&mut before.to_vec()),
        median(&mut values[values.len() - since..].to_vec()),
        median(&mut all[start..end].to_vec()),
        median(&mut all[start.saturating_sub(LEVEL_PERIODS)..start].to_vec()),
    ) else {
        return false;
    };
    // The same step then: from about the old level at least half the way to
    // the new one (a return from parental leave took no step a year before).
    let step = new - old;
    let then_step = then - before_then;
    then_step.signum() == step.signum()
        && 2 * then_step.abs() >= step.abs()
        && 2 * (before_then - old).abs() <= step.abs()
}

/// Whether the values `since` lie on another level than those `before`:
///
/// - their medians differ by at least [`MIN_CHANGE_PERCENT`] of the old one;
/// - all of `since` lie beyond every earlier value (leaving out earlier
///   one-offs: values more than twice as far from the old median as the new
///   one is, fewer than half of them), but one in four, which must lie beyond
///   the other side (an extra payment in the first months of a fall);
/// - the new median is no further from the nearest of those beyond than
///   twice that one's distance from the old median (two one-offs close to
///   each other are no level).
fn is_new_level(before: &[i128], since: &[i128]) -> bool {
    let (Some(old), Some(new)) = (median(&mut before.to_vec()), median(&mut since.to_vec())) else { return false };
    let step = (new - old).abs();
    if step == 0 || step * 100 < old.abs() * MIN_CHANGE_PERCENT {
        return false;
    }
    let usual_before: Vec<i128> = before.iter().copied().filter(|value| (value - old).abs() <= 2 * step).collect();
    if 2 * usual_before.len() <= before.len() {
        return false;
    }
    let up = new > old;
    let (Some(&low), Some(&high)) = (usual_before.iter().min(), usual_before.iter().max()) else { return false };
    let (edge, far) = if up { (high, low) } else { (low, high) };
    let beyond = |value: i128, edge: i128| if up { value > edge } else { value < edge };
    let inside: Vec<i128> = since.iter().copied().filter(|&value| !beyond(value, edge)).collect();
    // One in four may be an extra payment, on the far side of all.
    if inside.len() > since.len() / 4 || inside.iter().any(|&value| beyond(value, far) || value == far) {
        return false;
    }
    let nearest =
        since.iter().copied().filter(|&value| beyond(value, edge)).reduce(|a, b| if up { a.min(b) } else { a.max(b) });
    nearest.is_some_and(|nearest| (new - nearest).abs() <= 2 * (nearest - old).abs())
}

#[cfg(test)]
mod tests;
