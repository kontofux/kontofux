/* stats.rs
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

// Integer statistics for amounts in minor units: no floating point, so
// results are exact and the same on every machine.

/// `numerator / denominator` rounded half away from zero; `denominator`
/// must be positive (callers check it).
pub(crate) fn div_round(numerator: i128, denominator: i128) -> i128 {
    debug_assert!(denominator > 0);
    let half = denominator / 2;
    if numerator >= 0 {
        (numerator + half) / denominator
    } else {
        (numerator - half) / denominator
    }
}

/// The median of `values` (the mean of the two middle ones, rounded half
/// away from zero, for an even count); `None` if there are none. Reorders
/// `values`.
pub(crate) fn median(values: &mut [i128]) -> Option<i128> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let middle = values.len() / 2;
    Some(if values.len() % 2 == 1 { values[middle] } else { div_round(values[middle - 1] + values[middle], 2) })
}

/// The `permille`/1000 quantile of `values` (0 to 1000), interpolated
/// linearly between the two nearest values and rounded half away from
/// zero; `None` if there are none. Reorders `values`.
pub(crate) fn quantile(values: &mut [i128], permille: i128) -> Option<i128> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let position = (values.len() as i128 - 1) * permille.clamp(0, 1000);
    let (index, fraction) = ((position / 1000) as usize, position % 1000);
    let low = values[index];
    Some(match values.get(index + 1) {
        Some(&high) if fraction > 0 => low + div_round((high - low) * fraction, 1000),
        _ => low,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn division_rounds_half_away_from_zero() {
        for (numerator, denominator, expected) in
            [(5, 2, 3), (-5, 2, -3), (4, 3, 1), (-4, 3, -1), (1, 3, 0), (2, 3, 1), (0, 7, 0), (-1, 2, -1)]
        {
            assert_eq!(div_round(numerator, denominator), expected, "{numerator}/{denominator}");
        }
    }

    #[test]
    fn medians() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [7]), Some(7));
        assert_eq!(median(&mut [9, 1, 5]), Some(5));
        assert_eq!(median(&mut [4, 1, 2, 3]), Some(3), "2.5 rounds up");
        assert_eq!(median(&mut [-4, -1, -2, -3]), Some(-3), "-2.5 rounds away from zero");
    }

    #[test]
    fn quantiles_interpolate_between_neighbours() {
        assert_eq!(quantile(&mut [], 500), None);
        assert_eq!(quantile(&mut [7], 250), Some(7));
        let mut values = [40, 10, 30, 20];
        assert_eq!(quantile(&mut values, 0), Some(10));
        assert_eq!(quantile(&mut values, 250), Some(18), "17.5 rounds up");
        assert_eq!(quantile(&mut values, 500), Some(25));
        assert_eq!(quantile(&mut values, 750), Some(33), "32.5 rounds up");
        assert_eq!(quantile(&mut values, 1000), Some(40));
        assert_eq!(quantile(&mut [1, 2, 3, 4, 5], 250), Some(2));
    }
}
