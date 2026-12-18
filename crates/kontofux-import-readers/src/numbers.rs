/* numbers.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Amounts as statement files write them. Never rounded: an amount with
//! more (non-zero) decimals than its currency has is no amount.

use kontofux_model::money::{DecimalParts, ExtraZeros};
use kontofux_model::{Currency, Money};

/// `text` as an amount in `currency`, with `decimal` (`.` or `,`) as the
/// decimal mark: an optional sign, digits that the other mark, spaces or
/// apostrophes may group, and decimals.
pub fn amount(text: &str, decimal: char, currency: Currency) -> Option<Money> {
    let text = text.trim();
    let (negative, unsigned) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let grouping = if decimal == ',' { '.' } else { ',' };
    let (integer, fraction) = unsigned.split_once(decimal).unwrap_or((unsigned, ""));
    if fraction.contains(grouping) {
        return None;
    }
    let integer: String = integer.chars().filter(|&c| !matches!(c, ' ' | '\'' | '\u{a0}') && c != grouping).collect();
    let parts = DecimalParts::new(negative, &integer, fraction).ok()?;
    let minor = parts.to_minor(currency.exponent(), ExtraZeros::Accept).ok()?;
    Some(Money::from_minor(minor, currency))
}

/// Which decimal mark an amount's text shows, if it shows one: the last
/// `.` or `,` with one or two digits after it, or the last of both marks.
/// `None` for whole numbers and for `1,234` or `1.234` (grouping or three
/// decimals).
pub fn decimal_mark(text: &str) -> Option<char> {
    let text = text.trim();
    let position = text.rfind(['.', ','])?;
    let mark = if text.as_bytes()[position] == b',' { ',' } else { '.' };
    let other = if mark == ',' { '.' } else { ',' };
    let decimals = text[position + 1..].trim_end().len();
    if text[..position].contains(other) || matches!(decimals, 1 | 2) {
        Some(mark)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eur(text: &str, decimal: char) -> Option<i64> {
        amount(text, decimal, Currency::EUR).map(Money::minor)
    }

    #[test]
    fn amounts_are_exact_in_either_convention() {
        assert_eq!(eur("-1,234.56", '.'), Some(-123_456));
        assert_eq!(eur("1.234,56", ','), Some(123_456));
        assert_eq!(eur("+12.5", '.'), Some(1_250));
        assert_eq!(eur(" 7 ", '.'), Some(700));
        assert_eq!(eur("1'000.00", '.'), Some(100_000));
        assert_eq!(eur("0.10000", '.'), Some(10), "trailing zeros");
        assert_eq!(amount("1500", '.', Currency::new("JPY").unwrap()).map(Money::minor), Some(1500));
    }

    #[test]
    fn what_isnt_exactly_an_amount_is_none() {
        for (text, decimal) in [
            ("1.005", '.'),
            ("", '.'),
            ("-", '.'),
            ("abc", '.'),
            ("1,2,3", ','),
            ("1.234,5.6", ','),
            ("1e5", '.'),
            ("--1", '.'),
            ("99999999999999999999", '.'),
        ] {
            assert_eq!(eur(text, decimal), None, "{text}");
        }
    }

    #[test]
    fn the_decimal_mark_shows_where_it_can() {
        assert_eq!(decimal_mark("-12,50"), Some(','));
        assert_eq!(decimal_mark("12.5"), Some('.'));
        assert_eq!(decimal_mark("1,234.00"), Some('.'));
        assert_eq!(decimal_mark("1.234,00"), Some(','));
        assert_eq!(decimal_mark("1.234.567"), None);
        assert_eq!(decimal_mark("1,234"), None);
        assert_eq!(decimal_mark("1234"), None);
    }
}
