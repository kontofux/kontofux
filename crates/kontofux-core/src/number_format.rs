/* number_format.rs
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

// How amounts are written for people: shown in lists and typed into or
// pasted into entry fields. Purely a presentation concern. Amounts are
// stored, synced and imported as integer minor units (`Money`) and
// machine-written decimals (`Money::parse_decimal`/`to_plain_string`)
// never go through this module, so changing the format never changes data.
//
// Parsing is lenient about the *notation* but never guesses a *value*:
// input in either convention ("1.234,56" or "1,234.56") is accepted when
// only one reading makes sense, a lone separator before exactly three
// digits follows the configured convention, and everything else that could
// mean two different amounts is refused with an error instead.

use std::fmt;

use crate::{Currency, Decimal, DecimalSeparator, Money, ParseMoneyError};
use kontofux_model::money::{DecimalParts, ExtraZeros};
use kontofux_model::securities::MAX_DECIMAL_SCALE;

/// Characters accepted as digit grouping in either convention. They can't be
/// a decimal separator, so they never make an amount ambiguous: a space,
/// a no-break space, a narrow no-break space (French/SI style) and the
/// apostrophes used in Switzerland.
const NEUTRAL_GROUP_CHARS: &[char] = &[' ', '\u{a0}', '\u{202f}', '\'', '\u{2019}'];

/// Leading signs for negative amounts: ASCII hyphen-minus and the Unicode
/// minus sign that word processors and websites produce.
const MINUS_SIGNS: &[char] = &['-', '\u{2212}'];

/// The user's number format: which of `,`/`.` separates the decimals, and
/// whether whole numbers are grouped in thousands with the other one.
///
/// Grouping only affects how amounts are *shown*. When reading input the
/// other character is always accepted as thousands separator, so
/// "1.000" means one thousand with a decimal comma whether or not grouping
/// is switched on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumberFormat {
    decimal: DecimalSeparator,
    grouped: bool,
}

impl NumberFormat {
    pub const fn new(decimal: DecimalSeparator, grouped: bool) -> Self {
        NumberFormat { decimal, grouped }
    }

    pub const fn decimal_separator(self) -> DecimalSeparator {
        self.decimal
    }

    /// Whether amounts are shown with a thousands separator.
    pub const fn is_grouped(self) -> bool {
        self.grouped
    }

    /// `amount` with exactly as many decimals as its currency's minor unit
    /// (two for EUR, none for JPY), the configured decimal separator and,
    /// if enabled, the other character between groups of three digits.
    /// No currency symbol: callers add their own.
    ///
    /// Exact: works on the integer minor units, never on a float.
    pub fn format_amount(self, amount: Money) -> String {
        let (integer, fraction) = amount.magnitude_parts();
        let integer = integer.to_string();
        let integer = if self.grouped { group_thousands(&integer, self.decimal.other().as_char()) } else { integer };

        let sign = if amount.is_negative() { "-" } else { "" };
        let exponent = amount.currency().exponent() as usize;
        if exponent == 0 {
            format!("{sign}{integer}")
        } else {
            format!("{sign}{integer}{}{fraction:0exponent$}", self.decimal.as_char())
        }
    }

    /// `value / 10^decimals` written in this format, e.g. `(123_456, 1)`
    /// as "12.345,6": for figures that are not money (chart axis labels).
    /// `decimals` above 18 are treated as 18.
    pub fn format_fixed(self, value: i64, decimals: u32) -> String {
        let decimals = decimals.min(18);
        let scale = 10u64.pow(decimals);
        let magnitude = value.unsigned_abs();
        let integer = (magnitude / scale).to_string();
        let integer = if self.grouped { group_thousands(&integer, self.decimal.other().as_char()) } else { integer };
        let sign = if value < 0 { "-" } else { "" };
        if decimals == 0 {
            format!("{sign}{integer}")
        } else {
            let fraction = magnitude % scale;
            let width = decimals as usize;
            format!("{sign}{integer}{}{fraction:0width$}", self.decimal.as_char())
        }
    }

    /// An example amount in `currency` written in this format ("1.234,56"
    /// for EUR, "1.234" for JPY), for messages that show the expected
    /// format.
    pub fn example(self, currency: Currency) -> String {
        let exponent = currency.exponent();
        // 1234 followed by the fraction digits 5, 6, 7, ... as far as the
        // currency has decimals.
        let mut minor: i64 = 1234;
        for digit in (5..).take(exponent as usize) {
            minor = minor * 10 + digit % 10;
        }
        self.format_amount(Money::from_minor(minor, currency))
    }

    /// Reads an amount typed or pasted by a user.
    ///
    /// - Surrounding whitespace and the currency's own ISO code before or
    ///   after the number ("EUR 12,50", "12,50 eur") are ignored. Other
    ///   text, including other currencies, is refused. Display symbols such
    ///   as "€" are the frontend's business; it strips them before calling.
    /// - A leading `-` (or Unicode minus) or `+` is accepted; whether a
    ///   negative amount makes sense is for the caller to decide.
    /// - The configured decimal separator separates the decimals; the other
    ///   of `,`/`.` and the neutral grouping characters (space, no-break
    ///   space, narrow no-break space, `'` and `’`) group thousands, but
    ///   only where grouping is well formed (one to three leading digits
    ///   not starting with 0, then groups of exactly three, one kind of
    ///   grouping character, only before the decimals).
    /// - If that reading is impossible, the other convention is tried, so
    ///   "1,234.56" or "12.5" work with a decimal comma. A lone separator
    ///   followed by exactly three digits is a valid group and therefore
    ///   always read in the configured convention: "1.000" is one thousand
    ///   with a decimal comma. With a decimal period it is refused for a
    ///   two-decimal currency (see below), and for a three-decimal currency
    ///   like KWD it is 1.000 KWD, as configured.
    /// - Fraction digits beyond the currency's exponent are never rounded:
    ///   non-zero ones are refused, and zeros are accepted only if the
    ///   other convention can't read the text as a different amount
    ///   ("1,50000" with a decimal comma is 1.50 EUR, but "1.000" with a
    ///   decimal period could be one thousand and is refused), and the
    ///   other convention's decimal separator alone is never followed by
    ///   surplus zeros ("1.0000" with a decimal comma is refused, it may be
    ///   a mistyped "10.000").
    pub fn parse_amount(self, text: &str, currency: Currency) -> Result<Money, ParseMoneyError> {
        let body = strip_currency_code(text.trim(), currency).trim();
        if body.is_empty() {
            return Err(ParseMoneyError::Empty);
        }
        let (negative, unsigned) = match body.chars().next() {
            Some(c) if MINUS_SIGNS.contains(&c) => (true, &body[c.len_utf8()..]),
            Some('+') => (false, &body[1..]),
            _ => (false, body),
        };
        let allowed = |c: char| c.is_ascii_digit() || c == '.' || c == ',' || NEUTRAL_GROUP_CHARS.contains(&c);
        if !unsigned.chars().all(allowed)
            || !unsigned.chars().any(|c| c.is_ascii_digit())
            || unsigned.starts_with(NEUTRAL_GROUP_CHARS)
        {
            return Err(ParseMoneyError::Invalid);
        }

        let configured = Reading::of(unsigned, self.decimal);
        let other = Reading::of(unsigned, self.decimal.other());
        let (reading, extra_zeros) = match (configured, other) {
            (Some(configured), Some(other)) if configured != other => (configured, ExtraZeros::Reject),
            (Some(reading), _) => (reading, ExtraZeros::Accept),
            // Only the other convention reads the text, and its decimal
            // separator is the one character the user's own convention
            // groups with: surplus zeros after it look like a mistyped
            // group ("1.0000" with a decimal comma may be meant as 10.000),
            // not like decimals.
            (None, Some(reading)) if !unsigned.contains(self.decimal.as_char()) => (reading, ExtraZeros::Reject),
            (None, Some(reading)) => (reading, ExtraZeros::Accept),
            (None, None) => return Err(ParseMoneyError::MisplacedSeparator),
        };
        let parts = DecimalParts::new(negative, &reading.integer, reading.fraction)?;
        let minor = parts.to_minor(currency.exponent(), extra_zeros)?;
        Ok(Money::from_minor(minor, currency))
    }
}

impl NumberFormat {
    /// Reads a number that isn't money, such as a quantity of securities
    /// or a price, typed or pasted by a user; exactly, never rounded.
    ///
    /// The notation follows [`Self::parse_amount`] (either convention where
    /// only one reading makes sense, a lone separator before exactly three
    /// digits in the configured one), without currency codes. Any number of
    /// decimals up to [`MAX_DECIMAL_SCALE`] is kept, except that zeros after
    /// the first `places` decimals (the decimals such a number usually has:
    /// 0 for a quantity, 2 for a price in euros) are refused where another
    /// reading of the text means another number: "1.000" with a decimal
    /// period may be one thousand, and "1.0000" with a decimal comma a
    /// mistyped "10.000". Trailing zeros don't change the value, so the
    /// result has none.
    pub fn parse_decimal(self, text: &str, places: u32) -> Result<Decimal, ParseDecimalError> {
        let body = text.trim();
        if body.is_empty() {
            return Err(ParseDecimalError::Empty);
        }
        let (negative, unsigned) = match body.chars().next() {
            Some(c) if MINUS_SIGNS.contains(&c) => (true, &body[c.len_utf8()..]),
            Some('+') => (false, &body[1..]),
            _ => (false, body),
        };
        let allowed = |c: char| c.is_ascii_digit() || c == '.' || c == ',' || NEUTRAL_GROUP_CHARS.contains(&c);
        if !unsigned.chars().all(allowed)
            || !unsigned.chars().any(|c| c.is_ascii_digit())
            || unsigned.starts_with(NEUTRAL_GROUP_CHARS)
        {
            return Err(ParseDecimalError::Invalid);
        }
        let configured = Reading::of(unsigned, self.decimal);
        let other = Reading::of(unsigned, self.decimal.other());
        let (reading, extra_zeros) = match (configured, other) {
            (Some(configured), Some(other)) if configured != other => (configured, ExtraZeros::Reject),
            (Some(reading), _) => (reading, ExtraZeros::Accept),
            // As in `parse_amount`: the other convention's decimal
            // separator is the user's own grouping character.
            (None, Some(reading)) if !unsigned.contains(self.decimal.as_char()) => (reading, ExtraZeros::Reject),
            (None, Some(reading)) => (reading, ExtraZeros::Accept),
            (None, None) => return Err(ParseDecimalError::MisplacedSeparator),
        };
        let places = usize::try_from(places).unwrap_or(usize::MAX);
        if extra_zeros == ExtraZeros::Reject && reading.fraction.len() > places && reading.fraction.ends_with('0') {
            return Err(ParseDecimalError::Ambiguous);
        }
        let fraction = reading.fraction.trim_end_matches('0');
        if fraction.len() > usize::from(MAX_DECIMAL_SCALE) {
            return Err(ParseDecimalError::TooManyDecimals);
        }
        let mut mantissa: i64 = 0;
        for digit in reading.integer.bytes().chain(fraction.bytes()) {
            mantissa = mantissa
                .checked_mul(10)
                .and_then(|m| m.checked_add(i64::from(digit - b'0')))
                .ok_or(ParseDecimalError::OutOfRange)?;
        }
        let mantissa = if negative { -mantissa } else { mantissa };
        // At most 18 places (checked above).
        Decimal::new(mantissa, fraction.len() as u8).map_err(|_| ParseDecimalError::OutOfRange)
    }
}

/// Why [`NumberFormat::parse_decimal`] refused a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseDecimalError {
    Empty,
    /// Not a number at all.
    Invalid,
    /// Digits and separators that don't form a number in either
    /// convention.
    MisplacedSeparator,
    /// Zeros after the usual decimals that another reading of the text
    /// would make digit grouping ("1.000" with a decimal period).
    Ambiguous,
    /// More than [`MAX_DECIMAL_SCALE`] decimals.
    TooManyDecimals,
    /// Too large to store.
    OutOfRange,
}

impl fmt::Display for ParseDecimalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ParseDecimalError::Empty => "no number given",
            ParseDecimalError::Invalid => "not a number",
            ParseDecimalError::MisplacedSeparator => "misplaced decimal or thousands separator",
            ParseDecimalError::Ambiguous => "the separator could be a decimal or a thousands separator",
            ParseDecimalError::TooManyDecimals => "too many decimal places",
            ParseDecimalError::OutOfRange => "the number is too large",
        })
    }
}

impl std::error::Error for ParseDecimalError {}

/// The format of the default settings.
impl Default for NumberFormat {
    fn default() -> Self {
        crate::Settings::default().number_format()
    }
}

/// `text` without the currency's ISO code as prefix or suffix (in any
/// letter case).
fn strip_currency_code(text: &str, currency: Currency) -> &str {
    let code = currency.as_str();
    if let Some(rest) = text.get(..code.len()).filter(|prefix| prefix.eq_ignore_ascii_case(code)) {
        return &text[rest.len()..];
    }
    let suffix_start = text.len().saturating_sub(code.len());
    match text.get(suffix_start..) {
        Some(suffix) if suffix.eq_ignore_ascii_case(code) => &text[..suffix_start],
        _ => text,
    }
}

/// One way of reading the digits and separators of an amount: the integer
/// digits without grouping, and the fraction digits.
#[derive(Debug, PartialEq, Eq)]
struct Reading<'a> {
    integer: String,
    fraction: &'a str,
}

impl<'a> Reading<'a> {
    /// Reads `text` (digits, `,`, `.` and neutral grouping characters only)
    /// with `decimal` as decimal separator, or `None` if it isn't a well
    /// formed number that way.
    fn of(text: &'a str, decimal: DecimalSeparator) -> Option<Self> {
        let (integer, fraction) = match text.split_once(decimal.as_char()) {
            Some((integer, fraction)) => (integer, fraction),
            None => (text, ""),
        };
        if !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let integer = ungroup(integer, decimal.other().as_char())?;
        if integer.is_empty() && fraction.is_empty() {
            return None;
        }
        Some(Reading { integer, fraction })
    }
}

/// The digits of `integer` without its thousands grouping, or `None` if the
/// grouping isn't well formed. `group` is the convention's grouping
/// character; [`NEUTRAL_GROUP_CHARS`] are accepted as well, but a number
/// uses only one kind.
fn ungroup(integer: &str, group: char) -> Option<String> {
    let mut separators = integer.chars().filter(|c| !c.is_ascii_digit());
    let Some(separator) = separators.next() else {
        return Some(integer.to_owned());
    };
    if (separator != group && !NEUTRAL_GROUP_CHARS.contains(&separator)) || separators.any(|c| c != separator) {
        return None;
    }
    let mut groups = integer.split(separator);
    let first = groups.next().unwrap_or_default();
    // A grouped number starts with one to three digits, never with a 0
    // ("0.500" is not five hundred).
    if !(1..=3).contains(&first.len()) || first.starts_with('0') {
        return None;
    }
    let mut digits = first.to_owned();
    for group in groups {
        if group.len() != 3 {
            return None;
        }
        digits.push_str(group);
    }
    Some(digits)
}

/// Inserts `separator` between every group of three digits in `digits`,
/// counting from the right (e.g. "12343" -> "12.343").
fn group_thousands(digits: &str, separator: char) -> String {
    let chars: Vec<char> = digits.chars().collect();
    let mut result = String::with_capacity(chars.len() + chars.len() / 3);
    for (i, c) in chars.iter().enumerate() {
        if i > 0 && (chars.len() - i).is_multiple_of(3) {
            result.push(separator);
        }
        result.push(*c);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMA: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, true);
    const COMMA_PLAIN: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, false);
    const PERIOD: NumberFormat = NumberFormat::new(DecimalSeparator::Period, true);
    const PERIOD_PLAIN: NumberFormat = NumberFormat::new(DecimalSeparator::Period, false);
    const ALL_FORMATS: [NumberFormat; 4] = [COMMA, COMMA_PLAIN, PERIOD, PERIOD_PLAIN];

    fn currency(code: &str) -> Currency {
        Currency::new(code).unwrap()
    }

    fn money(minor: i64, code: &str) -> Money {
        Money::from_minor(minor, currency(code))
    }

    #[test]
    fn format_fixed_groups_and_places_the_decimals() {
        let comma = NumberFormat::new(DecimalSeparator::Comma, true);
        let period = NumberFormat::new(DecimalSeparator::Period, false);
        assert_eq!(comma.format_fixed(123_456, 1), "12.345,6");
        assert_eq!(comma.format_fixed(-123_456, 1), "-12.345,6");
        assert_eq!(period.format_fixed(123_456, 1), "12345.6");
        assert_eq!(comma.format_fixed(950, 0), "950");
        assert_eq!(comma.format_fixed(5, 2), "0,05");
        assert_eq!(comma.format_fixed(i64::MIN, 0), "-9.223.372.036.854.775.808");
    }

    #[test]
    fn format_amount_follows_the_convention_and_grouping() {
        let cases = [
            (COMMA, 123_456_789, "EUR", "1.234.567,89"),
            (COMMA_PLAIN, 123_456_789, "EUR", "1234567,89"),
            (PERIOD, 123_456_789, "EUR", "1,234,567.89"),
            (PERIOD_PLAIN, 123_456_789, "EUR", "1234567.89"),
            (COMMA, 1_234_567, "JPY", "1.234.567"),
            (PERIOD, 1_234_567, "JPY", "1,234,567"),
            (COMMA, -12_346, "KWD", "-12,346"),
            (PERIOD, 1_234_567, "KWD", "1,234.567"),
            (COMMA, 5, "EUR", "0,05"),
            (COMMA, 0, "JPY", "0"),
            (PERIOD, -100_000, "EUR", "-1,000.00"),
            (COMMA, 99_999, "EUR", "999,99"),
            (COMMA, i64::MIN, "EUR", "-92.233.720.368.547.758,08"),
            (PERIOD, i64::MAX, "JPY", "9,223,372,036,854,775,807"),
        ];
        for (format, minor, code, expected) in cases {
            assert_eq!(format.format_amount(money(minor, code)), expected, "{format:?} {minor} {code}");
        }
    }

    #[test]
    fn example_is_written_in_the_format_and_the_currency_precision() {
        assert_eq!(COMMA.example(Currency::EUR), "1.234,56");
        assert_eq!(PERIOD_PLAIN.example(Currency::EUR), "1234.56");
        assert_eq!(COMMA.example(currency("JPY")), "1.234");
        assert_eq!(PERIOD.example(currency("KWD")), "1,234.567");
        assert_eq!(COMMA.example(currency("CLF")), "1.234,5678");
    }

    #[test]
    fn formatted_amounts_parse_back_to_the_same_amount() {
        let minors = [
            0,
            1,
            -1,
            5,
            99,
            -100,
            1_000,
            123_456,
            -123_456_789,
            100_000_000_000,
            i64::MAX,
            i64::MAX - 1,
            i64::MIN,
            i64::MIN + 1,
        ];
        for format in ALL_FORMATS {
            for code in ["EUR", "JPY", "KWD", "CLF"] {
                for minor in minors {
                    let amount = money(minor, code);
                    let text = format.format_amount(amount);
                    assert_eq!(format.parse_amount(&text, currency(code)), Ok(amount), "{format:?} {text:?}");
                }
                let example = format.example(currency(code));
                assert!(format.parse_amount(&example, currency(code)).is_ok(), "{example:?}");
            }
        }
    }

    /// `(input, expected minor units)` must hold for every format in
    /// `formats`, in EUR.
    fn assert_eur(formats: &[NumberFormat], cases: &[(&str, Result<i64, ParseMoneyError>)]) {
        for format in formats {
            for (input, expected) in cases {
                let parsed = format.parse_amount(input, Currency::EUR).map(Money::minor);
                assert_eq!(parsed, *expected, "{format:?} {input:?}");
            }
        }
    }

    #[test]
    fn plain_numbers_and_unambiguous_decimals_parse_in_every_format() {
        assert_eur(
            &ALL_FORMATS,
            &[
                ("0", Ok(0)),
                ("1000", Ok(100_000)),
                ("-5", Ok(-500)),
                ("+5", Ok(500)),
                ("\u{2212}5", Ok(-500)),
                ("12,5", Ok(1_250)),
                ("12.5", Ok(1_250)),
                ("12,34", Ok(1_234)),
                ("12.34", Ok(1_234)),
                (",5", Ok(50)),
                (".5", Ok(50)),
                ("5,", Ok(500)),
                ("1234,56", Ok(123_456)),
                ("1234.56", Ok(123_456)),
                // Both separators: the last one is the decimal separator.
                ("1.234,56", Ok(123_456)),
                ("1,234.56", Ok(123_456)),
                ("-1.234.567,89", Ok(-123_456_789)),
                ("1,234,567.89", Ok(123_456_789)),
                // Neutral grouping characters.
                ("1 234 567,89", Ok(123_456_789)),
                ("1\u{a0}234.56", Ok(123_456)),
                ("1\u{202f}234,56", Ok(123_456)),
                ("1'234.56", Ok(123_456)),
                ("1\u{2019}234\u{2019}567", Ok(123_456_700)),
            ],
        );
    }

    #[test]
    fn a_lone_separator_before_three_digits_follows_the_configured_format() {
        assert_eur(
            &[COMMA, COMMA_PLAIN],
            &[
                ("1.000", Ok(100_000)),
                ("12.500", Ok(1_250_000)),
                ("1.234.567", Ok(123_456_700)),
                ("1,000", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
                ("1,234", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
            ],
        );
        assert_eur(
            &[PERIOD, PERIOD_PLAIN],
            &[
                ("1,000", Ok(100_000)),
                ("12,500", Ok(1_250_000)),
                ("1,234,567", Ok(123_456_700)),
                ("1.000", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
                ("1.234", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
                // Two periods can only be German grouping.
                ("1.234.567", Ok(123_456_700)),
            ],
        );
    }

    #[test]
    fn three_decimal_currencies_read_a_lone_separator_as_configured() {
        let kwd = currency("KWD");
        assert_eq!(COMMA.parse_amount("1,000", kwd), Ok(money(1_000, "KWD")));
        assert_eq!(COMMA.parse_amount("1.000", kwd), Ok(money(1_000_000, "KWD")));
        assert_eq!(PERIOD.parse_amount("1.000", kwd), Ok(money(1_000, "KWD")));
        assert_eq!(PERIOD.parse_amount("1,000", kwd), Ok(money(1_000_000, "KWD")));
        assert_eq!(COMMA.parse_amount("1.234,5", kwd), Ok(money(1_234_500, "KWD")));
    }

    #[test]
    fn zero_decimal_currencies_accept_only_unambiguous_zero_decimals() {
        let yen = currency("JPY");
        assert_eq!(COMMA.parse_amount("1.500", yen), Ok(money(1_500, "JPY")));
        assert_eq!(COMMA.parse_amount("1.500,00", yen), Ok(money(1_500, "JPY")));
        assert_eq!(COMMA.parse_amount("1500,00", yen), Ok(money(1_500, "JPY")));
        assert_eq!(PERIOD.parse_amount("1,500.00", yen), Ok(money(1_500, "JPY")));
        assert_eq!(COMMA.parse_amount("1,5", yen), Err(ParseMoneyError::TooManyDecimals { max: 0 }));
        // Could be 1 or 1000 yen.
        assert_eq!(PERIOD.parse_amount("1.000", yen), Err(ParseMoneyError::TooManyDecimals { max: 0 }));
    }

    #[test]
    fn surplus_decimals_are_never_rounded() {
        assert_eur(
            &ALL_FORMATS,
            &[
                ("0,999", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
                ("1.234,567", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
            ],
        );
        assert_eur(&[COMMA, COMMA_PLAIN], &[("1,005", Err(ParseMoneyError::TooManyDecimals { max: 2 }))]);
        assert_eur(&[PERIOD, PERIOD_PLAIN], &[("1.005", Err(ParseMoneyError::TooManyDecimals { max: 2 }))]);
        // Trailing zeros that no other reading turns into another amount.
        assert_eur(&[COMMA, COMMA_PLAIN], &[("1,5000", Ok(150)), ("1.000,000", Ok(100_000))]);
        assert_eur(&[PERIOD, PERIOD_PLAIN], &[("1.5000", Ok(150)), ("0.500", Ok(50))]);
    }

    /// Regression: with only the other convention able to read the text,
    /// its decimal separator is the user's own grouping character, so
    /// surplus zeros after it were read as decimals ("1.0000" as 1.00 EUR
    /// with a decimal comma) although a mistyped group is as likely.
    #[test]
    fn surplus_zeros_after_the_own_grouping_character_are_refused() {
        let too_many = Err(ParseMoneyError::TooManyDecimals { max: 2 });
        assert_eur(
            &[COMMA, COMMA_PLAIN],
            &[("1.0000", too_many), ("01.000", too_many), ("10.00000", too_many), ("1.50", Ok(150))],
        );
        assert_eur(
            &[PERIOD, PERIOD_PLAIN],
            &[("1,0000", too_many), ("01,000", too_many), ("10,00000", too_many), ("1,50", Ok(150))],
        );
        assert_eq!(COMMA.parse_amount("1.00", currency("JPY")), Err(ParseMoneyError::TooManyDecimals { max: 0 }));
        // A complete number in the other convention keeps its zeros.
        assert_eur(&[COMMA], &[("1,234.500", Ok(123_450))]);
        assert_eur(&[PERIOD], &[("1.234,500", Ok(123_450))]);
        assert_eq!(PERIOD.parse_amount("1.500,00", currency("JPY")), Ok(money(1_500, "JPY")));
    }

    /// Inputs a German or English user plausibly types or pastes: each is
    /// either read as meant or refused, never read as another amount.
    #[test]
    fn plausible_inputs_are_read_as_meant_or_refused() {
        let misplaced = Err(ParseMoneyError::MisplacedSeparator);
        assert_eur(
            &ALL_FORMATS,
            &[
                ("1.000,5", Ok(100_050)),
                ("1,000.5", Ok(100_050)),
                ("1,5.000", misplaced),
                ("1.234.5", misplaced),
                ("1,234,5", misplaced),
                ("12,34,567", misplaced),
                ("-0,00", Ok(0)),
                ("-0.00", Ok(0)),
                ("+", Err(ParseMoneyError::Invalid)),
                ("+-5", Err(ParseMoneyError::Invalid)),
                ("1 000,00", Ok(100_000)),
                ("1 000.00", Ok(100_000)),
                ("1'000", Ok(100_000)),
                ("1\u{a0}000 000", misplaced),
                ("1.000.", misplaced),
                ("1,000,", misplaced),
                ("'5", Err(ParseMoneyError::Invalid)),
                ("5'", misplaced),
                ("0.001", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
                ("0,001", Err(ParseMoneyError::TooManyDecimals { max: 2 })),
                ("USD 5", Err(ParseMoneyError::Invalid)),
                ("5 EURO", Err(ParseMoneyError::Invalid)),
                ("EUREUR 5", Err(ParseMoneyError::Invalid)),
            ],
        );
        // A trailing decimal separator after grouping fixes the convention.
        assert_eur(&ALL_FORMATS, &[("1.000,", Ok(100_000)), ("1,000.", Ok(100_000))]);
        let kwd = currency("KWD");
        assert_eq!(COMMA.parse_amount("1.234,5678", kwd), Err(ParseMoneyError::TooManyDecimals { max: 3 }));
        assert_eq!(PERIOD.parse_amount("0.0005", kwd), Err(ParseMoneyError::TooManyDecimals { max: 3 }));
    }

    #[test]
    fn malformed_grouping_and_repeated_decimal_separators_are_refused() {
        assert_eur(
            &ALL_FORMATS,
            &[
                ("1,2,3", Err(ParseMoneyError::MisplacedSeparator)),
                ("1.2.3", Err(ParseMoneyError::MisplacedSeparator)),
                ("12.34.5", Err(ParseMoneyError::MisplacedSeparator)),
                ("1..5", Err(ParseMoneyError::MisplacedSeparator)),
                ("1,,5", Err(ParseMoneyError::MisplacedSeparator)),
                ("1.234,5.6", Err(ParseMoneyError::MisplacedSeparator)),
                ("1.234,567,89", Err(ParseMoneyError::MisplacedSeparator)),
                ("12 34", Err(ParseMoneyError::MisplacedSeparator)),
                ("1 234.567 8", Err(ParseMoneyError::MisplacedSeparator)),
                ("1 234'567", Err(ParseMoneyError::MisplacedSeparator)),
                ("1.234 567", Err(ParseMoneyError::MisplacedSeparator)),
                ("0.500.000", Err(ParseMoneyError::MisplacedSeparator)),
                ("1,5 ", Ok(150)),
            ],
        );
    }

    #[test]
    fn non_numbers_are_refused() {
        assert_eur(
            &ALL_FORMATS,
            &[
                ("", Err(ParseMoneyError::Empty)),
                ("   ", Err(ParseMoneyError::Empty)),
                ("EUR", Err(ParseMoneyError::Empty)),
                ("abc", Err(ParseMoneyError::Invalid)),
                ("1e5", Err(ParseMoneyError::Invalid)),
                ("-", Err(ParseMoneyError::Invalid)),
                (".", Err(ParseMoneyError::Invalid)),
                (",", Err(ParseMoneyError::Invalid)),
                ("--1", Err(ParseMoneyError::Invalid)),
                ("- 1", Err(ParseMoneyError::Invalid)),
                ("1-", Err(ParseMoneyError::Invalid)),
                ("١٢", Err(ParseMoneyError::Invalid)),
                ("12 USD", Err(ParseMoneyError::Invalid)),
                ("12 €", Err(ParseMoneyError::Invalid)),
                ("EUR 1 EUR", Err(ParseMoneyError::Invalid)),
            ],
        );
    }

    #[test]
    fn surrounding_whitespace_and_the_currency_code_are_ignored() {
        assert_eur(
            &[COMMA],
            &[
                ("  1.234,56\n", Ok(123_456)),
                ("EUR 1.234,56", Ok(123_456)),
                ("1.234,56 EUR", Ok(123_456)),
                ("-12,50eur", Ok(-1_250)),
                ("Eur\u{a0}-12,50", Ok(-1_250)),
            ],
        );
    }

    #[test]
    fn amounts_beyond_i64_are_out_of_range() {
        assert_eq!(COMMA.parse_amount("92.233.720.368.547.758,07", Currency::EUR), Ok(money(i64::MAX, "EUR")));
        assert_eq!(COMMA.parse_amount("-92.233.720.368.547.758,08", Currency::EUR), Ok(money(i64::MIN, "EUR")));
        assert_eq!(COMMA.parse_amount("92.233.720.368.547.758,08", Currency::EUR), Err(ParseMoneyError::OutOfRange));
        assert_eq!(PERIOD.parse_amount(&"9".repeat(500), Currency::EUR), Err(ParseMoneyError::OutOfRange));
    }

    fn assert_decimals(formats: &[NumberFormat], places: u32, cases: &[(&str, Result<&str, ParseDecimalError>)]) {
        for format in formats {
            for (text, expected) in cases {
                let expected = expected.map(|value| value.parse::<Decimal>().unwrap());
                assert_eq!(format.parse_decimal(text, places), expected, "{text:?} in {format:?}");
            }
        }
    }

    #[test]
    fn decimals_keep_every_place_and_follow_the_convention() {
        assert_decimals(
            &ALL_FORMATS,
            0,
            &[
                ("152", Ok("152")),
                ("  0,412345 ", Ok("0.412345")),
                ("0.398765", Ok("0.398765")),
                ("-1,5", Ok("-1.5")),
                ("\u{2212}2", Ok("-2")),
                ("+3", Ok("3")),
                ("1.234,5678", Ok("1234.5678")),
                ("1,234.5678", Ok("1234.5678")),
                ("0,000000000000000001", Ok("0.000000000000000001")),
            ],
        );
        // A lone separator before three digits follows the configuration.
        assert_decimals(&[COMMA, COMMA_PLAIN], 0, &[("1.234", Ok("1234")), ("152,341", Ok("152.341"))]);
        assert_decimals(&[PERIOD, PERIOD_PLAIN], 0, &[("1,234", Ok("1234")), ("152.341", Ok("152.341"))]);
    }

    #[test]
    fn zeros_that_could_be_grouping_are_refused() {
        let ambiguous = Err(ParseDecimalError::Ambiguous);
        assert_decimals(&[PERIOD, PERIOD_PLAIN], 0, &[("1.000", ambiguous), ("1.500", ambiguous)]);
        assert_decimals(&[COMMA, COMMA_PLAIN], 0, &[("1.0000", ambiguous), ("1.50", ambiguous), ("1.5", Ok("1.5"))]);
        // Within the usual places (a price in euros) zeros are fine.
        assert_decimals(&[COMMA, COMMA_PLAIN], 2, &[("121.50", Ok("121.5")), ("1.0000", ambiguous)]);
        // Zeros nobody could read as grouping (or that are grouping).
        assert_decimals(&[COMMA, COMMA_PLAIN], 0, &[("1,000", ambiguous), ("1,2500", Ok("1.25"))]);
        assert_decimals(&[PERIOD, PERIOD_PLAIN], 0, &[("1.0000", Ok("1")), ("1.000,5", Ok("1000.5"))]);
    }

    #[test]
    fn malformed_and_oversized_decimals_are_refused() {
        assert_decimals(
            &ALL_FORMATS,
            0,
            &[
                ("", Err(ParseDecimalError::Empty)),
                ("   ", Err(ParseDecimalError::Empty)),
                ("abc", Err(ParseDecimalError::Invalid)),
                ("1e5", Err(ParseDecimalError::Invalid)),
                ("12 EUR", Err(ParseDecimalError::Invalid)),
                (",", Err(ParseDecimalError::Invalid)),
                ("1,2,3.4", Err(ParseDecimalError::MisplacedSeparator)),
                ("0,0000000000000000001", Err(ParseDecimalError::TooManyDecimals)),
                ("9223372036854775808", Err(ParseDecimalError::OutOfRange)),
                ("92233720368547758,08", Err(ParseDecimalError::OutOfRange)),
            ],
        );
        assert_decimals(&ALL_FORMATS, 0, &[("9223372036854775807", Ok("9223372036854775807"))]);
    }
}
