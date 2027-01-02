/* orders/trusted.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The payees a login trusts: as the bank lists them ([`listed_payee`]), and
//! the orders that add, change and remove one. They belong to the login; some
//! banks want one of its accounts named all the same ([`any_account`]).
//!
//! The bank takes a change or removal by the entry's id, and a short id may
//! be another entry's since the user saw the list. So right before such an
//! order is sent the list is read again in the same dialog, and only an entry
//! that says what the user saw in every field is changed or removed
//! ([`check_entry`]). The library compares it with that list once more.

use kontofux_banking::{BankError, BankErrorKind, Event, PaymentOutcome, Progress, RequestProblem};
use kontofux_fints_banking::ops::{AddTrustedPayee, ChangeTrustedPayee, RemoveTrustedPayee};
use kontofux_fints_banking::{
    Account, AccountRef, Bic, Iban, OrderId, OrderSummary, PreparedOrder, TrustedPayee as BankPayee,
    TrustedPayeeDetails as BankDetails,
};
use kontofux_model::{Currency, HeldPayment, Money, TrustedPayee, TrustedPayeeDetails, TrustedPayeeOrder};

use super::convert::order_ref;
use super::invalid;
use crate::access::Connector;
use crate::errors::bank_error;
use crate::listed::trusted_entries;
use crate::login::LoginOperation;

/// The account named for the login where the bank wants one: the first with an
/// IBAN, always the same for the same accounts.
///
/// # Errors
///
/// [`BankErrorKind::NotFound`] for a login without accounts.
pub fn any_account(accounts: &[Account]) -> Result<Account, BankError> {
    let with_iban = accounts.iter().find(|account| account.reference().iban().is_some());
    let none = || BankError::new(BankErrorKind::NotFound, "the login has no account");
    with_iban.or(accounts.first()).cloned().ok_or_else(none)
}

/// `entry` as the app's; `None` for one that can't be named in an order as it
/// is. The bank may name an account without an IBAN, which the app can't show:
/// then the entry has none.
pub fn listed_payee(entry: &BankPayee) -> Option<TrustedPayee> {
    let account = entry.account().filter(|account| account.iban().is_some());
    let listed = TrustedPayee {
        id: entry.id().as_str().to_owned(),
        entry_name: entry.entry_name().map(str::to_owned),
        name: entry.name().map(str::to_owned),
        iban: account.and_then(AccountRef::iban).map(|iban| iban.as_str().to_owned()),
        bic: account.and_then(AccountRef::bic).map(|bic| bic.as_str().to_owned()),
    };
    listed.is_usable().then_some(listed)
}

/// The entry in the library's terms: everything the bank listed, nothing else.
fn bank_payee(entry: &TrustedPayee) -> Result<BankPayee, BankError> {
    let mut payee = BankPayee::from_id(OrderId::new(&entry.id).map_err(|_| invalid("the entry's id"))?);
    if let Some(entry_name) = &entry.entry_name {
        payee = payee.with_entry_name(entry_name.as_str());
    }
    if let Some(name) = &entry.name {
        payee = payee.with_name(name.as_str());
    }
    if let Some(iban) = &entry.iban {
        payee = payee.with_account(AccountRef::sepa(bank_iban(iban)?, bank_bic(entry.bic.as_deref())?));
    }
    Ok(payee)
}

fn bank_details(details: &TrustedPayeeDetails) -> Result<BankDetails, BankError> {
    let named = BankDetails::new(details.name.as_str(), bank_iban(&details.iban)?).called(details.entry_name.as_str());
    Ok(match bank_bic(details.bic.as_deref())? {
        Some(bic) => named.with_bic(bic),
        None => named,
    })
}

fn bank_iban(iban: &str) -> Result<Iban, BankError> {
    Iban::parse(iban).map_err(|_| invalid("the trusted payee's IBAN"))
}

fn bank_bic(bic: Option<&str>) -> Result<Option<Bic>, BankError> {
    bic.map(Bic::parse).transpose().map_err(|_| invalid("the trusted payee's BIC"))
}

/// Prepares a new entry.
pub fn add<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    details: &TrustedPayeeDetails,
    reference: u64,
) -> Result<PreparedOrder<AddTrustedPayee>, BankError> {
    let account = any_account(login.bank.known_accounts())?;
    login
        .bank
        .prepare_add_trusted_payee(&account, &bank_details(details)?, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// Prepares the change of `entry` to `details`.
pub fn change<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    entry: &TrustedPayee,
    details: &TrustedPayeeDetails,
    reference: u64,
) -> Result<PreparedOrder<ChangeTrustedPayee>, BankError> {
    let account = any_account(login.bank.known_accounts())?;
    let (entry, details) = (bank_payee(entry)?, bank_details(details)?);
    login
        .bank
        .prepare_change_trusted_payee(&account, &entry, &details, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// Prepares the removal of `entry`.
pub fn remove<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    entry: &TrustedPayee,
    reference: u64,
) -> Result<PreparedOrder<RemoveTrustedPayee>, BankError> {
    let account = any_account(login.bank.known_accounts())?;
    login
        .bank
        .prepare_remove_trusted_payee(&account, &bank_payee(entry)?, Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}

/// What an order does to the trusted payees, as the library's summary has it;
/// `None` if that isn't an order the app can represent.
pub fn shown_order(summary: &OrderSummary) -> Option<TrustedPayeeOrder> {
    let shown = summary.trusted_payee()?;
    let details = shown.details().map(|details| TrustedPayeeDetails {
        entry_name: details.entry_name().to_owned(),
        name: details.name().to_owned(),
        iban: details.iban().as_str().to_owned(),
        bic: details.bic().map(|bic| bic.as_str().to_owned()),
    });
    match (shown.entry(), details) {
        (None, Some(details)) => Some(TrustedPayeeOrder::Add(details)),
        (Some(entry), Some(details)) => Some(TrustedPayeeOrder::Change { entry: listed_payee(entry)?, details }),
        (Some(entry), None) => Some(TrustedPayeeOrder::Remove(listed_payee(entry)?)),
        (None, None) => None,
    }
}

/// The payee trusted from then on, or no longer, as a payment of nothing.
pub fn payee_of(order: TrustedPayeeOrder) -> HeldPayment {
    let (payee_name, payee_iban, payee_bic) = match order {
        TrustedPayeeOrder::Add(details) | TrustedPayeeOrder::Change { details, .. } => {
            (details.name, details.iban, details.bic)
        }
        TrustedPayeeOrder::Remove(entry) => (entry.name.unwrap_or_default(), entry.iban.unwrap_or_default(), entry.bic),
    };
    HeldPayment {
        payee_name,
        payee_iban,
        payee_bic,
        amount: Money::zero(Currency::EUR),
        purpose: String::new(),
        end_to_end_reference: None,
    }
}

/// Reads the list and compares `entry`, which an order is about to change or
/// remove, with what the bank has now. It must list exactly one entry with its
/// id, and that must say the same in every field.
///
/// # Errors
///
/// What that means for the order, which wasn't sent: also where the list
/// can't be read, or the user gives up the TAN for it.
pub fn check_entry<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    entry: &TrustedPayee,
) -> Result<(), PaymentOutcome> {
    login.op().emit(Event::Progress(Progress::TrustedPayees));
    let account = any_account(login.bank.known_accounts()).map_err(not_sent)?;
    let listed = trusted_entries(login, &account).map_err(|failure| not_sent(failure.into()))?;
    let with_id: Vec<&BankPayee> = listed.iter().filter(|listed| listed.id().as_str() == entry.id).collect();
    let [now] = with_id.as_slice() else { return Err(not_sent(changed())) };
    if listed_payee(now).as_ref() != Some(entry) {
        return Err(not_sent(changed()));
    }
    Ok(())
}

/// What `error`, before an order left, means for it.
pub(super) fn not_sent(error: BankError) -> PaymentOutcome {
    match error.kind {
        BankErrorKind::Cancelled => PaymentOutcome::Cancelled,
        _ => PaymentOutcome::NotSent(error),
    }
}

fn changed() -> BankError {
    BankError::invalid_request(RequestProblem::ListedEntryChanged, "the bank lists the trusted payee otherwise now")
}
