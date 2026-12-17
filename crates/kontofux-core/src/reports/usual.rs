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
// latest three or more all above (or all below) the periods before them and
// about alike. Payments that come only every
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
/// most the latest [`MAX_USUAL_PERIODS`] count); `None` with fewer than
/// [`MIN_USUAL_PERIODS`].
pub(super) fn typical(values: &[i128]) -> Option<Typical> {
    let values = &values[values.len().saturating_sub(MAX_USUAL_PERIODS)..];
    if values.len() < MIN_USUAL_PERIODS {
        return None;
    }
    let change = lasting_change(values);
    let periods = change.unwrap_or(values.len());
    let value = median(&mut values[values.len() - periods..].to_vec())?;
    Some(Typical { value, periods, since_change: change.is_some() })
}

/// How many of the latest `values` follow the latest lasting change, if
/// there is one.
fn lasting_change(values: &[i128]) -> Option<usize> {
    let most = values.len().checked_sub(MIN_USUAL_PERIODS)?;
    (MIN_USUAL_PERIODS..=most).find(|&since| {
        let (before, since) = values.split_at(values.len() - since);
        is_new_level(&before[before.len().saturating_sub(LEVEL_PERIODS)..], since)
    })
}

/// Whether the values `since` lie on another level than those `before`:
/// all of them beyond every earlier one, and their median no further from
/// the nearest of them than twice that one's distance from the old level
/// (two one-offs close to each other are no level, and one after a pay
/// rise doesn't hide it). Earlier one-offs, more than twice as far from the
/// old level as the new one is, don't hide it either.
fn is_new_level(before: &[i128], since: &[i128]) -> bool {
    let (Some(old), Some(new)) = (median(&mut before.to_vec()), median(&mut since.to_vec())) else { return false };
    let usual_before = || before.iter().copied().filter(|value| (value - old).abs() <= 2 * (new - old).abs());
    if 2 * usual_before().count() <= before.len() {
        return false;
    }
    let nearest = if new > old { since.iter().min() } else { since.iter().max() };
    let Some(&nearest) = nearest else { return false };
    let beyond = if new > old {
        usual_before().all(|value| value < nearest)
    } else {
        new < old && usual_before().all(|value| value > nearest)
    };
    beyond && (new - nearest).abs() <= 2 * (nearest - old).abs()
}

#[cfg(test)]
mod tests;
