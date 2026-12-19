/* import_profile.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A saved way to read a bank's table files (CSV, spreadsheets): how the
//! text is read, which column means what, and how dates, numbers and signs
//! are written. The user saves one from the import dialog, and the database
//! keeps it (`kontofux_core`'s saved import profiles); the bank helper reads
//! one from a profile file.
//!
//! A profile holds structure only: the names of the header's columns and
//! the labels of the rows before it, never a value from a file (an IBAN, an
//! amount, a holder). Detecting and applying one is `kontofux-import`'s.

use serde::{Deserialize, Serialize};

/// Most columns of a profile, as of a table file read for import.
pub const MAX_COLUMNS: usize = 64;
/// Longest text of a profile (its name, a header cell, a label, a status or
/// direction text), in bytes.
pub const MAX_TEXT_LEN: usize = 256;
/// Most labels of preamble rows.
pub const MAX_PREAMBLE_LABELS: usize = 32;
/// Most status texts.
pub const MAX_STATUS_VALUES: usize = 32;
/// Most preamble rows that hold something about the account.
pub const MAX_METADATA: usize = 16;
/// Most texts of each direction of [`SignRule::Direction`].
pub const MAX_DIRECTION_TEXTS: usize = 16;

/// Why a profile breaks the limits of [`ImportProfile::check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileError(pub &'static str);

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ProfileError {}

/// How to read one format of table file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportProfile {
    /// The user's name for it, e.g. the bank's.
    pub name: String,
    /// The header's cells, one per column, as the import normalises them:
    /// what recognises a file of this format, with
    /// [`Self::preamble_labels`].
    pub header: Vec<String>,
    /// Labels of the rows before the header (e.g. "Kontonummer:") that
    /// files of this format have.
    pub preamble_labels: Vec<String>,
    /// `None`: recognised from the file.
    pub encoding: Option<TextEncoding>,
    /// `None`: recognised from the file.
    pub delimiter: Option<Delimiter>,
    pub date_format: DateFormat,
    pub number_format: NumberFormat,
    pub sign: SignRule,
    /// What each column holds, in the order of [`Self::header`].
    pub columns: Vec<ColumnRole>,
    /// What the texts of a [`ColumnRole::Status`] column mean.
    pub status_values: Vec<StatusValue>,
    /// Which preamble rows hold what about the account.
    pub metadata: Vec<PreambleValue>,
}

impl ImportProfile {
    /// Checks the limits every profile keeps, wherever it comes from (a
    /// profile file, the helper protocol, the database): a name, at most
    /// [`MAX_COLUMNS`] columns with one role each, bounded lists, and texts
    /// of at most [`MAX_TEXT_LEN`] bytes without control characters.
    /// Whether the roles make sense together is the import's to judge.
    pub fn check(&self) -> Result<(), ProfileError> {
        let text = |value: &str, what: &'static str| {
            if value.len() > MAX_TEXT_LEN || value.chars().any(char::is_control) {
                Err(ProfileError(what))
            } else {
                Ok(())
            }
        };
        let count =
            |len: usize, max: usize, what: &'static str| if len > max { Err(ProfileError(what)) } else { Ok(()) };
        if self.name.trim().is_empty() {
            return Err(ProfileError("the profile has no name"));
        }
        text(&self.name, "invalid profile name")?;
        count(self.header.len(), MAX_COLUMNS, "too many columns")?;
        if self.header.is_empty() || self.columns.len() != self.header.len() {
            return Err(ProfileError("the columns don't match the header"));
        }
        self.header.iter().try_for_each(|cell| text(cell, "invalid header cell"))?;
        count(self.preamble_labels.len(), MAX_PREAMBLE_LABELS, "too many preamble labels")?;
        self.preamble_labels.iter().try_for_each(|label| text(label, "invalid preamble label"))?;
        count(self.status_values.len(), MAX_STATUS_VALUES, "too many status texts")?;
        self.status_values.iter().try_for_each(|status| text(&status.text, "invalid status text"))?;
        count(self.metadata.len(), MAX_METADATA, "too many preamble values")?;
        self.metadata.iter().try_for_each(|value| text(&value.label, "invalid preamble label"))?;
        if let SignRule::Direction { outgoing, incoming } = &self.sign {
            for texts in [outgoing, incoming] {
                count(texts.len(), MAX_DIRECTION_TEXTS, "too many direction texts")?;
                texts.iter().try_for_each(|value| text(value, "invalid direction text"))?;
            }
        }
        Ok(())
    }

    /// Every text of the profile: its name, header cells, labels and the
    /// texts of status and direction values.
    pub fn texts(&self) -> impl Iterator<Item = &str> + '_ {
        let directions: Vec<&String> = match &self.sign {
            SignRule::Direction { outgoing, incoming } => outgoing.iter().chain(incoming).collect(),
            _ => Vec::new(),
        };
        std::iter::once(&self.name)
            .chain(&self.header)
            .chain(&self.preamble_labels)
            .chain(self.status_values.iter().map(|status| &status.text))
            .chain(self.metadata.iter().map(|value| &value.label))
            .chain(directions)
            .map(String::as_str)
    }
}

/// A text encoding of import files. New ones are added at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// Windows code page 1252 (0x80 is "€").
    Windows1252,
    /// ISO 8859-15 (0xA4 is "€").
    Iso8859_15,
}

/// What separates the cells of a row. New ones are added at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Delimiter {
    Semicolon,
    Comma,
    Tab,
    Pipe,
}

/// How a date is written. New ones are added at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateFormat {
    /// 31.12.2026, 31-12-2026, 31/12/2026.
    DayMonthYear(DateSeparator),
    /// 31.12.26.
    DayMonthShortYear(DateSeparator),
    /// 12/31/2026.
    MonthDayYear(DateSeparator),
    /// 12/31/26.
    MonthDayShortYear(DateSeparator),
    /// 2026-12-31 (ISO 8601).
    YearMonthDay(DateSeparator),
    /// 2026-12-31T10:15:00 with or without seconds, fraction and offset:
    /// the date counts.
    IsoTimestamp,
}

/// What separates a date's parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateSeparator {
    Dot,
    Dash,
    Slash,
}

/// How an amount's decimals are written: the other mark (and spaces,
/// apostrophes) may group the thousands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NumberFormat {
    /// 1.234,56
    DecimalComma,
    /// 1,234.56
    DecimalPoint,
}

/// How an amount's direction is written. New rules are added at the end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignRule {
    /// The amount has its sign: negative is money leaving the account.
    Signed,
    /// The other way round: charges positive, payments to the account
    /// negative (credit card statements).
    Reversed,
    /// Money out in a [`ColumnRole::Debit`] column, money in in a
    /// [`ColumnRole::Credit`] column.
    DebitCredit,
    /// A [`ColumnRole::Direction`] column says which way, with these texts.
    Direction { outgoing: Vec<String>, incoming: Vec<String> },
    /// The amount ends in "S" (Soll, money out) or "H" (Haben, money in).
    SollHabenSuffix,
    /// The signed amount less the [`ColumnRole::Fee`] is what the account
    /// moved: a fee always costs, whichever sign the file gives it.
    AmountPlusFee,
}

/// What a column holds. New roles are added at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColumnRole {
    /// Not read.
    Ignore,
    BookingDate,
    ValueDate,
    Amount,
    Debit,
    Credit,
    Direction,
    Currency,
    Counterparty,
    CounterpartyIban,
    CounterpartyBic,
    /// Several purpose columns are joined in their order.
    Purpose,
    BookingText,
    EndToEndReference,
    MandateReference,
    CreditorId,
    /// The source's own reference of each booking (never one shared by
    /// several).
    Reference,
    Status,
    /// The account's balance after the booking.
    Balance,
    Fee,
    OriginalAmount,
    OriginalCurrency,
    CardHolder,
    /// Who paid: the counterparty of money coming in (a file with separate
    /// payer and payee columns names the account holder in the other).
    Payer,
    /// Who was paid: the counterparty of money going out.
    Payee,
}

/// One text of a [`ColumnRole::Status`] column and what it means.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusValue {
    pub text: String,
    pub meaning: StatusMeaning,
}

/// What a status text says about a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatusMeaning {
    Booked,
    Pending,
    /// The row is no booking (e.g. a declined payment): it is left out.
    Skip,
}

/// A preamble row that holds something about the account, by its label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreambleValue {
    pub label: String,
    pub field: PreambleField,
}

/// What a preamble row holds. New ones are added at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreambleField {
    Iban,
    /// The period the file covers.
    Period,
    Balance,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> ImportProfile {
        ImportProfile {
            name: "Musterbank".into(),
            header: ["Buchungstag", "Verwendungszweck", "Betrag"].map(String::from).to_vec(),
            preamble_labels: vec!["Kontonummer:".into()],
            encoding: None,
            delimiter: Some(Delimiter::Semicolon),
            date_format: DateFormat::DayMonthYear(DateSeparator::Dot),
            number_format: NumberFormat::DecimalComma,
            sign: SignRule::Direction { outgoing: vec!["S".into()], incoming: vec!["H".into()] },
            columns: vec![ColumnRole::BookingDate, ColumnRole::Purpose, ColumnRole::Amount],
            status_values: vec![StatusValue { text: "Gebucht".into(), meaning: StatusMeaning::Booked }],
            metadata: vec![PreambleValue { label: "Kontonummer:".into(), field: PreambleField::Iban }],
        }
    }

    #[test]
    fn a_profile_within_its_limits_passes() {
        assert_eq!(profile().check(), Ok(()));
        let widest = ImportProfile {
            header: vec!["x".repeat(MAX_TEXT_LEN); MAX_COLUMNS],
            columns: vec![ColumnRole::Ignore; MAX_COLUMNS],
            ..profile()
        };
        assert_eq!(widest.check(), Ok(()));
    }

    #[test]
    fn columns_must_match_the_header() {
        let mut short = profile();
        short.columns.pop();
        assert!(short.check().is_err());
        let empty = ImportProfile { header: vec![], columns: vec![], ..profile() };
        assert!(empty.check().is_err());
        let wide = ImportProfile {
            header: vec![String::new(); MAX_COLUMNS + 1],
            columns: vec![ColumnRole::Ignore; MAX_COLUMNS + 1],
            ..profile()
        };
        assert!(wide.check().is_err());
    }

    #[test]
    fn every_text_is_bounded_and_plain() {
        let long = "x".repeat(MAX_TEXT_LEN + 1);
        let breaks: [fn(&mut ImportProfile, String); 6] = [
            |p, t| p.name = t,
            |p, t| p.header[1] = t,
            |p, t| p.preamble_labels[0] = t,
            |p, t| p.status_values[0].text = t,
            |p, t| p.metadata[0].label = t,
            |p, t| p.sign = SignRule::Direction { outgoing: vec![t], incoming: vec![] },
        ];
        for (index, set) in breaks.iter().enumerate() {
            for bad in [long.clone(), "line\nbreak".to_owned()] {
                let mut broken = profile();
                set(&mut broken, bad);
                assert!(broken.check().is_err(), "text {index}");
            }
        }
        assert!(ImportProfile { name: "  ".into(), ..profile() }.check().is_err());
    }

    #[test]
    fn lists_are_bounded() {
        let mut labels = profile();
        labels.preamble_labels = vec!["a".into(); MAX_PREAMBLE_LABELS + 1];
        let mut statuses = profile();
        statuses.status_values =
            vec![StatusValue { text: "a".into(), meaning: StatusMeaning::Skip }; MAX_STATUS_VALUES + 1];
        let mut metadata = profile();
        metadata.metadata = vec![PreambleValue { label: "a".into(), field: PreambleField::Period }; MAX_METADATA + 1];
        let directions = ImportProfile {
            sign: SignRule::Direction { outgoing: vec![], incoming: vec!["a".into(); 17] },
            ..profile()
        };
        for (what, broken) in
            [("labels", labels), ("statuses", statuses), ("metadata", metadata), ("directions", directions)]
        {
            assert!(broken.check().is_err(), "{what}");
        }
    }
}
