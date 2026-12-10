/* account.rs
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

//! Accounts as banks report them, in the terms both the database and the
//! banking backends use.

use serde::{Deserialize, Serialize};

use crate::money::Currency;

/// The kind of financial product a Kontofux account represents.
/// Independent of which account group it belongs to — grouping is entirely
/// user-defined, or an account's type doesn't dictate how the user chooses
/// to organize it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountType {
    Checking,
    Savings,
    CreditCard,
    Cash,
    Loan,
    /// An account with only a balance that grows as an investment
    /// (building savings, a pension, a crypto account); it behaves like a
    /// cash account. Securities are held in a [`Self::Depot`].
    Investment,
    /// A securities account ("Depot"): holds securities, not money. Its
    /// balance is the value of its holdings; it has no transactions.
    /// Appended: variants are stored by position.
    Depot,
}

/// An account reported by the bank through a connection, in the terms the
/// database needs for linking it to a Kontofux account. All fields come
/// from the bank (untrusted, plain text).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BankAccount {
    /// The banking backend's opaque reference to the account.
    pub backend_ref: Option<String>,
    pub iban: Option<String>,
    pub bic: Option<String>,
    pub account_number: Option<String>,
    pub sub_account_id: Option<String>,
    pub bank_code: Option<String>,
    /// The bank's name for the account or product.
    pub name: Option<String>,
    pub owner: Option<String>,
    pub currency: Option<Currency>,
    pub account_type: Option<AccountType>,
}
