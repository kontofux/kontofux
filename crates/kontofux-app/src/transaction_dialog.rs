/* transaction_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the transaction dialog (the GNOME app's `transaction_dialog`)
// offers and hands over: the accounts to choose from and the user's input.

use kontofux_core::{Currency, Date, Money};

/// An account the dialog offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountChoice {
    pub id: u64,
    /// "Name (Group)".
    pub label: String,
    pub currency: Currency,
}

/// The user's input from a completed dialog, whether creating or editing.
pub struct TransactionDraft {
    pub account_id: u64,
    pub booking_date: Date,
    pub value_date: Option<Date>,
    pub counterparty: String,
    pub purpose: String,
    /// Signed; in the account's currency (see the GNOME app's
    /// `transaction_dialog::amount_currency`).
    pub amount: Money,
    pub category_id: Option<u64>,
    pub comment: Option<String>,
    pub booked: bool,
    pub checkmark: bool,
}
