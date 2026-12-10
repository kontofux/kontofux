/* securities.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Exact values of securities: decimal quantities and prices, and the
//! identifiers of a security (ISIN, WKN). Part of the database's on-disk
//! format (see `kontofux_core`'s `model`).
//!
//! Never floating point: a [`Decimal`] is an `i64` mantissa with a decimal
//! scale of 0 to 18, the range banks report holdings in, so a bank's value
//! maps to it without loss. Arithmetic is checked and exact; the only
//! rounding is to an amount of money ([`Quantity::value_at`]).

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::money::{Currency, Money, MoneyError};

/// Largest [`Decimal`] scale: 18 decimal places.
pub const MAX_DECIMAL_SCALE: u8 = 18;

/// An exact decimal number: `mantissa × 10^-scale`.
///
/// The scale is 0 to [`MAX_DECIMAL_SCALE`] and the mantissa is never
/// `i64::MIN`, so negation can't overflow. Equality, ordering and hashing
/// are numeric: `12.5 == 12.50`. The scale a value was made with is kept
/// (a bank's "125.40" stays two places) but carries no meaning.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "DecimalParts", into = "DecimalParts")]
pub struct Decimal {
    mantissa: i64,
    scale: u8,
}

/// [`Decimal`] as stored, before its invariants are checked.
#[derive(Serialize, Deserialize)]
#[serde(rename = "Decimal")]
struct DecimalParts {
    mantissa: i64,
    scale: u8,
}

impl From<Decimal> for DecimalParts {
    fn from(decimal: Decimal) -> Self {
        DecimalParts { mantissa: decimal.mantissa, scale: decimal.scale }
    }
}

impl TryFrom<DecimalParts> for Decimal {
    type Error = DecimalError;

    fn try_from(parts: DecimalParts) -> Result<Self, Self::Error> {
        Decimal::new(parts.mantissa, parts.scale)
    }
}

/// Why a [`Decimal`] couldn't be made or computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecimalError {
    /// More than [`MAX_DECIMAL_SCALE`] decimal places would be needed.
    Inexact,
    /// The value doesn't fit (the mantissa would leave the `i64` range).
    OutOfRange,
    /// Not a decimal number (see [`Decimal::from_str`]).
    Invalid,
}

impl fmt::Display for DecimalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DecimalError::Inexact => "more than 18 decimal places",
            DecimalError::OutOfRange => "number out of range",
            DecimalError::Invalid => "not a decimal number",
        })
    }
}

impl std::error::Error for DecimalError {}

/// `10^exponent` for exponents up to 38 (`10^38 < i128::MAX`).
fn power_of_ten(exponent: u32) -> Option<i128> {
    10i128.checked_pow(exponent)
}

/// `numerator / denominator` rounded half away from zero ("kaufmännisch");
/// `denominator` is positive.
fn divide_rounding_half_away(numerator: i128, denominator: i128) -> i128 {
    let quotient = numerator / denominator;
    let remainder = (numerator % denominator).abs();
    // `remainder >= denominator - remainder` is `2 × remainder >= denominator`
    // without the overflow.
    if remainder >= denominator - remainder {
        quotient + numerator.signum()
    } else {
        quotient
    }
}

impl Decimal {
    pub const ZERO: Decimal = Decimal { mantissa: 0, scale: 0 };

    /// `mantissa × 10^-scale`; refused for a scale above
    /// [`MAX_DECIMAL_SCALE`] or a mantissa of `i64::MIN`.
    pub const fn new(mantissa: i64, scale: u8) -> Result<Decimal, DecimalError> {
        if scale > MAX_DECIMAL_SCALE {
            Err(DecimalError::Inexact)
        } else if mantissa == i64::MIN {
            Err(DecimalError::OutOfRange)
        } else {
            Ok(Decimal { mantissa, scale })
        }
    }

    /// The whole number `value`.
    pub const fn from_integer(value: i64) -> Result<Decimal, DecimalError> {
        Decimal::new(value, 0)
    }

    pub const fn mantissa(self) -> i64 {
        self.mantissa
    }

    pub const fn scale(self) -> u8 {
        self.scale
    }

    pub const fn is_zero(self) -> bool {
        self.mantissa == 0
    }

    pub const fn is_positive(self) -> bool {
        self.mantissa > 0
    }

    pub const fn is_negative(self) -> bool {
        self.mantissa < 0
    }

    /// The same number with the fewest decimal places (`12.50` → `12.5`).
    pub fn normalized(self) -> Decimal {
        let (mut mantissa, mut scale) = (self.mantissa, self.scale);
        while scale > 0 && mantissa % 10 == 0 {
            mantissa /= 10;
            scale -= 1;
        }
        Decimal { mantissa, scale }
    }

    /// `mantissa × 10^-scale` from a wide mantissa: trailing zeros are
    /// dropped as far as needed to fit the scale limit and the `i64`
    /// range.
    fn from_wide(mut mantissa: i128, mut scale: u32) -> Result<Decimal, DecimalError> {
        let fits = |m: i128| m > i128::from(i64::MIN) && m <= i128::from(i64::MAX);
        while scale > 0 && mantissa % 10 == 0 && (scale > u32::from(MAX_DECIMAL_SCALE) || !fits(mantissa)) {
            mantissa /= 10;
            scale -= 1;
        }
        if scale > u32::from(MAX_DECIMAL_SCALE) {
            return Err(DecimalError::Inexact);
        }
        let mantissa = i64::try_from(mantissa).map_err(|_| DecimalError::OutOfRange)?;
        Decimal::new(mantissa, scale as u8)
    }

    /// Both mantissas at the larger of the two scales.
    fn aligned(self, other: Decimal) -> (i128, i128, u32) {
        let scale = self.scale.max(other.scale);
        // At most 10^18 × |i64|: fits easily.
        let widen = |d: Decimal| i128::from(d.mantissa) * 10i128.pow(u32::from(scale - d.scale));
        (widen(self), widen(other), u32::from(scale))
    }

    pub fn checked_add(self, other: Decimal) -> Result<Decimal, DecimalError> {
        let (a, b, scale) = self.aligned(other);
        Decimal::from_wide(a + b, scale)
    }

    pub fn checked_sub(self, other: Decimal) -> Result<Decimal, DecimalError> {
        let (a, b, scale) = self.aligned(other);
        Decimal::from_wide(a - b, scale)
    }

    /// `self × numerator / denominator`, exactly (e.g. a quantity after a
    /// stock split); [`DecimalError::Inexact`] if the result needs more
    /// than 18 decimal places, and for a zero `denominator`.
    pub fn checked_mul_ratio(self, numerator: u32, denominator: u32) -> Result<Decimal, DecimalError> {
        if denominator == 0 {
            return Err(DecimalError::Inexact);
        }
        let product = i128::from(self.mantissa) * i128::from(numerator);
        let denominator = i128::from(denominator);
        // Add decimal places until the division is exact; past 18 places
        // it isn't representable. (The scaled product can outgrow an i128:
        // checked.)
        let mut scaled = product;
        let mut scale = u32::from(self.scale);
        loop {
            if scaled % denominator == 0 {
                return Decimal::from_wide(scaled / denominator, scale);
            }
            if scale >= u32::from(MAX_DECIMAL_SCALE) {
                return Err(DecimalError::Inexact);
            }
            scaled = scaled.checked_mul(10).ok_or(DecimalError::OutOfRange)?;
            scale += 1;
        }
    }
}

impl std::ops::Neg for Decimal {
    type Output = Decimal;

    /// Never overflows: the mantissa is never `i64::MIN`.
    fn neg(self) -> Decimal {
        Decimal { mantissa: -self.mantissa, scale: self.scale }
    }
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Decimal {}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        let (a, b, _) = self.aligned(*other);
        a.cmp(&b)
    }
}

impl Hash for Decimal {
    /// Of the normalised form, so numerically equal values hash alike.
    fn hash<H: Hasher>(&self, state: &mut H) {
        let normalized = self.normalized();
        normalized.mantissa.hash(state);
        normalized.scale.hash(state);
    }
}

impl fmt::Display for Decimal {
    /// Plain notation with a decimal point and every stored place
    /// (`-12.50`); the UI formats numbers for the user's locale itself.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.mantissa.unsigned_abs().to_string();
        let sign = if self.mantissa < 0 { "-" } else { "" };
        let scale = usize::from(self.scale);
        if scale == 0 {
            return write!(f, "{sign}{digits}");
        }
        let padded = format!("{digits:0>width$}", width = scale + 1);
        let (whole, fraction) = padded.split_at(padded.len() - scale);
        write!(f, "{sign}{whole}.{fraction}")
    }
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Decimal {
    type Err = DecimalError;

    /// Plain notation: an optional `-`, digits, and optionally `.` and
    /// more digits (`-12.50`, `0.412345`). No grouping, exponent or `+`;
    /// locale-aware input parsing belongs to the UI.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (negative, unsigned) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let all_digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if whole.is_empty()
            || !all_digits(whole)
            || !all_digits(fraction)
            || (unsigned.contains('.') && fraction.is_empty())
        {
            return Err(DecimalError::Invalid);
        }
        if fraction.len() > usize::from(MAX_DECIMAL_SCALE) {
            return Err(DecimalError::Inexact);
        }
        let mut mantissa: i128 = 0;
        for digit in whole.bytes().chain(fraction.bytes()) {
            mantissa = mantissa
                .checked_mul(10)
                .and_then(|m| m.checked_add(i128::from(digit - b'0')))
                .ok_or(DecimalError::OutOfRange)?;
        }
        if negative {
            mantissa = -mantissa;
        }
        let scale = fraction.len() as u8;
        let mantissa = i64::try_from(mantissa).map_err(|_| DecimalError::OutOfRange)?;
        Decimal::new(mantissa, scale)
    }
}

/// What a [`Quantity`] counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuantityKind {
    /// Pieces (shares, fund units).
    Units,
    /// A nominal amount in this currency, as bonds are held.
    FaceAmount(Currency),
}

/// How much of a security: a number of units or a nominal amount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Quantity {
    pub kind: QuantityKind,
    pub value: Decimal,
}

/// What a [`SecurityPrice`] is per.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PriceUnit {
    /// Per unit, in this currency.
    PerUnit(Currency),
    /// In percent of the nominal amount (bonds).
    PercentOfFace,
}

/// The price of a security.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SecurityPrice {
    pub value: Decimal,
    pub unit: PriceUnit,
}

impl SecurityPrice {
    /// Whether this price can value a quantity of `kind`: a price per unit
    /// a number of units, a percent price a nominal amount.
    pub fn fits(&self, kind: QuantityKind) -> bool {
        matches!(
            (self.unit, kind),
            (PriceUnit::PerUnit(_), QuantityKind::Units) | (PriceUnit::PercentOfFace, QuantityKind::FaceAmount(_))
        )
    }
}

impl Quantity {
    /// The value of this quantity at `price` in `currency`, rounded half
    /// away from zero to the currency's minor unit: units × price per unit
    /// in `currency`, or a nominal amount in `currency` × percent / 100.
    /// `None` when the price isn't in `currency` (nothing is ever
    /// converted) or doesn't fit the quantity; an error only if the value
    /// doesn't fit an amount of money.
    pub fn value_at(&self, price: &SecurityPrice, currency: Currency) -> Result<Option<Money>, MoneyError> {
        let percent = match (self.kind, price.unit) {
            (QuantityKind::Units, PriceUnit::PerUnit(c)) if c == currency => false,
            (QuantityKind::FaceAmount(c), PriceUnit::PercentOfFace) if c == currency => true,
            _ => return Ok(None),
        };
        // |mantissa| < 2^63 each, so the product is below 2^126.
        let product = i128::from(self.value.mantissa) * i128::from(price.value.mantissa);
        // At most 18 + 18 + 2 = 38 places: 10^38 fits an i128.
        let places = u32::from(self.value.scale) + u32::from(price.value.scale) + if percent { 2 } else { 0 };
        let exponent = currency.exponent();
        let minor = if places >= exponent {
            let divisor = power_of_ten(places - exponent).ok_or(MoneyError::Overflow)?;
            divide_rounding_half_away(product, divisor)
        } else {
            let factor = power_of_ten(exponent - places).ok_or(MoneyError::Overflow)?;
            product.checked_mul(factor).ok_or(MoneyError::Overflow)?
        };
        Money::from_minor_i128(minor, currency).map(Some)
    }
}

/// An International Securities Identification Number (ISO 6166): two
/// letters, nine letters or digits, and a check digit, which is verified.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Isin(String);

/// A text that is no valid [`Isin`] or [`Wkn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidIdentifier;

impl fmt::Display for InvalidIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a valid security identifier")
    }
}

impl std::error::Error for InvalidIdentifier {}

/// `text` without spaces, in upper case: the form identifiers are typed
/// and printed in varies.
fn compact_upper(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect()
}

impl Isin {
    pub const LEN: usize = 12;

    /// Accepts exactly the stored form: 12 upper-case letters and digits
    /// with a correct check digit.
    pub fn new(text: &str) -> Result<Isin, InvalidIdentifier> {
        let bytes = text.as_bytes();
        let valid = bytes.len() == Self::LEN
            && bytes[..2].iter().all(u8::is_ascii_uppercase)
            && bytes[2..11].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && bytes[11].is_ascii_digit()
            && isin_check_digit_holds(bytes);
        if valid {
            Ok(Isin(text.to_string()))
        } else {
            Err(InvalidIdentifier)
        }
    }

    /// Like [`Self::new`], but ignores spaces and letter case (user input,
    /// bank data).
    pub fn parse(text: &str) -> Result<Isin, InvalidIdentifier> {
        Isin::new(&compact_upper(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The Luhn check over the ISIN's digits, letters counting as 10 to 35.
fn isin_check_digit_holds(bytes: &[u8]) -> bool {
    let mut digits = Vec::with_capacity(2 * bytes.len());
    for &b in bytes {
        match b {
            b'0'..=b'9' => digits.push(b - b'0'),
            b'A'..=b'Z' => {
                let value = b - b'A' + 10;
                digits.extend([value / 10, value % 10]);
            }
            _ => return false,
        }
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(position, &digit)| {
            let digit = u32::from(digit);
            if position % 2 == 1 {
                let doubled = digit * 2;
                doubled / 10 + doubled % 10
            } else {
                digit
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

impl TryFrom<String> for Isin {
    type Error = InvalidIdentifier;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Isin::new(&text)
    }
}

impl From<Isin> for String {
    fn from(isin: Isin) -> Self {
        isin.0
    }
}

impl fmt::Display for Isin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A German securities identification number ("Wertpapierkennnummer"):
/// six upper-case letters or digits. It has no check digit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Wkn(String);

impl Wkn {
    pub const LEN: usize = 6;

    /// Accepts exactly the stored form: six upper-case letters and digits.
    pub fn new(text: &str) -> Result<Wkn, InvalidIdentifier> {
        let bytes = text.as_bytes();
        if bytes.len() == Self::LEN && bytes.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            Ok(Wkn(text.to_string()))
        } else {
            Err(InvalidIdentifier)
        }
    }

    /// Like [`Self::new`], but ignores spaces and letter case.
    pub fn parse(text: &str) -> Result<Wkn, InvalidIdentifier> {
        Wkn::new(&compact_upper(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Wkn {
    type Error = InvalidIdentifier;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Wkn::new(&text)
    }
}

impl From<Wkn> for String {
    fn from(wkn: Wkn) -> Self {
        wkn.0
    }
}

impl fmt::Display for Wkn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    #[test]
    fn equality_ordering_and_hashing_are_numeric() {
        use std::collections::hash_map::DefaultHasher;
        let hash = |d: Decimal| {
            let mut hasher = DefaultHasher::new();
            d.hash(&mut hasher);
            hasher.finish()
        };
        assert_eq!(dec("12.5"), dec("12.50"));
        assert_eq!(hash(dec("12.5")), hash(dec("12.500")));
        assert_eq!(dec("0"), dec("-0.000"));
        assert!(dec("12.49") < dec("12.5"));
        assert!(dec("-1") < dec("-0.999999999999999999"));
        assert_eq!(dec("12.50").scale(), 2, "the scale it was made with is kept");
    }

    #[test]
    fn construction_refuses_a_scale_above_18_and_the_smallest_mantissa() {
        assert_eq!(Decimal::new(1, 19), Err(DecimalError::Inexact));
        assert_eq!(Decimal::new(i64::MIN, 0), Err(DecimalError::OutOfRange));
        assert!(Decimal::new(i64::MAX, 18).is_ok());
        assert!(Decimal::new(-i64::MAX, 0).is_ok());
    }

    #[test]
    fn addition_aligns_scales() {
        assert_eq!(dec("0.412345").checked_add(dec("0.398765")).unwrap(), dec("0.81111"));
        assert_eq!(dec("1.5").checked_sub(dec("2.25")).unwrap(), dec("-0.75"));
        assert_eq!(dec("1").checked_add(dec("0.000000000000000001")).unwrap().scale(), 18);
        // 19 significant digits don't fit an i64 mantissa.
        assert_eq!(dec("100").checked_add(dec("0.000000000000000001")), Err(DecimalError::OutOfRange));
    }

    #[test]
    fn overflow_is_an_error_never_a_wrap_or_i64_min() {
        let max = Decimal::new(i64::MAX, 0).unwrap();
        assert_eq!(max.checked_add(dec("1")), Err(DecimalError::OutOfRange));
        assert_eq!((-max).checked_sub(dec("1")), Err(DecimalError::OutOfRange), "would be i64::MIN");
        assert_eq!(Decimal::new(i64::MAX, 18).unwrap().checked_add(dec("1")), Err(DecimalError::OutOfRange));
    }

    #[test]
    fn a_wide_result_drops_trailing_zeros_to_fit() {
        // 10^18 × 10 at scale 1 is 10^18: fits once the zero is dropped.
        let big = Decimal::new(1_000_000_000_000_000_000, 0).unwrap();
        assert_eq!(big.checked_add(dec("0.0")).unwrap(), big);
        assert_eq!(dec("0.5").checked_add(dec("0.5")).unwrap(), dec("1"));
    }

    #[test]
    fn negation_never_overflows() {
        let max = Decimal::new(i64::MAX, 3).unwrap();
        assert_eq!((-max).mantissa(), -i64::MAX);
        assert_eq!(-(-max), max);
    }

    #[test]
    fn ratios_are_exact_or_refused() {
        assert_eq!(dec("10").checked_mul_ratio(4, 1).unwrap(), dec("40"));
        assert_eq!(dec("3").checked_mul_ratio(1, 4).unwrap(), dec("0.75"));
        assert_eq!(dec("1").checked_mul_ratio(1, 3), Err(DecimalError::Inexact));
        assert_eq!(dec("3").checked_mul_ratio(1, 3).unwrap(), dec("1"));
        assert_eq!(dec("1").checked_mul_ratio(1, 0), Err(DecimalError::Inexact));
        assert_eq!(Decimal::new(i64::MAX, 0).unwrap().checked_mul_ratio(2, 1), Err(DecimalError::OutOfRange));
        assert_eq!(
            Decimal::new(1, 18).unwrap().checked_mul_ratio(1, 2),
            Err(DecimalError::Inexact),
            "would need 19 places"
        );
    }

    #[test]
    fn display_and_parse_round_trip() {
        for text in ["0", "-12.50", "0.412345", "123456789", "-0.000000000000000001", "9223372036854775807"] {
            assert_eq!(dec(text).to_string(), text);
        }
        assert_eq!(Decimal::new(-5, 3).unwrap().to_string(), "-0.005");
    }

    #[test]
    fn parsing_refuses_anything_but_plain_notation() {
        for text in ["", "-", ".5", "5.", "1,5", "+1", "1e3", "1.2.3", " 1", "1_000", "١"] {
            assert_eq!(text.parse::<Decimal>(), Err(DecimalError::Invalid), "{text:?}");
        }
        assert_eq!("0.0000000000000000001".parse::<Decimal>(), Err(DecimalError::Inexact));
        assert_eq!("9223372036854775808".parse::<Decimal>(), Err(DecimalError::OutOfRange));
        assert_eq!("-9223372036854775808".parse::<Decimal>(), Err(DecimalError::OutOfRange), "i64::MIN");
    }

    #[test]
    fn units_are_valued_at_a_price_per_unit_rounding_half_away_from_zero() {
        let units = |text| Quantity { kind: QuantityKind::Units, value: dec(text) };
        let per_unit = |text| SecurityPrice { value: dec(text), unit: PriceUnit::PerUnit(Currency::EUR) };
        assert_eq!(units("3").value_at(&per_unit("125.40"), Currency::EUR), Ok(Some(eur(37_620))));
        // 0.311110 × 50.005 = 15.55705555 → 15.56
        assert_eq!(units("0.311110").value_at(&per_unit("50.005"), Currency::EUR), Ok(Some(eur(1_556))));
        // Exactly half a cent rounds away from zero, either sign.
        assert_eq!(units("1").value_at(&per_unit("0.005"), Currency::EUR), Ok(Some(eur(1))));
        assert_eq!(units("-1").value_at(&per_unit("0.005"), Currency::EUR), Ok(Some(eur(-1))));
        assert_eq!(units("1").value_at(&per_unit("0.0049999"), Currency::EUR), Ok(Some(eur(0))));
    }

    #[test]
    fn a_nominal_amount_is_valued_at_a_percent_price() {
        let face = Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec("10000") };
        let percent = SecurityPrice { value: dec("98.765"), unit: PriceUnit::PercentOfFace };
        assert_eq!(face.value_at(&percent, Currency::EUR), Ok(Some(eur(987_650))));
    }

    #[test]
    fn nothing_is_converted_or_mixed() {
        let usd = Currency::new("USD").unwrap();
        let units = Quantity { kind: QuantityKind::Units, value: dec("2") };
        let in_usd = SecurityPrice { value: dec("10"), unit: PriceUnit::PerUnit(usd) };
        let percent = SecurityPrice { value: dec("100"), unit: PriceUnit::PercentOfFace };
        let face_usd = Quantity { kind: QuantityKind::FaceAmount(usd), value: dec("100") };
        assert_eq!(units.value_at(&in_usd, Currency::EUR), Ok(None));
        assert_eq!(units.value_at(&percent, Currency::EUR), Ok(None));
        assert_eq!(face_usd.value_at(&percent, Currency::EUR), Ok(None));
        assert!(!in_usd.fits(QuantityKind::FaceAmount(usd)));
        assert!(percent.fits(QuantityKind::FaceAmount(usd)));
    }

    #[test]
    fn a_value_out_of_range_is_an_error() {
        let max = Decimal::new(i64::MAX, 0).unwrap();
        let units = Quantity { kind: QuantityKind::Units, value: max };
        let price = SecurityPrice { value: max, unit: PriceUnit::PerUnit(Currency::EUR) };
        assert_eq!(units.value_at(&price, Currency::EUR), Err(MoneyError::Overflow));
        // The widest scales still compute (10^38 divisor) without overflow.
        let tiny = Decimal::new(i64::MAX, 18).unwrap();
        let units = Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: tiny };
        let price = SecurityPrice { value: tiny, unit: PriceUnit::PercentOfFace };
        assert_eq!(units.value_at(&price, Currency::EUR), Ok(Some(eur(85))));
    }

    #[test]
    fn isin_check_digits_are_verified() {
        for valid in ["DE0005140008", "US0378331005", "IE00B4L5Y983", "LU0274208692", "DE000A1EWWW0"] {
            assert_eq!(Isin::new(valid).unwrap().as_str(), valid);
        }
        for invalid in ["DE0005140009", "US0378331004", "IE00B4L5Y98", "IE00B4L5Y9833", "de0005140008", "0E0005140008"]
        {
            assert_eq!(Isin::new(invalid), Err(InvalidIdentifier), "{invalid}");
        }
        assert_eq!(Isin::parse(" de 0005 1400 08 ").unwrap().as_str(), "DE0005140008");
    }

    #[test]
    fn a_wkn_is_six_letters_or_digits() {
        assert_eq!(Wkn::new("A1EWWW").unwrap().as_str(), "A1EWWW");
        assert_eq!(Wkn::parse(" 514000 ").unwrap().as_str(), "514000");
        for invalid in ["", "A1EWW", "A1EWWWW", "a1ewww", "A1-WWW", "ÄBCDEF"] {
            assert_eq!(Wkn::new(invalid), Err(InvalidIdentifier), "{invalid}");
        }
    }

    #[test]
    fn serde_round_trips_and_refuses_invalid_stored_values() {
        let quantity = Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: dec("-0.125") };
        let price = SecurityPrice { value: dec("99.5"), unit: PriceUnit::PerUnit(Currency::EUR) };
        let isin = Isin::new("DE0005140008").unwrap();
        let wkn = Wkn::new("514000").unwrap();
        let encoded = postcard::to_allocvec(&(quantity, price, isin.clone(), wkn.clone())).unwrap();
        let decoded: (Quantity, SecurityPrice, Isin, Wkn) = postcard::from_bytes(&encoded).unwrap();
        assert_eq!(decoded, (quantity, price, isin, wkn));
        assert_eq!(decoded.0.value.scale(), 3, "the scale survives");

        let bad_scale = postcard::to_allocvec(&(1i64, 19u8)).unwrap();
        assert!(postcard::from_bytes::<Decimal>(&bad_scale).is_err());
        let min = postcard::to_allocvec(&(i64::MIN, 0u8)).unwrap();
        assert!(postcard::from_bytes::<Decimal>(&min).is_err());
        let bad_isin = postcard::to_allocvec("DE0005140009").unwrap();
        assert!(postcard::from_bytes::<Isin>(&bad_isin).is_err());
        let bad_wkn = postcard::to_allocvec("51400").unwrap();
        assert!(postcard::from_bytes::<Wkn>(&bad_wkn).is_err());
    }

    #[test]
    fn decimals_keep_their_encoding() {
        assert_eq!(postcard::to_allocvec(&dec("-12.50")).unwrap(), postcard::to_allocvec(&(-1250i64, 2u8)).unwrap());
    }
}
