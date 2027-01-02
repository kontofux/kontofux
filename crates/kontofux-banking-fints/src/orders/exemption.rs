/* orders/exemption.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Exemption orders: as the bank lists them ([`listed_exemption`]), and the
//! orders that submit, change and delete one. They belong to the login; a new
//! one goes to the bank of its accounts ([`own_bank`]).
//!
//! The bank takes a change or deletion by the order's id, for all entries it
//! lists with it. So right before such an order is sent the list is read again
//! in the same dialog, and only an order that has as many entries as the user
//! saw, one of them the same in every field, is changed or deleted
//! ([`check_order`]). The library compares it with that list once more.
//!
//! The partner's agreement is what the user stated and nothing else: a joint
//! order without it is refused, never given one.

use kontofux_banking::{BankError, Event, PaymentOutcome, Progress, RequestProblem};
use kontofux_fints_banking::ops::{ChangeExemptionOrder, CreateExemptionOrder, DeleteExemptionOrder};
use kontofux_fints_banking::{
    BankCode, ExemptionKind, ExemptionOrder as BankExemption, ExemptionOrderDetails, MaritalStatus as BankStatus,
    OrderId, OrderSummary, PreparedOrder,
};
use kontofux_model::{
    ExemptionChange, ExemptionDetails, ExemptionPlace, HeldExemptionOrder, HeldPayment, ListedExemptionOrder,
    MaritalStatus,
};

use super::convert::{amount_of, order_ref};
use super::invalid;
use super::trusted::{any_account, not_sent};
use crate::access::Connector;
use crate::errors::bank_error;
use crate::listed::exemption_entries;
use crate::login::LoginOperation;
use crate::mapping;

/// The bank code a new order goes to: that of the account it is given with,
/// else the login's.
pub fn own_bank<C: Connector>(login: &LoginOperation<'_, C>) -> String {
    let account = any_account(login.bank.known_accounts()).ok();
    let of_account = account.as_ref().and_then(|account| german_code(account.reference().bank()?));
    of_account.unwrap_or_else(|| login.settings().bank_code.clone())
}

/// The bank code as the app knows it, which knows German ones only.
fn german_code(bank: &BankCode) -> Option<String> {
    (bank.country() == BankCode::GERMANY).then(|| bank.code().to_owned())
}

/// `entry` as the app's, for a login at the bank `own`; `None` if something of
/// it can't be represented: it would say something else without it.
pub fn listed_exemption(entry: &BankExemption, own: &str) -> Option<ListedExemptionOrder> {
    let certificate = match entry.kind() {
        ExemptionKind::Order => false,
        ExemptionKind::Certificate => true,
        _ => return None,
    };
    let bank_code = entry.bank().and_then(german_code);
    let place = match &bank_code {
        _ if entry.bank_is_unclear() => ExemptionPlace::Unclear,
        None if entry.bank().is_some() => ExemptionPlace::Unclear,
        Some(code) if code != own => ExemptionPlace::OtherInstitution,
        _ => ExemptionPlace::LoginBank,
    };
    let status = match entry.marital_status() {
        Some(status) => Some(app_status(status)?),
        None => None,
    };
    let money = |amount: Option<_>| match amount {
        Some(amount) => mapping::money(amount).map(Some),
        None => Some(None),
    };
    let date = |date: Option<_>| match date {
        Some(date) => mapping::date(date).map(Some),
        None => Some(None),
    };
    let listed = ListedExemptionOrder {
        certificate,
        id: entry.id().map(|id| id.as_str().to_owned()),
        institution: entry.institution().map(|name| name.trim().to_owned()).filter(|name| !name.is_empty()),
        bank_code,
        place,
        valid_from: mapping::date(entry.valid_from())?,
        valid_to: date(entry.valid_to())?,
        amount: money(entry.amount())?,
        marital_status: status,
        used: money(entry.used())?,
        remaining: money(entry.remaining())?,
        submitted: date(entry.submitted())?,
        has_unread_entry: false,
    };
    listed.is_usable().then_some(listed)
}

/// The first `most` of `entries` that can be represented, for a login at the
/// bank `own`. Where the bank lists another entry of the same order that isn't
/// among them, they say so: the check before sending counts it, and it may say what
/// holds now.
pub fn listed_exemptions(entries: &[BankExemption], own: &str, most: usize) -> Vec<ListedExemptionOrder> {
    let mut listed = Vec::new();
    let mut unread = Vec::new();
    for entry in entries {
        match listed_exemption(entry, own).filter(|_| listed.len() < most) {
            Some(order) => listed.push((entry, order)),
            None => unread.push(entry),
        }
    }
    let is_of = |entry: &BankExemption, other: &&BankExemption| {
        entry.id().is_some_and(|id| is_entry_of(other, id.as_str(), entry.bank().map(german_code)))
    };
    let mark = |(entry, order)| {
        let has_unread_entry = unread.iter().any(|other| is_of(entry, other));
        ListedExemptionOrder { has_unread_entry, ..order }
    };
    listed.into_iter().map(mark).collect()
}

/// Whether `entry` is one of the order `id` at the institution `bank`.
fn is_entry_of(entry: &BankExemption, id: &str, bank: Option<Option<String>>) -> bool {
    entry.id().map(OrderId::as_str) == Some(id) && entry.bank().map(german_code) == bank
}

fn app_status(status: BankStatus) -> Option<MaritalStatus> {
    Some(match status {
        BankStatus::Single => MaritalStatus::Single,
        BankStatus::MarriedJointly => MaritalStatus::MarriedJointly,
        BankStatus::MarriedSeparately => MaritalStatus::MarriedSeparately,
        BankStatus::Divorced => MaritalStatus::Divorced,
        BankStatus::Separated => MaritalStatus::Separated,
        BankStatus::Widowed => MaritalStatus::Widowed,
        _ => return None,
    })
}

fn bank_status(status: MaritalStatus) -> BankStatus {
    match status {
        MaritalStatus::Single => BankStatus::Single,
        MaritalStatus::MarriedJointly => BankStatus::MarriedJointly,
        MaritalStatus::MarriedSeparately => BankStatus::MarriedSeparately,
        MaritalStatus::Divorced => BankStatus::Divorced,
        MaritalStatus::Separated => BankStatus::Separated,
        MaritalStatus::Widowed => BankStatus::Widowed,
    }
}

fn bank_date(date: kontofux_model::Date) -> Result<kontofux_fints_banking::Date, BankError> {
    mapping::bank_date(date).ok_or_else(|| invalid("the day"))
}

/// The order at the bank in the library's terms: everything the bank is told
/// of it, nothing else.
fn bank_order(held: &HeldExemptionOrder) -> Result<BankExemption, BankError> {
    let id = OrderId::new(&held.id).map_err(|_| invalid("the exemption order's id"))?;
    let mut order = BankExemption::new(id, bank_date(held.valid_from)?, amount_of(held.amount)?);
    if let Some(code) = &held.bank_code {
        order = order.at_bank(BankCode::germany(code).map_err(|_| invalid("the institution's bank code"))?);
    }
    if let Some(valid_to) = held.valid_to {
        order = order.with_valid_to(bank_date(valid_to)?);
    }
    if let Some(status) = held.marital_status {
        order = order.with_marital_status(bank_status(status));
    }
    if let Some(submitted) = held.submitted {
        order = order.with_submitted(bank_date(submitted)?);
    }
    Ok(order)
}

fn bank_details(details: &ExemptionDetails) -> Result<ExemptionOrderDetails, BankError> {
    let status = bank_status(details.marital_status);
    let mut declared = ExemptionOrderDetails::new(amount_of(details.amount)?, bank_date(details.valid_from)?, status);
    if let Some(valid_to) = details.valid_to {
        declared = declared.until(bank_date(valid_to)?);
    }
    Ok(if details.partner_consent { declared.with_partner_consent() } else { declared })
}

/// Prepares a new order.
pub fn create<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    details: &ExemptionDetails,
    reference: u64,
) -> Result<PreparedOrder<CreateExemptionOrder>, BankError> {
    let account = any_account(login.bank.known_accounts())?;
    login
        .bank
        .prepare_exemption_order(&account, &bank_details(details)?, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// Prepares the change of `held` to `details`.
pub fn change<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    held: &HeldExemptionOrder,
    details: &ExemptionDetails,
    reference: u64,
) -> Result<PreparedOrder<ChangeExemptionOrder>, BankError> {
    let account = any_account(login.bank.known_accounts())?;
    let (order, details) = (bank_order(held)?, bank_details(details)?);
    login
        .bank
        .prepare_change_exemption_order(&account, &order, &details, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// Prepares the deletion of `held`.
pub fn delete<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    held: &HeldExemptionOrder,
    partner_consent: bool,
    reference: u64,
) -> Result<PreparedOrder<DeleteExemptionOrder>, BankError> {
    let account = any_account(login.bank.known_accounts())?;
    login
        .bank
        .prepare_delete_exemption_order(&account, &bank_order(held)?, partner_consent, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// What an order does to the exemption orders, as the library's summary has
/// it; `None` if that isn't an order the app can represent.
pub fn shown_order(summary: &OrderSummary) -> Option<ExemptionChange> {
    let shown = summary.exemption_order()?;
    // Where it goes is its bank code; whose that is doesn't matter here.
    let held = match shown.order() {
        Some(order) => Some(listed_exemption(order, "")?.held()?),
        None => None,
    };
    let details = match shown.details() {
        Some(details) => Some(ExemptionDetails {
            amount: mapping::money(details.amount())?,
            valid_from: mapping::date(details.valid_from())?,
            valid_to: match details.valid_to() {
                Some(date) => Some(mapping::date(date)?),
                None => None,
            },
            marital_status: app_status(details.marital_status())?,
            partner_consent: shown.partner_consent(),
        }),
        None => None,
    };
    match (held, details) {
        (None, Some(details)) => Some(ExemptionChange::Create(details)),
        (Some(held), Some(details)) => Some(ExemptionChange::Change { held, details }),
        (Some(held), None) => Some(ExemptionChange::Delete { held, partner_consent: shown.partner_consent() }),
        (None, None) => None,
    }
}

/// The amount exempted from then on, or no longer, as a payment to nobody.
pub fn amount_only(order: &ExemptionChange) -> HeldPayment {
    HeldPayment {
        payee_name: String::new(),
        payee_iban: String::new(),
        payee_bic: None,
        amount: order.amount(),
        purpose: String::new(),
        end_to_end_reference: None,
    }
}

/// Reads the list and compares `held`, which an order is about to change or
/// delete, with what the bank has now: one entry must say the same in every
/// field, and as many entries as the user saw must be the order. What was used
/// meanwhile doesn't matter.
///
/// # Errors
///
/// What that means for the order, which wasn't sent: also where the list
/// can't be read, or the user gives up the TAN for it.
pub fn check_order<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    held: &HeldExemptionOrder,
    listed_times: u32,
) -> Result<(), PaymentOutcome> {
    login.op().emit(Event::Progress(Progress::ExemptionOrders));
    let entries = exemption_entries(login).map_err(|failure| not_sent(failure.into()))?;
    let own = own_bank(login);
    // An entry with its id that can't be read is one the user didn't see.
    let of_order = |entry: &&BankExemption| is_entry_of(entry, &held.id, held.bank_code.clone().map(Some));
    let of_order: Vec<&BankExemption> = entries.iter().filter(of_order).collect();
    let unchanged =
        of_order.iter().any(|entry| listed_exemption(entry, &own).is_some_and(|listed| listed.is_still(held)));
    if !unchanged || u32::try_from(of_order.len()) != Ok(listed_times) {
        let changed = "the bank lists the exemption order otherwise now";
        return Err(not_sent(BankError::invalid_request(RequestProblem::ListedEntryChanged, changed)));
    }
    Ok(())
}
