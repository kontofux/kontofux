/* instant.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Asking the bank again, along with a sync, where an instant transfer it
//! accepted stands ([`crate::FetchRequest::instant_orders`]). Right after
//! sending, the order's result says it ([`crate::OrderResult::instant_status`]).

use kontofux_model::InstantStatus;
use serde::{Deserialize, Serialize};

use crate::types::AccountRef;
use crate::validate::{self, Validate};

/// An instant transfer the bank accepted and hasn't settled as far as the
/// app knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstantOrder {
    /// The app's number of the order.
    pub order_ref: u64,
    /// The account it was sent from.
    pub account: AccountRef,
    /// The bank's id of it (`keys::ORDER_ID` of its result).
    pub order_id: String,
}

/// What became of asking for one [`InstantOrder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstantAnswer {
    pub order_ref: u64,
    pub outcome: InstantOutcome,
}

/// How asking where an instant transfer stands went. Whatever it is, the
/// account data of the same request are in the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstantOutcome {
    /// The bank said it; `code` is its own word for it (as
    /// `keys::PAYMENT_STATUS`).
    Reported { status: InstantStatus, code: Option<u8> },
    /// The bank wants a TAN for that. The user wasn't asked for it.
    WantsTan,
    /// The question ended the dialog, and with it whatever was to come after
    /// it. `by_bank`: by the bank's answer, so asking again would do the same;
    /// otherwise the connection failed.
    EndedDialog { by_bank: bool },
    /// The bank said nothing: it doesn't offer the question, refused it, gave
    /// no status, or the operation ended before.
    NotAnswered,
}

impl InstantAnswer {
    /// Whether it is the answer for `asked`.
    pub fn answers(&self, asked: &InstantOrder) -> bool {
        self.order_ref == asked.order_ref
    }
}

impl Validate for InstantOrder {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        validate::reference("fetch.instant_orders", &self.order_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AccountFetch, FetchRequest, FetchedData};

    fn account() -> AccountRef {
        AccountRef { iban: Some("DE1".into()), ..AccountRef::default() }
    }

    fn order(order_ref: u64) -> InstantOrder {
        InstantOrder { order_ref, account: account(), order_id: format!("IP-{order_ref}") }
    }

    fn request(instant_orders: Vec<InstantOrder>) -> FetchRequest {
        let data = AccountFetch {
            account: account(),
            balances: true,
            transactions: None,
            pending_list: false,
            holdings: false,
            depot_movements: None,
        };
        FetchRequest {
            accounts: vec![data],
            held_orders: vec![],
            instant_orders,
            statements: vec![],
            movements_without_tan: false,
        }
    }

    #[test]
    fn a_sync_answers_for_exactly_the_transfers_it_was_asked_about() {
        let asked = FetchRequest { accounts: vec![], ..request(vec![order(1), order(2)]) };
        let of = |refs: &[u64]| {
            let answer =
                |order_ref: &u64| InstantAnswer { order_ref: *order_ref, outcome: InstantOutcome::NotAnswered };
            FetchedData { instant_orders: refs.iter().map(answer).collect(), ..FetchedData::default() }
        };
        assert!(of(&[1, 2]).answers(&asked));
        for others in [&[1][..], &[2, 1], &[1, 3], &[1, 2, 2]] {
            assert!(!of(others).answers(&asked), "{others:?}");
        }
    }

    #[test]
    fn a_few_transfers_are_asked_about_and_only_along_with_account_data() {
        let most = validate::MAX_INSTANT_ORDERS as u64;
        assert!(request((1..=most).map(order).collect()).validate().is_ok());
        assert!(request((0..=most).map(order).collect()).validate().is_err());
        let alone = FetchRequest { accounts: vec![], statements: vec![account()], ..request(vec![order(1)]) };
        assert!(alone.validate().is_err());
        let unnamed = InstantOrder { order_id: String::new(), ..order(1) };
        assert!(request(vec![unnamed]).validate().is_err());
    }
}
