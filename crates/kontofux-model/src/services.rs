/* services.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank lets one account do (docs/architecture.md, "Data mapping"): read
//! from the bank's parameters by the backend, kept by the app with the
//! account's link, and used to offer only what the bank offers.

use serde::{Deserialize, Serialize};

use crate::payment::StandingOrderChangeRules;

/// Whether the bank lets an account use a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    /// The bank offers it for the account.
    Offered,
    /// The bank doesn't offer it, or not for this account.
    NotOffered,
    /// The bank offers it but doesn't say whether this account may use it:
    /// the bank decides when it is used.
    BankDecides,
}

impl Availability {
    /// Whether to offer the service: everything but
    /// [`Availability::NotOffered`] (where the bank decides, Kontofux tries).
    pub fn is_usable(self) -> bool {
        self != Self::NotOffered
    }
}

/// The calendar days an order must be given ahead of its date (`min`), and
/// how far ahead it may be at most (`max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeadDays {
    pub min: u16,
    pub max: u16,
}

/// The services the bank offers one account, as its parameters say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountServices {
    pub balance: Availability,
    pub transactions: Availability,
    /// Electronic account statements (documents).
    pub statements: Availability,
    pub transfers: Availability,
    pub instant_transfers: Availability,
    /// Transfers on a later date.
    pub scheduled_transfers: Availability,
    /// Listing and creating standing orders.
    pub standing_orders: Availability,
    /// Changing standing orders.
    pub standing_order_changes: Availability,
    /// What a change of a standing order may touch, where changes are
    /// offered and the bank says.
    pub standing_order_change_rules: Option<StandingOrderChangeRules>,
    /// Verification of Payee for the account's transfers.
    pub payee_verification: Availability,
    /// Lead days of a transfer on a later date, if the bank says.
    pub scheduled_transfer_lead_days: Option<LeadDays>,
    /// Lead days of a new standing order, if the bank says.
    pub standing_order_lead_days: Option<LeadDays>,
    /// Lead days of a change of a standing order that applies from a
    /// later execution on; `None`: a change applies from the next one.
    pub standing_order_dated_changes: Option<LeadDays>,
    /// Lead days of a deletion of a standing order from a later execution
    /// on; `None`: a deletion applies at once.
    pub standing_order_dated_deletions: Option<LeadDays>,
    /// For how many days back the bank keeps the account's transactions,
    /// if it says: an older start is cut to it.
    pub retention_days: Option<u16>,
    /// Statements of the holdings of a securities account.
    pub holdings: Availability,
    /// Whether the bank asks for a TAN for a statement of holdings.
    pub holdings_tan_required: bool,
    /// The movements (purchases, sales, transfers) of a securities
    /// account.
    pub depot_movements: Availability,
    /// Whether the bank asks for a TAN every time statements are fetched,
    /// also when a sync fetches them by their schedule. `false` is no
    /// promise; a bank may still ask.
    pub statements_tan_required: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_service_not_offered_is_unusable() {
        assert!(Availability::Offered.is_usable());
        assert!(Availability::BankDecides.is_usable());
        assert!(!Availability::NotOffered.is_usable());
    }
}
