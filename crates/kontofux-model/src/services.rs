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
    /// The services added since, for accounts ([`BankService`] below 16).
    pub more: MoreServices,
}

/// A service [`MoreServices`] reports on. The number is part of the on-disk
/// format: never change or reuse one, only add. Below 16 they are an
/// account's, from 16 on a login's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BankService {
    /// Transfers to the accounts the bank lists as the user's own.
    InternalTransfer = 0,
    /// One order with several transfers.
    CollectiveTransfer = 1,
    /// One order with several instant transfers.
    CollectiveInstantTransfer = 2,
    /// Returning a direct debit.
    DirectDebitReturn = 3,
    /// Listing the direct debits that can be returned.
    ReturnableDebits = 4,
    /// Listing the transfers on a later date.
    ScheduledTransferList = 5,
    /// Listing the standing orders. Only whether it needs a TAN: that it is
    /// offered says [`AccountServices::standing_orders`].
    StandingOrderList = 6,
    /// Asking where an instant transfer stands.
    InstantTransferStatus = 7,
    TrustedPayeeList = 16,
    TrustedPayeeAddition = 17,
    TrustedPayeeChange = 18,
    TrustedPayeeRemoval = 19,
    ExemptionOrderList = 20,
    ExemptionOrderCreation = 21,
    ExemptionOrderChange = 22,
    ExemptionOrderRemoval = 23,
    PinChange = 24,
    /// Locking the login's online access.
    AccessLock = 25,
}

/// What the bank offers of the services in [`BankService`], a bit for each
/// (1 shifted by its number). A bit this version doesn't know is kept as it
/// is.
///
/// Nothing reported means not offered, unlike the older services of
/// [`AccountServices`], which are tried until the bank says otherwise: none
/// of these is ever tried to see whether it works.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoreServices {
    pub offered: u64,
    /// Offered, but the bank decides for this account or login when it is
    /// used; a bit in `offered` as well means offered.
    pub bank_decides: u64,
    /// The bank asks for a TAN.
    pub needs_tan: u64,
}

impl MoreServices {
    /// Whether the service is offered, by the bank's last report; without
    /// one it isn't.
    pub fn availability(report: Option<MoreServices>, service: BankService) -> Availability {
        let Some(report) = report else {
            return Availability::NotOffered;
        };
        if report.offered & service.bit() != 0 {
            Availability::Offered
        } else if report.bank_decides & service.bit() != 0 {
            Availability::BankDecides
        } else {
            Availability::NotOffered
        }
    }

    /// Whether the bank said that it asks for a TAN.
    pub fn needs_tan(self, service: BankService) -> bool {
        self.needs_tan & service.bit() != 0
    }

    /// Notes what the bank says about a service.
    pub fn set(&mut self, service: BankService, availability: Availability, needs_tan: bool) {
        let bit = service.bit();
        let mark = |bits: &mut u64, on: bool| if on { *bits |= bit } else { *bits &= !bit };
        mark(&mut self.offered, availability == Availability::Offered);
        mark(&mut self.bank_decides, availability == Availability::BankDecides);
        mark(&mut self.needs_tan, needs_tan);
    }
}

/// The bits as numbers of the services, readable for unknown ones too.
impl std::fmt::Debug for MoreServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let numbers = |bits: u64| (0..u64::BITS).filter(|bit| bits & (1 << bit) != 0).collect::<Vec<_>>();
        f.debug_struct("MoreServices")
            .field("offered", &numbers(self.offered))
            .field("bank_decides", &numbers(self.bank_decides))
            .field("needs_tan", &numbers(self.needs_tan))
            .finish()
    }
}

impl AccountServices {
    /// Whether the bank lets the user return direct debits: it lists them
    /// and takes the returns.
    pub fn offers_debit_returns(&self) -> bool {
        [BankService::ReturnableDebits, BankService::DirectDebitReturn]
            .into_iter()
            .all(|service| MoreServices::availability(Some(self.more), service).is_usable())
    }
}

impl BankService {
    const fn bit(self) -> u64 {
        1 << self as u8
    }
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

    /// The numbers are on disk.
    #[test]
    fn services_keep_their_numbers() {
        let numbered = [
            (0, BankService::InternalTransfer),
            (1, BankService::CollectiveTransfer),
            (2, BankService::CollectiveInstantTransfer),
            (3, BankService::DirectDebitReturn),
            (4, BankService::ReturnableDebits),
            (5, BankService::ScheduledTransferList),
            (6, BankService::StandingOrderList),
            (7, BankService::InstantTransferStatus),
            (16, BankService::TrustedPayeeList),
            (17, BankService::TrustedPayeeAddition),
            (18, BankService::TrustedPayeeChange),
            (19, BankService::TrustedPayeeRemoval),
            (20, BankService::ExemptionOrderList),
            (21, BankService::ExemptionOrderCreation),
            (22, BankService::ExemptionOrderChange),
            (23, BankService::ExemptionOrderRemoval),
            (24, BankService::PinChange),
            (25, BankService::AccessLock),
        ];
        for (number, service) in numbered {
            let mut services = MoreServices::default();
            services.set(service, Availability::Offered, true);
            assert_eq!(services, MoreServices { offered: 1 << number, bank_decides: 0, needs_tan: 1 << number });
        }
    }

    #[test]
    fn a_service_nobody_reported_is_not_offered() {
        let service = BankService::InternalTransfer;
        assert_eq!(MoreServices::availability(None, service), Availability::NotOffered, "no report");
        assert_eq!(MoreServices::availability(Some(MoreServices::default()), service), Availability::NotOffered);
    }

    #[test]
    fn offered_wins_over_the_bank_deciding_and_unknown_bits_stay() {
        let service = BankService::DirectDebitReturn;
        let bit = 1 << 3;
        let decides = MoreServices { offered: 0, bank_decides: bit, needs_tan: 0 };
        assert_eq!(MoreServices::availability(Some(decides), service), Availability::BankDecides);
        assert!(!decides.needs_tan(service));
        let both = MoreServices { offered: bit, bank_decides: bit, needs_tan: bit };
        assert_eq!(MoreServices::availability(Some(both), service), Availability::Offered);
        assert!(both.needs_tan(service));

        let unknown = 1 << 63;
        let mut services = MoreServices { offered: unknown | bit, bank_decides: unknown, needs_tan: unknown | bit };
        services.set(service, Availability::BankDecides, false);
        assert_eq!(services, MoreServices { offered: unknown, bank_decides: unknown | bit, needs_tan: unknown });
        assert_eq!(format!("{services:?}"), "MoreServices { offered: [63], bank_decides: [3, 63], needs_tan: [63] }");
    }
}
