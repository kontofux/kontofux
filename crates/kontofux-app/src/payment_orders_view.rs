/* payment_orders_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The texts of "Payment Orders" (the GNOME app's `payment_orders_view`)
// that other views share.

use kontofux_core::PaymentOrderKind;

use crate::i18n::gettext;

/// What kind of payment order `kind` is, e.g. "Instant transfer".
pub fn kind_label(kind: &PaymentOrderKind) -> String {
    match kind {
        PaymentOrderKind::Transfer => gettext("Transfer"),
        PaymentOrderKind::InstantTransfer => gettext("Instant transfer"),
        PaymentOrderKind::StandingOrder(_) => gettext("New standing order"),
        PaymentOrderKind::StandingOrderChange { .. } => gettext("Standing order change"),
        PaymentOrderKind::StandingOrderSuspension { .. } => gettext("Standing order suspension"),
        PaymentOrderKind::StandingOrderDeletion { .. } => gettext("Standing order deletion"),
        PaymentOrderKind::ScheduledTransferChange { .. } => gettext("Scheduled transfer change"),
        PaymentOrderKind::ScheduledTransferDeletion { .. } => gettext("Scheduled transfer deletion"),
    }
}
