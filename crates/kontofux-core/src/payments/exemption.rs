/* payments/exemption.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Orders that submit, change and delete an exemption order at the bank
//! ([`OtherOrderKind::ExemptionOrderCreation`], `…Change`, `…Removal`): an order
//! made from what the user declared and the bank listed, and back.
//!
//! What all orders on a list of the login have in common is in
//! [`super::login_orders`]. Such an order pays nobody: its amount is the one
//! exempted from then on, or no longer, and everything else is in its details,
//! also what a changed or deleted one said before. All of it is tax data, kept
//! like every payment order.
//!
//! What shows that one was carried out is a later list
//! ([`Database::confirm_exemption_orders`]): an entry that says what the order
//! declared and wasn't there before, or for a deletion that nothing that may be
//! the order is left.

use kontofux_model::extras::{keys, ExactAmount, Key};
use kontofux_model::{
    listed_times, BankExtras, BankService, ExemptionChange, ExemptionDetails, ExemptionPlace, HeldExemptionOrder,
    ListedExemptionOrder, MaritalStatus,
};

use super::login_orders::{Given, LoginList, LoginOrder, LoginOrderRefusal};
use super::PaymentOrder;
use crate::database::Database;
use crate::model::{OtherOrder, OtherOrderKind, PaymentOrderKind, Timestamp};

/// The exemption orders the bank lists.
pub type ExemptionList<'a> = LoginList<'a, ListedExemptionOrder>;

fn kind_of(change: &ExemptionChange) -> OtherOrderKind {
    match change {
        ExemptionChange::Create(_) => OtherOrderKind::ExemptionOrderCreation,
        ExemptionChange::Change { .. } => OtherOrderKind::ExemptionOrderChange,
        ExemptionChange::Delete { .. } => OtherOrderKind::ExemptionOrderRemoval,
    }
}

fn status(details: &BankExtras, key: Key<i64>) -> Option<MaritalStatus> {
    details.get(key).and_then(MaritalStatus::from_number)
}

/// What the user declared, from a stored order.
fn details_of(order: &PaymentOrder, details: &BankExtras) -> Option<ExemptionDetails> {
    Some(ExemptionDetails {
        amount: order.amount,
        valid_from: details.get(keys::EXEMPTION_VALID_FROM)?,
        valid_to: details.get(keys::EXEMPTION_VALID_TO),
        marital_status: status(details, keys::EXEMPTION_MARITAL_STATUS)?,
        partner_consent: details.has(keys::EXEMPTION_PARTNER_CONSENT),
    })
}

/// The order at the bank a stored one names.
fn held_of(other: &OtherOrder) -> Option<HeldExemptionOrder> {
    let details = &other.details;
    Some(HeldExemptionOrder {
        id: other.target.clone()?,
        bank_code: details.text(keys::EXEMPTION_BANK_CODE).map(str::to_owned),
        valid_from: details.get(keys::EXEMPTION_FORMER_VALID_FROM)?,
        valid_to: details.get(keys::EXEMPTION_FORMER_VALID_TO),
        amount: details.get(keys::EXEMPTION_FORMER_AMOUNT)?.to_money()?,
        marital_status: status(details, keys::EXEMPTION_FORMER_MARITAL_STATUS),
        submitted: details.get(keys::EXEMPTION_SUBMITTED),
    })
}

impl OtherOrder {
    /// The bank code of the institution that holds the exemption order this one
    /// changes or deletes, if that is another than the login's bank.
    pub fn exemption_elsewhere(&self) -> Option<&str> {
        self.details.text(keys::EXEMPTION_BANK_CODE).filter(|_| self.details.has(keys::EXEMPTION_ELSEWHERE))
    }
}

impl PaymentOrder {
    /// `change` for the login of `connection_id`, whose bank lists `list` now:
    /// read since the last order on it. Validated, like an order
    /// [`PaymentOrder::validate_draft`] made.
    ///
    /// # Errors
    ///
    /// Why it can't be given.
    pub fn for_exemption(
        connection_id: u64,
        change: &ExemptionChange,
        list: Option<ExemptionList<'_>>,
        now: Timestamp,
    ) -> Result<PaymentOrder, LoginOrderRefusal> {
        if !change.is_valid() {
            return Err(LoginOrderRefusal::Invalid);
        }
        let list = list.ok_or(LoginOrderRefusal::NoList)?;
        let entry = change.held().map(|held| list.entries.iter().find(|entry| entry.is_still(held)));
        if entry == Some(None) {
            return Err(LoginOrderRefusal::NotListed);
        }
        if change.is_listed_already(list.entries) {
            return Err(LoginOrderRefusal::AlreadyListed);
        }
        let mut more = BankExtras::builder();
        let number = |status: MaritalStatus| i64::from(status.number());
        if let Some(details) = change.details() {
            more.put(keys::EXEMPTION_VALID_FROM, Some(details.valid_from))
                .put(keys::EXEMPTION_VALID_TO, details.valid_to)
                .put(keys::EXEMPTION_MARITAL_STATUS, Some(number(details.marital_status)))
                .mark(keys::EXEMPTION_WAS_NOT_LISTED, list.complete && change.is_new_to(list.entries));
        }
        more.mark(keys::EXEMPTION_PARTNER_CONSENT, change.declared().1);
        let elsewhere = entry.flatten().is_some_and(|entry| entry.place == ExemptionPlace::OtherInstitution);
        if let Some(held) = change.held() {
            let amount = ExactAmount::of(held.amount).ok_or(LoginOrderRefusal::Invalid)?;
            more.text(keys::EXEMPTION_BANK_CODE, held.bank_code.as_deref())
                .put(keys::EXEMPTION_FORMER_AMOUNT, Some(amount))
                .put(keys::EXEMPTION_FORMER_VALID_FROM, Some(held.valid_from))
                .put(keys::EXEMPTION_FORMER_VALID_TO, held.valid_to)
                .put(keys::EXEMPTION_FORMER_MARITAL_STATUS, held.marital_status.map(number))
                .put(keys::EXEMPTION_SUBMITTED, held.submitted)
                .put(keys::EXEMPTION_LISTED_TIMES, Some(i64::from(listed_times(list.entries, held))))
                .mark(keys::EXEMPTION_ELSEWHERE, elsewhere);
        }
        let given = Given {
            kind: kind_of(change),
            payee: Default::default(),
            amount: change.amount(),
            target: change.held().map(|held| held.id.clone()),
            details: more.build(),
        };
        Ok(given.for_login(connection_id, now))
    }

    /// What the order does to the exemption orders at the bank; `None` for any
    /// other order, and for one that lacks something.
    pub fn exemption_change(&self) -> Option<ExemptionChange> {
        let PaymentOrderKind::Other(other) = &self.kind else { return None };
        let change = match other.kind()? {
            OtherOrderKind::ExemptionOrderCreation => ExemptionChange::Create(details_of(self, &other.details)?),
            OtherOrderKind::ExemptionOrderChange => {
                ExemptionChange::Change { held: held_of(other)?, details: details_of(self, &other.details)? }
            }
            OtherOrderKind::ExemptionOrderRemoval => ExemptionChange::Delete {
                held: held_of(other)?,
                partner_consent: other.details.has(keys::EXEMPTION_PARTNER_CONSENT),
            },
            OtherOrderKind::TrustedPayeeAddition
            | OtherOrderKind::TrustedPayeeChange
            | OtherOrderKind::TrustedPayeeRemoval => return None,
        };
        (change.is_valid() && change.amount() == self.amount).then_some(change)
    }

    /// As [`OtherOrder::exemption_elsewhere`]; `None` for any other order.
    pub fn exemption_elsewhere(&self) -> Option<&str> {
        let PaymentOrderKind::Other(other) = &self.kind else { return None };
        other.exemption_elsewhere()
    }

    /// How many entries of the bank's list were the order this one changes or
    /// deletes; 0 for any other.
    pub fn exemption_listed_times(&self) -> u32 {
        let PaymentOrderKind::Other(other) = &self.kind else { return 0 };
        let times = other.details.get(keys::EXEMPTION_LISTED_TIMES);
        times.and_then(|times| u32::try_from(times).ok()).unwrap_or(0)
    }
}

impl Database {
    /// Whether the bank lists the exemption orders of the login.
    pub fn lists_exemption_orders(&self, connection_id: u64) -> bool {
        self.offers_for_login(connection_id, BankService::ExemptionOrderList)
    }

    /// Whether it isn't known what became of an order on the exemption orders
    /// of the login.
    pub fn has_open_exemption_order(&self, connection_id: u64) -> bool {
        self.open_login_orders(connection_id).any(|order| matches!(order, LoginOrder::Exemption(_)))
    }

    /// Takes note of what the bank's list, just read for the login, says about
    /// the orders whose outcome isn't known:
    ///
    /// - one that submits or changes an exemption order was carried out if the
    ///   list has an entry that says what it declared, the complete one before
    ///   had none, and the former entry is gone from a complete list;
    /// - one that deletes one, if nothing in a complete list may be it: none
    ///   with its id, none with its amount and period, none without an id.
    ///
    /// Only where no other order came to the same. An order whose connection is
    /// gone is left to the user. Returns whether anything changed.
    pub fn confirm_exemption_orders(&mut self, connection_id: u64, list: ExemptionList<'_>, at: Timestamp) -> bool {
        let carried_out = |order: &PaymentOrder, what: &LoginOrder| {
            let LoginOrder::Exemption(change) = what else { return false };
            let shown = || {
                let PaymentOrderKind::Other(other) = &order.kind else { return false };
                other.details.has(keys::EXEMPTION_WAS_NOT_LISTED)
                    && list.entries.iter().any(|entry| change.is_shown_by(entry))
            };
            let former_gone = || list.complete && change.is_former_gone_from(list.entries);
            match change {
                ExemptionChange::Create(_) => shown(),
                ExemptionChange::Change { .. } => shown() && former_gone(),
                ExemptionChange::Delete { .. } => former_gone(),
            }
        };
        self.settle_login_orders(connection_id, at, carried_out)
    }
}

#[cfg(test)]
mod tests;
