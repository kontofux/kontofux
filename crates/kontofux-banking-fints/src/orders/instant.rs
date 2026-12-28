/* orders/instant.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Where an accepted instant transfer stands: as the bank's receipt says,
//! and as the bank answers while it isn't final, for a bounded time
//! (`status`). A sync asks once more about those that weren't final by then
//! ([`fetch_with_sync`]), in its dialog and after all account data; whatever
//! goes wrong with that is only its own result. Nobody is asked for a TAN for
//! it: it isn't asked where the bank announces one, and a challenge that comes
//! all the same is given up unseen. As it may have reached the user's phone,
//! the bank isn't asked about the others either.

use std::time::Duration;

use kontofux_banking::{BankErrorKind, InstantAnswer, InstantOrder, InstantOutcome, InstantStatus, PaymentRequest};
use kontofux_fints_banking::{Account, OrderId, OrderReceipt, PaymentStatus};

use crate::access::Connector;
use crate::challenge::Failure;
use crate::login::{LoginOperation, Turn};
use crate::{identity, services};

/// How often an accepted instant transfer that isn't final yet is asked
/// about, and how long apart: half a minute in all.
const INSTANT_STATUS_QUERIES: u32 = 10;
const INSTANT_STATUS_INTERVAL: Duration = Duration::from_secs(3);

/// Where the accepted instant transfer stands (bounded, see
/// [`INSTANT_STATUS_QUERIES`]). A failed query changes nothing.
pub(super) fn status<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    payment: &PaymentRequest,
    receipt: &OrderReceipt,
) -> Option<PaymentStatus> {
    let mut status = receipt.status();
    let (Some(order_id), Ok(account)) =
        (receipt.order_id().cloned(), identity::resolve_account(login.bank.known_accounts(), &payment.account))
    else {
        return status;
    };
    let account = account.clone();
    for _ in 0..INSTANT_STATUS_QUERIES {
        if status.is_some_and(PaymentStatus::is_final) || login.op().pause(INSTANT_STATUS_INTERVAL).is_err() {
            break;
        }
        match login.session().run(|bank, credentials| bank.instant_status(credentials, &account, &order_id)) {
            Ok(reply) => status = reply.value().status().or(status),
            Err(_) => {
                log::info!("asking for the instant transfer's status failed");
                break;
            }
        }
    }
    status
}

/// Asks the bank once where each of the transfers `wanted` stands, from those
/// of the login's `accounts`, in the open dialog of `login`; one answer each,
/// in their order.
pub fn fetch_with_sync<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    accounts: &[Account],
    wanted: &[InstantOrder],
) -> Vec<InstantAnswer> {
    let mut wants_tan = false;
    login.without_asking(|login| {
        wanted
            .iter()
            .map(|order| {
                let outcome = if wants_tan { InstantOutcome::WantsTan } else { ask_again(login, accounts, order) };
                wants_tan = outcome == InstantOutcome::WantsTan;
                log::info!("status of an instant transfer sent before: {outcome:?}");
                InstantAnswer { order_ref: order.order_ref, outcome }
            })
            .collect()
    })
}

fn ask_again<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    accounts: &[Account],
    order: &InstantOrder,
) -> InstantOutcome {
    // Not worth a login of its own.
    if login.needs_new_dialog() {
        return InstantOutcome::NotAnswered;
    }
    let Ok(order_id) = OrderId::new(&order.order_id) else { return InstantOutcome::NotAnswered };
    let mut turns = login.each_account(
        accounts,
        std::slice::from_ref(order),
        |order| &order.account,
        |login, _, _, account| {
            if services::instant_status_needs_tan(&login.bank.capabilities()) {
                return Ok(InstantOutcome::WantsTan);
            }
            match login.session().run(|bank, credentials| bank.instant_status(credentials, account, &order_id)) {
                Ok(reply) => Ok(outcome_of(&order_id, reply.value().order_id(), reply.value().status())),
                Err(Failure::Skipped) => Ok(InstantOutcome::WantsTan),
                Err(failure) => Err(failure),
            }
        },
    );
    match turns.pop() {
        Some(Turn::Taken(Ok(outcome))) => outcome,
        // It hadn't before, or the turn would never have come.
        Some(Turn::Taken(Err(error))) if login.has_ended() => match error.kind {
            BankErrorKind::Cancelled => InstantOutcome::NotAnswered,
            kind => InstantOutcome::EndedDialog { by_bank: !matches!(kind, BankErrorKind::Network) },
        },
        _ => InstantOutcome::NotAnswered,
    }
}

/// What the bank's answer that `answered` stands at `status` says about the
/// transfer `asked`: nothing if it is about another one.
fn outcome_of(asked: &OrderId, answered: &OrderId, status: Option<PaymentStatus>) -> InstantOutcome {
    match status.filter(|_| asked == answered) {
        Some(status) => {
            InstantOutcome::Reported { status: instant_of(Some(status)), code: Some(status_number(status)) }
        }
        None => InstantOutcome::NotAnswered,
    }
}

/// The number of `status` in [`keys::PAYMENT_STATUS`](kontofux_model::extras::keys::PAYMENT_STATUS).
pub(super) fn status_number(status: PaymentStatus) -> u8 {
    match status {
        PaymentStatus::Scheduled => 1,
        PaymentStatus::RejectedByFirstAgent => 2,
        PaymentStatus::InProcess => 3,
        PaymentStatus::ProcessedByCreditor => 4,
        PaymentStatus::ReturnInitiated => 5,
        PaymentStatus::Failed => 6,
        PaymentStatus::Executed => 7,
        PaymentStatus::RejectedByPayerBank => 8,
        PaymentStatus::RejectedByPayeeBank => 9,
        _ => 0,
    }
}

/// What `status` means for the payment.
pub(super) fn instant_of(status: Option<PaymentStatus>) -> InstantStatus {
    match status {
        Some(PaymentStatus::Executed) => InstantStatus::Executed,
        Some(status) if status.is_final() => InstantStatus::Failed,
        _ => InstantStatus::InProcess,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_counts_only_for_the_transfer_asked_about() {
        let id = |id: &str| OrderId::new(id).unwrap();
        let answer = |answered: &str, status| outcome_of(&id("IP-1"), &id(answered), status);
        let reported = |status, code| InstantOutcome::Reported { status, code: Some(code) };

        assert_eq!(answer("IP-1", Some(PaymentStatus::Executed)), reported(InstantStatus::Executed, 7));
        assert_eq!(answer("IP-1", Some(PaymentStatus::RejectedByPayeeBank)), reported(InstantStatus::Failed, 9));
        assert_eq!(answer("IP-1", Some(PaymentStatus::ProcessedByCreditor)), reported(InstantStatus::InProcess, 4));
        assert_eq!(answer("IP-1", Some(PaymentStatus::Unknown)), reported(InstantStatus::InProcess, 0));
        assert_eq!(answer("IP-1", None), InstantOutcome::NotAnswered);
        assert_eq!(answer("IP-2", Some(PaymentStatus::Executed)), InstantOutcome::NotAnswered);
    }
}
