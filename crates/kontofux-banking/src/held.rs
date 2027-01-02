/* held.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The orders a bank holds for an account, as it lists them: standing
//! orders and transfers on a later date. The user asks for one list
//! ([`crate::Request::ListStandingOrders`],
//! [`crate::Request::ListScheduledTransfers`]); a sync brings those of
//! several accounts along ([`crate::FetchRequest::held_orders`]). Changing,
//! suspending or deleting an order is an order ([`crate::OrderRequest`])
//! that names it as listed ([`ListedStandingOrder::held`],
//! [`ListedTransfer::held`]).
//!
//! What a bank lists is bounded, but not held to the rules for new orders:
//! the bank may know older or other forms, and deleting such an order must
//! still be possible.
//!
//! The direct debits an account's user can return
//! ([`crate::Request::ListReturnableDebits`]) are a listing too, of bounded
//! texts that fit into the response. So are the payees a login trusts
//! ([`TrustedPayees`]) and its exemption orders
//! ([`crate::Request::ListExemptionOrders`]).
//!
//! The orders travel ahead of the response, in batches
//! ([`crate::protocol::ServiceMessage::HeldOrders`]): with their references
//! one full list is larger than a frame.

use kontofux_model::{
    DebitDetails, HeldPayment, ListedExemptionOrder, ListedStandingOrder, ListedTransfer, ReturnableDebit,
    StandingOrderSuspension, TrustedPayee, TrustedPayeeParts,
};
use serde::{Deserialize, Serialize};

use crate::display;
use crate::error::BankError;
use crate::types::{positive, AccountRef};
use crate::validate::{self, ensure, Validate};

/// The orders of one kind a bank holds for an account, as far as they
/// could be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldListing<T> {
    /// In the bank's order, at most [`validate::MAX_HELD_ORDERS`].
    pub orders: Vec<T>,
    /// The list ends early: the bank holds others nobody can name. Not
    /// said for orders that came and were left out.
    pub cut_short: bool,
    /// How many orders of the list were left out: unreadable, or more than
    /// a listing takes.
    pub left_out: u32,
}

impl<T> HeldListing<T> {
    /// A list with every order the bank holds.
    pub fn all(orders: Vec<T>) -> Self {
        Self { orders, cut_short: false, left_out: 0 }
    }
}

/// The payees a login trusts ([`crate::Request::ListTrustedPayees`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPayees {
    pub listing: HeldListing<TrustedPayee>,
    /// What of an entry the bank lets a change touch; `None` if it takes no
    /// changes.
    pub changeable: Option<TrustedPayeeParts>,
}

/// Which lists of an account's held orders come along with a sync: at
/// least one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldOrdersFetch {
    pub account: AccountRef,
    pub standing_orders: bool,
    pub scheduled_transfers: bool,
    /// The user wants them also where the bank asks for a TAN, which may be
    /// skipped ([`SyncHeldOrders::Skipped`]). Otherwise nobody is asked, and
    /// such a list is left out ([`SyncHeldOrders::NeedsTan`]).
    pub ask_for_tan: bool,
}

/// What became of the lists of one [`HeldOrdersFetch`]; `None` for a list
/// it doesn't ask for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHeldOrders {
    pub account: AccountRef,
    pub standing_orders: Option<SyncHeldOrders<ListedStandingOrder>>,
    pub scheduled_transfers: Option<SyncHeldOrders<ListedTransfer>>,
}

/// How reading a list of held orders along with a sync went. Whatever it
/// is, the account data of the same request are in the response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncHeldOrders<T> {
    /// Without the backend's references: a sync's orders are for looking
    /// at, and a stale reference must not reach the bank.
    Read(HeldListing<T>),
    /// The bank doesn't offer the list for the account.
    NotOffered,
    /// The bank gives the list only with a TAN: it said so beforehand, or when
    /// it was asked without one. The user wasn't asked for it.
    NeedsTan,
    /// See [`SyncHeldOrders::failed`].
    Failed(BankError),
    /// The operation ended before the list's turn, or the user cancelled it
    /// meanwhile.
    NotTried,
    /// The user skipped the TAN or approval the bank asked for; only where one
    /// may be asked for ([`HeldOrdersFetch::ask_for_tan`]).
    Skipped,
    /// As [`SyncHeldOrders::Failed`], and with it the operation ended: the
    /// dialog is gone, or the bank refused the TAN
    /// ([`crate::BankErrorKind::TanRefused`]), after which nobody is asked for
    /// another one. What came after it was not tried.
    Ended(BankError),
}

/// Held orders of one list, sent ahead of the response they belong to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeldOrdersBatch {
    StandingOrders(Vec<ListedStandingOrder>),
    ScheduledTransfers(Vec<ListedTransfer>),
}

/// `error` with texts as short as a list's may be.
fn cut(mut error: BankError) -> BankError {
    error.detail = display::line(&error.detail, validate::MAX_HELD_FAILURE_TEXT);
    error.bank_message = error.bank_message.map(|message| display::message(&message, validate::MAX_HELD_FAILURE_TEXT));
    error
}

impl<T> SyncHeldOrders<T> {
    /// Reading failed with `error`, whose texts are cut to what a list may
    /// say ([`validate::MAX_HELD_FAILURE_TEXT`]).
    pub fn failed(error: BankError) -> Self {
        Self::Failed(cut(error))
    }

    /// As [`Self::failed`], for a failure that ended the operation.
    pub fn ended(error: BankError) -> Self {
        Self::Ended(cut(error))
    }

    /// The listing, if there is one.
    pub fn listing(&self) -> Option<&HeldListing<T>> {
        match self {
            Self::Read(listing) => Some(listing),
            _ => None,
        }
    }

    pub(crate) fn listing_mut(&mut self) -> Option<&mut HeldListing<T>> {
        match self {
            Self::Read(listing) => Some(listing),
            _ => None,
        }
    }
}

impl AccountHeldOrders {
    /// Whether it says what `asked` asks for, and no more.
    pub fn answers(&self, asked: &HeldOrdersFetch) -> bool {
        let skipped = matches!(self.standing_orders, Some(SyncHeldOrders::Skipped))
            || matches!(self.scheduled_transfers, Some(SyncHeldOrders::Skipped));
        self.account == asked.account
            && self.standing_orders.is_some() == asked.standing_orders
            && self.scheduled_transfers.is_some() == asked.scheduled_transfers
            // Nobody skips a TAN nobody was asked for.
            && (asked.ask_for_tan || !skipped)
    }

    /// How many orders its lists hold.
    pub(crate) fn len(&self) -> usize {
        fn listed<T>(list: &Option<SyncHeldOrders<T>>) -> usize {
            list.as_ref().and_then(SyncHeldOrders::listing).map_or(0, |listing| listing.orders.len())
        }
        listed(&self.standing_orders) + listed(&self.scheduled_transfers)
    }
}

impl HeldOrdersBatch {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::StandingOrders(orders) => orders.len(),
            Self::ScheduledTransfers(transfers) => transfers.len(),
        }
    }

    /// The size of the backend's references in it.
    pub(crate) fn references_size(&self) -> usize {
        let size = |reference: &Option<String>| reference.as_ref().map_or(0, String::len);
        match self {
            Self::StandingOrders(orders) => orders.iter().map(|order| size(&order.backend_ref)).sum(),
            Self::ScheduledTransfers(transfers) => transfers.iter().map(|transfer| size(&transfer.backend_ref)).sum(),
        }
    }
}

fn opt_held_ref(field: &'static str, reference: &Option<String>) -> validate::Result {
    reference.as_deref().map_or(Ok(()), |reference| validate::held_ref(field, reference))
}

/// A payment as the bank lists it: bounded only.
pub(crate) fn held_payment(field: &'static str, payment: &HeldPayment) -> validate::Result {
    validate::short(field, &payment.payee_name)?;
    validate::short(field, &payment.payee_iban)?;
    validate::opt_short(field, &payment.payee_bic)?;
    positive(field, &payment.amount)?;
    validate::short(field, &payment.purpose)?;
    validate::opt_short(field, &payment.end_to_end_reference)
}

impl Validate for ListedStandingOrder {
    fn validate(&self) -> validate::Result {
        opt_held_ref("standing_order.backend_ref", &self.backend_ref)?;
        held_payment("standing_order.payment", &self.payment)?;
        if let Some(suspension) = &self.suspension {
            let field = "standing_order.suspension";
            ensure(suspension.end.is_none_or(StandingOrderSuspension::is_valid), field, "invalid end")?;
            suspension.amount.as_ref().map_or(Ok(()), |amount| validate::money(field, amount))?;
        }
        ensure(self.extras.is_empty(), "standing_order.extras", "none are defined")?;
        self.schedule.validate()
    }
}

impl Validate for ListedTransfer {
    fn validate(&self) -> validate::Result {
        opt_held_ref("scheduled_transfer.backend_ref", &self.backend_ref)?;
        ensure(self.extras.is_empty(), "scheduled_transfer.extras", "none are defined")?;
        held_payment("scheduled_transfer.payment", &self.payment)
    }
}

/// A text of a direct debit: bounded only, and never there but empty.
fn opt_debit_text(field: &'static str, text: &Option<String>) -> validate::Result {
    let Some(text) = text else { return Ok(()) };
    ensure(!text.is_empty(), field, "empty")?;
    validate::text(field, text, validate::MAX_DEBIT_TEXT)
}

/// What a direct debit paid, as the bank lists it.
pub(crate) fn debit_payment(payment: &HeldPayment) -> validate::Result {
    let field = "debit.payment";
    for text in [&payment.payee_name, &payment.payee_iban, &payment.purpose] {
        validate::text(field, text, validate::MAX_DEBIT_TEXT)?;
    }
    opt_debit_text(field, &payment.payee_bic)?;
    opt_debit_text(field, &payment.end_to_end_reference)?;
    positive(field, &payment.amount)
}

impl Validate for DebitDetails {
    fn validate(&self) -> validate::Result {
        for text in [&self.bank_id, &self.transaction_code, &self.mandate_reference, &self.creditor_id] {
            opt_debit_text("debit.details", text)?;
        }
        Ok(())
    }
}

impl Validate for ReturnableDebit {
    fn validate(&self) -> validate::Result {
        debit_payment(&self.payment)?;
        ensure(self.returned || self.returned_on.is_none(), "debit.returned_on", "for a debit not returned")?;
        self.details.validate()
    }
}

/// An entry that can be named in an order as it is listed.
impl Validate for TrustedPayee {
    fn validate(&self) -> validate::Result {
        ensure(self.is_usable(), "trusted_payee", "an entry that can't be named")
    }
}

/// Of bounded texts; what an order can name is a question of its own
/// ([`ListedExemptionOrder::held`]).
impl Validate for ListedExemptionOrder {
    fn validate(&self) -> validate::Result {
        ensure(self.is_usable(), "exemption_order", "a text that can't be shown")?;
        let amounts = [&self.amount, &self.used, &self.remaining];
        amounts.into_iter().flatten().try_for_each(|amount| validate::money("exemption_order.amount", amount))
    }
}

impl Validate for TrustedPayees {
    fn validate(&self) -> validate::Result {
        self.listing.validate()
    }
}

impl<T: Validate> Validate for HeldListing<T> {
    fn validate(&self) -> validate::Result {
        validate::items("held_orders", &self.orders, validate::MAX_HELD_ORDERS)
    }
}

impl Validate for HeldOrdersFetch {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        ensure(self.standing_orders || self.scheduled_transfers, "fetch.held_orders", "nothing to fetch")
    }
}

impl Validate for AccountHeldOrders {
    fn validate(&self) -> validate::Result {
        self.account.validate()?;
        sync_list(&self.standing_orders, |order| order.backend_ref.is_none())?;
        sync_list(&self.scheduled_transfers, |transfer| transfer.backend_ref.is_none())
    }
}

/// A list a sync brought: each order `unnamed`, without a reference.
fn sync_list<T: Validate>(list: &Option<SyncHeldOrders<T>>, unnamed: impl Fn(&T) -> bool) -> validate::Result {
    match list {
        Some(SyncHeldOrders::Read(listing)) => {
            listing.validate()?;
            ensure(listing.orders.iter().all(unnamed), "held_orders", "a reference in a sync")
        }
        Some(SyncHeldOrders::Failed(error) | SyncHeldOrders::Ended(error)) => {
            let texts = [Some(&error.detail), error.bank_message.as_ref()];
            let short = texts.into_iter().flatten().all(|text| text.len() <= validate::MAX_HELD_FAILURE_TEXT);
            ensure(short, "held_orders.failed", "too long")?;
            error.validate()
        }
        _ => Ok(()),
    }
}

impl Validate for HeldOrdersBatch {
    fn validate(&self) -> validate::Result {
        ensure(self.len() > 0, "held_orders", "empty")?;
        match self {
            Self::StandingOrders(orders) => validate::items("held_orders", orders, validate::MAX_HELD_ORDERS),
            Self::ScheduledTransfers(transfers) => validate::items("held_orders", transfers, validate::MAX_HELD_ORDERS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FetchRequest, FetchedData};
    use crate::BankErrorKind;

    fn account(name: &str) -> AccountRef {
        AccountRef { backend_ref: Some(name.into()), ..AccountRef::default() }
    }

    fn both(name: &str) -> HeldOrdersFetch {
        HeldOrdersFetch { account: account(name), standing_orders: true, scheduled_transfers: true, ask_for_tan: false }
    }

    fn not_offered(name: &str) -> AccountHeldOrders {
        AccountHeldOrders {
            account: account(name),
            standing_orders: Some(SyncHeldOrders::NotOffered),
            scheduled_transfers: Some(SyncHeldOrders::NotOffered),
        }
    }

    #[test]
    fn a_sync_answers_exactly_the_lists_it_was_asked_for() {
        let request = FetchRequest {
            accounts: vec![],
            held_orders: vec![both("a"), HeldOrdersFetch { scheduled_transfers: false, ..both("b") }],
            instant_orders: vec![],
            statements: vec![],
            movements_without_tan: false,
        };
        let of = |held_orders| FetchedData { held_orders, ..FetchedData::default() };
        let b = AccountHeldOrders { scheduled_transfers: None, ..not_offered("b") };
        assert!(of(vec![not_offered("a"), b.clone()]).answers(&request));

        assert!(!of(vec![not_offered("a")]).answers(&request), "one missing");
        assert!(!of(vec![b.clone(), not_offered("a")]).answers(&request), "another order");
        assert!(!of(vec![not_offered("a"), b.clone(), b.clone()]).answers(&request), "one too many");
        assert!(!of(vec![not_offered("a"), not_offered("b")]).answers(&request), "a list not asked for");
        let silent = AccountHeldOrders { standing_orders: None, ..not_offered("a") };
        assert!(!of(vec![silent, b.clone()]).answers(&request), "nothing said about a list");

        let skipped = [
            AccountHeldOrders { standing_orders: Some(SyncHeldOrders::Skipped), ..not_offered("a") },
            AccountHeldOrders { scheduled_transfers: Some(SyncHeldOrders::Skipped), ..not_offered("a") },
        ];
        let mut asking = request.clone();
        asking.held_orders[0].ask_for_tan = true;
        for skipped in skipped {
            assert!(!of(vec![skipped.clone(), b.clone()]).answers(&request), "nobody was asked for a TAN");
            assert!(of(vec![skipped, b.clone()]).answers(&asking));
        }
    }

    /// The lists come along with account data only, so that they never make
    /// the app log in.
    #[test]
    fn lists_are_asked_for_only_along_with_account_data() {
        let fetch = |accounts, held_orders| FetchRequest {
            accounts,
            held_orders,
            instant_orders: vec![],
            statements: vec![account("s")],
            movements_without_tan: false,
        };
        let data = crate::AccountFetch {
            account: account("a"),
            balances: true,
            transactions: None,
            pending_list: false,
            holdings: false,
            depot_movements: None,
        };
        assert!(fetch(vec![data.clone()], vec![both("a")]).validate().is_ok());
        assert!(fetch(vec![], vec![both("a")]).validate().is_err());
        let neither = HeldOrdersFetch { standing_orders: false, scheduled_transfers: false, ..both("a") };
        assert!(fetch(vec![data], vec![neither]).validate().is_err());
    }

    #[test]
    fn why_a_list_failed_is_short() {
        let long = BankError::new(BankErrorKind::Rejected, "d".repeat(1_000)).with_bank_message(&"ü".repeat(1_000));
        let of = |outcome| AccountHeldOrders { standing_orders: Some(outcome), ..not_offered("a") };
        assert!(of(SyncHeldOrders::Failed(long.clone())).validate().is_err());
        assert!(of(SyncHeldOrders::Ended(long.clone())).validate().is_err());
        assert!(of(SyncHeldOrders::ended(long.clone())).validate().is_ok());
        let cut = SyncHeldOrders::failed(long);
        assert!(matches!(&cut, SyncHeldOrders::Failed(error) if error.kind == BankErrorKind::Rejected));
        assert!(of(cut).validate().is_ok());
        let quiet = SyncHeldOrders::<ListedStandingOrder>::failed(BankError::cancelled());
        assert_eq!(quiet, SyncHeldOrders::Failed(BankError::cancelled()));
    }
}
