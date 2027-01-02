/* values.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The values in a table's cells: dates, amounts, currencies, IBANs and
//! BICs, each read in one fixed format.
//!
//! Every reader is total and bounded: it takes a cell (at most a few KiB of
//! plain text), looks at each character a bounded number of times, never
//! panics and never rounds. What isn't exactly a value of the format is
//! `None`, so a wrong format shows as unreadable cells, never as other
//! values.

use kontofux_model::import_profile::{DateFormat, DateSeparator, NumberFormat};
use kontofux_model::money::{DecimalParts, ExtraZeros};
use kontofux_model::sepa;
use kontofux_model::{Currency, Date, Money};

/// Space characters that may stand between a number and its currency, or
/// group a number's digits.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}' | '\u{2009}')
}

fn trim_spaces(text: &str) -> &str {
    text.trim_matches(|c: char| is_space(c) || c.is_whitespace())
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// `text` as a date in `format`. A two-digit year is the one in the hundred
/// years from 79 years before `today` to 20 years after it, so `26` is 2026
/// and `98` is 1998 in 2026.
pub fn parse_date(text: &str, format: DateFormat, today: Date) -> Option<Date> {
    let text = trim_spaces(text);
    let (separator, order, short_year) = match format {
        DateFormat::IsoTimestamp => return iso_timestamp(text),
        DateFormat::DayMonthYear(s) => (s, Order::Dmy, false),
        DateFormat::DayMonthShortYear(s) => (s, Order::Dmy, true),
        DateFormat::MonthDayYear(s) => (s, Order::Mdy, false),
        DateFormat::MonthDayShortYear(s) => (s, Order::Mdy, true),
        DateFormat::YearMonthDay(s) => (s, Order::Ymd, false),
    };
    let mut parts = text.split(separator_char(separator));
    let (a, b, c) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (year, month, day) = match order {
        Order::Dmy => (c, b, a),
        Order::Mdy => (c, a, b),
        Order::Ymd => (a, b, c),
    };
    let year_len = if short_year { 2 } else { 4 };
    if year.len() != year_len || !(1..=2).contains(&month.len()) || !(1..=2).contains(&day.len()) {
        return None;
    }
    let mut year = digits(year)?;
    if short_year {
        let earliest = today.year() - 79;
        year = earliest + (year - earliest).rem_euclid(100);
    }
    Date::new(year, u32::try_from(digits(month)?).ok()?, u32::try_from(digits(day)?).ok()?)
}

#[derive(Clone, Copy)]
enum Order {
    Dmy,
    Mdy,
    Ymd,
}

pub(crate) fn separator_char(separator: DateSeparator) -> char {
    match separator {
        DateSeparator::Dot => '.',
        DateSeparator::Dash => '-',
        DateSeparator::Slash => '/',
    }
}

/// ASCII digits only (at most four, so no overflow) as a number.
fn digits(text: &str) -> Option<i32> {
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `2026-12-31T10:15`, with seconds, a fraction and an offset (`Z`,
/// `+01:00`, `+0100`) optional, and a space instead of the `T`: its date.
fn iso_timestamp(text: &str) -> Option<Date> {
    let date = Date::parse_iso(text.get(..10)?)?;
    let rest = text.get(10..)?;
    let time = rest.strip_prefix(['T', ' '])?;
    let time = time.strip_suffix('Z').unwrap_or(time);
    // The offset: a sign after the time's first part.
    let (time, offset) = match time.char_indices().skip(5).find(|&(_, c)| c == '+' || c == '-') {
        Some((at, _)) => (&time[..at], Some(&time[at + 1..])),
        None => (time, None),
    };
    let (clock, fraction) = time.split_once('.').unwrap_or((time, "0"));
    if fraction.is_empty() || fraction.len() > 9 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let fields: Vec<&str> = clock.split(':').collect();
    let limits: &[i32] = match fields.len() {
        2 => &[23, 59],
        3 => &[23, 59, 60],
        _ => return None,
    };
    let in_range = |field: &&str, limit: &i32| field.len() == 2 && digits(field).is_some_and(|v| v <= *limit);
    if !fields.iter().zip(limits).all(|(field, limit)| in_range(field, limit)) {
        return None;
    }
    if let Some(offset) = offset {
        let (hours, minutes) = match offset.split_once(':') {
            Some(parts) => parts,
            // Four bytes may be less than four characters.
            None if offset.len() == 4 => offset.split_at_checked(2)?,
            None => (offset, "00"),
        };
        if !(in_range(&hours, &23) && in_range(&minutes, &59)) {
            return None;
        }
    }
    Some(date)
}

/// Every date format, for detection.
pub(crate) fn date_formats() -> impl Iterator<Item = DateFormat> {
    let separators = [DateSeparator::Dot, DateSeparator::Dash, DateSeparator::Slash];
    std::iter::once(DateFormat::IsoTimestamp).chain(separators.into_iter().flat_map(|s| {
        [
            DateFormat::DayMonthYear(s),
            DateFormat::DayMonthShortYear(s),
            DateFormat::MonthDayYear(s),
            DateFormat::MonthDayShortYear(s),
            DateFormat::YearMonthDay(s),
        ]
    }))
}

// ---------------------------------------------------------------------------
// Amounts
// ---------------------------------------------------------------------------

/// An amount as a cell writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellAmount {
    /// With the sign the text gives (a leading or trailing `-`, or
    /// parentheses); a Soll/Haben letter doesn't change it.
    pub money: Money,
    /// The currency the text names with a symbol or code, if it names one.
    pub currency: Option<Currency>,
    /// A trailing `S` (Soll) or `H` (Haben).
    pub soll_haben: Option<SollHaben>,
    /// Whether the text has a sign of its own (`+`, `-`, parentheses).
    pub signed: bool,
}

impl CellAmount {
    /// Whether the text's sign and its Soll/Haben letter contradict each
    /// other: `-12,50 H`, `+12,50 S` (`-12,50 S` only says it twice).
    pub fn signs_conflict(&self) -> bool {
        match self.soll_haben {
            Some(SollHaben::Haben) => self.money.is_negative(),
            Some(SollHaben::Soll) => self.signed && !self.money.is_negative() && !self.money.is_zero(),
            None => false,
        }
    }
}

/// The letter after an amount in a Soll/Haben notation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SollHaben {
    /// Money out.
    Soll,
    /// Money in.
    Haben,
}

/// `text` as an amount in `format`, in the currency it names or else in
/// `currency`. Allowed around the number: a sign before or after it (also
/// `−`), parentheses for a negative amount, a currency symbol (`€`, `$`,
/// `£`) or code before or after it, and a trailing `S` or `H`. Digits may be
/// grouped by threes with the other mark, spaces or apostrophes; decimals
/// beyond the currency's must be zeros.
pub fn parse_amount(text: &str, format: NumberFormat, currency: Currency) -> Option<CellAmount> {
    let mut rest = trim_spaces(text);
    let mut soll_haben = None;
    if let Some((before, letter)) = split_last_char(rest) {
        let mark = match letter {
            'S' | 's' => Some(SollHaben::Soll),
            'H' | 'h' => Some(SollHaben::Haben),
            _ => None,
        };
        // Only after a digit or a space: "EUR" and "CHF" end in letters.
        if mark.is_some() && before.ends_with(|c: char| c.is_ascii_digit() || is_space(c)) {
            soll_haben = mark;
            rest = trim_spaces(before);
        }
    }
    // A sign (or parentheses) and a currency, each at most once, in any
    // order around the number: "-12,50 €", "€ -12,50", "(12,50) €".
    let (mut negative, mut signed) = (false, false);
    let mut named = None;
    loop {
        if let Some(inner) = rest.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            if signed {
                return None;
            }
            (negative, signed, rest) = (true, true, trim_spaces(inner));
        } else if let Some((after, sign)) = take_sign_prefix(rest).or_else(|| take_sign_suffix(rest)) {
            if signed {
                return None;
            }
            (negative, signed, rest) = (sign, true, after);
        } else if let Some((after, found)) = take_currency_prefix(rest).or_else(|| take_currency_suffix(rest)) {
            if named.replace(found).is_some() {
                return None;
            }
            rest = after;
        } else {
            break;
        }
    }
    let (integer, fraction) = split_number(rest, format)?;
    let in_currency = named.unwrap_or(currency);
    let minor = DecimalParts::new(negative, &integer, fraction)
        .ok()?
        .to_minor(in_currency.exponent(), ExtraZeros::Accept)
        .ok()?;
    Some(CellAmount { money: Money::from_minor(minor, in_currency), currency: named, soll_haben, signed })
}

fn split_last_char(text: &str) -> Option<(&str, char)> {
    let c = text.chars().next_back()?;
    Some((&text[..text.len() - c.len_utf8()], c))
}

/// A sign at the start: (the rest, whether it is negative).
fn take_sign_prefix(text: &str) -> Option<(&str, bool)> {
    let c = text.chars().next()?;
    let negative = match c {
        '-' | '\u{2212}' => true,
        '+' => false,
        _ => return None,
    };
    Some((trim_spaces(&text[c.len_utf8()..]), negative))
}

fn take_sign_suffix(text: &str) -> Option<(&str, bool)> {
    let (before, c) = split_last_char(text)?;
    let negative = match c {
        '-' | '\u{2212}' => true,
        '+' => false,
        _ => return None,
    };
    Some((trim_spaces(before), negative))
}

fn take_currency_prefix(text: &str) -> Option<(&str, Currency)> {
    let c = text.chars().next()?;
    if let Some(currency) = symbol_currency(c) {
        return Some((trim_spaces(&text[c.len_utf8()..]), currency));
    }
    let code = text.get(..3)?;
    let after = &text[3..];
    // A code is a word of its own: "EUR 5", "EUR5", not "EURO".
    if after.starts_with(|c: char| c.is_alphabetic()) {
        return None;
    }
    Some((trim_spaces(after), currency_code(code)?))
}

fn take_currency_suffix(text: &str) -> Option<(&str, Currency)> {
    let (before, c) = split_last_char(text)?;
    if let Some(currency) = symbol_currency(c) {
        return Some((trim_spaces(before), currency));
    }
    let at = text.len().checked_sub(3)?;
    let (before, code) = (text.get(..at)?, text.get(at..)?);
    if before.ends_with(|c: char| c.is_alphabetic()) {
        return None;
    }
    Some((trim_spaces(before), currency_code(code)?))
}

fn symbol_currency(c: char) -> Option<Currency> {
    let code = match c {
        '€' => "EUR",
        '$' => "USD",
        '£' => "GBP",
        _ => return None,
    };
    Currency::new(code).ok()
}

/// Three ASCII letters, in either case, as a currency code.
fn currency_code(text: &str) -> Option<Currency> {
    if text.len() != 3 || !text.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    Currency::new(&text.to_ascii_uppercase()).ok()
}

/// The digits before and after the decimal mark of `text`, a number
/// without sign or currency in `format`. Grouping marks must group by
/// threes; none may follow the decimal mark.
fn split_number(text: &str, format: NumberFormat) -> Option<(String, &str)> {
    let decimal = match format {
        NumberFormat::DecimalComma => ',',
        NumberFormat::DecimalPoint => '.',
    };
    let (integer, fraction) = match text.split_once(decimal) {
        Some((integer, fraction)) => (integer, fraction),
        None => (text, ""),
    };
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let is_group_mark = |c: char| c != decimal && (c == '.' || c == ',' || c == '\'' || is_space(c));
    let mut groups = integer.split(is_group_mark);
    let first = groups.next()?;
    let mut digits = String::with_capacity(integer.len());
    if first.is_empty() && !integer.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) || first.len() > 19 {
        return None;
    }
    digits.push_str(first);
    let mut grouped = false;
    for group in groups {
        if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) || first.len() > 3 {
            return None;
        }
        grouped = true;
        digits.push_str(group);
    }
    // One kind of grouping mark only.
    if grouped {
        let mut marks = integer.chars().filter(|&c| is_group_mark(c));
        let mark = marks.next()?;
        if !marks.all(|c| c == mark) {
            return None;
        }
    }
    if digits.is_empty() && fraction.is_empty() {
        return None;
    }
    Some((digits, fraction))
}

/// Which formats `text` reads as an amount in: (decimal comma, decimal
/// point).
pub(crate) fn amount_formats(text: &str) -> (bool, bool) {
    let eur = Currency::EUR;
    (
        parse_amount(text, NumberFormat::DecimalComma, eur).is_some(),
        parse_amount(text, NumberFormat::DecimalPoint, eur).is_some(),
    )
}

// ---------------------------------------------------------------------------
// Currencies, IBANs, BICs
// ---------------------------------------------------------------------------

/// A cell that names a currency: its code (any case) or `€`, `$`, `£`.
pub fn parse_currency(text: &str) -> Option<Currency> {
    let text = trim_spaces(text);
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => symbol_currency(c),
        _ => currency_code(text),
    }
}

/// Codes common enough in bank files to recognise a currency column by.
const COMMON_CURRENCIES: [&str; 32] = [
    "EUR", "USD", "GBP", "CHF", "JPY", "CNY", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF", "RON", "BGN", "TRY", "AUD",
    "CAD", "NZD", "HKD", "SGD", "INR", "THB", "ZAR", "MXN", "BRL", "ILS", "AED", "KRW", "ISK", "IDR", "MYR", "PHP",
];

/// Whether `text` is a currency as currency columns write it: one of the
/// common codes or a symbol.
pub(crate) fn is_common_currency(text: &str) -> bool {
    parse_currency(text).is_some_and(|c| COMMON_CURRENCIES.contains(&c.as_str()))
}

/// `text` as an IBAN: in compact form, if it is one with valid check digits
/// (and the length of its country, for SEPA countries).
pub fn parse_iban(text: &str) -> Option<String> {
    let text = trim_spaces(text);
    if text.len() > 42 {
        return None;
    }
    sepa::validate_any_iban(text).ok()
}

/// The first IBAN in `text`, which may hold more (`DE89 3704 … / Girokonto`):
/// a word that starts with a country and check digits, read on over
/// single spaces (an IBAN printed in groups), of which a prefix is a valid
/// IBAN. Only the first 512 characters are searched.
pub fn find_iban(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().take(512).collect();
    let mut candidate = String::with_capacity(34);
    for start in 0..chars.len() {
        let word_start = start == 0 || !chars[start - 1].is_alphanumeric();
        let starts_iban = word_start
            && chars[start..].len() >= 15
            && chars[start].is_ascii_uppercase()
            && chars[start + 1].is_ascii_uppercase()
            && chars[start + 2].is_ascii_digit()
            && chars[start + 3].is_ascii_digit();
        if !starts_iban {
            continue;
        }
        candidate.clear();
        let mut previous_space = false;
        for &c in &chars[start..] {
            if c.is_ascii_alphanumeric() && candidate.len() < 34 {
                candidate.push(c);
                previous_space = false;
            } else if is_space(c) && !previous_space {
                previous_space = true;
            } else {
                break;
            }
        }
        for len in (15..=candidate.len()).rev() {
            if let Ok(iban) = sepa::validate_any_iban(&candidate[..len]) {
                return Some(iban);
            }
        }
    }
    None
}

/// Whether `text` is a BIC (8 or 11 characters).
pub fn is_bic(text: &str) -> bool {
    let text = trim_spaces(text);
    text.len() <= 11 && sepa::validate_bic(text).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_model::import_profile::DateSeparator::{Dash, Dot, Slash};

    const TODAY: Date = Date::new(2026, 12, 19).unwrap();

    fn date(text: &str, format: DateFormat) -> Option<(i32, u32, u32)> {
        parse_date(text, format, TODAY).map(|d| (d.year(), d.month(), d.day()))
    }

    #[test]
    fn dates_are_read_in_their_format_only() {
        use DateFormat::*;
        assert_eq!(date("31.12.2026", DayMonthYear(Dot)), Some((2026, 12, 31)));
        assert_eq!(date(" 1.2.2026 ", DayMonthYear(Dot)), Some((2026, 2, 1)));
        assert_eq!(date("31-12-2026", DayMonthYear(Dash)), Some((2026, 12, 31)));
        assert_eq!(date("12/31/2026", MonthDayYear(Slash)), Some((2026, 12, 31)));
        assert_eq!(date("2026-12-31", YearMonthDay(Dash)), Some((2026, 12, 31)));
        assert_eq!(date("2026/12/31", YearMonthDay(Slash)), Some((2026, 12, 31)));
        for (text, format) in [
            ("31.12.2026", DayMonthYear(Dash)),
            ("31.12.26", DayMonthYear(Dot)),
            ("31.12.2026", DayMonthShortYear(Dot)),
            ("12/31/2026", DayMonthYear(Slash)),
            ("31.13.2026", DayMonthYear(Dot)),
            ("29.02.2026", DayMonthYear(Dot)),
            ("31.12.2026.", DayMonthYear(Dot)),
            ("031.12.2026", DayMonthYear(Dot)),
            ("+1.12.2026", DayMonthYear(Dot)),
            ("31.12.20266", DayMonthYear(Dot)),
            ("", DayMonthYear(Dot)),
            ("2026-12-31", IsoTimestamp),
            ("2026-12-31T", IsoTimestamp),
        ] {
            assert_eq!(date(text, format), None, "{text} {format:?}");
        }
        assert_eq!(date("29.02.2028", DayMonthYear(Dot)), Some((2028, 2, 29)));
    }

    #[test]
    fn two_digit_years_fall_into_a_window_around_today() {
        let short = DateFormat::DayMonthShortYear(Dot);
        assert_eq!(date("31.12.26", short), Some((2026, 12, 31)));
        assert_eq!(date("01.01.46", short), Some((2046, 1, 1)), "20 years ahead");
        assert_eq!(date("01.01.47", short), Some((1947, 1, 1)));
        assert_eq!(date("01.01.00", short), Some((2000, 1, 1)));
        assert_eq!(date("12/31/98", DateFormat::MonthDayShortYear(Slash)), Some((1998, 12, 31)));
        // The window moves with today.
        let later = Date::new(2090, 1, 1).unwrap();
        assert_eq!(parse_date("01.01.05", short, later).map(|d| d.year()), Some(2105));
        assert_eq!(parse_date("01.01.11", short, later).map(|d| d.year()), Some(2011));
    }

    #[test]
    fn timestamps_give_their_date() {
        let iso = DateFormat::IsoTimestamp;
        for text in [
            "2026-12-31T10:15",
            "2026-12-31T10:15:00",
            "2026-12-31 10:15:59",
            "2026-12-31T23:59:60Z",
            "2026-12-31T10:15:00.123456+01:00",
            "2026-12-31T10:15:00-0500",
            "2026-12-31T10:15:00+01",
        ] {
            assert_eq!(date(text, iso), Some((2026, 12, 31)), "{text}");
        }
        for text in
            ["2026-12-31T24:00", "2026-12-31T10:60", "2026-12-31T10", "2026-12-31T10:15:00+25:00", "2026-12-31T1:15"]
        {
            assert_eq!(date(text, iso), None, "{text}");
        }
        // Offsets of four bytes that aren't four digits.
        for text in ["2026-12-31T10:15:00+\u{fffd}1", "2026-12-10 09:15-2€"] {
            assert_eq!(date(text, iso), None, "{text}");
        }
    }

    fn eur(text: &str, format: NumberFormat) -> Option<i64> {
        parse_amount(text, format, Currency::EUR).map(|a| a.money.minor())
    }

    #[test]
    fn german_and_english_numbers() {
        use NumberFormat::{DecimalComma as De, DecimalPoint as En};
        assert_eq!(eur("1.234,56", De), Some(123_456));
        assert_eq!(eur("-1.234,56", De), Some(-123_456));
        assert_eq!(eur("1,234.56", En), Some(123_456));
        assert_eq!(eur("1234.5", En), Some(123_450));
        assert_eq!(eur("1 234,56", De), Some(123_456));
        assert_eq!(eur("1'234.56", En), Some(123_456));
        assert_eq!(eur("1.234.567,00", De), Some(123_456_700));
        assert_eq!(eur(",5", De), Some(50));
        assert_eq!(eur("12,500", De), Some(1_250), "zeros beyond the cents");
        assert_eq!(eur("1.500", De), Some(150_000), "grouping");
        for (text, format) in [
            ("1,5", En),
            ("1.5", De),
            ("12.34,56", De),
            ("1.234,56", En),
            ("1.234.56", En),
            ("1,234.5,6", En),
            ("1.234 567,00", De),
            ("12,345", De),
            ("", De),
            ("-", De),
            ("abc", De),
            ("1e5", En),
            ("12,5x", De),
            ("1.2345,00", De),
            ("1234.567,00", De),
            ("1234,567.00", En),
            ("99999999999999999999", En),
        ] {
            assert_eq!(eur(text, format), None, "{text}");
        }
    }

    #[test]
    fn signs_currencies_and_soll_haben_around_the_number() {
        use NumberFormat::{DecimalComma as De, DecimalPoint as En};
        assert_eq!(eur("12,50-", De), Some(-1_250));
        assert_eq!(eur("+12,50", De), Some(1_250));
        assert_eq!(eur("\u{2212}12,50", De), Some(-1_250));
        assert_eq!(eur("(12.50)", En), Some(-1_250));
        assert_eq!(eur("-12,50 €", De), Some(-1_250));
        assert_eq!(eur("€ -12,50", De), Some(-1_250));
        assert_eq!(eur("-€12.50", En), Some(-1_250));
        assert_eq!(eur("12,50\u{a0}EUR", De), Some(1_250));
        assert_eq!(eur("--12,50", De), None);
        assert_eq!(eur("-12,50-", De), None);
        assert_eq!(eur("€12,50 EUR", De), None, "two currencies");
        assert_eq!(eur("12,50 EURO", De), None);

        let dollars = parse_amount("$1,234.50", En, Currency::EUR).unwrap();
        assert_eq!(dollars.currency, Currency::new("USD").ok());
        assert_eq!(dollars.money, Money::from_minor(123_450, Currency::new("USD").unwrap()));
        let yen = parse_amount("1500 JPY", En, Currency::EUR).unwrap();
        assert_eq!(yen.money.minor(), 1500, "in the named currency's minor units");
        assert_eq!(parse_amount("12,345 JPY", En, Currency::EUR).map(|a| a.money.minor()), Some(12_345));

        let soll = parse_amount("12,50 S", De, Currency::EUR).unwrap();
        assert_eq!((soll.money.minor(), soll.soll_haben), (1_250, Some(SollHaben::Soll)));
        let haben = parse_amount("1.000,00H", De, Currency::EUR).unwrap();
        assert_eq!((haben.money.minor(), haben.soll_haben), (100_000, Some(SollHaben::Haben)));
        assert_eq!(parse_amount("12 CHF", De, Currency::EUR).unwrap().soll_haben, None);
        let conflict = |text: &str| parse_amount(text, De, Currency::EUR).unwrap().signs_conflict();
        assert!(conflict("-12,50 H") && conflict("+12,50 S") && conflict("(12,50) H"));
        assert!(!conflict("-12,50 S") && !conflict("12,50 S") && !conflict("+12,50 H") && !conflict("12,50"));
        // A code that ends in S or H is no Soll/Haben letter.
        let shekel = parse_amount("12,50 ILS", De, Currency::EUR).unwrap();
        assert_eq!((shekel.currency, shekel.soll_haben), (Currency::new("ILS").ok(), None));
        assert_eq!(parse_amount("12,00", De, Currency::EUR).unwrap().soll_haben, None);
    }

    #[test]
    fn currencies_ibans_and_bics() {
        assert_eq!(parse_currency(" eur "), Currency::new("EUR").ok());
        assert_eq!(parse_currency("€"), Currency::new("EUR").ok());
        assert_eq!(parse_currency("EURO"), None);
        assert!(is_common_currency("USD") && !is_common_currency("XYZ") && !is_common_currency("Soll"));

        assert_eq!(parse_iban("DE89 3704 0044 0532 0130 00").as_deref(), Some("DE89370400440532013000"));
        assert_eq!(parse_iban("DE89 3704 0044 0532 0130 01"), None, "check digits");
        assert_eq!(find_iban("DE89370400440532013000 / Girokonto").as_deref(), Some("DE89370400440532013000"));
        assert_eq!(find_iban("IBAN: DE89 3704 0044 0532 0130 00 Girokonto").as_deref(), Some("DE89370400440532013000"));
        assert_eq!(find_iban("GB29NWBK60161331926819").as_deref(), Some("GB29NWBK60161331926819"));
        assert_eq!(find_iban("IBAN DE89 3704 0044 0532 0130 00").as_deref(), Some("DE89370400440532013000"));
        assert_eq!(find_iban("Konto 0532013000"), None);
        assert_eq!(find_iban("XDE89370400440532013000"), None, "inside a word");
        assert!(is_bic("COBADEFFXXX") && is_bic("COBADEFF") && !is_bic("COBADE") && !is_bic("Betrag"));
    }
}
