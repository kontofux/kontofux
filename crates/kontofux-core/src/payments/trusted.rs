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
//! While the outcome of an order is unknown, none that comes to the same is
//! sent ([`Database::open_trusted_payee_order`]), whichever connection of the
//! login it was given through. What shows that it was
//! carried out is a later list ([`Database::confirm_trusted_payees`]): an entry
//! that says what the order wanted and wasn't there before, or for a removal
//! that no entry for the account is left. A list that looks as before proves
//! nothing: the bank may only be slow.

use kontofux_model::extras::keys;
use kontofux_model::{
    Availability, BankExtras, BankService, Currency, Money, MoreServices, TrustedPayee, TrustedPayeeDetails,
    TrustedPayeeOrder,
};

use super::{PaymentOrder, NO_ACCOUNT};
use crate::database::Database;
use crate::model::{
    ConnectionKind, OtherOrder, OtherOrderKind, PaymentOrderEvent, PaymentOrderKind, PaymentOrderState, Timestamp,
};

/// What the bank lists before the user changes it.
#[derive(Debug, Clone, Copy)]
pub struct TrustedPayeeList<'a> {
    pub entries: &'a [TrustedPayee],
    /// The bank holds no other entry.
    pub complete: bool,
}

/// Why an order on the trusted payees isn't made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustedPayeeRefusal {
    /// It isn't valid ([`TrustedPayeeOrder::is_valid`]).
    Invalid,
    /// The list has an entry that says the same already.
    AlreadyListed,
    /// The entry to change or remove isn't in the list, or not only once.
    NotListed,
    /// There is no list to hold the order to: none was read yet, or an order
    /// was sent since. What was added then may be added twice, and nothing
    /// later could show that the order was carried out.
    NoList,
}

/// Whose list a stored order is on, for a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListOwner {
    /// The login's.
    Login,
    /// Nobody can tell: the connection it was given through is gone. It may
    /// have been the same login, set up again since.
    Unknown,
}

