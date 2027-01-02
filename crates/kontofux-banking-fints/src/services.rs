/* services.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the bank offers each account, from the bank's and the user's
//! parameter data the login's record holds (docs/architecture.md, "Data mapping"):
//! the app offers only that, instead of knowing what a protocol version
//! can do. Reported to the app with every request on an existing login
//! ([`report`]).
//!
//! Whether a depot's holdings (`HKWPD`) and movements (`HKWDU`) need a TAN
//! is known only from the bank's parameters, not whether the bank then asks
//! for one (it may waive it). "Synchronize All" leaves out what would ask for
//! a TAN each time, and no more than that:
//!
//! - the holdings where the bank requires a TAN for them and the user's
//!   parameters permit them for the account. Where those leave it to the
//!   bank, they are read, as Kontofux 0.0.2 did: the bank may not ask.
//! - the movements where the bank requires a TAN for them, as the helper
//!   decides with the parameters it has at that moment ([`movements_need_tan`]).
//!
//! For electronic statements the report says whether the bank requires a
//! TAN each time ([`statements_need_tan`]): fetched along with a sync, the
//! TAN is asked like any other, and the app says so where the schedule is
//! set.

use std::fmt;

use kontofux_banking::types::{AccountServicesReport, LoginReport};
use kontofux_fints_banking::{
    Account, Availability as Offer, Capabilities, Permission, SegmentId, Service, StandingOrderChanges,
    StatementFormat, TanNeed,
};
use kontofux_model::{
    AccountServices, Availability, BankService, LeadDays, MoreServices, StandingOrderChangeRules, TrustedPayeeParts,
};

use crate::identity;

/// The report on `accounts` (the login's accounts) by `capabilities`.
pub fn report(capabilities: &Capabilities<'_>, accounts: &[Account]) -> LoginReport {
    let accounts = accounts
        .iter()
        .map(|account| AccountServicesReport {
            account: identity::account_ref(account),
            services: of_account(capabilities, account),
        })
        .collect();
    LoginReport { accounts, tracked_orders: Vec::new(), services: of_login(capabilities) }
}

/// What the bank offers for the login itself, of what the library can do.
fn of_login(capabilities: &Capabilities<'_>) -> MoreServices {
    let mut services = MoreServices::default();
    let offered = [
        (BankService::PinChange, Service::PinChange),
        (BankService::TrustedPayeeList, Service::TrustedPayees),
        (BankService::TrustedPayeeAddition, Service::AddTrustedPayee),
        (BankService::TrustedPayeeRemoval, Service::RemoveTrustedPayee),
        (BankService::ExemptionOrderList, Service::ExemptionOrders),
        (BankService::ExemptionOrderCreation, Service::CreateExemptionOrder),
        (BankService::ExemptionOrderChange, Service::ChangeExemptionOrder),
        (BankService::ExemptionOrderRemoval, Service::DeleteExemptionOrder),
    ];
    for (service, order) in offered {
        note(&mut services, service, capabilities.service(order, None));
    }
    if changeable_parts(capabilities).is_some() {
        note(&mut services, BankService::TrustedPayeeChange, capabilities.service(Service::ChangeTrustedPayee, None));
    }
    services
}

/// What of a trusted payee the bank lets a change touch; `None` if nothing.
pub fn changeable_parts(capabilities: &Capabilities<'_>) -> Option<TrustedPayeeParts> {
    let offer = availability(capabilities.service(Service::ChangeTrustedPayee, None));
    let changes = capabilities.trusted_payee_changes().filter(|_| offer.is_usable())?;
    let parts = TrustedPayeeParts { entry_name: changes.entry_name, name: changes.name, account: changes.account };
    (!parts.is_empty()).then_some(parts)
}

/// Notes the bank's `offer` of `service`.
fn note(services: &mut MoreServices, service: BankService, offer: Offer) {
    services.set(service, availability(offer), matches!(offer, Offer::Offered { tan: TanNeed::Required }));
}

/// What the bank offers `account`.
pub fn of_account(capabilities: &Capabilities<'_>, account: &Account) -> AccountServices {
    let service = |service| availability(capabilities.service(service, Some(account)));
    let standing_orders = service(Service::StandingOrders);
    let securities = capabilities.service(Service::Securities, Some(account));
    let holdings = availability(securities);
    let changes = capabilities.standing_order_changes().filter(|_| standing_orders.is_usable());
    let standing_order_changes = if changes.is_some() { standing_orders } else { Availability::NotOffered };
    AccountServices {
        balance: service(Service::Balance),
        transactions: service(Service::Statement),
        statements: service(Service::ElectronicStatements),
        transfers: service(Service::Transfer),
        instant_transfers: service(Service::InstantTransfer),
        scheduled_transfers: service(Service::ScheduledTransfer),
        standing_orders,
        standing_order_changes,
        standing_order_change_rules: changes.map(change_rules),
        payee_verification: availability(capabilities.payee_verification()),
        scheduled_transfer_lead_days: lead_days(capabilities, Service::ScheduledTransfer),
        standing_order_lead_days: lead_days(capabilities, Service::StandingOrders),
        standing_order_dated_changes: changes
            .filter(|changes| changes.max_scheduled_changes > 0)
            .map(|changes| LeadDays { min: changes.min_lead_days, max: changes.max_lead_days }),
        standing_order_dated_deletions: capabilities
            .standing_order_deletion()
            .filter(|deletion| deletion.dated && standing_orders.is_usable())
            .map(|deletion| LeadDays { min: deletion.min_lead_days, max: deletion.max_lead_days }),
        retention_days: retention_days(capabilities),
        holdings,
        holdings_tan_required: matches!(securities, Offer::Offered { tan: TanNeed::Required }),
        depot_movements: service(Service::SecuritiesTransactions),
        statements_tan_required: statements_need_tan(capabilities),
        more: more(capabilities, account),
    }
}

/// The services added to [`AccountServices`] since, of what the library can
/// do.
fn more(capabilities: &Capabilities<'_>, account: &Account) -> MoreServices {
    let mut services = MoreServices::default();
    let orders = [
        (BankService::CollectiveTransfer, Service::BatchTransfer),
        (BankService::CollectiveInstantTransfer, Service::InstantBatchTransfer),
        (BankService::InstantTransferStatus, Service::InstantStatus),
        (BankService::DirectDebitReturn, Service::DebitReturn),
        (BankService::ReturnableDebits, Service::ReturnableDebits),
    ];
    for (service, order) in orders {
        note(&mut services, service, capabilities.service(order, Some(account)));
    }
    // The bank says with each internal transfer which accounts it may go to,
    // and the user isn't asked for a TAN of its own for that.
    if capabilities.segment_tan_need(INTERNAL_RECIPIENTS) != TanNeed::Required {
        let offer = capabilities.service(Service::InternalTransfer, Some(account));
        note(&mut services, BankService::InternalTransfer, offer);
    }
    let lists = [
        (BankService::ScheduledTransferList, HeldList::ScheduledTransfers),
        (BankService::StandingOrderList, HeldList::StandingOrders),
    ];
    for (service, list) in lists {
        let (offer, needs_tan) = held_list(capabilities, account, list);
        services.set(service, offer, needs_tan);
    }
    services
}

/// A list of the orders a bank holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldList {
    StandingOrders,
    ScheduledTransfers,
}

impl HeldList {
    /// The request segment.
    fn segment(self) -> SegmentId {
        SegmentId::from_static(match self {
            Self::StandingOrders => "HKCDB",
            Self::ScheduledTransfers => "HKCSB",
        })
    }
}

/// For the log.
impl fmt::Display for HeldList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StandingOrders => "standing orders",
            Self::ScheduledTransfers => "transfers on a later date",
        })
    }
}

/// Whether the bank lists `list` for `account`, and whether it requires a TAN
/// each time. The parameters name every order the bank takes with PIN and TAN
/// (`HIPINS`); whether in a version the library knows shows only when it is
/// asked for.
pub fn held_list(capabilities: &Capabilities<'_>, account: &Account, list: HeldList) -> (Availability, bool) {
    let need = capabilities.segment_tan_need(list.segment());
    let offer = match account.permission(list.segment()) {
        _ if need == TanNeed::Unknown => Availability::NotOffered,
        Permission::NotPermitted => Availability::NotOffered,
        Permission::Permitted => Availability::Offered,
        _ => Availability::BankDecides,
    };
    (offer, offer.is_usable() && need == TanNeed::Required)
}

/// The request segment of a depot's movements.
const DEPOT_TRANSACTIONS: SegmentId = SegmentId::from_static("HKWDU");

/// Whether the bank's parameters require a TAN each time it sends a
/// depot's movements.
pub fn movements_need_tan(capabilities: &Capabilities<'_>) -> bool {
    capabilities.segment_tan_need(DEPOT_TRANSACTIONS) == TanNeed::Required
}

/// The request segment of the accounts internal transfers may go to.
pub(crate) const INTERNAL_RECIPIENTS: SegmentId = SegmentId::from_static("HKCUB");

/// The request segment of an internal transfer.
pub(crate) const INTERNAL_TRANSFER: SegmentId = SegmentId::from_static("HKCUM");

/// The orders [`noted_orders`] names, by their request segments: the bank's own
/// list of pending transactions (HKVMK), the accounts it takes internal
/// transfers to (HKCUB) and such a transfer (HKCUM), and the messages in its
/// mailbox (HKPOF). Kontofux doesn't use the last.
const NOTED_ORDERS: [&str; 4] = ["HKVMK", "HKCUB", "HKCUM", "HKPOF"];

/// Which of a few orders the bank's parameters offer (`NOTED_ORDERS`), whether
/// they want a TAN for them, and what the user's say of `account`; for the log.
///
/// The parameters list every order the bank takes with PIN and TAN, with
/// whether it needs a TAN (`HIPINS`): also those the library doesn't know, in
/// whatever version.
pub fn noted_orders(capabilities: &Capabilities<'_>, account: &Account) -> String {
    let noted = NOTED_ORDERS.map(|order| {
        let segment = SegmentId::from_static(order);
        let tan = match capabilities.segment_tan_need(segment) {
            TanNeed::Required => "with a TAN",
            TanNeed::NotRequired => "without a TAN",
            _ => return format!("{order} not offered"),
        };
        let permission = match account.permission(segment) {
            Permission::Permitted => "",
            Permission::NotPermitted => ", but not for this account",
            _ => ", not said if for this account",
        };
        format!("{order} {tan}{permission}")
    });
    noted.join("; ")
}

/// The request segments of electronic statements: as PDF documents, which
/// the library prefers, and in other formats.
const PDF_STATEMENTS: SegmentId = SegmentId::from_static("HKEKP");
const STATEMENTS: SegmentId = SegmentId::from_static("HKEKA");

/// Whether the bank's parameters require a TAN each time it sends
/// electronic statements. `false` is no promise: a bank may ask for one all
/// the same, e.g. every 180 days.
pub fn statements_need_tan(capabilities: &Capabilities<'_>) -> bool {
    let need = match capabilities.segment_tan_need(PDF_STATEMENTS) {
        TanNeed::Unknown => capabilities.segment_tan_need(STATEMENTS),
        known => known,
    };
    need == TanNeed::Required
}

/// What the bank's parameters let a change of a standing order touch.
fn change_rules(changes: StandingOrderChanges) -> StandingOrderChangeRules {
    StandingOrderChangeRules {
        payee_name: changes.creditor,
        payee_account: changes.creditor_account,
        amount: changes.amount,
        purpose: changes.remittance,
        first_execution: changes.first_date,
        period: changes.unit,
        cycle: changes.rhythm,
        execution_day: changes.day,
        last_execution: changes.last_date,
    }
}

fn availability(offer: Offer) -> Availability {
    match offer {
        Offer::Offered { .. } => Availability::Offered,
        Offer::BankDecides => Availability::BankDecides,
        // And whatever a later library version adds: not offered until
        // this adapter knows it.
        _ => Availability::NotOffered,
    }
}

fn lead_days(capabilities: &Capabilities<'_>, service: Service) -> Option<LeadDays> {
    capabilities.lead_days(service).map(|days| LeadDays { min: *days.start(), max: *days.end() })
}

/// The retention of the format the library reads transactions in: camt
/// where the bank offers both.
fn retention_days(capabilities: &Capabilities<'_>) -> Option<u16> {
    let formats = capabilities.statement_formats();
    let format = if formats.contains(&StatementFormat::Camt) { StatementFormat::Camt } else { StatementFormat::Mt940 };
    formats.contains(&format).then(|| capabilities.statement_retention_days(format)).flatten()
}
