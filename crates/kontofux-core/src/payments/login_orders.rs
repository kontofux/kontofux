/* payments/login_orders.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Orders a user gives for a login, not for an account: they change a list the
//! bank keeps for it, the trusted payees ([`super::trusted`]) or the exemption
//! orders ([`super::exemption`]). What both have in common.
//!
//! The lists themselves aren't kept. While the outcome of an order is unknown,
//! none that comes to the same is sent ([`Database::open_login_order`]),
//! whichever connection of the login it was given through. What shows that it
//! was carried out is a later list; one that looks as before
//! proves nothing: the bank may only be slow.

use kontofux_model::{Availability, BankExtras, BankService, ExemptionChange, Money, MoreServices, TrustedPayeeOrder};

use super::{PaymentOrder, NO_ACCOUNT};
use crate::database::Database;
use crate::model::{
    ConnectionKind, OtherOrder, OtherOrderKind, PaymentOrderEvent, PaymentOrderKind, PaymentOrderState, Timestamp,
};

/// What the bank lists before the user changes it.
#[derive(Debug)]
pub struct LoginList<'a, T> {
    pub entries: &'a [T],
    /// The bank holds no other entry.
    pub complete: bool,
}

impl<T> Clone for LoginList<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for LoginList<'_, T> {}

/// Why an order on an entry of a list isn't made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginOrderRefusal {
    /// It isn't valid, e.g. [`TrustedPayeeOrder::is_valid`].
    Invalid,
    /// The list has an entry that says the same already.
    AlreadyListed,
    /// The entry to change or remove isn't in the list, or not for sure.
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

/// What an order does to a list of the login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOrder {
    TrustedPayee(TrustedPayeeOrder),
    Exemption(ExemptionChange),
}

impl LoginOrder {
    /// Whether the order makes the list say what `other` makes it say.
    fn has_result_of(&self, other: &LoginOrder) -> bool {
        match (self, other) {
            (Self::TrustedPayee(own), Self::TrustedPayee(other)) => own.has_result_of(other),
            (Self::Exemption(own), Self::Exemption(other)) => own.has_result_of(other),
            (Self::TrustedPayee(_), Self::Exemption(_)) | (Self::Exemption(_), Self::TrustedPayee(_)) => false,
        }
    }
}

/// An order on a list, as it is stored.
pub(super) struct Given {
    pub(super) kind: OtherOrderKind,
    pub(super) payee: (String, String, Option<String>),
    pub(super) amount: Money,
    /// The bank's id of the entry it changes or removes.
    pub(super) target: Option<String>,
    pub(super) details: BankExtras,
}

impl Given {
    /// The order for the login of `connection_id`, validated.
    pub(super) fn for_login(self, connection_id: u64, now: Timestamp) -> PaymentOrder {
        let (payee_name, payee_iban, payee_bic) = self.payee;
        PaymentOrder {
            id: 0,
            account_id: NO_ACCOUNT,
            kind: PaymentOrderKind::Other(OtherOrder {
                number: self.kind.number(),
                connection_id: Some(connection_id),
                target: self.target,
                details: self.details,
            }),
            payee_name,
            payee_iban,
            payee_bic,
            amount: self.amount,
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
        }
    }
}

impl PaymentOrder {
    /// What the order does to a list of the login; `None` for any other order,
    /// and for one that lacks something.
    pub fn login_order(&self) -> Option<LoginOrder> {
        let trusted = self.trusted_payee_order().map(LoginOrder::TrustedPayee);
        trusted.or_else(|| self.exemption_change().map(LoginOrder::Exemption))
    }
}

impl Database {
    /// Whether the bank offers `service` for the login of the connection, by
    /// its last report. Never tried to see.
    pub(super) fn offers_for_login(&self, connection_id: u64, service: BankService) -> bool {
        let report = self.bank_connection(connection_id).and_then(|connection| connection.services);
        MoreServices::availability(report, service) != Availability::NotOffered
    }

    /// Whether the bank takes orders like `order` from the login, and lists
    /// what they change.
    pub fn takes_login_order(&self, connection_id: u64, order: OtherOrderKind) -> bool {
        use BankService as S;
        let (list, service) = match order {
            OtherOrderKind::TrustedPayeeAddition => (S::TrustedPayeeList, S::TrustedPayeeAddition),
            OtherOrderKind::TrustedPayeeChange => (S::TrustedPayeeList, S::TrustedPayeeChange),
            OtherOrderKind::TrustedPayeeRemoval => (S::TrustedPayeeList, S::TrustedPayeeRemoval),
            OtherOrderKind::ExemptionOrderCreation => (S::ExemptionOrderList, S::ExemptionOrderCreation),
            OtherOrderKind::ExemptionOrderChange => (S::ExemptionOrderList, S::ExemptionOrderChange),
            OtherOrderKind::ExemptionOrderRemoval => (S::ExemptionOrderList, S::ExemptionOrderRemoval),
        };
        self.offers_for_login(connection_id, list) && self.offers_for_login(connection_id, service)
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

    /// The orders on lists that were carried out or may have been, with what
    /// they do: those of the login, through whichever of its connections, and
    /// those whose connection is gone.
    fn standing_login_orders(
        &self,
        connection_id: u64,
    ) -> impl Iterator<Item = (&PaymentOrder, ListOwner, LoginOrder)> {
        self.payment_orders().filter_map(move |order| {
            let owner = self.list_owner(order, connection_id)?;
            let stands = matches!(
                order.state(),
                PaymentOrderState::Sending | PaymentOrderState::Unknown | PaymentOrderState::Accepted
            );
            Some((order, owner, stands.then(|| order.login_order())??))
        })
    }

    /// What the orders on lists of the login do of which nobody knows what
    /// became of them.
    pub(super) fn open_login_orders(&self, connection_id: u64) -> impl Iterator<Item = LoginOrder> + '_ {
        self.standing_login_orders(connection_id)
            .filter(|(order, owner, _)| *owner == ListOwner::Login && *order.state() != PaymentOrderState::Accepted)
            .map(|(.., what)| what)
    }

    /// The earlier order that stands in the way of `order`: it comes to the
    /// same for the same login, or for one whose connection is gone, and nobody
    /// knows whether it was carried out.
    pub fn open_login_order(&self, order: &PaymentOrder) -> Option<&PaymentOrder> {
        let wanted = order.login_order()?;
        self.standing_login_orders(order.login_connection()?)
            .filter(|(stored, ..)| stored.id != order.id && *stored.state() != PaymentOrderState::Accepted)
            .find(|(.., what)| what.has_result_of(&wanted))
            .map(|(stored, ..)| stored)
    }

    /// Records as accepted the orders of the login with an unknown outcome
    /// that, by a list just read, were `carried_out`. Only where no other order
    /// came to the same: it may have been that one. An order whose connection
    /// is gone is left to the user. Returns whether anything changed.
    pub(super) fn settle_login_orders(
        &mut self,
        connection_id: u64,
        at: Timestamp,
        carried_out: impl Fn(&PaymentOrder, &LoginOrder) -> bool,
    ) -> bool {
        let orders: Vec<(&PaymentOrder, ListOwner, LoginOrder)> = self.standing_login_orders(connection_id).collect();
        let confirmed: Vec<u64> = orders
            .iter()
            .filter(|(order, owner, _)| *owner == ListOwner::Login && *order.state() == PaymentOrderState::Unknown)
            .filter(|(.., what)| orders.iter().filter(|(.., other)| other.has_result_of(what)).count() == 1)
            .filter(|(order, _, what)| carried_out(order, what))
            .map(|(order, ..)| order.id)
            .collect();
        confirmed.into_iter().filter(|&id| self.confirm_payment_accepted(id, at) == Ok(true)).count() > 0
    }
}
