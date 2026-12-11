/* row_columns.rs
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
// The columns of the Transactions tab's rows, free of GTK so they can be
// tested: how wide the amount and the category are, and where the category
// goes when the list is narrow.
//
// Every row gets the same widths, so amounts, categories, menu buttons and
// arrows line up. The widths are numbers of characters, which labels turn
// into pixels with their font (text scaling included); nothing is measured
// while scrolling, and no size group ties the recycled rows together (each
// one bound would lay out all of them again).

use kontofux_core::{Currency, Money, Settings};

use crate::transaction_rows::amount_text;

/// The list is at most this wide (in sp) to be [`WidthClass::Tight`]: the
/// least window, as soon as text is larger than normal.
pub(crate) const TIGHT_MAX_WIDTH: f64 = 340.0;
/// The list is at most this wide (in sp) to be [`WidthClass::Narrow`].
pub(crate) const NARROW_MAX_WIDTH: f64 = 600.0;
/// The list is at most this wide (in sp) to be [`WidthClass::Medium`].
pub(crate) const MEDIUM_MAX_WIDTH: f64 = 760.0;

/// The amount column has room for at least this many characters
/// ("-1.234,56 €" has 11), so switching between accounts with everyday
/// amounts doesn't move the columns.
const MIN_AMOUNT_CHARS: usize = 11;

/// How much room the list has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum WidthClass {
    /// As narrow, and no room for a menu button's column either: the menu
    /// button is under the amount, too.
    Tight,
    /// No room for a category column: the category is under the amount.
    Narrow,
    Medium,
    #[default]
    Wide,
}

/// The columns every transaction row has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Columns {
    pub(crate) width: WidthClass,
    /// The amount column's width in characters.
    pub(crate) amount_chars: i32,
}

impl Default for Columns {
    fn default() -> Self {
        Columns { width: WidthClass::default(), amount_chars: to_chars(MIN_AMOUNT_CHARS) }
    }
}

/// Which parts of a row's category are there (and take up their room).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CategoryParts {
    pub(crate) category: bool,
    /// The place of the transfer icon before the text.
    pub(crate) icon_slot: bool,
}

impl Columns {
    /// Whether the menu button has a column of its own, after the amount.
    pub(crate) fn menu_column(self) -> bool {
        self.width != WidthClass::Tight
    }

    /// The category column's width in characters; `None` if there is no
    /// such column and the category is under the amount.
    pub(crate) fn category_chars(self) -> Option<i32> {
        match self.width {
            WidthClass::Tight | WidthClass::Narrow => None,
            WidthClass::Medium => Some(16),
            WidthClass::Wide => Some(24),
        }
    }

    /// What a row shows of its category: a column keeps its room (and the
    /// transfer icon's, so the texts line up) whatever the row has; under
    /// the amount only what is there takes a line.
    pub(crate) fn category_parts(self, has_category: bool, is_transfer: bool) -> CategoryParts {
        let column = self.category_chars().is_some();
        CategoryParts { category: column || has_category, icon_slot: column || is_transfer }
    }
}

/// The least and greatest amount of each currency in the list: the widest
/// one is among them, as figures get longer away from zero.
#[derive(Debug, Clone, Default)]
pub(crate) struct AmountRange {
    /// A list has one currency, rarely a few.
    by_currency: Vec<(Currency, i64, i64)>,
}

impl AmountRange {
    pub(crate) fn of(amounts: impl Iterator<Item = Money>) -> Self {
        let mut range = AmountRange::default();
        amounts.for_each(|amount| range.include(amount));
        range
    }

    pub(crate) fn include(&mut self, amount: Money) {
        let (currency, minor) = (amount.currency(), amount.minor());
        match self.by_currency.iter_mut().find(|(known, _, _)| *known == currency) {
            Some((_, least, greatest)) => {
                *least = minor.min(*least);
                *greatest = minor.max(*greatest);
            }
            None => self.by_currency.push((currency, minor, minor)),
        }
    }

    /// The width of a column with room for every amount as `settings`
    /// formats it, in characters.
    pub(crate) fn chars(&self, settings: Settings) -> i32 {
        let widest = self
            .by_currency
            .iter()
            .flat_map(|&(currency, least, greatest)| [least, greatest].map(|minor| Money::from_minor(minor, currency)))
            .map(|amount| amount_text(amount, settings).chars().count())
            .max();
        to_chars(widest.unwrap_or(0).max(MIN_AMOUNT_CHARS))
    }
}

fn to_chars(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::DecimalSeparator;

    const EUR: Currency = Currency::EUR;

    fn settings(decimal_separator: DecimalSeparator) -> Settings {
        Settings { decimal_separator, ..Settings::default() }
    }

    #[test]
    fn the_amount_column_fits_the_widest_amount() {
        type Case = (&'static str, &'static [(i64, &'static str)], i32);
        let cases: [Case; 8] = [
            ("no transactions", &[], 11),
            ("everyday amounts", &[(-254, "EUR"), (99_999, "EUR")], 11),
            ("the least room exactly", &[(-123_456, "EUR")], 11),
            ("a large spending", &[(-1_234_567, "EUR"), (100, "EUR")], 12),
            ("the minus sign counts", &[(1_234_567, "EUR"), (-100, "EUR")], 11),
            ("a large income", &[(123_456_789, "EUR"), (-100, "EUR")], 14),
            ("a longer currency", &[(-123_456, "EUR"), (-123_456, "CHF")], 13),
            ("the widest of either sign", &[(-100, "EUR"), (1_000_000_000, "EUR"), (-99_999_999, "EUR")], 15),
        ];
        for (name, amounts, chars) in cases {
            let money = |&(minor, code): &(i64, &str)| Money::from_minor(minor, Currency::new(code).unwrap());
            let range = AmountRange::of(amounts.iter().map(money));
            for separator in [DecimalSeparator::Comma, DecimalSeparator::Period] {
                assert_eq!(range.chars(settings(separator)), chars, "{name}, {separator:?}");
            }
        }
    }

    #[test]
    fn no_amount_is_wider_than_the_column() {
        let minors: Vec<i64> = (0..18)
            .map(|digits| 10_i64.pow(digits))
            .flat_map(|power| [power - 1, power, -power, 1 - power])
            .chain([i64::MIN, i64::MAX])
            .collect();
        for limit in 1..=minors.len() {
            let amounts: Vec<Money> = minors[..limit].iter().map(|&minor| Money::from_minor(minor, EUR)).collect();
            let settings = Settings::default();
            let chars = AmountRange::of(amounts.iter().copied()).chars(settings);
            let widest = amounts.iter().map(|&amount| amount_text(amount, settings).chars().count()).max().unwrap();
            assert_eq!(chars, to_chars(widest.max(MIN_AMOUNT_CHARS)), "{amounts:?}");
        }
    }

    #[test]
    fn a_category_column_keeps_its_room_and_a_category_line_doesnt() {
        let parts = |width, has_category, is_transfer| {
            let parts = Columns { width, ..Columns::default() }.category_parts(has_category, is_transfer);
            (parts.category, parts.icon_slot)
        };
        for width in [WidthClass::Wide, WidthClass::Medium] {
            assert_eq!(parts(width, false, false), (true, true), "{width:?}");
            assert_eq!(parts(width, true, false), (true, true), "{width:?}");
            assert_eq!(parts(width, true, true), (true, true), "{width:?}");
        }
        for width in [WidthClass::Narrow, WidthClass::Tight] {
            assert_eq!(parts(width, false, false), (false, false), "{width:?}");
            assert_eq!(parts(width, true, false), (true, false), "{width:?}");
            assert_eq!(parts(width, true, true), (true, true), "{width:?}");
        }
    }

    #[test]
    fn a_wider_list_has_a_wider_category_column() {
        let chars = |width| Columns { width, ..Columns::default() }.category_chars();
        assert_eq!(chars(WidthClass::Tight), None);
        assert_eq!(chars(WidthClass::Narrow), None);
        assert!(chars(WidthClass::Medium).is_some() && chars(WidthClass::Medium) < chars(WidthClass::Wide));
    }
}
