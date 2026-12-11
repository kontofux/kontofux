/* orders/instant.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Where an accepted instant transfer stands: as the bank's receipt says,
//! and as the bank answers while it isn't final, for a bounded time.

use std::time::Duration;

use kontofux_banking::{InstantStatus, PaymentRequest};
use kontofux_fints_banking::{OrderReceipt, PaymentStatus};

use crate::access::Connector;
use crate::identity;
use crate::login::LoginOperation;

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

/// The number of `status` in [`keys::PAYMENT_STATUS`](kontofux_model::extras::keys::PAYMENT_STATUS).
pub(super) fn status_number(status: PaymentStatus) -> i64 {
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
