/* development.rs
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

// Developments in colour (design: docs/architecture.md, section 8).
//
// A figure is a development if it says how something changed compared to an
// earlier time or to what was paid for it: a gain or loss, "more or less than
// usual". Better is shown in the "success" colour, worse in the "error"
// colour, no change in the default one. Everything else (balances, bookings,
// income, sums) is a level or a flow: negative amounts and spending red, the
// rest in the default colour.
//
// Which way is better depends on the thing, not on the sign: more money owned
// or earned is better, more spent or a dearer fixed cost is worse. So every
// place names the kind of thing through a constructor here and never compares
// signs itself. The colour never stands alone: the figure has its sign or the
// words "more"/"less", and screen readers hear "gain" or "loss".

use kontofux_core::reports::PriceChange;
use kontofux_core::Money;

use crate::report_text::Comparison;

/// Whether a development is better, worse or no change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Development {
    Better,
    Worse,
    /// No change, or nothing to compare with: the default colour.
    Same,
}

impl Development {
    /// A gain (above zero) or loss of money owned: the gain of a position,
    /// the change of a balance or a value.
    pub fn gain(amount: Money) -> Development {
        if amount.is_negative() {
            Development::Worse
        } else if amount.is_zero() {
            Development::Same
        } else {
            Development::Better
        }
    }

    /// [`Self::gain`], or [`Development::Same`] if it isn't known.
    pub fn gain_of(amount: Option<Money>) -> Development {
        amount.map_or(Development::Same, Development::gain)
    }

    /// Total income compared with the usual (see
    /// [`crate::report_text::income_comparison`]: `None` for a running
    /// period or too few complete ones): more is better.
    pub fn income_change(comparison: Option<Comparison>) -> Development {
        match comparison {
            Some(Comparison::More(_)) => Development::Better,
            Some(Comparison::Less(_)) => Development::Worse,
            Some(Comparison::Alike) | None => Development::Same,
        }
    }

    /// Total spending compared with the usual: less is better.
    pub fn spending_change(comparison: Option<Comparison>) -> Development {
        match Development::income_change(comparison) {
            Development::Better => Development::Worse,
            Development::Worse => Development::Better,
            Development::Same => Development::Same,
        }
    }

    /// A new price of a fixed cost: dearer is worse.
    pub fn cost_change(change: PriceChange) -> Development {
        match change.to.minor().cmp(&change.from.minor()) {
            std::cmp::Ordering::Greater => Development::Worse,
            std::cmp::Ordering::Less => Development::Better,
            std::cmp::Ordering::Equal => Development::Same,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::{Currency, Date};

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    #[test]
    fn a_gain_is_better_a_loss_worse_and_nothing_no_change() {
        assert_eq!(Development::gain(eur(1)), Development::Better);
        assert_eq!(Development::gain(eur(-1)), Development::Worse);
        assert_eq!(Development::gain(eur(0)), Development::Same);
        assert_eq!(Development::gain_of(None), Development::Same, "unknown");
        assert_eq!(Development::gain_of(Some(eur(-5))), Development::Worse);
    }

    #[test]
    fn more_income_is_better_but_more_spending_worse() {
        let more = Some(Comparison::More(180));
        let less = Some(Comparison::Less(60));
        assert_eq!(Development::income_change(more), Development::Better);
        assert_eq!(Development::income_change(less), Development::Worse);
        assert_eq!(Development::spending_change(more), Development::Worse);
        assert_eq!(Development::spending_change(less), Development::Better);
    }

    #[test]
    fn about_as_usual_or_without_a_basis_has_no_colour() {
        for comparison in [Some(Comparison::Alike), None] {
            assert_eq!(Development::income_change(comparison), Development::Same);
            assert_eq!(Development::spending_change(comparison), Development::Same);
        }
    }

    #[test]
    fn a_dearer_fixed_cost_is_worse_and_a_cheaper_one_better() {
        let change = |from, to| PriceChange { from: eur(from), to: eur(to), since: Date::new(2026, 9, 4).unwrap() };
        assert_eq!(Development::cost_change(change(999, 1_099)), Development::Worse);
        assert_eq!(Development::cost_change(change(1_099, 999)), Development::Better);
        assert_eq!(Development::cost_change(change(999, 999)), Development::Same);
    }
}
