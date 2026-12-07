/* money.rs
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

// Exact monetary amounts. Every amount and balance Kontofux stores or
// computes is an integer count of the currency's minor unit (cents for EUR,
// whole yen for JPY, fils for KWD, ...), never a binary floating-point
// number: f64 can't represent most decimal fractions (0.1 + 0.2 != 0.3), so
// sums drift and equality checks (e.g. "does the imported closing balance
// match?") become unreliable.
//
// Arithmetic is checked: adding two amounts in different currencies or
// overflowing i64 is an error, never a silently wrong number.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// ISO 4217 currencies whose minor-unit exponent is not 2. Every other
/// code (including non-ISO codes a user may have typed, like "BTC") uses 2.
///
/// **This table is part of the on-disk format**: stored amounts are minor
/// units, so changing an existing code's exponent would silently rescale
/// every stored amount in that currency by a power of ten. Never change an
/// entry without a schema migration that rescales the affected amounts.
/// Adding a code whose exponent is not 2 needs the same care, since a user
/// may already have amounts stored under that code with exponent 2.
const EXPONENT_EXCEPTIONS: &[(&[u8; 3], u32)] = &[
    (b"BHD", 3),
    (b"BIF", 0),
    (b"CLF", 4),
    (b"CLP", 0),
    (b"DJF", 0),
    (b"GNF", 0),
    (b"IQD", 3),
    (b"ISK", 0),
    (b"JOD", 3),
    (b"JPY", 0),
    (b"KMF", 0),
    (b"KRW", 0),
    (b"KWD", 3),
    (b"LYD", 3),
    (b"OMR", 3),
    (b"PYG", 0),
    (b"RWF", 0),
    (b"TND", 3),
    (b"UGX", 0),
    (b"UYI", 0),
    (b"UYW", 4),
    (b"VND", 0),
    (b"VUV", 0),
    (b"XAF", 0),
    (b"XOF", 0),
    (b"XPF", 0),
];

/// The minor-unit exponent used for codes not in [`EXPONENT_EXCEPTIONS`].
const DEFAULT_EXPONENT: u32 = 2;

/// An ISO 4217-shaped currency code: exactly three ASCII uppercase letters.
///
/// Codes outside the ISO list are accepted (users have always been able to
/// type any three letters) and then have two minor-unit digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Currency([u8; 3]);

impl Currency {
    pub const EUR: Currency = Currency(*b"EUR");

    /// Validates `code` (exactly three ASCII uppercase letters).
    pub fn new(code: &str) -> Result<Self, CurrencyError> {
        match code.as_bytes() {
            &[a, b, c] if [a, b, c].iter().all(u8::is_ascii_uppercase) => Ok(Currency([a, b, c])),
            _ => Err(CurrencyError),
        }
    }

    pub fn as_str(&self) -> &str {
        // Only ever constructed from three ASCII uppercase letters.
        std::str::from_utf8(&self.0).expect("currency codes are ASCII")
    }

    /// Number of decimal digits of the minor unit (2 for EUR, 0 for JPY,
    /// 3 for KWD).
    pub fn exponent(self) -> u32 {
        EXPONENT_EXCEPTIONS
            .iter()
            .find(|(code, _)| **code == self.0)
            .map_or(DEFAULT_EXPONENT, |(_, exponent)| *exponent)
    }
}

impl fmt::Debug for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TryFrom<String> for Currency {
    type Error = CurrencyError;

    fn try_from(code: String) -> Result<Self, Self::Error> {
        Currency::new(&code)
    }
}

impl From<Currency> for String {
    fn from(currency: Currency) -> Self {
        currency.as_str().to_string()
    }
}

/// A currency code that isn't three ASCII uppercase letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrencyError;

impl fmt::Display for CurrencyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a currency code must be three uppercase letters (ISO 4217)")
    }
}

impl std::error::Error for CurrencyError {}

/// An exact amount of money: an integer number of `currency`'s minor units.
///
/// Every `i64` is a valid amount, so construction from minor units is
/// infallible; operations that combine or transform amounts are checked.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Money {
    minor: i64,
    currency: Currency,
}

/// Why an arithmetic operation on [`Money`] was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoneyError {
    /// The operands are in different currencies; converting between them
    /// needs an exchange rate, which this type deliberately never guesses.
    CurrencyMismatch { expected: Currency, found: Currency },
    /// The result doesn't fit into an `i64` count of minor units.
    Overflow,
}

impl fmt::Display for MoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MoneyError::CurrencyMismatch { expected, found } => {
                write!(f, "currency mismatch: expected {expected}, found {found}")
            }
            MoneyError::Overflow => f.write_str("amount out of range"),
        }
    }
}

impl std::error::Error for MoneyError {}

/// Why a decimal string couldn't be turned into [`Money`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMoneyError {
    Empty,
    /// Not a number at all (letters, other symbols, exponent notation, a
    /// sign in the wrong place, ...).
    Invalid,
    /// Digits and separators that don't form a number in either
    /// convention (several decimal separators, malformed digit grouping);
    /// only from `kontofux_core::NumberFormat::parse_amount`.
    MisplacedSeparator,
    /// More fractional digits than the currency's minor unit has: non-zero
    /// ones (e.g. "1.005" EUR), or zeros that could also be read as digit
    /// grouping (e.g. "1.000" with a decimal period). Never rounded
    /// silently.
    TooManyDecimals {
        max: u32,
    },
    /// Doesn't fit into an `i64` count of minor units.
    OutOfRange,
}

impl fmt::Display for ParseMoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseMoneyError::Empty => f.write_str("no amount given"),
            ParseMoneyError::Invalid => f.write_str("not a decimal number"),
            ParseMoneyError::MisplacedSeparator => f.write_str("misplaced decimal or thousands separator"),
            ParseMoneyError::TooManyDecimals { max } => {
                write!(f, "more than {max} decimal places")
            }
            ParseMoneyError::OutOfRange => f.write_str("amount out of range"),
        }
    }
}

impl std::error::Error for ParseMoneyError {}

impl Money {
    pub const fn from_minor(minor: i64, currency: Currency) -> Self {
        Money { minor, currency }
    }

    pub const fn zero(currency: Currency) -> Self {
        Money { minor: 0, currency }
    }

    /// The amount as an integer count of the currency's minor unit.
    pub const fn minor(self) -> i64 {
        self.minor
    }

    pub const fn currency(self) -> Currency {
        self.currency
    }

    pub const fn is_negative(self) -> bool {
        self.minor < 0
    }

    pub const fn is_zero(self) -> bool {
        self.minor == 0
    }

    pub fn checked_add(self, other: Money) -> Result<Money, MoneyError> {
        self.ensure_same_currency(other)?;
        let minor = self.minor.checked_add(other.minor).ok_or(MoneyError::Overflow)?;
        Ok(Money { minor, ..self })
    }

    pub fn checked_sub(self, other: Money) -> Result<Money, MoneyError> {
        self.ensure_same_currency(other)?;
        let minor = self.minor.checked_sub(other.minor).ok_or(MoneyError::Overflow)?;
        Ok(Money { minor, ..self })
    }

    pub fn checked_neg(self) -> Result<Money, MoneyError> {
        let minor = self.minor.checked_neg().ok_or(MoneyError::Overflow)?;
        Ok(Money { minor, ..self })
    }

    pub fn checked_abs(self) -> Result<Money, MoneyError> {
        let minor = self.minor.checked_abs().ok_or(MoneyError::Overflow)?;
        Ok(Money { minor, ..self })
    }

    /// Converts an `i128` minor-unit total (see [`CurrencyTotals`]) back
    /// into `Money`, failing if it no longer fits.
    pub fn from_minor_i128(minor: i128, currency: Currency) -> Result<Money, MoneyError> {
        let minor = i64::try_from(minor).map_err(|_| MoneyError::Overflow)?;
        Ok(Money { minor, currency })
    }

    /// Parses a machine-written decimal (ISO 20022 / XML `xs:decimal`
    /// style: optional sign, digits, optional `.` and fraction digits).
    /// Trailing zeros beyond the currency's exponent are accepted; any
    /// other extra precision is rejected rather than rounded.
    pub fn parse_decimal(text: &str, currency: Currency) -> Result<Money, ParseMoneyError> {
        let parts = DecimalParts::split(text)?;
        let minor = parts.to_minor(currency.exponent(), ExtraZeros::Accept)?;
        Ok(Money { minor, currency })
    }

    /// The amount's magnitude split into its integer part and the fraction
    /// digits as an integer (e.g. -1234.05 EUR → (1234, 5)), for formatting.
    pub fn magnitude_parts(self) -> (u64, u64) {
        let magnitude = self.minor.unsigned_abs();
        let scale = 10u64.pow(self.currency.exponent());
        (magnitude / scale, magnitude % scale)
    }

    /// Plain machine-style decimal without grouping or currency, e.g.
    /// "-1234.50" (EUR) or "150000" (JPY), for logs and machine use;
    /// `kontofux_core::NumberFormat` writes amounts for people.
    pub fn to_plain_string(self) -> String {
        let exponent = self.currency.exponent() as usize;
        let (integer, fraction) = self.magnitude_parts();
        let sign = if self.is_negative() { "-" } else { "" };
        if exponent == 0 {
            format!("{sign}{integer}")
        } else {
            format!("{sign}{integer}.{fraction:0exponent$}")
        }
    }

    /// The amount in major units as an `f64`. Lossy — **only** for
    /// presentation that is inherently approximate, such as plotting a
    /// chart. Never feed the result back into stored data.
    pub fn to_major_f64(self) -> f64 {
        self.minor as f64 / 10f64.powi(self.currency.exponent() as i32)
    }

    fn ensure_same_currency(self, other: Money) -> Result<(), MoneyError> {
        if self.currency == other.currency {
            Ok(())
        } else {
            Err(MoneyError::CurrencyMismatch { expected: self.currency, found: other.currency })
        }
    }
}

impl fmt::Debug for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.to_plain_string(), self.currency)
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.to_plain_string(), self.currency)
    }
}

/// Running per-currency totals. Accumulates in `i128`, so summing any
/// realistic number of `i64` amounts can't overflow midway; the range check
/// happens once, when converting back to [`Money`].
#[derive(Debug, Default, Clone)]
pub struct CurrencyTotals(BTreeMap<Currency, i128>);

impl CurrencyTotals {
    /// Adds `amount` to its currency's total; fails only if the `i128`
    /// total would overflow.
    pub fn add(&mut self, amount: Money) -> Result<(), MoneyError> {
        let total = self.0.entry(amount.currency).or_insert(0);
        *total = total.checked_add(i128::from(amount.minor)).ok_or(MoneyError::Overflow)?;
        Ok(())
    }

    /// The raw total for `currency` (0 if nothing was added).
    pub fn get(&self, currency: Currency) -> i128 {
        self.0.get(&currency).copied().unwrap_or(0)
    }

    /// One `Money` per currency, sorted by currency code.
    pub fn into_money(self) -> Result<Vec<Money>, MoneyError> {
        self.0.into_iter().map(|(currency, total)| Money::from_minor_i128(total, currency)).collect()
    }
}

/// Whether fraction digits beyond the currency's exponent are accepted
/// when they are all zeros.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExtraZeros {
    /// Trailing zeros carry no meaning: machine input ("1.50000" from an
    /// `xs:decimal`) has no digit grouping, and user input only gets here
    /// when no other reading of the text is possible.
    Accept,
    /// User input that could also be read as digit grouping ("1.000"), so
    /// any surplus digit makes the number ambiguous.
    Reject,
}

/// A syntactically valid decimal, split but not yet scaled: ASCII digits
/// only, at least one of `integer`/`fraction` non-empty. The building block
/// for parsers of other notations (`kontofux_core::NumberFormat`).
pub struct DecimalParts<'a> {
    negative: bool,
    integer: &'a str,
    fraction: &'a str,
}

impl<'a> DecimalParts<'a> {
    /// The decimal with the given sign, integer digits and fraction digits;
    /// [`ParseMoneyError::Invalid`] unless both are ASCII digits only and
    /// not both empty.
    pub fn new(negative: bool, integer: &'a str, fraction: &'a str) -> Result<Self, ParseMoneyError> {
        let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if (integer.is_empty() && fraction.is_empty()) || !all_digits(integer) || !all_digits(fraction) {
            return Err(ParseMoneyError::Invalid);
        }
        Ok(DecimalParts { negative, integer, fraction })
    }

    /// Splits a machine-written decimal at its `.`.
    fn split(text: &'a str) -> Result<Self, ParseMoneyError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ParseMoneyError::Empty);
        }
        let (negative, unsigned) = match text.as_bytes()[0] {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        let (integer, fraction) = match unsigned.split_once('.') {
            Some((integer, fraction)) => (integer, fraction),
            None => (unsigned, ""),
        };
        DecimalParts::new(negative, integer, fraction)
    }

    /// Scales to minor units. Fraction digits beyond `exponent` must be
    /// zeros (or, with [`ExtraZeros::Reject`], absent): extra precision is
    /// rejected, never rounded (fail closed).
    pub fn to_minor(&self, exponent: u32, extra_zeros: ExtraZeros) -> Result<i64, ParseMoneyError> {
        let exponent_len = exponent as usize;
        let (kept, extra) = self.fraction.split_at(self.fraction.len().min(exponent_len));

        // Bounded well above i64::MAX so the loop can't overflow i128 no
        // matter how many digits the input has.
        let limit = i128::from(i64::MAX) + 1;
        let mut magnitude: i128 = 0;
        for digit in self.integer.bytes().chain(kept.bytes()) {
            magnitude = magnitude * 10 + i128::from(digit - b'0');
            if magnitude > limit {
                return Err(ParseMoneyError::OutOfRange);
            }
        }
        for _ in kept.len()..exponent_len {
            magnitude *= 10;
            if magnitude > limit {
                return Err(ParseMoneyError::OutOfRange);
            }
        }

        if extra.bytes().any(|b| b != b'0') || (extra_zeros == ExtraZeros::Reject && !extra.is_empty()) {
            return Err(ParseMoneyError::TooManyDecimals { max: exponent });
        }

        let signed = if self.negative { -magnitude } else { magnitude };
        i64::try_from(signed).map_err(|_| ParseMoneyError::OutOfRange)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn currency(code: &str) -> Currency {
        Currency::new(code).unwrap()
    }

    #[test]
    fn currency_accepts_three_uppercase_letters_only() {
        assert_eq!(Currency::new("EUR"), Ok(Currency::EUR));
        assert_eq!(Currency::new("BTC").unwrap().as_str(), "BTC");
        for bad in ["", "EU", "EURO", "eur", "E1R", "ÄUR", " EUR"] {
            assert_eq!(Currency::new(bad), Err(CurrencyError), "{bad:?}");
        }
    }

    #[test]
    fn currency_exponents_follow_iso_4217() {
        assert_eq!(currency("EUR").exponent(), 2);
        assert_eq!(currency("USD").exponent(), 2);
        assert_eq!(currency("JPY").exponent(), 0);
        assert_eq!(currency("KWD").exponent(), 3);
        assert_eq!(currency("CLF").exponent(), 4);
        // Non-ISO codes fall back to two decimals.
        assert_eq!(currency("ABC").exponent(), 2);
    }

    #[test]
    fn exponent_table_is_sorted_and_free_of_duplicates() {
        let codes: Vec<&[u8; 3]> = EXPONENT_EXCEPTIONS.iter().map(|(code, _)| *code).collect();
        let mut sorted = codes.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(codes, sorted);
    }

    #[test]
    fn currency_serializes_as_its_code_and_validates_on_deserialize() {
        let bytes = postcard::to_stdvec(&Currency::EUR).unwrap();
        assert_eq!(postcard::from_bytes::<Currency>(&bytes).unwrap(), Currency::EUR);

        let bad = postcard::to_stdvec("eur").unwrap();
        assert!(postcard::from_bytes::<Currency>(&bad).is_err());
    }

    #[test]
    fn checked_arithmetic_refuses_mixed_currencies() {
        let usd = Money::from_minor(100, currency("USD"));
        assert_eq!(
            eur(100).checked_add(usd),
            Err(MoneyError::CurrencyMismatch { expected: Currency::EUR, found: currency("USD") })
        );
        assert!(eur(100).checked_sub(usd).is_err());
    }

    #[test]
    fn checked_arithmetic_reports_overflow_instead_of_wrapping() {
        assert_eq!(eur(i64::MAX).checked_add(eur(1)), Err(MoneyError::Overflow));
        assert_eq!(eur(i64::MIN).checked_sub(eur(1)), Err(MoneyError::Overflow));
        assert_eq!(eur(i64::MIN).checked_neg(), Err(MoneyError::Overflow));
        assert_eq!(eur(i64::MIN).checked_abs(), Err(MoneyError::Overflow));
        assert_eq!(eur(30).checked_add(eur(-50)), Ok(eur(-20)));
        assert_eq!(eur(-20).checked_neg(), Ok(eur(20)));
    }

    #[test]
    fn parse_decimal_is_exact() {
        assert_eq!(Money::parse_decimal("3349.01", Currency::EUR), Ok(eur(334_901)));
        assert_eq!(Money::parse_decimal("0.1", Currency::EUR), Ok(eur(10)));
        assert_eq!(Money::parse_decimal("-850.99", Currency::EUR), Ok(eur(-85_099)));
        assert_eq!(Money::parse_decimal("+5", Currency::EUR), Ok(eur(500)));
        assert_eq!(Money::parse_decimal(".5", Currency::EUR), Ok(eur(50)));
        assert_eq!(Money::parse_decimal("5.", Currency::EUR), Ok(eur(500)));
        assert_eq!(Money::parse_decimal(" 12.30 ", Currency::EUR), Ok(eur(1_230)));
        assert_eq!(Money::parse_decimal("1500", currency("JPY")), Ok(Money::from_minor(1_500, currency("JPY"))));
        assert_eq!(Money::parse_decimal("1.234", currency("KWD")), Ok(Money::from_minor(1_234, currency("KWD"))));
    }

    #[test]
    fn parse_decimal_accepts_trailing_zeros_but_rejects_extra_precision() {
        assert_eq!(Money::parse_decimal("1.50000", Currency::EUR), Ok(eur(150)));
        assert_eq!(Money::parse_decimal("1.005", Currency::EUR), Err(ParseMoneyError::TooManyDecimals { max: 2 }));
        assert_eq!(Money::parse_decimal("1.5", currency("JPY")), Err(ParseMoneyError::TooManyDecimals { max: 0 }));
        assert_eq!(Money::parse_decimal("7.0", currency("JPY")), Ok(Money::from_minor(7, currency("JPY"))));
    }

    #[test]
    fn parse_decimal_rejects_anything_that_is_not_a_plain_decimal() {
        for bad in ["abc", "1e5", "NaN", "inf", "-", ".", "1.2.3", "1,5", "--1", "1 000", "١٢"] {
            assert_eq!(Money::parse_decimal(bad, Currency::EUR), Err(ParseMoneyError::Invalid), "{bad:?}");
        }
        assert_eq!(Money::parse_decimal("  ", Currency::EUR), Err(ParseMoneyError::Empty));
    }

    #[test]
    fn parse_decimal_checks_the_i64_range() {
        assert_eq!(Money::parse_decimal("92233720368547758.07", Currency::EUR), Ok(eur(i64::MAX)));
        assert_eq!(Money::parse_decimal("-92233720368547758.08", Currency::EUR), Ok(eur(i64::MIN)));
        assert_eq!(Money::parse_decimal("92233720368547758.08", Currency::EUR), Err(ParseMoneyError::OutOfRange));
        let many_digits = "9".repeat(200);
        assert_eq!(Money::parse_decimal(&many_digits, Currency::EUR), Err(ParseMoneyError::OutOfRange));
    }

    #[test]
    fn to_plain_string_uses_the_currency_exponent() {
        assert_eq!(eur(-123_450).to_plain_string(), "-1234.50");
        assert_eq!(eur(5).to_plain_string(), "0.05");
        assert_eq!(eur(i64::MIN).to_plain_string(), "-92233720368547758.08");
        assert_eq!(Money::from_minor(150_000, currency("JPY")).to_plain_string(), "150000");
        assert_eq!(Money::from_minor(-12_346, currency("KWD")).to_plain_string(), "-12.346");
    }

    #[test]
    fn plain_string_round_trips_through_parse_decimal() {
        for minor in [0, 1, -1, 99, -100, 123_456_789, i64::MAX, i64::MIN] {
            for code in ["EUR", "JPY", "KWD", "CLF"] {
                let money = Money::from_minor(minor, currency(code));
                assert_eq!(Money::parse_decimal(&money.to_plain_string(), currency(code)), Ok(money));
            }
        }
    }

    #[test]
    fn to_major_f64_scales_by_the_exponent() {
        assert_eq!(eur(-1_050).to_major_f64(), -10.5);
        assert_eq!(Money::from_minor(1_500, currency("JPY")).to_major_f64(), 1_500.0);
    }

    #[test]
    fn currency_totals_keep_currencies_apart_and_check_the_final_range() {
        let mut totals = CurrencyTotals::default();
        totals.add(eur(i64::MAX)).unwrap();
        totals.add(eur(i64::MAX)).unwrap();
        totals.add(eur(-i64::MAX)).unwrap();
        totals.add(Money::from_minor(5, currency("USD"))).unwrap();
        assert_eq!(totals.get(currency("USD")), 5);
        assert_eq!(totals.into_money(), Ok(vec![eur(i64::MAX), Money::from_minor(5, currency("USD"))]));

        let mut overflowing = CurrencyTotals::default();
        overflowing.add(eur(i64::MAX)).unwrap();
        overflowing.add(eur(1)).unwrap();
        assert_eq!(overflowing.into_money(), Err(MoneyError::Overflow));
    }
}
