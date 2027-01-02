/* payments/trusted.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Orders that change the payees a login trusts
//! ([`OtherOrderKind::TrustedPayeeAddition`], `…Change`, `…Removal`): an order
//! made from what the user entered and the bank listed, and back.
//!
//! The list itself isn't kept. An order keeps what it names: the new entry,
//! or the one removed, in the payee's fields, and what a changed entry said
//! before in its details, so that Payment Orders can say what was done.
//!
//! What all orders on a list of the login have in common is in
//! [`super::login_orders`]. What shows that one was carried out is a later list
//! ([`Database::confirm_trusted_payees`]): an entry that says what the order
//! wanted and wasn't there before, or for a removal that no entry for the
//! account is left.

use kontofux_model::extras::keys;
use kontofux_model::{BankExtras, BankService, Currency, Money, TrustedPayee, TrustedPayeeDetails, TrustedPayeeOrder};

use super::login_orders::{Given, LoginList, LoginOrder, LoginOrderRefusal};
use super::PaymentOrder;
use crate::database::Database;
use crate::model::{OtherOrderKind, PaymentOrderKind, Timestamp};

/// The payees the bank lists.
pub type TrustedPayeeList<'a> = LoginList<'a, TrustedPayee>;

fn kind_of(order: &TrustedPayeeOrder) -> OtherOrderKind {
    match order {
        TrustedPayeeOrder::Add(_) => OtherOrderKind::TrustedPayeeAddition,
        TrustedPayeeOrder::Change { .. } => OtherOrderKind::TrustedPayeeChange,
        TrustedPayeeOrder::Remove(_) => OtherOrderKind::TrustedPayeeRemoval,
    }
}

impl PaymentOrder {
    /// `order` for the login of `connection_id`, whose bank lists `list` now:
    /// read since the last order on it.
    /// Validated, like an order [`PaymentOrder::validate_draft`] made.
    ///
    /// # Errors
    ///
    /// Why it can't be given.
    pub fn for_trusted_payee(
        connection_id: u64,
        order: &TrustedPayeeOrder,
        list: Option<TrustedPayeeList<'_>>,
        now: Timestamp,
    ) -> Result<PaymentOrder, LoginOrderRefusal> {
        if !order.is_valid() {
            return Err(LoginOrderRefusal::Invalid);
        }
        let list = list.ok_or(LoginOrderRefusal::NoList)?;
        if order.entry().is_some_and(|entry| list.entries.iter().filter(|listed| *listed == entry).count() != 1) {
            return Err(LoginOrderRefusal::NotListed);
        }
        // Not the entry being changed, which may lack only its BIC.
        let mut others = list.entries.iter().filter(|listed| order.entry() != Some(*listed));
        if order.details().is_some_and(|details| others.any(|listed| listed.says(details))) {
            return Err(LoginOrderRefusal::AlreadyListed);
        }
        let mut more = BankExtras::builder();
        let (name, iban, bic) = match order {
            TrustedPayeeOrder::Add(TrustedPayeeDetails { entry_name, name, iban, bic })
            | TrustedPayeeOrder::Change { details: TrustedPayeeDetails { entry_name, name, iban, bic }, .. } => {
                more.text(keys::TRUSTED_ENTRY_NAME, entry_name.as_str());
                more.mark(keys::TRUSTED_WAS_NOT_LISTED, list.complete);
                (name.clone(), iban.clone(), bic.clone())
            }
            TrustedPayeeOrder::Remove(entry) => {
                more.text(keys::TRUSTED_ENTRY_NAME, entry.entry_name.as_deref());
                (entry.name.clone().unwrap_or_default(), entry.iban.clone().unwrap_or_default(), entry.bic.clone())
            }
        };
        if let TrustedPayeeOrder::Change { entry, .. } = order {
            more.text(keys::TRUSTED_FORMER_ENTRY_NAME, entry.entry_name.as_deref())
                .text(keys::TRUSTED_FORMER_NAME, entry.name.as_deref())
                .text(keys::TRUSTED_FORMER_IBAN, entry.iban.as_deref())
                .text(keys::TRUSTED_FORMER_BIC, entry.bic.as_deref());
        }
        let given = Given {
            kind: kind_of(order),
            payee: (name, iban, bic),
            amount: Money::zero(Currency::EUR),
            target: order.entry().map(|entry| entry.id.clone()),
            details: more.build(),
        };
        Ok(given.for_login(connection_id, now))
    }

    /// What the order does to the trusted payees; `None` for any other order,
    /// and for one that lacks something.
    pub fn trusted_payee_order(&self) -> Option<TrustedPayeeOrder> {
        let PaymentOrderKind::Other(other) = &self.kind else { return None };
        let text = |key| other.details.text(key).map(str::to_owned);
        let some = |text: &String| Some(text.clone()).filter(|text| !text.is_empty());
        let details = || {
            Some(TrustedPayeeDetails {
                entry_name: text(keys::TRUSTED_ENTRY_NAME)?,
                name: some(&self.payee_name)?,
                iban: some(&self.payee_iban)?,
                bic: self.payee_bic.clone(),
            })
        };
        let order = match other.kind()? {
            OtherOrderKind::TrustedPayeeAddition => TrustedPayeeOrder::Add(details()?),
            OtherOrderKind::TrustedPayeeChange => TrustedPayeeOrder::Change {
                entry: TrustedPayee {
                    id: other.target.clone()?,
                    entry_name: text(keys::TRUSTED_FORMER_ENTRY_NAME),
                    name: text(keys::TRUSTED_FORMER_NAME),
                    iban: text(keys::TRUSTED_FORMER_IBAN),
                    bic: text(keys::TRUSTED_FORMER_BIC),
                },
                details: details()?,
            },
            OtherOrderKind::TrustedPayeeRemoval => TrustedPayeeOrder::Remove(TrustedPayee {
                id: other.target.clone()?,
                entry_name: text(keys::TRUSTED_ENTRY_NAME),
                name: some(&self.payee_name),
                iban: some(&self.payee_iban),
                bic: self.payee_bic.clone(),
            }),
            OtherOrderKind::ExemptionOrderCreation
            | OtherOrderKind::ExemptionOrderChange
            | OtherOrderKind::ExemptionOrderRemoval => return None,
        };
        order.is_valid().then_some(order)
    }

    /// Whether the bank's complete list before the order had no entry that
    /// says what the order wants.
    fn was_not_listed(&self) -> bool {
        matches!(&self.kind, PaymentOrderKind::Other(other) if other.details.has(keys::TRUSTED_WAS_NOT_LISTED))
    }
}

impl Database {
    /// Whether the bank lists the payees the login trusts.
    pub fn lists_trusted_payees(&self, connection_id: u64) -> bool {
        self.offers_for_login(connection_id, BankService::TrustedPayeeList)
    }

    /// Whether it isn't known what became of an order on the trusted payees of
    /// the login.
    pub fn has_open_trusted_payee_order(&self, connection_id: u64) -> bool {
        self.open_login_orders(connection_id).any(|order| matches!(order, LoginOrder::TrustedPayee(_)))
    }

    /// Takes note of what the bank's list, just read for the login, says about
    /// the orders whose outcome isn't known:
    ///
    /// - one that adds or changes an entry was carried out if the list has the
    ///   entry it wanted, the complete one before had none, and the one it
    ///   changed is gone;
    /// - one that removes an entry, if a complete list has none for its
    ///   account any more (without an IBAN: none with its id or name).
    ///
    /// Only where no other order came to the same: it may have been that one.
    /// An order whose connection is gone is left to the user.
    /// Returns whether anything changed.
    pub fn confirm_trusted_payees(&mut self, connection_id: u64, list: TrustedPayeeList<'_>, at: Timestamp) -> bool {
        let is_listed = |details: &TrustedPayeeDetails| list.entries.iter().any(|entry| entry.says(details));
        let carried_out = |order: &PaymentOrder, what: &LoginOrder| match what {
            LoginOrder::Exemption(_) => false,
            LoginOrder::TrustedPayee(TrustedPayeeOrder::Add(details)) => order.was_not_listed() && is_listed(details),
            LoginOrder::TrustedPayee(TrustedPayeeOrder::Change { entry, details }) => {
                order.was_not_listed() && is_listed(details) && list.complete && !list.entries.contains(entry)
            }
            LoginOrder::TrustedPayee(TrustedPayeeOrder::Remove(entry)) => {
                let may_be = |listed: &TrustedPayee| match (&entry.iban, &listed.iban) {
                    (Some(own), Some(listed)) => own == listed,
                    _ => entry.id == listed.id || entry.name == listed.name || entry.entry_name == listed.entry_name,
                };
                list.complete && !list.entries.iter().any(may_be)
            }
        };
        self.settle_login_orders(connection_id, at, carried_out)
    }
}

#[cfg(test)]
mod tests;
