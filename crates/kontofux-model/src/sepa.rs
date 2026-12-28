/* sepa.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The rules a SEPA credit transfer or standing order must follow before
//! Kontofux hands it to a bank: IBAN and BIC syntax (with the IBAN's
//! mod-97 check digits), the SEPA character sets, field lengths, amount
//! bounds and execution dates.
//!
//! Everything here is pure and works on plain values, so the UI can check
//! input as it is typed and the bank service can check the same rules
//! again (fail closed) before anything is sent. The bank's own limits
//! (purpose lines, setup times, allowed execution days) are checked by the
//! banking backend on top of these.

use crate::date::Date;
use crate::money::{Currency, Money};
use crate::payment::{StandingOrderPeriod, StandingOrderSchedule};

/// Longest payee name a SEPA credit transfer carries (pain.001 `Nm`).
pub const MAX_NAME_LEN: usize = 70;
/// Longest unstructured remittance information (pain.001 `Ustrd`).
pub const MAX_PURPOSE_LEN: usize = 140;
/// Longest end-to-end reference (pain.001 `EndToEndId`).
pub const MAX_END_TO_END_LEN: usize = 35;
/// The largest amount the SEPA credit transfer scheme allows:
/// 999 999 999.99 EUR, in cents.
pub const MAX_AMOUNT_MINOR: i64 = 99_999_999_999;
/// How far ahead a dated transfer or the first execution of a standing
/// order may be scheduled. Banks usually allow less; their own limit is
/// checked by the backend.
pub const MAX_SCHEDULE_DAYS: i64 = 365;
/// FinTS's "last day of the month" for a monthly standing order's
/// execution day ("Ultimo").
pub const LAST_DAY_OF_MONTH: u8 = 99;
/// FinTS's "second-to-last day of the month" ("Ultimo-1").
pub const SECOND_TO_LAST_DAY_OF_MONTH: u8 = 98;
/// FinTS's "third-to-last day of the month" ("Ultimo-2").
pub const THIRD_TO_LAST_DAY_OF_MONTH: u8 = 97;
/// How far ahead a standing order's last execution may lie.
pub const MAX_STANDING_ORDER_YEARS: i64 = 50;
/// The end-to-end reference that means "none given"; reserved.
pub const NOT_PROVIDED: &str = "NOTPROVIDED";

/// Which characters a SEPA text field may contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SepaCharset {
    /// The EPC's basic Latin set every SEPA bank must accept: `a-z A-Z
    /// 0-9 / - ? : ( ) . , ' +` and space. References are restricted to it.
    Basic,
    /// The set German banks accept (Deutsche Kreditwirtschaft, DFÜ
    /// agreement annex 3): the basic set plus `Ä Ö Ü ä ö ü ß & * $ %`.
    German,
}

impl SepaCharset {
    pub fn allows(self, c: char) -> bool {
        let basic = c.is_ascii_alphanumeric() || "/-?:().,'+ ".contains(c);
        match self {
            Self::Basic => basic,
            Self::German => basic || "ÄÖÜäöüß&*$%".contains(c),
        }
    }

    /// The first character of `text` outside this set.
    pub fn first_invalid(self, text: &str) -> Option<char> {
        text.chars().find(|&c| !self.allows(c))
    }
}

/// Why an IBAN was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IbanError {
    Empty,
    /// Something other than letters and digits (spaces are allowed and
    /// ignored), or digits where the country code belongs.
    InvalidCharacters,
    /// Not an IBAN of a SEPA country.
    NotSepaCountry,
    /// The length doesn't match the country's IBAN length.
    WrongLength {
        expected: usize,
    },
    /// The check digits don't match (a typo).
    Checksum,
}

/// Why a BIC was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BicError {
    /// Not 8 or 11 characters of the form `AAAA BB CC (DDD)`.
    Malformed,
}

/// IBAN lengths of the countries and territories in the SEPA schemes'
/// geographical scope with their own IBAN format (territories such as the
/// French overseas departments, Jersey or Åland use their parent
/// country's).
const SEPA_IBAN_LENGTHS: [(&str, usize); 42] = [
    ("AD", 24),
    ("AL", 28),
    ("AT", 20),
    ("BE", 16),
    ("BG", 22),
    ("CH", 21),
    ("CY", 28),
    ("CZ", 24),
    ("DE", 22),
    ("DK", 18),
    ("EE", 20),
    ("ES", 24),
    ("FI", 18),
    ("FR", 27),
    ("GB", 22),
    ("GI", 23),
    ("GR", 27),
    ("HR", 21),
    ("HU", 28),
    ("IE", 22),
    ("IS", 26),
    ("IT", 27),
    ("LI", 21),
    ("LT", 20),
    ("LU", 20),
    ("LV", 21),
    ("MC", 27),
    ("MD", 24),
    ("ME", 22),
    ("MK", 19),
    ("MT", 31),
    ("NL", 18),
    ("NO", 15),
    ("PL", 28),
    ("PT", 25),
    ("RO", 24),
    ("RS", 22),
    ("SE", 24),
    ("SI", 19),
    ("SK", 24),
    ("SM", 27),
    ("VA", 22),
];

/// The IBAN without spaces, in upper case (how it is stored and sent).
///
/// Only a pure case and spacing normalisation: ASCII letters are upper-cased
/// and spaces, tabs and no-break spaces (as pasted from documents) removed.
/// Anything else stays as it is and fails [`validate_iban`]'s character
/// check, so Unicode case mapping (`ſ` → `S`, `ﬁ` → `FI`) or other white
/// space can't turn text into an IBAN the user never saw.
pub fn normalize_iban(input: &str) -> String {
    input.chars().filter(|c| !matches!(c, ' ' | '\t' | '\u{a0}' | '\u{202f}')).map(|c| c.to_ascii_uppercase()).collect()
}

/// Checks an IBAN of a SEPA country and returns it normalized (see
/// [`normalize_iban`]).
pub fn validate_iban(input: &str) -> Result<String, IbanError> {
    check_iban(input, true)
}

/// Checks the IBAN of an account, which may also be one outside SEPA: as
/// [`validate_iban`], but for a country it doesn't know (a non-SEPA one)
/// only the characters and the check digits.
pub fn validate_any_iban(input: &str) -> Result<String, IbanError> {
    check_iban(input, false)
}

fn check_iban(input: &str, sepa_only: bool) -> Result<String, IbanError> {
    let iban = normalize_iban(input);
    if iban.is_empty() {
        return Err(IbanError::Empty);
    }
    let bytes = iban.as_bytes();
    if !bytes.iter().all(u8::is_ascii_alphanumeric)
        || bytes.len() < 4
        || !bytes[..2].iter().all(u8::is_ascii_uppercase)
        || !bytes[2..4].iter().all(u8::is_ascii_digit)
    {
        return Err(IbanError::InvalidCharacters);
    }
    let expected = SEPA_IBAN_LENGTHS.iter().find(|(country, _)| country.as_bytes() == &bytes[..2]).map(|(_, len)| *len);
    match expected {
        Some(expected) if bytes.len() != expected => return Err(IbanError::WrongLength { expected }),
        Some(_) => {}
        None if sepa_only => return Err(IbanError::NotSepaCountry),
        // ISO 13616 allows at most 34 characters.
        None if bytes.len() > 34 => return Err(IbanError::WrongLength { expected: 34 }),
        None => {}
    }
    if !has_valid_iban_check_digits(&iban) {
        return Err(IbanError::Checksum);
    }
    Ok(iban)
}

/// Whether `iban`, an IBAN of any country in its compact form (upper case,
/// no spaces), has valid check digits (ISO 13616: mod 97 of the rearranged
/// number is 1). Checks nothing else: not the country, not the length.
pub fn has_valid_iban_check_digits(iban: &str) -> bool {
    let bytes = iban.as_bytes();
    bytes.len() >= 4
        && bytes.iter().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        && mod97(bytes[4..].iter().chain(&bytes[..4]).copied()) == 1
}

/// The remainder modulo 97 of the number formed by `chars`, with letters
/// counting as 10 (A) to 35 (Z), as ISO 13616 defines it.
fn mod97(chars: impl Iterator<Item = u8>) -> u32 {
    chars.fold(0, |remainder, c| {
        if c.is_ascii_digit() {
            (remainder * 10 + u32::from(c - b'0')) % 97
        } else {
            (remainder * 100 + u32::from(c - b'A' + 10)) % 97
        }
    })
}

/// The IBAN in its printed form: groups of four characters.
pub fn format_iban(iban: &str) -> String {
    let compact = normalize_iban(iban);
    let mut out = String::with_capacity(compact.len() + compact.len() / 4);
    for (i, c) in compact.chars().enumerate() {
        if i > 0 && i % 4 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// The German bank code ("Bankleitzahl") inside a German IBAN, for looking
/// the bank up in a bank directory.
pub fn german_bank_code(iban: &str) -> Option<String> {
    let iban = validate_iban(iban).ok()?;
    iban.starts_with("DE").then(|| iban[4..12].to_owned())
}

/// Checks a BIC (ISO 9362) and returns it in upper case without spaces.
pub fn validate_bic(input: &str) -> Result<String, BicError> {
    let bic = normalize_iban(input);
    let bytes = bic.as_bytes();
    let well_formed = matches!(bytes.len(), 8 | 11)
        && bytes[..6].iter().all(u8::is_ascii_uppercase)
        && bytes[6..].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if well_formed {
        Ok(bic)
    } else {
        Err(BicError::Malformed)
    }
}

/// Why a text field was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextError {
    Empty,
    TooLong {
        max: usize,
    },
    /// A character outside the field's [`SepaCharset`].
    InvalidCharacter(char),
    /// A reference starting with `/` or containing `//`, or the reserved
    /// [`NOT_PROVIDED`].
    Reserved,
}

/// Checks a payee (or own) name: 1 to [`MAX_NAME_LEN`] characters of the
/// German SEPA set, not only spaces. Returns it trimmed.
pub fn validate_name(input: &str) -> Result<String, TextError> {
    sepa_text(input, MAX_NAME_LEN, SepaCharset::German)
}

/// Checks the remittance information: 1 to [`MAX_PURPOSE_LEN`] characters
/// of the German SEPA set. SEPA allows none, but German banks' software
/// requires one, and the payee needs it to assign the payment. Returns it
/// trimmed.
pub fn validate_purpose(input: &str) -> Result<String, TextError> {
    sepa_text(input, MAX_PURPOSE_LEN, SepaCharset::German)
}

/// Checks an end-to-end reference chosen by the user: 1 to
/// [`MAX_END_TO_END_LEN`] characters of the basic set without spaces, not
/// starting with `/`, without `//`, and not [`NOT_PROVIDED`].
pub fn validate_end_to_end_reference(input: &str) -> Result<String, TextError> {
    let reference = sepa_text(input, MAX_END_TO_END_LEN, SepaCharset::Basic)?;
    if let Some(space) = reference.chars().find(|c| *c == ' ') {
        return Err(TextError::InvalidCharacter(space));
    }
    if reference.starts_with('/') || reference.contains("//") || reference == NOT_PROVIDED {
        return Err(TextError::Reserved);
    }
    Ok(reference)
}

fn sepa_text(input: &str, max: usize, charset: SepaCharset) -> Result<String, TextError> {
    let text = input.trim();
    if text.is_empty() {
        return Err(TextError::Empty);
    }
    if let Some(c) = charset.first_invalid(text) {
        return Err(TextError::InvalidCharacter(c));
    }
    if text.chars().count() > max {
        return Err(TextError::TooLong { max });
    }
    Ok(text.to_owned())
}

/// Why an amount was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmountError {
    NotPositive,
    /// SEPA transfers are in euro.
    NotEuro,
    /// Above [`MAX_AMOUNT_MINOR`].
    TooLarge,
}

/// Checks the amount of a SEPA payment: euro, positive, at most
/// [`MAX_AMOUNT_MINOR`].
pub fn validate_amount(amount: Money) -> Result<Money, AmountError> {
    if amount.currency() != Currency::EUR {
        Err(AmountError::NotEuro)
    } else if amount.minor() <= 0 {
        Err(AmountError::NotPositive)
    } else if amount.minor() > MAX_AMOUNT_MINOR {
        Err(AmountError::TooLarge)
    } else {
        Ok(amount)
    }
}

/// Why a date was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateError {
    /// Today or earlier: scheduled payments start tomorrow at the earliest.
    NotInFuture,
    /// More than [`MAX_SCHEDULE_DAYS`] ahead.
    TooFarAhead,
    /// A standing order's last execution before its first.
    EndsBeforeStart,
    /// A standing order's last execution more than
    /// [`MAX_STANDING_ORDER_YEARS`] ahead.
    EndTooFarAhead,
    /// A new standing order's first execution not on its execution day
    /// (weekday, or day of the month).
    NotOnExecutionDay,
    /// A standing order's last execution not a day its schedule runs on
    /// (its execution day, every `cycle` weeks or months from the first).
    NotInSchedule,
}

/// Checks the execution date of a dated (scheduled) transfer: tomorrow at
/// the earliest, at most [`MAX_SCHEDULE_DAYS`] ahead.
pub fn validate_execution_date(date: Date, today: Date) -> Result<Date, DateError> {
    match today.days_until(date) {
        days if days < 1 => Err(DateError::NotInFuture),
        days if days > MAX_SCHEDULE_DAYS => Err(DateError::TooFarAhead),
        _ => Ok(date),
    }
}

/// Why a standing order's schedule was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleError {
    /// Weeks: 1 to 52; months: 1 to 12.
    Cycle,
    /// Weekly: 1 (Monday) to 7; monthly: 1 to 30, or 97 to 99 (see
    /// [`LAST_DAY_OF_MONTH`]).
    ExecutionDay,
    /// A new standing order needs its first execution date.
    MissingFirstExecution,
    FirstExecution(DateError),
    LastExecution(DateError),
}

/// Checks a standing order's schedule as FinTS defines it. `today` applies
/// to the first execution of a new standing order, which must also fall on
/// the execution day; changes to an existing one (`is_new == false`) keep
/// the bank's first execution date. The last execution, if any, lies after
/// today, not before the first and at most [`MAX_STANDING_ORDER_YEARS`]
/// ahead, and is one of the days the schedule runs on (FinTS: a date that
/// results from the schedule; see [`scheduled_date_near`]): its execution
/// day and, if the first execution is known, a whole number of cycles
/// after it.
pub fn validate_schedule(schedule: &StandingOrderSchedule, today: Date, is_new: bool) -> Result<(), ScheduleError> {
    let day = schedule.execution_day;
    let (cycles, days_ok) = match schedule.period {
        StandingOrderPeriod::Weekly => (1..=52, (1..=7).contains(&day)),
        StandingOrderPeriod::Monthly => (1..=12, (1..=30).contains(&day) || (97..=99).contains(&day)),
    };
    if !cycles.contains(&schedule.cycle) {
        return Err(ScheduleError::Cycle);
    }
    if !days_ok {
        return Err(ScheduleError::ExecutionDay);
    }
    match (schedule.first_execution, is_new) {
        (Some(first), true) => {
            validate_execution_date(first, today).map_err(ScheduleError::FirstExecution)?;
            if !is_execution_day(schedule.period, day, first) {
                return Err(ScheduleError::FirstExecution(DateError::NotOnExecutionDay));
            }
        }
        (None, true) => return Err(ScheduleError::MissingFirstExecution),
        (_, false) => {}
    }
    if let Some(last) = schedule.last_execution {
        if today.days_until(last) < 1 {
            return Err(ScheduleError::LastExecution(DateError::NotInFuture));
        }
        if schedule.first_execution.is_some_and(|first| last < first) {
            return Err(ScheduleError::LastExecution(DateError::EndsBeforeStart));
        }
        if today.days_until(last) > MAX_STANDING_ORDER_YEARS * 366 {
            return Err(ScheduleError::LastExecution(DateError::EndTooFarAhead));
        }
        if !runs_on(schedule.period, schedule.cycle, day, schedule.first_execution, last) {
            return Err(ScheduleError::LastExecution(DateError::NotInSchedule));
        }
    }
    Ok(())
}

/// The schedule's execution date nearest to `wanted` that isn't before
/// `first` (if known): the last one on or before `wanted` (so the order
/// doesn't run longer than wanted), else the first one after it. `None` for
/// a schedule that never runs (an invalid cycle or execution day). FinTS
/// requires a standing order's last execution to be such a date; the form
/// proposes it instead of refusing the date picked.
pub fn scheduled_date_near(
    period: StandingOrderPeriod,
    cycle: u8,
    execution_day: u8,
    first: Option<Date>,
    wanted: Date,
) -> Option<Date> {
    if cycle == 0 {
        return None;
    }
    // One cycle is at most 52 weeks or 12 months (+ one month's slack for
    // the month-end days).
    let span = match period {
        StandingOrderPeriod::Weekly => 7 * i64::from(cycle),
        StandingOrderPeriod::Monthly => 31 * (i64::from(cycle) + 1),
    };
    let fits =
        |date: &Date| first.is_none_or(|first| *date >= first) && runs_on(period, cycle, execution_day, first, *date);
    (0..=span)
        .map(|offset| wanted.add_days(-offset))
        .find(fits)
        .or_else(|| (1..=span).map(|offset| wanted.add_days(offset)).find(fits))
        .or_else(|| first.filter(|first| *first > wanted && fits(first)))
}

/// Whether a standing order runs on `date`: an execution day and, if the
/// first execution is known, a whole number of cycles after it.
fn runs_on(period: StandingOrderPeriod, cycle: u8, execution_day: u8, first: Option<Date>, date: Date) -> bool {
    if cycle == 0 || !is_execution_day(period, execution_day, date) {
        return false;
    }
    let Some(first) = first else { return true };
    let cycle = i64::from(cycle);
    match period {
        StandingOrderPeriod::Weekly => first.days_until(date).rem_euclid(7 * cycle) == 0,
        StandingOrderPeriod::Monthly => {
            let months = |date: Date| i64::from(date.year()) * 12 + i64::from(date.month());
            (months(date) - months(first)).rem_euclid(cycle) == 0
        }
    }
}

/// The days from `from` to `to`, both inclusive, on which a standing order
/// with `schedule` runs, oldest first. If the first execution isn't known, a
/// cycle of several weeks or months has none to count from: then every day it
/// may run on.
pub fn executions_between(
    schedule: &StandingOrderSchedule,
    from: Date,
    to: Date,
) -> impl Iterator<Item = Date> + use<> {
    let from = schedule.first_execution.map_or(from, |first| first.max(from));
    let to = schedule.last_execution.map_or(to, |last| last.min(to));
    rhythm_between(schedule, from, to)
}

/// As [`executions_between`], but also before the first and after the last
/// execution: banks may name the next one as the first, so the order can
/// have run before.
pub fn rhythm_between(schedule: &StandingOrderSchedule, from: Date, to: Date) -> impl Iterator<Item = Date> + use<> {
    let StandingOrderSchedule { period, cycle, execution_day, first_execution, .. } = *schedule;
    // Some banks name a first execution on another weekday (moved for a
    // holiday); weeks are counted from the one it was meant for.
    let first_execution = match period {
        StandingOrderPeriod::Weekly => {
            first_execution.and_then(|first| next_execution_date(period, execution_day, first))
        }
        StandingOrderPeriod::Monthly => first_execution,
    };
    // One day per week or month is a candidate: the first in `from`'s, then
    // step by step.
    let mut next = (0..7).map(|offset| from.add_days(offset)).find(|day| match period {
        StandingOrderPeriod::Weekly => is_execution_day(period, execution_day, *day),
        StandingOrderPeriod::Monthly => true,
    });
    std::iter::from_fn(move || {
        let day = next.filter(|day| *day <= to)?;
        next = match period {
            StandingOrderPeriod::Weekly => Some(day.add_days(7)),
            // The first of the next month.
            StandingOrderPeriod::Monthly => Some(day.add_days(i64::from(day.days_in_month() - day.day()) + 1)),
        }
        .filter(|next| *next > day);
        Some(match period {
            StandingOrderPeriod::Weekly => Some(day),
            StandingOrderPeriod::Monthly => (day.day()..=day.days_in_month())
                .filter_map(|of_month| Date::new(day.year(), day.month(), of_month))
                .find(|of_month| is_execution_day(period, execution_day, *of_month))
                .filter(|of_month| *of_month <= to),
        })
    })
    .flatten()
    .filter(move |day| runs_on(period, cycle, execution_day, first_execution, *day))
}

/// The first day on or after `from` on which a standing order with
/// `execution_day` runs (see [`validate_schedule`]: FinTS requires a new
/// order's first execution to be such a day, and leaves computing it to
/// the client), or `None` for an execution day that never comes.
pub fn next_execution_date(period: StandingOrderPeriod, execution_day: u8, from: Date) -> Option<Date> {
    // Every valid execution day comes within two months.
    (0..=62).map(|offset| from.add_days(offset)).find(|date| is_execution_day(period, execution_day, *date))
}

/// Whether a standing order with `execution_day` runs on `date`. A monthly
/// day beyond the month's end (30 in February) means its last day, as
/// banks execute it.
fn is_execution_day(period: StandingOrderPeriod, execution_day: u8, date: Date) -> bool {
    let day = u32::from(execution_day);
    match period {
        StandingOrderPeriod::Weekly => date.weekday() == day,
        StandingOrderPeriod::Monthly => {
            let last = date.days_in_month();
            let expected = match execution_day {
                THIRD_TO_LAST_DAY_OF_MONTH => last - 2,
                SECOND_TO_LAST_DAY_OF_MONTH => last - 1,
                LAST_DAY_OF_MONTH => last,
                _ => day.min(last),
            };
            date.day() == expected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iban_check_digits_of_any_country() {
        assert!(has_valid_iban_check_digits("DE02120300000000202051"));
        assert!(has_valid_iban_check_digits("GB82WEST12345698765432"), "outside the SEPA length table too");
        assert!(!has_valid_iban_check_digits("DE02120300000000202052"));
        assert!(!has_valid_iban_check_digits("de02120300000000202051"), "only the compact upper-case form");
        assert!(!has_valid_iban_check_digits("DE02 1203 0000 0000 2020 51"));
        assert!(!has_valid_iban_check_digits("DE0"));
    }

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn valid_ibans_of_several_countries_pass_and_are_normalized() {
        for iban in [
            "DE02120300000000202051",
            "de02 1203 0000 0000 2020 51",
            "AT611904300234573201",
            "FR1420041010050500013M02606",
            "NL91ABNA0417164300",
            "NO9386011117947",
            "MT84MALT011000012345MTLCAST001S",
            "CH9300762011623852957",
            "GB29NWBK60161331926819",
            "VA59001123000012345678",
            "RS35260005601001611379",
        ] {
            let normalized = validate_iban(iban).unwrap_or_else(|e| panic!("{iban}: {e:?}"));
            assert!(!normalized.contains(' ') && normalized == normalized.to_uppercase());
        }
    }

    #[test]
    fn unicode_that_only_looks_like_an_iban_is_refused() {
        // `ſ` and `ı` upper-case to `S` and `I`, the ligature `ﬁ` to "FI";
        // U+2028 is white space to Unicode, but not a space.
        assert_eq!(validate_iban("DE02120300000000202051ſ"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("\u{fb01}02120300000000202051"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("DE02120300000000\u{2028}202051"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("DE02\u{a0}1203\u{202f}0000 0000\t2020 51"), Ok("DE02120300000000202051".to_owned()));
        assert_eq!(normalize_iban("deſ ı"), "DEſı");
    }

    #[test]
    fn account_ibans_may_be_from_outside_sepa_but_need_their_check_digits() {
        assert_eq!(validate_any_iban("BR1800360305000010009795493C1"), Ok("BR1800360305000010009795493C1".to_owned()));
        assert_eq!(validate_any_iban("BR1800360305000010009795493C2"), Err(IbanError::Checksum));
        assert_eq!(validate_any_iban("de02 1203 0000 0000 2020 51"), Ok("DE02120300000000202051".to_owned()));
        assert_eq!(validate_any_iban("DE0212030000000020205"), Err(IbanError::WrongLength { expected: 22 }));
        assert_eq!(validate_any_iban(&format!("BR18{}", "1".repeat(31))), Err(IbanError::WrongLength { expected: 34 }));
    }

    #[test]
    fn a_single_typo_or_swap_breaks_the_checksum() {
        assert_eq!(validate_iban("DE02120300000000202052"), Err(IbanError::Checksum));
        assert_eq!(validate_iban("DE02120300000000202015"), Err(IbanError::Checksum));
        assert_eq!(validate_iban("DE20120300000000202051"), Err(IbanError::Checksum));
    }

    #[test]
    fn malformed_ibans_say_why() {
        assert_eq!(validate_iban("  "), Err(IbanError::Empty));
        assert_eq!(validate_iban("DE02-1203-0000"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("D"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("1E02120300000000202051"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("DEXX120300000000202051"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("DE0212030000000020205"), Err(IbanError::WrongLength { expected: 22 }));
        assert_eq!(validate_iban("DE021203000000002020511"), Err(IbanError::WrongLength { expected: 22 }));
        // Valid IBANs, but outside SEPA.
        assert_eq!(validate_iban("BR1800360305000010009795493C1"), Err(IbanError::NotSepaCountry));
        assert_eq!(validate_iban("TR330006100519786457841326"), Err(IbanError::NotSepaCountry));
        assert_eq!(validate_iban("DE02120300000000202051\u{0}"), Err(IbanError::InvalidCharacters));
        assert_eq!(validate_iban("DE02120300000000202051ü"), Err(IbanError::InvalidCharacters));
    }

    #[test]
    fn ibans_print_in_groups_of_four() {
        assert_eq!(format_iban("DE02120300000000202051"), "DE02 1203 0000 0000 2020 51");
        assert_eq!(format_iban("de02 12030000"), "DE02 1203 0000");
        assert_eq!(format_iban(""), "");
    }

    #[test]
    fn german_bank_codes_come_from_valid_german_ibans_only() {
        assert_eq!(german_bank_code("DE02 1203 0000 0000 2020 51").as_deref(), Some("12030000"));
        assert_eq!(german_bank_code("AT611904300234573201"), None);
        assert_eq!(german_bank_code("DE02120300000000202052"), None);
    }

    #[test]
    fn bics_have_eight_or_eleven_characters_in_their_pattern() {
        assert_eq!(validate_bic("byladem1001").as_deref(), Ok("BYLADEM1001"));
        assert_eq!(validate_bic("DEUT DE FF").as_deref(), Ok("DEUTDEFF"));
        assert_eq!(validate_bic("BYLADEM1"), Ok("BYLADEM1".to_owned()));
        for bad in ["", "BYLADEM", "BYLADEM10", "BYLADEM100", "BYLADEM10011", "1YLADEM1", "BYLAD1M1", "BYLADEM_"] {
            assert_eq!(validate_bic(bad), Err(BicError::Malformed), "{bad}");
        }
    }

    #[test]
    fn the_basic_set_is_the_epcs_and_the_german_set_extends_it() {
        let basic = "Aa0/-?:().,'+ ";
        assert_eq!(SepaCharset::Basic.first_invalid(basic), None);
        assert_eq!(SepaCharset::German.first_invalid(basic), None);
        assert_eq!(SepaCharset::Basic.first_invalid("Müller"), Some('ü'));
        assert_eq!(SepaCharset::German.first_invalid("Müller & Söhne 5% *$ß"), None);
        for c in ['é', '@', '_', '"', '\n', '€', '#', ';', '!', '<'] {
            assert!(!SepaCharset::German.allows(c), "{c:?}");
        }
    }

    #[test]
    fn names_are_required_trimmed_and_bounded() {
        assert_eq!(validate_name("  Erika Mustermann ").as_deref(), Ok("Erika Mustermann"));
        assert_eq!(validate_name("   "), Err(TextError::Empty));
        assert_eq!(validate_name(&"a".repeat(70)).map(|n| n.len()), Ok(70));
        assert_eq!(validate_name(&"ä".repeat(71)), Err(TextError::TooLong { max: 70 }));
        assert_eq!(validate_name("Café Paris"), Err(TextError::InvalidCharacter('é')));
    }

    #[test]
    fn purposes_are_required_and_bounded() {
        assert_eq!(validate_purpose(" "), Err(TextError::Empty));
        assert_eq!(validate_purpose(" Miete ").as_deref(), Ok("Miete"));
        assert_eq!(validate_purpose(&"x".repeat(140)).map(|p| p.len()), Ok(140));
        assert_eq!(validate_purpose(&"x".repeat(141)), Err(TextError::TooLong { max: 140 }));
        assert_eq!(validate_purpose("Rechnung 4711\nKunde"), Err(TextError::InvalidCharacter('\n')));
    }

    #[test]
    fn end_to_end_references_follow_the_reference_rules() {
        assert_eq!(validate_end_to_end_reference(" INV-2026/04 ").as_deref(), Ok("INV-2026/04"));
        assert_eq!(validate_end_to_end_reference(""), Err(TextError::Empty));
        assert_eq!(validate_end_to_end_reference(&"R".repeat(36)), Err(TextError::TooLong { max: 35 }));
        assert_eq!(validate_end_to_end_reference("INV 1"), Err(TextError::InvalidCharacter(' ')));
        assert_eq!(validate_end_to_end_reference("Rechnung-ä"), Err(TextError::InvalidCharacter('ä')));
        assert_eq!(validate_end_to_end_reference("/INV1"), Err(TextError::Reserved));
        assert_eq!(validate_end_to_end_reference("INV//1"), Err(TextError::Reserved));
        assert_eq!(validate_end_to_end_reference("NOTPROVIDED"), Err(TextError::Reserved));
    }

    #[test]
    fn amounts_are_positive_euro_within_the_scheme_limit() {
        assert!(validate_amount(Money::from_minor(1, Currency::EUR)).is_ok());
        assert!(validate_amount(Money::from_minor(MAX_AMOUNT_MINOR, Currency::EUR)).is_ok());
        assert_eq!(validate_amount(Money::from_minor(MAX_AMOUNT_MINOR + 1, Currency::EUR)), Err(AmountError::TooLarge));
        assert_eq!(validate_amount(Money::from_minor(0, Currency::EUR)), Err(AmountError::NotPositive));
        assert_eq!(validate_amount(Money::from_minor(-5, Currency::EUR)), Err(AmountError::NotPositive));
        let usd = Currency::new("USD").unwrap();
        assert_eq!(validate_amount(Money::from_minor(100, usd)), Err(AmountError::NotEuro));
    }

    #[test]
    fn execution_dates_lie_between_tomorrow_and_a_year_ahead() {
        let today = d(2026, 12, 31);
        assert_eq!(validate_execution_date(d(2026, 12, 31), today), Err(DateError::NotInFuture));
        assert_eq!(validate_execution_date(d(2026, 12, 1), today), Err(DateError::NotInFuture));
        assert_eq!(validate_execution_date(d(2027, 1, 1), today), Ok(d(2027, 1, 1)));
        assert_eq!(validate_execution_date(today.add_days(365), today), Ok(today.add_days(365)));
        assert_eq!(validate_execution_date(today.add_days(366), today), Err(DateError::TooFarAhead));
    }

    fn schedule(period: StandingOrderPeriod, cycle: u8, day: u8, first: Option<Date>) -> StandingOrderSchedule {
        StandingOrderSchedule { period, cycle, execution_day: day, first_execution: first, last_execution: None }
    }

    #[test]
    fn executions_are_exactly_the_days_the_schedule_runs_on() {
        let (from, to) = (d(2027, 11, 3), d(2028, 5, 17));
        let every_day = |from: Date, to: Date| (0..=from.days_until(to)).map(move |offset| from.add_days(offset));
        let mut compared = 0;
        let weekly = (1..=7).map(|day| (StandingOrderPeriod::Weekly, day));
        let monthly = (1..=30).chain(97..=99).map(|day| (StandingOrderPeriod::Monthly, day));
        for (period, day) in weekly.chain(monthly) {
            for cycle in [1, 2, 3, 12] {
                let known = next_execution_date(period, day, d(2027, 9, 20));
                let later = next_execution_date(period, day, d(2028, 1, 10));
                for first in [None, known, later] {
                    for last in [None, Some(d(2028, 3, 31))] {
                        let schedule =
                            StandingOrderSchedule { last_execution: last, ..schedule(period, cycle, day, first) };
                        let runs: Vec<Date> =
                            every_day(from, to).filter(|date| runs_on(period, cycle, day, first, *date)).collect();
                        assert_eq!(rhythm_between(&schedule, from, to).collect::<Vec<_>>(), runs, "{schedule:?}");
                        let within = |date: &Date| {
                            first.is_none_or(|first| *date >= first) && last.is_none_or(|last| *date <= last)
                        };
                        let runs: Vec<Date> = runs.into_iter().filter(within).collect();
                        assert_eq!(executions_between(&schedule, from, to).collect::<Vec<_>>(), runs, "{schedule:?}");
                        compared += runs.len();
                    }
                }
            }
        }
        assert!(compared > 1_000, "{compared}");
    }

    #[test]
    fn executions_at_the_months_and_years_end() {
        let days = |cycle, day, first, from, to| {
            let schedule = schedule(StandingOrderPeriod::Monthly, cycle, day, first);
            executions_between(&schedule, from, to).collect::<Vec<_>>()
        };
        assert_eq!(
            days(1, 30, None, d(2026, 12, 30), d(2027, 3, 30)),
            [d(2026, 12, 30), d(2027, 1, 30), d(2027, 2, 28), d(2027, 3, 30)]
        );
        assert_eq!(days(1, 99, None, d(2028, 1, 31), d(2028, 2, 29)), [d(2028, 1, 31), d(2028, 2, 29)]);
        assert_eq!(days(3, 1, Some(d(2026, 10, 1)), d(2026, 11, 1), d(2027, 4, 1)), [d(2027, 1, 1), d(2027, 4, 1)]);
        assert_eq!(days(1, 15, None, d(2026, 11, 16), d(2026, 12, 14)), []);
        assert_eq!(days(1, 15, None, d(2026, 11, 16), d(2026, 11, 1)), [], "nothing before its start");
        assert_eq!(days(0, 15, None, d(2026, 11, 1), d(2026, 12, 31)), [], "a cycle that never comes");
        assert_eq!(days(1, 45, None, d(2026, 4, 1), d(2026, 4, 30)), [d(2026, 4, 30)], "beyond every month");
    }

    #[test]
    fn a_weekly_order_whose_first_execution_was_moved_still_runs() {
        // Fridays every two weeks, the first moved to Monday 4 January 2027.
        let schedule = schedule(StandingOrderPeriod::Weekly, 2, 5, Some(d(2027, 1, 4)));
        let days: Vec<Date> = executions_between(&schedule, d(2027, 1, 1), d(2027, 2, 6)).collect();
        assert_eq!(days, [d(2027, 1, 8), d(2027, 1, 22), d(2027, 2, 5)]);
    }

    #[test]
    fn schedules_follow_the_fints_ranges() {
        let today = d(2026, 11, 16);
        let first = Some(d(2026, 12, 1));
        // Changes: the first execution isn't checked against the day.
        let monthly =
            |cycle, day| validate_schedule(&schedule(StandingOrderPeriod::Monthly, cycle, day, first), today, false);
        let weekly =
            |cycle, day| validate_schedule(&schedule(StandingOrderPeriod::Weekly, cycle, day, first), today, false);
        assert_eq!(monthly(1, 1), Ok(()));
        assert_eq!(monthly(12, 30), Ok(()));
        assert_eq!(monthly(3, LAST_DAY_OF_MONTH), Ok(()));
        assert_eq!(monthly(1, SECOND_TO_LAST_DAY_OF_MONTH), Ok(()));
        assert_eq!(monthly(1, THIRD_TO_LAST_DAY_OF_MONTH), Ok(()));
        assert_eq!(monthly(1, 96), Err(ScheduleError::ExecutionDay));
        assert_eq!(monthly(13, 1), Err(ScheduleError::Cycle));
        assert_eq!(monthly(0, 1), Err(ScheduleError::Cycle));
        assert_eq!(monthly(1, 31), Err(ScheduleError::ExecutionDay));
        assert_eq!(monthly(1, 0), Err(ScheduleError::ExecutionDay));
        assert_eq!(weekly(52, 7), Ok(()));
        assert_eq!(weekly(53, 1), Err(ScheduleError::Cycle));
        assert_eq!(weekly(1, 8), Err(ScheduleError::ExecutionDay));
    }

    #[test]
    fn new_standing_orders_start_in_the_future_and_end_after_they_start() {
        let today = d(2026, 11, 16);
        let base = schedule(StandingOrderPeriod::Monthly, 1, 15, Some(d(2026, 12, 15)));
        assert_eq!(validate_schedule(&base, today, true), Ok(()));
        let no_start = StandingOrderSchedule { first_execution: None, ..base.clone() };
        assert_eq!(validate_schedule(&no_start, today, true), Err(ScheduleError::MissingFirstExecution));
        assert_eq!(validate_schedule(&no_start, today, false), Ok(()), "changes keep the bank's start");
        let past = StandingOrderSchedule { first_execution: Some(today), ..base.clone() };
        assert_eq!(validate_schedule(&past, today, true), Err(ScheduleError::FirstExecution(DateError::NotInFuture)));
        assert_eq!(validate_schedule(&past, today, false), Ok(()), "an existing order may have started already");
        let ends_early = StandingOrderSchedule { last_execution: Some(d(2026, 12, 14)), ..base.clone() };
        assert_eq!(
            validate_schedule(&ends_early, today, true),
            Err(ScheduleError::LastExecution(DateError::EndsBeforeStart))
        );
        let ends = StandingOrderSchedule { last_execution: Some(d(2027, 12, 15)), ..base.clone() };
        assert_eq!(validate_schedule(&ends, today, true), Ok(()));
    }

    #[test]
    fn standing_orders_end_in_the_future_but_not_beyond_the_limit() {
        let today = d(2026, 11, 16);
        let change = |last| StandingOrderSchedule {
            last_execution: Some(last),
            ..schedule(StandingOrderPeriod::Monthly, 1, 15, None)
        };
        let check = |last| validate_schedule(&change(last), today, false);
        assert_eq!(check(d(2026, 11, 15)), Err(ScheduleError::LastExecution(DateError::NotInFuture)));
        assert_eq!(check(d(2026, 12, 15)), Ok(()));
        assert_eq!(check(d(2076, 11, 15)), Ok(()));
        assert_eq!(check(d(2078, 1, 15)), Err(ScheduleError::LastExecution(DateError::EndTooFarAhead)));
    }

    #[test]
    fn a_new_standing_order_starts_on_its_execution_day() {
        let today = d(2026, 11, 16);
        let check = |period, day, first| validate_schedule(&schedule(period, 1, day, Some(first)), today, true);
        let not_on_day = Err(ScheduleError::FirstExecution(DateError::NotOnExecutionDay));
        let monthly = StandingOrderPeriod::Monthly;
        assert_eq!(check(monthly, 15, d(2026, 12, 15)), Ok(()));
        assert_eq!(check(monthly, 15, d(2026, 12, 16)), not_on_day);
        // Day 30 in February is its last day.
        assert_eq!(check(monthly, 30, d(2027, 2, 28)), Ok(()));
        assert_eq!(check(monthly, 30, d(2027, 2, 27)), not_on_day);
        assert_eq!(check(monthly, LAST_DAY_OF_MONTH, d(2026, 12, 31)), Ok(()));
        assert_eq!(check(monthly, LAST_DAY_OF_MONTH, d(2026, 12, 30)), not_on_day);
        assert_eq!(check(monthly, SECOND_TO_LAST_DAY_OF_MONTH, d(2026, 12, 30)), Ok(()));
        assert_eq!(check(monthly, THIRD_TO_LAST_DAY_OF_MONTH, d(2027, 2, 26)), Ok(()));
        assert_eq!(check(monthly, THIRD_TO_LAST_DAY_OF_MONTH, d(2027, 2, 28)), not_on_day);
        // 2026-11-23 is a Monday.
        let weekly = StandingOrderPeriod::Weekly;
        assert_eq!(check(weekly, 1, d(2026, 11, 23)), Ok(()));
        assert_eq!(check(weekly, 7, d(2026, 11, 29)), Ok(()));
        assert_eq!(check(weekly, 1, d(2026, 11, 24)), not_on_day);
    }

    #[test]
    fn the_next_execution_date_is_proposed_for_any_picked_day() {
        let monthly = StandingOrderPeriod::Monthly;
        let weekly = StandingOrderPeriod::Weekly;
        assert_eq!(next_execution_date(monthly, 15, d(2026, 12, 15)), Some(d(2026, 12, 15)));
        assert_eq!(next_execution_date(monthly, 15, d(2026, 12, 16)), Some(d(2027, 1, 15)));
        assert_eq!(next_execution_date(monthly, 30, d(2027, 2, 1)), Some(d(2027, 2, 28)));
        assert_eq!(next_execution_date(monthly, LAST_DAY_OF_MONTH, d(2026, 12, 31)), Some(d(2026, 12, 31)));
        assert_eq!(next_execution_date(monthly, THIRD_TO_LAST_DAY_OF_MONTH, d(2027, 2, 27)), Some(d(2027, 3, 29)));
        // 2026-11-24 is a Tuesday.
        assert_eq!(next_execution_date(weekly, 1, d(2026, 11, 24)), Some(d(2026, 11, 30)));
        assert_eq!(next_execution_date(weekly, 0, d(2026, 11, 24)), None);
        assert_eq!(next_execution_date(monthly, 31, d(2026, 11, 24)), Some(d(2026, 11, 30)), "day 31 is month end");
        // Whatever is proposed passes the check.
        let today = d(2026, 11, 16);
        for day in (1..=30).chain(97..=99) {
            let first = next_execution_date(monthly, day, today.add_days(1));
            let schedule = StandingOrderSchedule { first_execution: first, ..schedule(monthly, 1, day, None) };
            assert_eq!(validate_schedule(&schedule, today, true), Ok(()), "day {day}");
        }
    }

    #[test]
    fn the_last_execution_is_a_day_the_schedule_runs_on() {
        let today = d(2026, 11, 16);
        let not_in_schedule = Err(ScheduleError::LastExecution(DateError::NotInSchedule));
        let check = |period, cycle, day, first, last| {
            let schedule = StandingOrderSchedule { last_execution: Some(last), ..schedule(period, cycle, day, first) };
            validate_schedule(&schedule, today, first.is_some_and(|first| first > today))
        };
        let monthly = StandingOrderPeriod::Monthly;
        let first = Some(d(2026, 12, 15));
        assert_eq!(check(monthly, 1, 15, first, d(2027, 3, 15)), Ok(()));
        assert_eq!(check(monthly, 1, 15, first, d(2027, 3, 16)), not_in_schedule);
        // Every three months from December: March, June, …
        assert_eq!(check(monthly, 3, 15, first, d(2027, 6, 15)), Ok(()));
        assert_eq!(check(monthly, 3, 15, first, d(2027, 5, 15)), not_in_schedule);
        assert_eq!(check(monthly, 1, LAST_DAY_OF_MONTH, Some(d(2026, 12, 31)), d(2027, 2, 28)), Ok(()));
        assert_eq!(check(monthly, 1, LAST_DAY_OF_MONTH, Some(d(2026, 12, 31)), d(2027, 2, 27)), not_in_schedule);
        // A change whose first execution the bank didn't report: the day
        // is checked, the cycle can't be.
        assert_eq!(check(monthly, 3, 15, None, d(2027, 5, 15)), Ok(()));
        assert_eq!(check(monthly, 3, 15, None, d(2027, 5, 16)), not_in_schedule);
        // Every two weeks on Monday from 2026-11-23.
        let weekly = StandingOrderPeriod::Weekly;
        assert_eq!(check(weekly, 2, 1, Some(d(2026, 11, 23)), d(2026, 12, 7)), Ok(()));
        assert_eq!(check(weekly, 2, 1, Some(d(2026, 11, 23)), d(2026, 11, 30)), not_in_schedule);
    }

    #[test]
    fn the_nearest_scheduled_date_is_proposed() {
        let monthly = StandingOrderPeriod::Monthly;
        let first = Some(d(2026, 12, 15));
        let near = |cycle, wanted| scheduled_date_near(monthly, cycle, 15, first, wanted);
        // The last one on or before the day picked …
        assert_eq!(near(1, d(2027, 3, 20)), Some(d(2027, 3, 15)));
        assert_eq!(near(1, d(2027, 3, 15)), Some(d(2027, 3, 15)));
        assert_eq!(near(3, d(2027, 5, 31)), Some(d(2027, 3, 15)));
        // … unless that would be before the first execution.
        assert_eq!(near(1, d(2026, 12, 10)), Some(d(2026, 12, 15)));
        assert_eq!(near(3, d(2026, 11, 1)), Some(d(2026, 12, 15)));
        assert_eq!(scheduled_date_near(monthly, 1, LAST_DAY_OF_MONTH, None, d(2027, 2, 20)), Some(d(2027, 1, 31)));
        let weekly = StandingOrderPeriod::Weekly;
        assert_eq!(scheduled_date_near(weekly, 2, 1, Some(d(2026, 11, 23)), d(2026, 12, 6)), Some(d(2026, 11, 23)));
        assert_eq!(scheduled_date_near(weekly, 0, 1, None, d(2026, 12, 6)), None);
        assert_eq!(scheduled_date_near(weekly, 1, 9, None, d(2026, 12, 6)), None);
        // Whatever is proposed passes the check.
        for cycle in [1, 2, 5, 12] {
            for offset in 0..400 {
                let wanted = d(2027, 1, 1).add_days(offset);
                let last = near(cycle, wanted).unwrap();
                let schedule =
                    StandingOrderSchedule { last_execution: Some(last), ..schedule(monthly, cycle, 15, first) };
                assert_eq!(validate_schedule(&schedule, d(2026, 11, 16), true), Ok(()), "{cycle} {wanted:?}");
            }
        }
    }
}
