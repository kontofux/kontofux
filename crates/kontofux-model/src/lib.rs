/* lib.rs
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

//! Kontofux's value types and the rules for them: money and currencies,
//! exact securities quantities and prices, dates, the identity and
//! settings of a bank connection and of a plugin login, saved ways to read
//! a bank's import files, the SEPA and FinTS input rules, the limits app and bank helper share, and dev mode's
//! offline demo bank ([`offline_demo`]).
//!
//! The vocabulary of both processes (see docs/architecture.md, "Crates"):
//! `kontofux-core` builds the database on it, and the bank helper and its
//! backend use it without linking any of the app's storage. That is why
//! this crate has no cryptography, no file access and no database code;
//! keep it that way (a test in `kontofux-bank-helper` checks the helper's
//! dependencies).
//!
//! Every type that derives `Serialize` here is also part of the database's
//! on-disk format and of the helper protocol: see `kontofux_core`'s
//! `model` for what a change to one of them means.

#![forbid(unsafe_code)]

mod account;
mod booking;
mod connection;
pub mod date;
mod debits;
pub mod exact_bytes;
mod exemption;
pub mod extras;
pub mod fints;
mod held;
pub mod import_profile;
pub mod money;
pub mod offline_demo;
mod payment;
pub mod plugin;
pub mod securities;
pub mod sepa;
mod services;
pub mod text;
mod tracked;
mod trusted;

pub use account::{AccountType, BankAccount};
pub use booking::{BookingStatus, PendingListFailure, PendingReport};
pub use connection::{BackendId, BackendIdError, BackendState, ConnectionKind, FinTsPinTan, FinTsTanMethod};
pub use date::{Date, InvalidDate, Timestamp};
pub use debits::{DebitDetails, NotReturnable, ReturnReason, ReturnableDebit};
pub use exemption::{
    listed_times, ExemptionChange, ExemptionDetails, ExemptionPlace, ExemptionProblem, HeldExemptionOrder,
    ListedExemptionOrder, MaritalStatus,
};
pub use extras::BankExtras;
pub use held::{ListedStandingOrder, ListedSuspension, ListedTransfer};
pub use import_profile::ImportProfile;
pub use money::{Currency, CurrencyError, Money, MoneyError, ParseMoneyError};
pub use payment::{
    HeldPayment, HeldStandingOrder, HeldTransfer, InstantStatus, PayeeVerification, StandingOrderChangeRules,
    StandingOrderPart, StandingOrderPeriod, StandingOrderSchedule, StandingOrderSuspension, MAX_SUSPENDED_EXECUTIONS,
};
pub use plugin::{
    is_plugin_login_ref, PluginCredentials, PluginId, PluginKind, PluginLogin, PluginSettings, PluginVersion, SignerId,
};
pub use securities::{
    Decimal, DecimalError, InvalidIdentifier, Isin, PriceUnit, Quantity, QuantityKind, SecurityPrice, Wkn,
};
pub use services::{AccountServices, Availability, BankService, LeadDays, MoreServices};
pub use tracked::{DoubtReason, TrackedOrder, TrackedStatus};
pub use trusted::{
    TrustedPayee, TrustedPayeeDetails, TrustedPayeeOrder, TrustedPayeeParts, TrustedPayeeProblem, MAX_ENTRY_NAME_LEN,
};

/// Largest statement file accepted, in bytes: by the app's own parsers and,
/// for the formats a banking backend reads, by the bank helper.
pub const MAX_IMPORT_FILE_LEN: usize = 16 << 20;