/// Whether two connections are one login at the bank, so that it keeps one list
/// for both.
fn is_same_login(one: &ConnectionKind, other: &ConnectionKind) -> bool {
    let login = |kind: &ConnectionKind| kind.fints().map(|login| (login.bank_code.clone(), login.user_id.clone()));
    login(one).is_some_and(|one| login(other) == Some(one))
}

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
    ) -> Result<PaymentOrder, TrustedPayeeRefusal> {
        if !order.is_valid() {
            return Err(TrustedPayeeRefusal::Invalid);
        }
        let list = list.ok_or(TrustedPayeeRefusal::NoList)?;
        if order.entry().is_some_and(|entry| list.entries.iter().filter(|listed| *listed == entry).count() != 1) {
            return Err(TrustedPayeeRefusal::NotListed);
        }
        // Not the entry being changed, which may lack only its BIC.
        let mut others = list.entries.iter().filter(|listed| order.entry() != Some(*listed));
        if order.details().is_some_and(|details| others.any(|listed| listed.says(details))) {
            return Err(TrustedPayeeRefusal::AlreadyListed);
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
        Ok(PaymentOrder {
            id: 0,
            account_id: NO_ACCOUNT,
            kind: PaymentOrderKind::Other(OtherOrder {
                number: kind_of(order).number(),
                connection_id: Some(connection_id),
                target: order.entry().map(|entry| entry.id.clone()),
                details: more.build(),
            }),
            payee_name: name,
            payee_iban: iban,
            payee_bic: bic,
            amount: Money::zero(Currency::EUR),
            purpose: String::new(),
            end_to_end_reference: String::new(),
            requested_execution_date: None,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            matched_transaction_id: None,
            created_at: now,
            history: vec![
                PaymentOrderEvent { at: now, state: PaymentOrderState::Draft },
                PaymentOrderEvent { at: now, state: PaymentOrderState::Validated },
            ],
            extras: BankExtras::default(),
        })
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
    /// Whether the bank offers `service` for the login of the connection, by
    /// its last report. Never tried to see.
    fn offers_for_login(&self, connection_id: u64, service: BankService) -> bool {
        let report = self.bank_connection(connection_id).and_then(|connection| connection.services);
        MoreServices::availability(report, service) != Availability::NotOffered
    }

    /// Whether the bank lists the payees the login trusts.
    pub fn lists_trusted_payees(&self, connection_id: u64) -> bool {
        self.offers_for_login(connection_id, BankService::TrustedPayeeList)
    }

    /// Whether the bank takes orders like `order` from the login, and lists
    /// what they change.
    pub fn takes_trusted_payee_order(&self, connection_id: u64, order: OtherOrderKind) -> bool {
        let service = match order {
            OtherOrderKind::TrustedPayeeAddition => BankService::TrustedPayeeAddition,
            OtherOrderKind::TrustedPayeeChange => BankService::TrustedPayeeChange,
            OtherOrderKind::TrustedPayeeRemoval => BankService::TrustedPayeeRemoval,
            OtherOrderKind::ExemptionOrderCreation
            | OtherOrderKind::ExemptionOrderChange
            | OtherOrderKind::ExemptionOrderRemoval => return false,
        };
        self.lists_trusted_payees(connection_id) && self.offers_for_login(connection_id, service)
    }

    /// Whose list an order of a login is on, seen from the login of
    /// `connection_id`; `None` if it is another login's.
    fn list_owner(&self, order: &PaymentOrder, connection_id: u64) -> Option<ListOwner> {
        let own = self.bank_connection(connection_id);
        match order.login_connection().and_then(|id| self.bank_connection(id)) {
            _ if !order.is_for_login() => None,
            None => Some(ListOwner::Unknown),
            Some(other) if other.id == connection_id => Some(ListOwner::Login),
            Some(other) => own.is_some_and(|own| is_same_login(&own.kind, &other.kind)).then_some(ListOwner::Login),
        }
    }

    /// The orders on the trusted payees that were carried out or may have
    /// been, with what they do: those of the login, through whichever of its
    /// connections, and those whose connection is gone.
    fn standing_trusted_payee_orders(
        &self,
        connection_id: u64,
    ) -> impl Iterator<Item = (&PaymentOrder, ListOwner, TrustedPayeeOrder)> {
        self.payment_orders().filter_map(move |order| {
            let owner = self.list_owner(order, connection_id)?;
            let stands = matches!(
                order.state(),
                PaymentOrderState::Sending | PaymentOrderState::Unknown | PaymentOrderState::Accepted
            );
            Some((order, owner, stands.then(|| order.trusted_payee_order())??))
        })
    }

    /// Whether it isn't known what became of an order on the trusted payees of
    /// the login.
    pub fn has_open_trusted_payee_order(&self, connection_id: u64) -> bool {
        self.standing_trusted_payee_orders(connection_id)
            .any(|(order, owner, _)| owner == ListOwner::Login && *order.state() != PaymentOrderState::Accepted)
    }

    /// The earlier order that stands in the way of `order`: it comes to the
    /// same for the same login, or for one whose connection is gone, and nobody
    /// knows whether it was carried out.
    pub fn open_trusted_payee_order(&self, order: &PaymentOrder) -> Option<&PaymentOrder> {
        let wanted = order.trusted_payee_order()?;
        self.standing_trusted_payee_orders(order.login_connection()?)
            .filter(|(stored, ..)| stored.id != order.id && *stored.state() != PaymentOrderState::Accepted)
            .find(|(_, _, stored)| stored.has_result_of(&wanted))
            .map(|(stored, ..)| stored)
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
        let orders: Vec<(&PaymentOrder, ListOwner, TrustedPayeeOrder)> =
            self.standing_trusted_payee_orders(connection_id).collect();
        let is_listed = |details: &TrustedPayeeDetails| list.entries.iter().any(|entry| entry.says(details));
        let carried_out = |order: &PaymentOrder, what: &TrustedPayeeOrder| match what {
            TrustedPayeeOrder::Add(details) => order.was_not_listed() && is_listed(details),
            TrustedPayeeOrder::Change { entry, details } => {
                order.was_not_listed() && is_listed(details) && list.complete && !list.entries.contains(entry)
            }
            TrustedPayeeOrder::Remove(entry) => {
                let may_be = |listed: &TrustedPayee| match (&entry.iban, &listed.iban) {
                    (Some(own), Some(listed)) => own == listed,
                    _ => entry.id == listed.id || entry.name == listed.name || entry.entry_name == listed.entry_name,
                };
                list.complete && !list.entries.iter().any(may_be)
            }
        };
        let confirmed: Vec<u64> = orders
            .iter()
            .filter(|(order, owner, _)| *owner == ListOwner::Login && *order.state() == PaymentOrderState::Unknown)
            .filter(|(_, _, what)| orders.iter().filter(|(_, _, other)| other.has_result_of(what)).count() == 1)
            .filter(|(order, _, what)| carried_out(order, what))
            .map(|(order, ..)| order.id)
            .collect();
        confirmed.into_iter().filter(|&id| self.confirm_payment_accepted(id, at) == Ok(true)).count() > 0
    }
}

#[cfg(test)]
mod tests;
