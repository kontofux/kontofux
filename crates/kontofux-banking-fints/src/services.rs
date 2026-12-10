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
//! A depot's movements (`HKWDU`) have no service of the library's: they
//! are offered where the user parameter data permit them for the account,
//! left to the bank where they don't say.

use kontofux_banking::types::{AccountServicesReport, LoginReport};
use kontofux_fints_banking::{
    Account, Availability as Offer, Capabilities, Permission, SegmentId, Service, StandingOrderChanges,
    StatementFormat, TanNeed,
};
use kontofux_model::{AccountServices, Availability, LeadDays, StandingOrderChangeRules};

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
    LoginReport { accounts, tracked_orders: Vec::new() }
}

/// What the bank offers `account`.
pub fn of_account(capabilities: &Capabilities<'_>, account: &Account) -> AccountServices {
    let service = |service| availability(capabilities.service(service, Some(account)));
    let standing_orders = service(Service::StandingOrders);
    let holdings = capabilities.service(Service::Securities, Some(account));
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
        holdings: availability(holdings),
        holdings_tan_required: matches!(holdings, Offer::Offered { tan: TanNeed::Required }),
        depot_movements: permission(account.permission(DEPOT_TRANSACTIONS)),
    }
}

/// The request segment of a depot's movements.
const DEPOT_TRANSACTIONS: SegmentId = SegmentId::from_static("HKWDU");

fn permission(permission: Permission) -> Availability {
    match permission {
        Permission::Permitted => Availability::Offered,
        Permission::BankDecides => Availability::BankDecides,
        // And whatever a later library version adds.
        _ => Availability::NotOffered,
    }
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
