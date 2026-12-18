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
    /// The signed amount and the [`ColumnRole::Fee`] together are what the
    /// account moved.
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
