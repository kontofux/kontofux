/* held_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The orders an account's bank holds (standing orders, transfers on a
//! later date), as it last listed them, and the last attempt to read them.
//!
//! A list says what will be paid, so two things must never be mistaken for
//! each other: that the bank holds no orders, and that Kontofux doesn't
//! know. The lists are therefore read only through [`HeldList`], which
//! tells them apart; the fields are private.
//!
//! What a sync or the user reads replaces the last list
//! ([`Database::store_held_orders`]), unless it was cut short: then orders
//! are missing that nobody can name, so it never takes the place of a
//! complete one. Whatever else goes wrong leaves the last list as it is,
//! and is kept as an attempt, by which a sync decides whether to ask again
//! ([`Database::asks_for_held_orders`]). An order that may change a list
//! marks it outdated in the change that stores the order as being sent; the
//! list itself is never changed by guess.
//!
//! A list belongs to the link between an account and its bank: it goes with
//! that link (`Database::end_links`), whichever way that ends. A backup's
//! lists may be old, so a restore marks them outdated
//! ([`Database::settle_after_restore`]).
//!
//! The types are part of the on-disk format, like those in `crate::model`.
//! Limits are kept when a list is stored, not checked when one is decoded.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::extras::{keys, Flag, Key};
use crate::{Database, Date, ListedStandingOrder, ListedTransfer, Timestamp};

/// The most orders kept of one list; the bank's others are counted.
pub const MAX_HELD_ORDERS: usize = 1_000;

/// On how many days reading a list may fail before a sync stops asking for
/// it, for [`PAUSE_DAYS`].
const MAX_FAILED_DAYS: u8 = 3;

/// How long after the last failure a sync asks again.
const PAUSE_DAYS: i64 = 7;

/// The last list of one kind of orders an account's bank holds. At most one
/// per account and kind, sorted by both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HeldOrders {
    account_id: u64,
    /// The connection whose bank listed them.
    connection_id: u64,
    items: HeldItems,
    /// When the list was read; `None`: never, there were only attempts.
    fetched_at: Option<Timestamp>,
    /// Whether the bank said that these are all.
    complete: bool,
    /// How many of its orders were unreadable or more than are kept.
    left_out: u32,
    /// An order was sent since that may have changed the list, or the list
    /// comes from a backup.
    outdated: bool,
    last_attempt: Option<HeldAttempt>,
    /// On how many days reading failed since it last succeeded.
    failed_days: u8,
}

/// The orders of one list, as the bank ordered them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeldItems {
    StandingOrders(Vec<ListedStandingOrder>),
    ScheduledTransfers(Vec<ListedTransfer>),
}

/// The number of orders only: they name other people.
impl fmt::Debug for HeldItems {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeldItems::StandingOrders(orders) => write!(f, "StandingOrders({})", orders.len()),
            HeldItems::ScheduledTransfers(transfers) => write!(f, "ScheduledTransfers({})", transfers.len()),
        }
    }
}

/// What a list lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HeldKind {
    StandingOrders,
    ScheduledTransfers,
}

impl HeldItems {
    pub fn kind(&self) -> HeldKind {
        match self {
            HeldItems::StandingOrders(_) => HeldKind::StandingOrders,
            HeldItems::ScheduledTransfers(_) => HeldKind::ScheduledTransfers,
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            HeldItems::StandingOrders(orders) => orders.is_empty(),
            HeldItems::ScheduledTransfers(transfers) => transfers.is_empty(),
        }
    }

    fn none_of(kind: HeldKind) -> Self {
        match kind {
            HeldKind::StandingOrders => HeldItems::StandingOrders(Vec::new()),
            HeldKind::ScheduledTransfers => HeldItems::ScheduledTransfers(Vec::new()),
        }
    }

    /// Cuts the list to [`MAX_HELD_ORDERS`] and drops the backend's
    /// references, which a kept list never has; how many orders were cut.
    fn limit(&mut self) -> usize {
        match self {
            HeldItems::StandingOrders(orders) => {
                let cut = orders.len().saturating_sub(MAX_HELD_ORDERS);
                orders.truncate(MAX_HELD_ORDERS);
                orders.iter_mut().for_each(|order| order.backend_ref = None);
                cut
            }
            HeldItems::ScheduledTransfers(transfers) => {
                let cut = transfers.len().saturating_sub(MAX_HELD_ORDERS);
                transfers.truncate(MAX_HELD_ORDERS);
                transfers.iter_mut().for_each(|transfer| transfer.backend_ref = None);
                cut
            }
        }
    }
}

/// An attempt to read a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldAttempt {
    /// The local day it started on.
    pub day: Date,
    pub outcome: HeldOutcome,
}

/// How an attempt to read a list ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeldOutcome {
    /// The bank listed its orders, or said that it holds none.
    Done,
    /// The bank answered with an error, or with a list cut short that
    /// couldn't take the place of the last one.
    Failed,
    /// The list needs a TAN; a sync leaves it out without asking. No
    /// failure.
    NeedsTan,
    /// The bank asked for a TAN it hadn't announced and a sync gave it up,
    /// or the user skipped the TAN or the PIN; not asked again until the list
    /// was fetched by hand without a TAN, as every time would send one. No
    /// failure.
    Declined,
    /// The bank doesn't offer the list for this account.
    NotOffered,
}

/// What Kontofux knows about the orders of one kind an account's bank holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldList<'a, T> {
    /// Nothing: no list was ever read. Not that there are none.
    NeverRead,
    Read {
        orders: &'a [T],
        at: Timestamp,
        /// Whether these are all the bank holds.
        complete: bool,
        /// Whether an order sent since, or a restore, may have changed
        /// them.
        outdated: bool,
    },
}

impl<T> HeldList<'_, T> {
    /// Whether the bank is known to hold no order of the kind.
    pub fn is_known_empty(&self) -> bool {
        matches!(self, HeldList::Read { orders: [], complete: true, outdated: false, .. })
    }
}

/// A list as a bank gave it, to be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadHeldOrders {
    /// The connection it was read through.
    pub connection_id: u64,
    pub items: HeldItems,
    pub at: Timestamp,
    /// The local day of `at`.
    pub day: Date,
    /// The bank's list ends early: it holds others nobody can name.
    pub cut_short: bool,
    /// How many of the orders that came were left out: unreadable, or too
    /// many.
    pub left_out: u32,
    /// The user entered a TAN or gave an approval while it was fetched:
    /// perhaps for the list.
    pub needed_tan: bool,
}

/// What became of a list that was read ([`Database::store_held_orders`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldStored {
    /// It is the account's list now.
    Stored,
    /// It was cut short, and the last one, a complete one, stays: marked as
    /// outdated.
    LastKept,
    /// The account isn't linked to the connection the list was read through
    /// (any more): nothing is kept.
    NotLinked,
}

impl HeldOrders {
    fn key(&self) -> (u64, HeldKind) {
        (self.account_id, self.items.kind())
    }

    pub(crate) fn account_id(&self) -> u64 {
        self.account_id
    }

    pub(crate) fn connection_id(&self) -> u64 {
        self.connection_id
    }

    pub(crate) fn kind(&self) -> HeldKind {
        self.items.kind()
    }

    /// Before any list was read.
    fn unread(account_id: u64, connection_id: u64, kind: HeldKind) -> Self {
        HeldOrders {
            account_id,
            connection_id,
            items: HeldItems::none_of(kind),
            fetched_at: None,
            complete: false,
            left_out: 0,
            outdated: false,
            last_attempt: None,
            failed_days: 0,
        }
    }

    fn list<'a, T>(&self, orders: &'a [T]) -> HeldList<'a, T> {
        match self.fetched_at {
            None => HeldList::NeverRead,
            Some(at) => HeldList::Read { orders, at, complete: self.complete, outdated: self.outdated },
        }
    }

    /// A failure counts once per day; a skipped TAN, a declined PIN and a
    /// list the bank doesn't offer are none.
    fn record(&mut self, attempt: HeldAttempt) {
        match attempt.outcome {
            HeldOutcome::Done => self.failed_days = 0,
            HeldOutcome::Failed => {
                let failed_today = self
                    .last_attempt
                    .is_some_and(|last| last.outcome == HeldOutcome::Failed && last.day == attempt.day);
                if !failed_today {
                    self.failed_days = self.failed_days.saturating_add(1);
                }
            }
            HeldOutcome::NeedsTan | HeldOutcome::Declined | HeldOutcome::NotOffered => {}
        }
        self.last_attempt = Some(attempt);
    }
}

/// Where an account's link keeps [`Database::held_list_needs_tan`].
fn needs_tan_key(kind: HeldKind) -> Key<Flag> {
    match kind {
        HeldKind::StandingOrders => keys::STANDING_ORDERS_NEED_TAN,
        HeldKind::ScheduledTransfers => keys::SCHEDULED_TRANSFERS_NEED_TAN,
    }
}

impl Database {
    fn held_orders(&self, account_id: u64, kind: HeldKind) -> Option<&HeldOrders> {
        self.held_orders.iter().find(|held| held.key() == (account_id, kind))
    }

    /// The account's entry for `kind`, made if it has none; `None` if the
    /// account isn't linked to the connection `connection_id`.
    fn held_orders_mut(&mut self, account_id: u64, connection_id: u64, kind: HeldKind) -> Option<&mut HeldOrders> {
        self.account_link(account_id).filter(|link| link.connection_id == connection_id)?;
        let key = (account_id, kind);
        let index = match self.held_orders.iter().position(|held| held.key() == key) {
            Some(index) => index,
            None => {
                let index = self.held_orders.partition_point(|held| held.key() < key);
                self.held_orders.insert(index, HeldOrders::unread(account_id, connection_id, kind));
                index
            }
        };
        self.held_orders.get_mut(index)
    }

    /// The standing orders the account's bank holds, as it last listed them.
    pub fn held_standing_orders(&self, account_id: u64) -> HeldList<'_, ListedStandingOrder> {
        match self.held_orders(account_id, HeldKind::StandingOrders) {
            Some(held @ HeldOrders { items: HeldItems::StandingOrders(orders), .. }) => held.list(orders),
            _ => HeldList::NeverRead,
        }
    }

    /// The transfers on a later date the account's bank holds, as it last
    /// listed them.
    pub fn held_scheduled_transfers(&self, account_id: u64) -> HeldList<'_, ListedTransfer> {
        match self.held_orders(account_id, HeldKind::ScheduledTransfers) {
            Some(held @ HeldOrders { items: HeldItems::ScheduledTransfers(transfers), .. }) => held.list(transfers),
            _ => HeldList::NeverRead,
        }
    }

    /// How many of the bank's orders its last list lacks: unreadable, or
    /// more than [`MAX_HELD_ORDERS`].
    pub fn held_orders_left_out(&self, account_id: u64, kind: HeldKind) -> u32 {
        self.held_orders(account_id, kind).map_or(0, |held| held.left_out)
    }

    /// The last attempt to read the list, and on how many days reading it
    /// failed since it last succeeded.
    pub fn held_orders_attempt(&self, account_id: u64, kind: HeldKind) -> (Option<HeldAttempt>, u8) {
        self.held_orders(account_id, kind).map_or((None, 0), |held| (held.last_attempt, held.failed_days))
    }

    /// Keeps the list the account's bank gave, in place of the last one of
    /// its kind: at most [`MAX_HELD_ORDERS`], without the backend's
    /// references. Nothing if the account went to another connection while
    /// the list was read.
    ///
    /// Orders left out are counted: the list is still what the bank holds
    /// now. One cut short never takes the place of a complete one with
    /// orders: some would seem to be gone that the bank still executes.
    pub fn store_held_orders(&mut self, account_id: u64, read: ReadHeldOrders) -> HeldStored {
        let ReadHeldOrders { connection_id, mut items, at, day, cut_short, left_out, needed_tan } = read;
        let kind = items.kind();
        let Some(held) = self.held_orders_mut(account_id, connection_id, kind) else {
            return HeldStored::NotLinked;
        };
        let stored = if cut_short && held.complete && !held.items.is_empty() {
            held.outdated = true;
            held.record(HeldAttempt { day, outcome: HeldOutcome::Failed });
            HeldStored::LastKept
        } else {
            let cut = u32::try_from(items.limit()).unwrap_or(u32::MAX);
            held.left_out = left_out.saturating_add(cut);
            held.complete = !cut_short && held.left_out == 0;
            held.items = items;
            held.fetched_at = Some(at);
            held.outdated = false;
            held.record(HeldAttempt { day, outcome: HeldOutcome::Done });
            HeldStored::Stored
        };
        if !needed_tan {
            self.note_list_needs_tan(account_id, kind, false);
        }
        stored
    }

    /// Whether a sync on `today` asks the account's bank for the list: not
    /// if the bank wants a TAN for it ([`Self::held_list_needs_tan`]); not
    /// again on a day it failed, so that a list over which the whole sync
    /// breaks down can't cost the next one its data too; and for a week not
    /// after it failed on several days.
    pub fn asks_for_held_orders(&self, account_id: u64, kind: HeldKind, today: Date) -> bool {
        if self.held_list_needs_tan(account_id, kind) {
            return false;
        }
        match self.held_orders_attempt(account_id, kind) {
            (Some(HeldAttempt { day, outcome: HeldOutcome::Failed }), failed_days) => {
                let pause = if failed_days >= MAX_FAILED_DAYS { PAUSE_DAYS } else { 1 };
                // Asks also if the clock was wrong and the attempt lies ahead.
                !(0..pause).contains(&(today.day_number() - day.day_number()))
            }
            _ => true,
        }
    }

    /// Keeps that a list was to be read through `connection_id` and wasn't;
    /// the last list stays. Nothing for an account that isn't linked to that
    /// connection (any more).
    pub fn record_held_attempt(&mut self, account_id: u64, connection_id: u64, kind: HeldKind, attempt: HeldAttempt) {
        let Some(held) = self.held_orders_mut(account_id, connection_id, kind) else { return };
        held.record(attempt);
        if attempt.outcome == HeldOutcome::Declined {
            self.note_list_needs_tan(account_id, kind, true);
        }
    }

    /// Whether the account's bank wants a TAN for the list that it doesn't
    /// announce. It comes as a message or an approval on the user's phone, so
    /// no sync asks for the list until it was fetched by hand without one.
    pub fn held_list_needs_tan(&self, account_id: u64, kind: HeldKind) -> bool {
        self.account_link(account_id).is_some_and(|link| link.extras.has(needs_tan_key(kind)))
    }

    fn note_list_needs_tan(&mut self, account_id: u64, kind: HeldKind, needs: bool) {
        let key = needs_tan_key(kind);
        let links = self.account_links.iter_mut();
        for link in links.filter(|link| link.account_id == account_id && link.extras.has(key) != needs) {
            let mut extras = link.extras.edit();
            if needs {
                extras.mark(key, true);
            } else {
                extras.remove(key.number());
            }
            link.extras = extras.build();
        }
    }

    /// Marks the account's list as outdated: an order was sent that may
    /// change it.
    pub fn outdate_held_orders(&mut self, account_id: u64, kind: HeldKind) {
        for held in self.held_orders.iter_mut().filter(|held| held.key() == (account_id, kind)) {
            held.outdated = true;
        }
    }

    /// Marks every list as outdated: they come from a backup.
    pub(crate) fn outdate_all_held_orders(&mut self) {
        for held in &mut self.held_orders {
            held.outdated = true;
        }
    }

    /// Forgets the lists read through the link of `account_id` to
    /// `connection_id`, which ends.
    pub(crate) fn forget_held_orders(&mut self, account_id: u64, connection_id: u64) {
        self.held_orders.retain(|held| (held.account_id, held.connection_id) != (account_id, connection_id));
    }
}

#[cfg(test)]
impl HeldOrders {
    /// Makes it another account's list, whether that exists or not.
    pub(crate) fn set_account_for_tests(&mut self, account_id: u64) {
        self.account_id = account_id;
    }

    /// Makes it another connection's list, whether that exists or not.
    pub(crate) fn set_connection_for_tests(&mut self, connection_id: u64) {
        self.connection_id = connection_id;
    }
}

#[cfg(test)]
pub(crate) mod tests;
