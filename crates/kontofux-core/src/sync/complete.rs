/* sync/complete.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a stored transaction learns from the same booking when a bank or a
//! file reports it again, e.g. from a camt file after a sync in MT940, or
//! because an earlier version of Kontofux kept less of it.
//!
//! Only what it lacks is added, and only where nobody would miss the
//! difference: nothing the user can edit, nothing the rules and reports
//! categorise by (purpose code, transaction code, booking text), and nothing
//! a booking is recognised by (its references, the counterparty's IBAN). An
//! IBAN learned this way has a key of its own, and so has the purpose, where
//! an earlier version read less of it.

use crate::extras::keys;
use crate::{BankExtras, Transaction};

use crate::sepa::normalize_iban;

/// The fields that are only shown.
type Field = (fn(&Transaction) -> &Option<String>, fn(&mut Transaction) -> &mut Option<String>);
const FIELDS: [Field; 7] = [
    (|tx| &tx.counterparty_bic, |tx| &mut tx.counterparty_bic),
    (|tx| &tx.customer_reference, |tx| &mut tx.customer_reference),
    (|tx| &tx.booking_key, |tx| &mut tx.booking_key),
    (|tx| &tx.text_key_extension, |tx| &mut tx.text_key_extension),
    (|tx| &tx.primanota_number, |tx| &mut tx.primanota_number),
    (|tx| &tx.batch_reference, |tx| &mut tx.batch_reference),
    (|tx| &tx.return_reason, |tx| &mut tx.return_reason),
];

/// `stored` with what it lacks and `again`, the same booking, has; `None`
/// if that is nothing. `own_iban` is that of the account, `text_lost`
/// says that an earlier version lost a part of its purpose.
pub(super) fn completed(
    stored: &Transaction,
    again: &Transaction,
    own_iban: Option<&str>,
    text_lost: bool,
) -> Option<Transaction> {
    let mut extras = stored.extras.clone();
    let learned = learned(stored, again, own_iban, text_lost);
    // Both are evaluated: each adds something of its own.
    let more = extras.fill_from(&again.extras) | extras.fill_from(&learned);
    let lacking = FIELDS.iter().filter(|(get, _)| get(stored).is_none() && get(again).is_some());
    if !more && lacking.clone().next().is_none() {
        return None;
    }
    let mut completed = Transaction { extras, ..stored.clone() };
    for (get, get_mut) in lacking {
        get_mut(&mut completed).clone_from(get(again));
    }
    Some(completed)
}

/// What `again` says in fields that are not filled in `stored`.
fn learned(stored: &Transaction, again: &Transaction, own_iban: Option<&str>, text_lost: bool) -> BankExtras {
    let is_own = |iban: &str| own_iban.is_some_and(|own| normalize_iban(own) == normalize_iban(iban));
    // The own account as the counterparty is what earlier versions read
    // where the bank names only that side.
    let lacks_iban = stored.counterparty_iban.as_deref().is_none_or(is_own);
    let iban = again.counterparty_iban.as_deref().filter(|iban| lacks_iban && !is_own(iban));
    let mut extras = BankExtras::builder();
    extras
        .text(keys::LEARNED_IBAN, iban)
        .text(keys::LEARNED_PURPOSE, Some(&*again.purpose).filter(|purpose| text_lost && *purpose != stored.purpose));
    extras.build()
}

/// What describes the entry of a statement rather than the payment: a
/// booking doesn't inherit it from the pending entry it succeeds.
const OF_THE_ENTRY: [u16; 8] = [
    keys::BANK_REFERENCE.number(),
    keys::BOOKING_REFERENCE.number(),
    keys::ENTRY_REFERENCE.number(),
    keys::ITEM_AMOUNT.number(),
    keys::BOOKED_AT.number(),
    keys::BOOKING_ISO_CODE.number(),
    keys::BOOKING_PROPRIETARY_CODE.number(),
    keys::DETAILS_MESSAGE_ID.number(),
];

/// Adds to the booking `successor` what only the pending entry `pending`
/// said about the payment. Nothing if the amount is another one: it may be
/// another payment, and what was said about the amount is no longer true.
///
/// What `pending` learned of what an earlier version lost isn't the
/// booking's: its own purpose is read whole, and its own IBAN is the bank's.
/// Only where it has no IBAN does the one learned stand for the bank's.
///
/// Nor is the mark of a possible duplicate: a booking is marked only by its
/// own verdict (the one a pending entry carried may have been about another
/// booking, and the successor may be that very booking), nor where the pending
/// entry came from.
pub(super) fn inherit(successor: &mut Transaction, pending: &Transaction) {
    if successor.amount != pending.amount {
        return;
    }
    let mut extras = pending.extras.edit();
    OF_THE_ENTRY.iter().for_each(|key| extras.remove(*key));
    extras.remove(keys::POSSIBLE_DUPLICATE.number());
    extras.remove(keys::FROM_PENDING_LIST.number());
    extras.remove(keys::LEARNED_PURPOSE.number());
    if successor.counterparty_iban.is_some() {
        extras.remove(keys::LEARNED_IBAN.number());
    }
    successor.extras.fill_from(&extras.build());
}
