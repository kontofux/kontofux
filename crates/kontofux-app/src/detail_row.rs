/* detail_row.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What a detail row says ("Booking Date", "11.12.2026"): the texts the GNOME
// app's `detail_row` shows in a transaction's details and in Payment Orders.

use crate::iban_text::IbanText;

/// What a detail row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailTexts {
    /// Its name, e.g. "Booking Date".
    pub title: String,
    /// An amount above the value, with a colour of its own: of a payment
    /// of a batch, whose value says who and what for.
    pub amount: Option<AmountText>,
    pub value: IbanText,
    /// Something about the value, e.g. where it comes from.
    pub note: Option<String>,
    /// The value is a negative amount.
    pub negative: bool,
    /// The value is a status that should be noticed.
    pub mark: Option<StatusMark>,
}

/// How a status is told apart besides its words: each by an icon, a failure
/// also by the error colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusMark {
    Done,
    Waiting,
    Failed,
    Unknown,
}

impl StatusMark {
    pub fn icon_name(self) -> &'static str {
        match self {
            StatusMark::Done => "object-select-symbolic",
            // A clock.
            StatusMark::Waiting => "document-open-recent-symbolic",
            StatusMark::Failed => "dialog-error-symbolic",
            StatusMark::Unknown => "dialog-question-symbolic",
        }
    }
}

/// An amount as a row shows it, and whether it is negative (then red).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmountText {
    pub text: String,
    pub negative: bool,
}

impl DetailTexts {
    /// `value` by the name `title`, in blocks if it is an IBAN.
    pub fn new(title: impl Into<String>, value: &str) -> Self {
        DetailTexts::of(title, IbanText::detect(value))
    }

    /// `value` by the name `title`.
    pub fn of(title: impl Into<String>, value: IbanText) -> Self {
        DetailTexts { title: title.into(), amount: None, value, note: None, negative: false, mark: None }
    }

    pub fn with_note(self, note: Option<String>) -> Self {
        DetailTexts { note, ..self }
    }

    pub fn marked_negative(self, negative: bool) -> Self {
        DetailTexts { negative, ..self }
    }

    pub fn marked(self, mark: StatusMark) -> Self {
        DetailTexts { mark: Some(mark), ..self }
    }
}
