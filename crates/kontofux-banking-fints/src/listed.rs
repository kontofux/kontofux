/* listed.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The orders the bank holds for an account, as it lists them: standing
//! orders and transfers on a later date not executed yet. Changing,
//! suspending or deleting one is an order ([`crate::orders`]).
//!
//! What each pays is what the library read from the pain.001 document the
//! bank lists it with. An order Kontofux can't read (an unknown schedule, a
//! document the library couldn't read, an amount not in euro cents) is
//! left out and counted rather than shown wrong; so are orders beyond
//! what one answer may carry. That is not the same as a list the bank cut
//! ([`HeldListing::cut_short`]): then orders are missing that nobody can
//! name. Each order comes with its reference
//! ([`crate::held_ref`]), which names it in a later change, suspension or
//! deletion; one the bank listed without an id has none and can't be acted
//! on. Where the bank doesn't say whether an order may be changed,
//! suspended or deleted, it decides when asked.
//!
//! The user asks for one list ([`standing_orders`],
//! [`scheduled_transfers`], and of the direct debits that can be returned
//! [`returnable_debits`]; of the payees the login trusts [`trusted_payees`],
//! of its exemption orders [`exemption_orders`]).
//! A sync brings those of several accounts along
//! ([`Along`]), in its dialog and after all account data, and whatever goes
//! wrong with one is only its own result. They cause a TAN or an approval only
//! where the user wants that for the account
//! ([`HeldOrdersFetch::ask_for_tan`]), and it can be skipped; a wrong one ends
//! everything of the sync that is still to come. Otherwise a list
//! the bank announces one for isn't asked for, and the others are asked for
//! without one, so that a bank that wants one all the same can only refuse.
//! None of them logs in again where something before them ended the dialog.
//!
//! Only counts and times are logged, never what an order says.

use std::time::Instant;

use kontofux_banking::types::{AccountRef, ConnectionRef};
use kontofux_banking::validate::{MAX_HELD_ORDERS, MAX_HELD_ORDERS_TOTAL};
use kontofux_banking::{
    AccountHeldOrders, BankError, BankErrorKind, Event, HeldListing, HeldOrdersFetch, LeftOut, Operation, Progress,
    SyncHeldOrders, TrustedPayees,
};
use kontofux_fints_banking::ops::{PendingTransfer, StandingOrder as BankStanding, Suspension};
use kontofux_fints_banking::{
    Account, Error, ExemptionOrder as BankExemption, Gap, Listed, NotOffered, Payment, Period, Reply,
    TrustedPayee as BankPayee,
};
use kontofux_model::{
    Availability, BankExtras, HeldPayment, ListedExemptionOrder, ListedStandingOrder, ListedSuspension, ListedTransfer,
    ReturnableDebit, StandingOrderSuspension, TrustedPayee, TrustedPayeeParts,
};

use crate::access::Connector;
use crate::challenge::Failure;
use crate::login::{LoginOperation, Turn};
use crate::orders::{any_account, listed_debit, listed_exemptions, listed_payee, listed_schedule, own_bank};
use crate::services::{self, HeldList};
use crate::store::Checkpoints;
use crate::{held_ref, identity, mapping};

/// The standing orders the bank holds for `account`.
///
/// # Errors
///
/// Why they couldn't be listed: the login can't be opened, the bank
/// refused the login, doesn't offer the listing
/// ([`kontofux_banking::BankErrorKind::Unsupported`]) or refused it.
pub fn standing_orders<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    account: &AccountRef,
) -> Result<HeldListing<ListedStandingOrder>, BankError> {
    list(connector, op, connection, account, read_standing_orders)
}

/// The transfers on a later date the bank holds for `account`, not
/// executed yet.
///
/// # Errors
///
/// As [`standing_orders`].
pub fn scheduled_transfers<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    account: &AccountRef,
) -> Result<HeldListing<ListedTransfer>, BankError> {
    list(connector, op, connection, account, read_scheduled_transfers)
}

/// The direct debits of `account` the bank lets its user return, as far back
/// as it lists them.
///
/// # Errors
///
/// As [`standing_orders`].
pub fn returnable_debits<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    account: &AccountRef,
) -> Result<HeldListing<ReturnableDebit>, BankError> {
    list(connector, op, connection, account, |login, account| {
        let listed =
            login.session().run(|bank, credentials| bank.returnable_debits(credentials, account, Period::all()));
        read(listed, |debit| listed_debit(account, &debit.clone().with_known_account(account.reference())))
    })
}

/// The payees the login trusts, and what of them the bank lets a change touch.
///
/// # Errors
///
/// As [`standing_orders`].
pub fn trusted_payees<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
) -> Result<TrustedPayees, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Unavailable)?;
    let read = trusted_payees_in(&mut login);
    login.finish();
    let (read, changeable) = read?;
    Ok(TrustedPayees { listing: read.up_to(MAX_HELD_ORDERS), changeable })
}

fn trusted_payees_in<C: Connector>(
    login: &mut LoginOperation<'_, C>,
) -> Result<(Read<TrustedPayee>, Option<TrustedPayeeParts>), BankError> {
    login.log_in()?;
    let account = any_account(&login.accounts()?)?;
    let listed = login.session().run(|bank, credentials| bank.trusted_payees(credentials, &account));
    let read = read(listed, listed_payee)?;
    Ok((read, services::changeable_parts(&login.bank.capabilities())))
}

/// The entries of the trusted payees as the library has them, as far as they
/// could be read, in the open dialog of `login`.
pub(crate) fn trusted_entries<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
) -> Result<Vec<BankPayee>, Failure> {
    let listed = login.session().run(|bank, credentials| bank.trusted_payees(credentials, account));
    Ok(read(listed, |entry: &BankPayee| Some(entry.clone()))?.orders)
}

/// The exemption orders the bank holds for the login, of all years it lists.
///
/// # Errors
///
/// As [`standing_orders`].
pub fn exemption_orders<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
) -> Result<HeldListing<ListedExemptionOrder>, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Unavailable)?;
    let read = exemption_orders_in(&mut login);
    login.finish();
    read
}

fn exemption_orders_in<C: Connector>(
    login: &mut LoginOperation<'_, C>,
) -> Result<HeldListing<ListedExemptionOrder>, BankError> {
    login.log_in()?;
    login.accounts()?;
    let listed = login.session().run(|bank, credentials| bank.exemption_orders(credentials, &[]));
    let own = own_bank(login);
    let Read { orders, cut_short, unreadable } = read(listed, |entry: &BankExemption| Some(entry.clone()))?;
    let entries = listed_exemptions(&orders, &own, MAX_HELD_ORDERS);
    let left_out = u32::try_from(orders.len() - entries.len()).unwrap_or(u32::MAX);
    Ok(HeldListing { orders: entries, cut_short, left_out: unreadable.saturating_add(left_out) })
}

/// The exemption orders as the library has them, as far as they could be read,
/// in the open dialog of `login`.
pub(crate) fn exemption_entries<C: Connector>(
    login: &mut LoginOperation<'_, C>,
) -> Result<Vec<BankExemption>, Failure> {
    let listed = login.session().run(|bank, credentials| bank.exemption_orders(credentials, &[]));
    Ok(read(listed, |entry: &BankExemption| Some(entry.clone()))?.orders)
}

/// Lists with `read` what the bank holds for `wanted`, in one operation;
/// says what is missing in the list.
fn list<C: Connector, T>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    wanted: &AccountRef,
    read: impl FnOnce(&mut LoginOperation<'_, C>, &Account) -> Result<Read<T>, Failure>,
) -> Result<HeldListing<T>, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Unavailable)?;
    let read = list_in(&mut login, wanted, read);
    login.finish();
    let read = read?;
    if read.cut_short {
        op.emit(Event::LeftOut(LeftOut::OrdersCutShort));
    }
    let beyond = read.beyond(MAX_HELD_ORDERS);
    if beyond > 0 {
        op.emit(Event::LeftOut(LeftOut::OrdersBeyondLimit { count: beyond }));
    }
    if read.unreadable > 0 {
        op.emit(Event::LeftOut(LeftOut::UnreadableOrders { count: read.unreadable }));
    }
    Ok(read.up_to(MAX_HELD_ORDERS))
}

fn list_in<C: Connector, T>(
    login: &mut LoginOperation<'_, C>,
    wanted: &AccountRef,
    read: impl FnOnce(&mut LoginOperation<'_, C>, &Account) -> Result<Read<T>, Failure>,
) -> Result<Read<T>, BankError> {
    login.log_in()?;
    let accounts = login.accounts()?;
    let account = identity::resolve_account(&accounts, wanted)?.clone();
    Ok(read(login, &account)?)
}

/// The lists a sync brings along, read in two goes: what may ask the user for
/// something comes after everything that never does.
pub struct Along<'a> {
    wanted: &'a [HeldOrdersFetch],
    /// One per entry of `wanted`, not tried until its go.
    results: Vec<AccountHeldOrders>,
    room: Room,
}

impl<'a> Along<'a> {
    pub fn new(wanted: &'a [HeldOrdersFetch]) -> Self {
        let not_tried = |fetch: &HeldOrdersFetch| AccountHeldOrders {
            account: fetch.account.clone(),
            standing_orders: fetch.standing_orders.then_some(SyncHeldOrders::NotTried),
            scheduled_transfers: fetch.scheduled_transfers.then_some(SyncHeldOrders::NotTried),
        };
        Self { wanted, results: wanted.iter().map(not_tried).collect(), room: Room(MAX_HELD_ORDERS_TOTAL) }
    }

    /// Reads the lists of those of the login's `accounts` for which a TAN may
    /// be asked for or may not, as `ask_for_tan` says, in the open dialog of
    /// `login`. Where it may, the user may skip it, from now on for whatever
    /// the operation still asks.
    pub fn read<C: Connector>(&mut self, login: &mut LoginOperation<'_, C>, accounts: &[Account], ask_for_tan: bool) {
        let turns = (0_u32..).zip(self.wanted).zip(&mut self.results);
        for ((index, fetch), result) in turns.filter(|((_, fetch), _)| fetch.ask_for_tan == ask_for_tan) {
            if ask_for_tan {
                login.let_user_skip();
            }
            let room = &mut self.room;
            if let Some(result) = &mut result.standing_orders {
                *result = read_along(login, accounts, fetch, HeldList::StandingOrders, room, |login, account| {
                    login.op().emit(Event::Progress(Progress::StandingOrders { account: index }));
                    let mut read = if ask_for_tan {
                        read_standing_orders(login, account)?
                    } else {
                        let listed = login.session().run_without_tan(|bank, credentials| {
                            bank.standing_orders_without_tan(credentials, account)
                        });
                        read(listed, standing_order)?
                    };
                    read.orders.iter_mut().for_each(|order| order.backend_ref = None);
                    Ok(read)
                });
            }
            if let Some(result) = &mut result.scheduled_transfers {
                *result = read_along(login, accounts, fetch, HeldList::ScheduledTransfers, room, |login, account| {
                    login.op().emit(Event::Progress(Progress::ScheduledTransfers { account: index }));
                    let mut read = if ask_for_tan {
                        read_scheduled_transfers(login, account)?
                    } else {
                        let listed = login.session().run_without_tan(|bank, credentials| {
                            bank.scheduled_transfers_without_tan(credentials, account)
                        });
                        read(listed, scheduled_transfer)?
                    };
                    read.orders.iter_mut().for_each(|transfer| transfer.backend_ref = None);
                    Ok(read)
                });
            }
        }
    }

    /// One result per entry, in its order. The orders have no references, and
    /// are at most as many as a response may carry.
    pub fn into_results(self) -> Vec<AccountHeldOrders> {
        self.results
    }
}

/// Reads one `list` of the account `wanted` names with `read` along with a
/// sync, unless the bank wants a TAN nobody is to be asked for; as many orders
/// as there is `room` for in the response.
fn read_along<C: Connector, T>(
    login: &mut LoginOperation<'_, C>,
    accounts: &[Account],
    wanted: &HeldOrdersFetch,
    list: HeldList,
    room: &mut Room,
    mut read: impl FnMut(&mut LoginOperation<'_, C>, &Account) -> Result<Read<T>, Failure>,
) -> SyncHeldOrders<T> {
    if login.needs_new_dialog() {
        return SyncHeldOrders::NotTried;
    }
    let started = Instant::now();
    let mut turns = login.each_account(
        accounts,
        std::slice::from_ref(&wanted.account),
        |account| account,
        |login, _, _, account| {
            let (offer, needs_tan) = services::held_list(&login.bank.capabilities(), account, list);
            match offer {
                Availability::NotOffered => Ok(SyncHeldOrders::NotOffered),
                _ if needs_tan && !wanted.ask_for_tan => Ok(SyncHeldOrders::NeedsTan),
                _ => match read(login, account) {
                    Ok(read) => Ok(SyncHeldOrders::Read(room.take(read))),
                    Err(Failure::Bank(Error::NotOffered(NotOffered::AuthenticationRequired { .. }))) => {
                        Ok(SyncHeldOrders::NeedsTan)
                    }
                    Err(Failure::Bank(Error::NotOffered(_))) => Ok(SyncHeldOrders::NotOffered),
                    Err(Failure::Skipped) => Ok(SyncHeldOrders::Skipped),
                    Err(failure) => Err(failure),
                },
            }
        },
    );
    let result = match turns.pop() {
        Some(Turn::Taken(Ok(result))) => result,
        Some(Turn::Taken(Err(error))) if error.kind != BankErrorKind::Cancelled => match login.has_ended() {
            // It hadn't before, or the turn would never have come.
            true => SyncHeldOrders::ended(error),
            false => SyncHeldOrders::failed(error),
        },
        // The operation ended, or the user cancelled it meanwhile.
        _ => SyncHeldOrders::NotTried,
    };
    log::info!("{list}: {} in {} ms", outcome_text(&result), started.elapsed().as_millis());
    result
}

/// How many orders a sync's response may still carry, over all its lists.
struct Room(usize);

impl Room {
    /// The list `read` as far as there is room for it. One that would have
    /// had more orders if it were the only one is cut short like one the bank
    /// cut: it doesn't show what the bank holds for the account.
    fn take<T>(&mut self, read: Read<T>) -> HeldListing<T> {
        let lacks_room = self.0 < MAX_HELD_ORDERS && read.beyond(self.0) > 0;
        let mut listing = read.up_to(MAX_HELD_ORDERS.min(self.0));
        listing.cut_short |= lacks_room;
        self.0 -= listing.orders.len();
        listing
    }
}

/// What became of a list, for the log.
fn outcome_text<T>(result: &SyncHeldOrders<T>) -> String {
    match result {
        SyncHeldOrders::Read(listing) => format!(
            "read {} ({} left out{})",
            listing.orders.len(),
            listing.left_out,
            if listing.cut_short { ", cut short" } else { "" }
        ),
        SyncHeldOrders::NotOffered => "not offered".into(),
        SyncHeldOrders::NeedsTan => "not read, the bank wants a TAN".into(),
        SyncHeldOrders::Failed(error) => format!("failed ({:?})", error.kind),
        SyncHeldOrders::Ended(error) => format!("failed ({:?}), nothing after it is tried", error.kind),
        SyncHeldOrders::NotTried => "not read, the operation ended".into(),
        SyncHeldOrders::Skipped => "not read, the user skipped the TAN".into(),
    }
}

/// A list as it was read.
#[derive(Debug, PartialEq, Eq)]
struct Read<T> {
    orders: Vec<T>,
    /// The bank cut it: others are missing.
    cut_short: bool,
    /// How many of its orders can't be read.
    unreadable: u32,
}

impl<T> Read<T> {
    /// How many orders are beyond the first `most`.
    fn beyond(&self, most: usize) -> u32 {
        u32::try_from(self.orders.len().saturating_sub(most)).unwrap_or(u32::MAX)
    }

    /// The list with its first `most` orders; the others count as left out.
    fn up_to(mut self, most: usize) -> HeldListing<T> {
        let left_out = self.unreadable.saturating_add(self.beyond(most));
        self.orders.truncate(most);
        HeldListing { orders: self.orders, cut_short: self.cut_short, left_out }
    }
}

fn read_standing_orders<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
) -> Result<Read<ListedStandingOrder>, Failure> {
    let listed = login.session().run(|bank, credentials| bank.standing_orders(credentials, account));
    read(listed, standing_order)
}

fn read_scheduled_transfers<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
) -> Result<Read<ListedTransfer>, Failure> {
    let listed = login.session().run(|bank, credentials| bank.scheduled_transfers(credentials, account));
    read(listed, scheduled_transfer)
}

/// The orders the bank `listed` in the app's form (`order`), also those of an
/// incomplete list. That there are none is for the bank to say (3010, or that
/// it did what was asked): the library refuses an answer that neither lists an
/// order nor says so ([`Error::Rejected`]), as it may hide some.
fn read<V: 'static, T>(
    listed: Result<Reply<Vec<V>>, Failure>,
    order: impl Fn(&V) -> Option<T>,
) -> Result<Read<T>, Failure> {
    let (listed, missing) = match listed {
        Ok(reply) => (reply.into_value(), Missing { cut_short: false, unreadable: 0 }),
        Err(Failure::Bank(Error::Incomplete(incomplete))) => {
            let missing = Missing::of(incomplete.gaps());
            match incomplete.into_partial::<Vec<V>>() {
                Ok(partial) => (partial.into_value(), missing),
                Err(incomplete) => return Err(Failure::Bank(Error::Incomplete(incomplete))),
            }
        }
        Err(failure) => return Err(failure),
    };
    let orders: Vec<T> = listed.iter().filter_map(order).collect();
    let unreadable = u32::try_from(listed.len() - orders.len()).unwrap_or(u32::MAX);
    Ok(Read { orders, cut_short: missing.cut_short, unreadable: missing.unreadable.saturating_add(unreadable) })
}

/// What the library says is missing in a list.
#[derive(Debug, PartialEq, Eq)]
struct Missing {
    cut_short: bool,
    unreadable: u32,
}

impl Missing {
    /// Only entries that came and couldn't be read leave the list whole;
    /// anything else, also what this version doesn't know, may hide orders.
    fn of(gaps: &[Gap]) -> Self {
        let mut missing = Self { cut_short: gaps.is_empty(), unreadable: 0 };
        for gap in gaps {
            match gap {
                Gap::EntriesLeftOut { count } => missing.unreadable = missing.unreadable.saturating_add(*count),
                _ => missing.cut_short = true,
            }
        }
        missing
    }
}

/// Whether the bank lets an order be acted on, as it listed it.
fn availability(allowed: Option<bool>) -> Availability {
    match allowed {
        Some(true) => Availability::Offered,
        Some(false) => Availability::NotOffered,
        None => Availability::BankDecides,
    }
}

/// The app's form of a listed standing order; `None` if it can't be read.
fn standing_order(listed: &Listed<BankStanding>) -> Option<ListedStandingOrder> {
    let order = listed.order();
    let schedule = listed_schedule(order.schedule())?;
    let payment = held_payment(listed)?;
    let backend_ref = held_ref::of_standing_order(order);
    let named = |allowed| if backend_ref.is_some() { availability(allowed) } else { Availability::NotOffered };
    Some(ListedStandingOrder {
        payment,
        schedule: schedule.schedule,
        suspension: order.suspension().map(suspension),
        // A change names a new schedule in the app's terms: one Kontofux can
        // only approximate (31 April) can't be changed.
        change: if schedule.exact { named(order.changeable()) } else { Availability::NotOffered },
        suspend: named(order.suspendable()),
        delete: named(order.deletable()),
        backend_ref,
        extras: BankExtras::default(),
    })
}

/// The app's form of a listed suspension. Without an end where a part of it
/// can't be read: the order then counts as executed.
fn suspension(listed: &Suspension) -> ListedSuspension {
    let from = listed.from().map(mapping::date);
    let amount = listed.amount().map(mapping::money);
    let readable = from != Some(None) && amount != Some(None);
    let end = match (listed.count(), listed.until()) {
        (Some(count), None) => Some(StandingOrderSuspension::Executions(count)),
        (None, Some(until)) => mapping::date(until).map(StandingOrderSuspension::Until),
        _ => None,
    };
    ListedSuspension {
        yearly: listed.is_yearly(),
        from: from.flatten(),
        end: end.filter(|end| readable && end.is_valid()),
        amount: amount.flatten(),
    }
}

/// The app's form of a listed transfer on a later date; `None` if it can't
/// be read or names no date.
fn scheduled_transfer(listed: &Listed<PendingTransfer>) -> Option<ListedTransfer> {
    let order = listed.order();
    let execution_date = listed.execution_date().and_then(mapping::date)?;
    let payment = held_payment(listed)?;
    let backend_ref = held_ref::of_scheduled_transfer(order);
    let named = |allowed| if backend_ref.is_some() { availability(allowed) } else { Availability::NotOffered };
    Some(ListedTransfer {
        payment,
        execution_date,
        change: named(order.changeable()),
        delete: named(order.deletable()),
        backend_ref,
        extras: BankExtras::default(),
    })
}

/// What a listed order pays, as the app keeps it; `None` where the
/// library couldn't read its document.
fn held_payment<O>(listed: &Listed<O>) -> Option<HeldPayment> {
    let Some(payment) = listed.payment() else {
        if let Some(problem) = listed.problem() {
            log::info!("a listed order's document can't be read: {problem:?}");
        }
        return None;
    };
    paid(payment)
}

/// `payment` as the app keeps a held order's; `None` for an amount the app
/// can't represent exactly or that isn't positive.
fn paid(payment: &Payment) -> Option<HeldPayment> {
    let amount = mapping::money(payment.amount()).filter(|amount| amount.minor() > 0)?;
    Some(HeldPayment {
        payee_name: payment.name().to_owned(),
        payee_iban: payment.iban().as_str().to_owned(),
        payee_bic: payment.bic().map(|bic| bic.as_str().to_owned()),
        amount,
        purpose: payment.purpose().unwrap_or_default().to_owned(),
        end_to_end_reference: payment.end_to_end_id().map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use kontofux_fints_banking::Amount;
    use kontofux_model::{Currency, Date, Money};

    use super::*;

    #[test]
    fn only_entries_that_came_unreadable_leave_a_list_whole() {
        let left_out = |count| Gap::EntriesLeftOut { count };
        let whole = Missing { cut_short: false, unreadable: 3 };
        assert_eq!(Missing::of(&[left_out(1), left_out(2)]), whole);
        for other in [Gap::CutWithoutContinuation, Gap::Other, Gap::UnreadableEntries { count: 1 }] {
            assert_eq!(Missing::of(std::slice::from_ref(&other)), Missing { cut_short: true, unreadable: 0 });
            assert_eq!(Missing::of(&[left_out(3), other]), Missing { cut_short: true, unreadable: 3 });
        }
        assert!(Missing::of(&[]).cut_short, "no reason given");
    }

    #[test]
    fn what_is_beyond_the_limit_is_counted_with_the_unreadable() {
        let read = || Read { orders: vec![1, 2, 3], cut_short: false, unreadable: 2 };
        assert_eq!(read().up_to(3), HeldListing { orders: vec![1, 2, 3], cut_short: false, left_out: 2 });
        assert_eq!(read().up_to(1), HeldListing { orders: vec![1], cut_short: false, left_out: 4 });
        assert_eq!(read().up_to(0), HeldListing { orders: vec![], cut_short: false, left_out: 5 });
    }

    #[test]
    fn a_response_takes_no_more_than_its_room_and_counts_the_rest() {
        let read = |count| Read { orders: vec![(); count], cut_short: false, unreadable: 0 };
        let mut room = Room(MAX_HELD_ORDERS_TOTAL);
        let full = MAX_HELD_ORDERS_TOTAL / MAX_HELD_ORDERS;
        for _ in 1..full {
            let listing = room.take(read(MAX_HELD_ORDERS + 1));
            let limited = (MAX_HELD_ORDERS, 1, false);
            assert_eq!((listing.orders.len(), listing.left_out, listing.cut_short), limited, "the list's own limit");
        }
        let mut take = |count| {
            let listing = room.take(read(count));
            (listing.orders.len(), listing.left_out, listing.cut_short)
        };
        assert_eq!(take(MAX_HELD_ORDERS - 2), (MAX_HELD_ORDERS - 2, 0, false));
        assert_eq!(take(1), (1, 0, false));
        assert_eq!(take(5), (1, 4, true), "no fault of the list");
        assert_eq!(take(5), (0, 5, true), "not a list of none");
        assert_eq!(take(0), (0, 0, false));
    }

    #[test]
    fn a_suspension_keeps_what_the_bank_says_of_it() {
        let day = |month| Date::new(2027, month, 1).unwrap();
        let bank = |month| mapping::bank_date(day(month)).unwrap();
        let plain = ListedSuspension {
            yearly: false,
            from: None,
            end: Some(StandingOrderSuspension::Executions(3)),
            amount: None,
        };
        assert_eq!(suspension(&Suspension::times(3).unwrap()), plain);
        let paying = Suspension::up_to(bank(4)).starting(bank(2)).every_year().paying(Amount::eur("12.50").unwrap());
        assert_eq!(
            suspension(&paying),
            ListedSuspension {
                yearly: true,
                from: Some(day(2)),
                end: Some(StandingOrderSuspension::Until(day(4))),
                amount: Some(Money::from_minor(1_250, Currency::EUR)),
            }
        );
        // More than the currency's cents: not known what is paid meanwhile.
        let odd = suspension(&Suspension::times(3).unwrap().paying(Amount::eur("12.505").unwrap()));
        assert_eq!((odd.end, odd.amount), (None, None));
    }
}
