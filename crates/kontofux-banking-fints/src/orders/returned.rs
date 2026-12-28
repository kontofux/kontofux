/* orders/returned.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Direct debits to return: as the bank lists them ([`listed_debit`]), and
//! the return of one ([`return_debit`]), which names the debit with
//! everything the list said, as the bank wants it. Whether the bank finds a
//! debit by its id or by its data is for the library to say.

use kontofux_banking::{BankError, Validate};
use kontofux_fints_banking::ops::ReturnDirectDebit;
use kontofux_fints_banking::{Account, AccountRef, Bic, Iban, OrderId, PreparedOrder, Time};
use kontofux_fints_banking::{ReturnReason as BankReason, ReturnableDebit as BankDebit};
use kontofux_model::extras::TimeOfDay;
use kontofux_model::{DebitDetails, HeldPayment, ReturnReason, ReturnableDebit};

use super::convert::{amount_of, order_ref};
use super::invalid;
use crate::access::Connector;
use crate::errors::bank_error;
use crate::login::LoginOperation;
use crate::mapping;

/// What identifies `debit`; `None` if the app can't represent its date.
pub fn details_of(debit: &BankDebit) -> Option<DebitDetails> {
    let time = |time: Time| {
        let seconds = u32::from(time.hour()) * 3600 + u32::from(time.minute()) * 60 + u32::from(time.second());
        TimeOfDay::new(seconds, None).ok()
    };
    Some(DebitDetails {
        booked_on: mapping::date(debit.booked())?,
        booked_time: debit.booked_time().and_then(time),
        bank_id: debit.order_id().map(|id| id.as_str().to_owned()),
        transaction_code: debit.transaction_code().map(str::to_owned),
        mandate_reference: debit.mandate_id().map(str::to_owned),
        creditor_id: debit.creditor_id().map(str::to_owned),
        value_date: debit.value_date().and_then(mapping::date),
    })
}

/// What `debit` paid, to its creditor; `None` for an amount the app can't
/// represent.
pub fn payment_of(debit: &BankDebit) -> Option<HeldPayment> {
    let creditor = debit.creditor_account();
    Some(HeldPayment {
        payee_name: debit.creditor_name().unwrap_or_default().to_owned(),
        payee_iban: creditor
            .and_then(|account| account.iban())
            .map(|iban| iban.as_str().to_owned())
            .unwrap_or_default(),
        payee_bic: creditor.and_then(|account| account.bic()).map(|bic| bic.as_str().to_owned()),
        amount: mapping::money(debit.amount())?,
        purpose: debit.purpose().unwrap_or_default().to_owned(),
        end_to_end_reference: debit.end_to_end_id().map(str::to_owned),
    })
}

/// `debit` as the app's, if it is one of `account`; `None` for one it can't
/// represent.
pub fn listed_debit(account: &Account, debit: &BankDebit) -> Option<ReturnableDebit> {
    let of_account = debit.account().iban().is_some() && debit.account().iban() == account.reference().iban();
    if !of_account {
        return None;
    }
    let listed = ReturnableDebit {
        payment: payment_of(debit)?,
        details: details_of(debit)?,
        returned: debit.is_returned(),
        returned_on: debit.returned_on().and_then(mapping::date),
    };
    listed.validate().ok()?;
    Some(listed)
}

/// The reason as the app's; `None` for one it doesn't know.
pub fn reason_of(reason: BankReason) -> Option<ReturnReason> {
    match reason {
        BankReason::NoMandate => Some(ReturnReason::NoMandate),
        BankReason::Disputed => Some(ReturnReason::Disputed),
        _ => None,
    }
}

/// The debit of `account` with this `payment` and these `details` in the
/// library's terms: everything the bank listed, nothing else.
fn bank_debit(account: &Account, payment: &HeldPayment, details: &DebitDetails) -> Result<BankDebit, BankError> {
    let booked = mapping::bank_date(details.booked_on).ok_or_else(|| invalid("the booking date"))?;
    let mut debit = BankDebit::new(account, booked, amount_of(payment.amount)?);
    if let Some(time) = details.booked_time {
        let part = |value: u32| u8::try_from(value).map_err(|_| invalid("the booking time"));
        let seconds = time.seconds();
        let time = Time::new(part(seconds / 3600)?, part(seconds / 60 % 60)?, part(seconds % 60)?);
        debit = debit.with_booked_time(time.map_err(|_| invalid("the booking time"))?);
    }
    let creditor = match (payment.payee_iban.as_str(), payment.payee_bic.as_deref()) {
        ("", None) => None,
        ("", Some(_)) => return Err(invalid("the creditor's IBAN")),
        (iban, bic) => {
            let iban = Iban::parse(iban).map_err(|_| invalid("the creditor's IBAN"))?;
            let bic = bic.map(Bic::parse).transpose().map_err(|_| invalid("the creditor's BIC"))?;
            Some(AccountRef::sepa(iban, bic))
        }
    };
    debit = match (payment.payee_name.as_str(), creditor) {
        ("", None) => debit,
        ("", Some(account)) => debit.with_creditor_account(account),
        (name, account) => debit.with_creditor(name, account),
    };
    if let Some(code) = &details.transaction_code {
        debit = debit.with_transaction_code(code);
    }
    if let Some(reference) = &payment.end_to_end_reference {
        debit = debit.with_end_to_end_id(reference);
    }
    if let Some(mandate) = &details.mandate_reference {
        debit = debit.with_mandate_id(mandate);
    }
    if let Some(creditor_id) = &details.creditor_id {
        debit = debit.with_creditor_id(creditor_id);
    }
    if !payment.purpose.is_empty() {
        debit = debit.with_purpose(&payment.purpose);
    }
    if let Some(id) = &details.bank_id {
        debit = debit.with_order_id(OrderId::new(id).map_err(|_| invalid("the bank's id of the debit"))?);
    }
    if let Some(date) = details.value_date {
        debit = debit.with_value_date(mapping::bank_date(date).ok_or_else(|| invalid("the value date"))?);
    }
    Ok(debit)
}

/// Prepares the return of the debit for `reason`.
pub fn return_debit<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
    (payment, details): (&HeldPayment, &DebitDetails),
    reason: ReturnReason,
    reference: u64,
) -> Result<PreparedOrder<ReturnDirectDebit>, BankError> {
    let debit = bank_debit(account, payment, details)?;
    let reason = match reason {
        ReturnReason::NoMandate => BankReason::NoMandate,
        ReturnReason::Disputed => BankReason::Disputed,
    };
    login
        .bank
        .prepare_debit_return(&debit, Some(reason), Some(order_ref(reference)?))
        .map_err(|error| bank_error(&error))
}
