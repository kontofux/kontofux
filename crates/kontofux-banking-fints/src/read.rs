/* read.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Balances and transactions of a login's accounts, and their depots'
//! holdings and movements, in one dialog (docs/architecture.md, "Sync and
//! duplicate detection").
//!
//! Each account gets its own outcome: the bank may refuse one account and
//! serve the others. A failure that ends the dialog (a refused PIN, a lost
//! connection, a cancelled challenge) ends the operation: the accounts not
//! read yet get that failure, the ones read keep their data.
//!
//! Transactions are read for the requested range as far as the bank keeps
//! them (the range read goes back with them), and only what the bank
//! offers is asked for. A result that isn't all the bank holds (entries the
//! library couldn't read, an answer cut short) is reported with what was
//! read and marked incomplete, never as complete. The same holds for a
//! depot's holdings and movements, which a response carries up to the
//! protocol's limits over all its accounts: what goes beyond is left out,
//! counted and marked incomplete.
//!
//! Pending transactions a bank names only in a list of its own (`HKVMK`) come
//! along with the booked ones where the bank gives that list without a TAN.
//! Whatever becomes of it is said beside them ([`PendingReport`]) and never
//! fails the account ([`LoginOperation::list_failed`]).
//!
//! The lists of the orders the bank holds come after all of that
//! ([`listed::Along`]), then where instant transfers sent before stand
//! ([`instant::fetch_with_sync`]). What may ask for a TAN comes last: the lists
//! the user wants also with one, and electronic statements
//! ([`documents::fetch_with_sync`]). Each account's turn is reported ([`Progress`]), so the app can name what it is waiting for.
//!
//! Only counts are logged, never what a depot holds or a transaction says.
//! One line per account says how many entries the bank sent, whether it sent a
//! document of pending ones at all, and what became of its own list of them
//! (`ReadCounts`): the answer to "my bank's app shows pending transactions,
//! Kontofux doesn't". Another one names some orders the bank offers for the
//! account ([`services::noted_orders`]; docs/development.md, "Logging").

use std::collections::BTreeSet;
use std::fmt;

use kontofux_banking::types::{
    AccountData, AccountFetch, AccountFetchResult, ConnectionRef, DateRange, FetchRequest, FetchedData,
};
use kontofux_banking::validate::{MAX_DEPOT_MOVEMENTS, MAX_DEPOT_POSITIONS, MAX_POSITIONS_TOTAL};
use kontofux_banking::{BankError, Event, Operation, Progress};
use kontofux_fints_banking::ops::Balances;
use kontofux_fints_banking::{Account, DialogFate, Error, PendingList, Period, Transactions};
use kontofux_fints_formats::Format;
use kontofux_model::{BookingStatus, PendingListFailure, PendingReport};

use crate::access::Connector;
use crate::challenge::Failure;
use crate::login::LoginOperation;
use crate::mapping::securities::{self, FaceCurrencies};
use crate::mapping::transactions::Mapped;
use crate::mapping::{self, app_balance, bank_date, Budget};
use crate::orders::instant;
use crate::store::Checkpoints;
use crate::{documents, listed, services};

/// Fetches what `fetch` asks for: first one result per requested account in
/// its order, then the lists of held orders, the instant transfers and the
/// statements, which can't take any of them away.
///
/// # Errors
///
/// Why the operation couldn't start: the login can't be opened or the
/// bank refused the login.
pub fn fetch_account_data<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    fetch: &FetchRequest,
) -> Result<FetchedData, BankError> {
    // Only a request that brings documents may have the app store something
    // before it ends.
    let checkpoints = if fetch.statements.is_empty() { Checkpoints::Unavailable } else { Checkpoints::Available };
    let mut login = LoginOperation::open(connector, op, connection, checkpoints)?;
    let result = fetch_in(&mut login, fetch);
    login.finish();
    result
}

fn fetch_in<C: Connector>(login: &mut LoginOperation<'_, C>, fetch: &FetchRequest) -> Result<FetchedData, BankError> {
    if fetch.accounts.is_empty() {
        let statements = documents::fetch_alone_with_sync(login, &fetch.statements)?;
        return Ok(FetchedData { statements, ..FetchedData::default() });
    }
    login.op().emit(Event::Progress(Progress::LoggingIn));
    let mut accounts = fetch_all(login, fetch)?;
    let (mut held_orders, mut instant_orders, mut statements) = (Vec::new(), Vec::new(), Vec::new());
    if !fetch.held_orders.is_empty() || !fetch.instant_orders.is_empty() || !fetch.statements.is_empty() {
        // All of it may wait for another sync.
        login.end_after_refused_tan();
        // Listed already for the account data.
        let known = login.accounts()?;
        let mut lists = listed::Along::new(&fetch.held_orders);
        lists.read(login, &known, false);
        instant_orders = instant::fetch_with_sync(login, &known, &fetch.instant_orders);
        lists.read(login, &known, true);
        held_orders = lists.into_results();
        if !fetch.statements.is_empty() {
            statements = documents::fetch_with_sync(login, &known, &fetch.statements);
        }
    }
    if login.login_refused_after_list() {
        note_refused_login(&mut accounts);
    }
    Ok(FetchedData { accounts, held_orders, instant_orders, statements })
}

/// Notes at the account whose list of pending transactions cost the dialog that
/// the bank then refused the login.
fn note_refused_login(accounts: &mut [AccountFetchResult]) {
    let failures =
        accounts.iter_mut().filter_map(|account| account.outcome.as_mut().ok()?.pending_list_failure.as_mut());
    // Refused for the account alone, the list cost no dialog.
    for failure in failures.filter(|failure| **failure != PendingListFailure::Refused) {
        *failure = PendingListFailure::LoginRefused;
    }
}

fn fetch_all<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    fetch: &FetchRequest,
) -> Result<Vec<AccountFetchResult>, BankError> {
    let mut budget = DepotBudget { positions: MAX_POSITIONS_TOTAL, movements: MAX_DEPOT_MOVEMENTS };
    let mut extras = Budget::default();
    let outcomes = login.per_account(
        &fetch.accounts,
        |wanted| &wanted.account,
        |login, index, wanted, account| {
            login.op().emit(Event::Progress(Progress::AccountData { account: index }));
            fetch_account(login, index, account, wanted, fetch.movements_without_tan, &mut budget, &mut extras)
        },
    )?;
    extras.log_left_out();
    Ok(fetch
        .accounts
        .iter()
        .zip(outcomes)
        .map(|(wanted, outcome)| AccountFetchResult { account: wanted.account.clone(), outcome })
        .collect())
}

/// How many depot positions and movements the response may still carry
/// (the protocol's limits over all its accounts).
struct DepotBudget {
    positions: usize,
    movements: usize,
}

/// The balances, transactions, holdings and movements of `account` (the
/// `index`th of the request) that `wanted` asks for and the bank offers; movements that need a TAN not if
/// only those `movements_without_tan` are wanted.
fn fetch_account<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    index: u32,
    account: &Account,
    wanted: &AccountFetch,
    movements_without_tan: bool,
    budget: &mut DepotBudget,
    extras: &mut Budget,
) -> Result<AccountData, Failure> {
    let offered = services::of_account(&login.bank.capabilities(), account);
    log::info!(
        "account {} of the synchronization: orders of the bank: {}",
        index.saturating_add(1),
        services::noted_orders(&login.bank.capabilities(), account)
    );
    let mut data = AccountData::default();
    if wanted.balances && offered.balance.is_usable() {
        let balances = login.session().run(|bank, credentials| bank.balance(credentials, account));
        match balances {
            Ok(reply) => add_balances(&mut data, reply.value(), account, extras),
            Err(Failure::Bank(Error::NotOffered(_))) => {}
            Err(failure) => return Err(failure),
        }
    }
    if let Some(range) = wanted.transactions.filter(|_| offered.transactions.is_usable()) {
        add_transactions(login, index, account, (range, wanted.pending_list), &mut data, extras)?;
        if wanted.holdings || wanted.depot_movements.is_some() {
            login.resume_dialog()?;
        }
    }
    if wanted.holdings && offered.holdings.is_usable() {
        add_holdings(login, account, &mut data, budget, extras)?;
    }
    if let Some(range) = wanted.depot_movements.filter(|_| offered.depot_movements.is_usable()) {
        data.movements_need_tan = services::movements_need_tan(&login.bank.capabilities());
        if data.movements_need_tan && movements_without_tan {
            log::info!("left out a depot's movements: the bank asks for a TAN for them");
        } else {
            add_depot_movements(login, account, range, &mut data, budget, extras)?;
        }
    }
    Ok(data)
}

/// The statement of holdings of the depot `account`, as far as `budget`
/// allows. A bank that doesn't offer it gives none; an incomplete one is
/// kept with what was read.
fn add_holdings<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
    data: &mut AccountData,
    budget: &mut DepotBudget,
    extras: &mut Budget,
) -> Result<(), Failure> {
    let Some((read, incomplete)) =
        partial(login.session().run(|bank, credentials| bank.holdings(credentials, account)))?
    else {
        return Ok(());
    };
    let holdings = securities::holdings(&read, budget.positions.min(MAX_DEPOT_POSITIONS), incomplete, extras);
    budget.positions -= holdings.positions.len();
    log::info!(
        "read {} positions of a depot ({} left out{})",
        holdings.positions.len(),
        holdings.skipped,
        if holdings.incomplete { ", incomplete" } else { "" }
    );
    data.holdings = Some(holdings);
    Ok(())
}

/// The movements of the depot `account` in `range`, as far as `budget`
/// allows; nominal amounts in the currencies of the holdings read before
/// (if any). A bank that doesn't offer them gives none; an incomplete
/// answer is kept with what was read.
fn add_depot_movements<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    account: &Account,
    range: DateRange,
    data: &mut AccountData,
    budget: &mut DepotBudget,
    extras: &mut Budget,
) -> Result<(), Failure> {
    let Some(period) = period(range) else {
        return Ok(());
    };
    let Some((read, incomplete)) =
        partial(login.session().run(|bank, credentials| bank.depot_transactions(credentials, account, period)))?
    else {
        return Ok(());
    };
    let faces = data.holdings.as_ref().map(FaceCurrencies::of).unwrap_or_default();
    let movements = securities::movements(&read, range, &faces, budget.movements, incomplete, extras);
    budget.movements -= movements.entries.len();
    log::info!(
        "read {} movements of a depot from {} ({} left out{})",
        movements.entries.len(),
        movements.read_range.from,
        movements.skipped,
        if movements.incomplete { ", incomplete" } else { "" }
    );
    data.depot_movements = Some(movements);
    Ok(())
}

/// The value of a depot request, and whether it is incomplete: an
/// incomplete answer's part read; `None` where the bank doesn't offer the
/// request.
fn partial<V: 'static>(
    result: Result<kontofux_fints_banking::Reply<V>, Failure>,
) -> Result<Option<(V, bool)>, Failure> {
    match result {
        Ok(reply) => Ok(Some((reply.into_value(), false))),
        Err(Failure::Bank(Error::NotOffered(_))) => Ok(None),
        Err(Failure::Bank(Error::Incomplete(incomplete))) => match incomplete.into_partial::<V>() {
            Ok(partial) => {
                log::warn!("the bank's depot data are incomplete; the part read is kept");
                Ok(Some((partial.into_value(), true)))
            }
            Err(incomplete) => Err(Failure::Bank(Error::Incomplete(incomplete))),
        },
        Err(failure) => Err(failure),
    }
}

/// The booked balance and the amount available, as of the booked
/// balance's date, and what else the bank says about the `account`.
fn add_balances(data: &mut AccountData, balances: &Balances, account: &Account, extras: &mut Budget) {
    data.balance_details = mapping::balance_details(balances, account);
    extras.bound(&mut data.balance_details);
    let booked = balances.booked();
    let date = mapping::date(booked.date());
    data.booked_balance = app_balance(booked.amount(), date);
    data.available_balance = balances.available().and_then(|amount| app_balance(amount, date));
}

/// The transactions of `account` (the `index`th of the request) in
/// `range`: as far as the bank keeps them, and marked incomplete if they
/// aren't all it holds. A bank that doesn't offer them for the account
/// gives none. Pending ones come from its own list where the answer names none,
/// if `wants_list`.
fn add_transactions<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    index: u32,
    account: &Account,
    (range, wants_list): (DateRange, bool),
    data: &mut AccountData,
    extras: &mut Budget,
) -> Result<(), Failure> {
    let Some(period) = period(range) else {
        return Ok(());
    };
    let lists = wants_list && login.asks_for_lists();
    let (read, incomplete) = match login.session().run(|bank, credentials| match lists {
        true => bank.transactions_with_pending(credentials, account, period),
        false => bank.transactions(credentials, account, period),
    }) {
        Ok(reply) => (reply.into_value(), false),
        Err(Failure::Bank(Error::NotOffered(_))) => return Ok(()),
        Err(Failure::Bank(Error::Incomplete(incomplete))) => match incomplete.into_partial::<Transactions>() {
            Ok(partial) => {
                log::warn!("the bank's transactions are incomplete; the part read is kept");
                (partial.into_value(), true)
            }
            Err(incomplete) => return Err(Failure::Bank(Error::Incomplete(incomplete))),
        },
        Err(failure) => return Err(failure),
    };
    data.pending_list_failure = match read.pending_list() {
        PendingList::Failed(failure) => login.list_failed(failure, came_as_list(&read)),
        // Refused, and the empty document beside it counts instead.
        PendingList::InStatement => read.pending_feedback().errors().next().map(|_| PendingListFailure::Refused),
        _ => None,
    };
    let mapped = mapping::transactions::transactions(&read, extras);
    log::info!(
        "account {} of the synchronization: {}",
        index.saturating_add(1),
        ReadCounts::of(&read, &mapped, wants_list)
    );
    data.skipped_entries = data.skipped_entries.saturating_add(mapped.skipped);
    data.transactions = Some(mapped.entries);
    data.statements = mapped.statements;
    data.read_range = Some(read_range(&read.period(), range));
    data.incomplete = incomplete;
    data.pending = pending_report(&read);
    Ok(())
}

/// What `read` says about the account's pending transactions: that those in it
/// are all there are only where the library says so
/// ([`Transactions::pending_is_complete`]), or where the bank has no list of
/// its own.
fn pending_report(read: &Transactions) -> PendingReport {
    match read.pending_list() {
        PendingList::Listed if read.pending_is_complete() => PendingReport::Listed,
        // Named by the answer with the booked ones, or nothing else to ask.
        PendingList::InStatement | PendingList::NotOffered => PendingReport::WithBooked,
        PendingList::TanRequired => PendingReport::NeedsTan,
        // Not for this account, failed, with gaps, for a past period, or not
        // asked for because one failed before; and whatever a later library
        // version adds.
        _ => PendingReport::Unknown,
    }
}

/// What the bank sent of an account's transactions, in numbers, for the log:
/// nothing in it says whose account it is or what was paid.
#[derive(Debug, PartialEq, Eq)]
struct ReadCounts {
    booked: usize,
    /// Announced, not booked: also those dated in the future.
    pending: usize,
    /// For information only: no transactions.
    information: usize,
    /// Unreadable, or not representable.
    skipped: u32,
    /// Of the booked transactions; `None` if the bank sent none.
    format: Option<Format>,
    document: PendingDocument,
    /// What became of the bank's own list of pending transactions.
    list: String,
}

/// The document(s) of pending transactions beside the booked ones.
#[derive(Debug, PartialEq, Eq)]
enum PendingDocument {
    NotSent,
    /// How many entries it held, whatever became of them.
    Sent(usize),
    /// The bank's list came, which it is only asked for where there was none or
    /// it named none.
    NamedNone,
}

impl ReadCounts {
    fn of(read: &Transactions, mapped: &Mapped, wants_list: bool) -> Self {
        let booked = mapped.entries.iter().filter(|entry| entry.status == BookingStatus::Booked).count();
        let documents = read.pending_statements();
        let entries = documents.iter().map(|document| document.entries().len() + document.unreadable().len());
        let document = match read.pending_list() {
            PendingList::Listed => PendingDocument::NamedNone,
            PendingList::Incomplete { .. } if came_as_list(read) => PendingDocument::NamedNone,
            _ if documents.is_empty() => PendingDocument::NotSent,
            _ => PendingDocument::Sent(entries.sum()),
        };
        Self {
            booked,
            pending: mapped.entries.len() - booked,
            information: read.information().count(),
            skipped: mapped.skipped,
            format: read.format(),
            document,
            list: list_text(read, wants_list),
        }
    }
}

/// Whether the bank answered the request for its own list: only then are there
/// return codes on it.
fn came_as_list(read: &Transactions) -> bool {
    read.pending_feedback().iter().next().is_some()
}

/// What became of the bank's own list of pending transactions, with its return
/// codes: never its words, which can name an account. The app may not have
/// wanted it (`wants_list`).
fn list_text(read: &Transactions, wants_list: bool) -> String {
    let count = read.pending_entries().count();
    let mut text = match read.pending_list() {
        PendingList::NotRequested | PendingList::InStatement if count == 0 && !wants_list => {
            "not asked for, the bank refused it or ended the dialog over it lately".into()
        }
        PendingList::Listed => format!("listed {count}"),
        PendingList::Incomplete { .. } if came_as_list(read) => format!("listed {count}, incomplete"),
        PendingList::Incomplete { .. } => "not asked for, the document has gaps".into(),
        PendingList::InStatement if count > 0 => "not asked for, the bank named them with the booked ones".into(),
        PendingList::InStatement => "not given, the empty document counts".into(),
        PendingList::NotOffered => "not offered".into(),
        PendingList::NotPermitted => "not permitted for this account".into(),
        PendingList::TanRequired => "needs a TAN, left out".into(),
        PendingList::NotRequested => "not asked for after one that ended the dialog".into(),
        PendingList::Failed(failure) => match failure.dialog() {
            DialogFate::Alive => "failed".into(),
            DialogFate::Closed => "failed, dialog ended".into(),
            DialogFate::Unknown => "failed, connection lost".into(),
        },
        _ => "unknown".to_owned(),
    };
    let codes: BTreeSet<String> = read.pending_feedback().iter().map(|item| item.code().to_string()).collect();
    if !codes.is_empty() {
        let codes: Vec<String> = codes.into_iter().collect();
        text.push_str(&format!(" (codes {})", codes.join(" ")));
    }
    text
}

impl fmt::Display for ReadCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { booked, pending, information, skipped, .. } = self;
        write!(f, "read {booked} booked and {pending} pending transactions")?;
        write!(f, " ({information} entries for information only, {skipped} left out), format ")?;
        match self.format {
            Some(Format::Mt940) => f.write_str("MT940")?,
            Some(Format::Iso20022(schema)) => write!(f, "{schema}")?,
            Some(_) => f.write_str("another")?,
            None => f.write_str("none")?,
        }
        f.write_str("; document of pending transactions: ")?;
        match self.document {
            PendingDocument::NotSent => f.write_str("none sent")?,
            PendingDocument::Sent(0) => f.write_str("sent, but empty")?,
            PendingDocument::Sent(entries) => write!(f, "sent, {entries} entries")?,
            PendingDocument::NamedNone => f.write_str("none sent, or empty")?,
        }
        write!(f, "; the bank's own list of them (HKVMK): {}", self.list)
    }
}

/// The library's period for `range`; `None` for dates FinTS can't name.
fn period(range: DateRange) -> Option<Period> {
    let from = bank_date(range.from)?;
    match range.to {
        Some(to) => Some(Period::between(from, bank_date(to)?)),
        None => Some(Period::since(from)),
    }
}

/// The range the bank's answer covers, within the requested `range`: the
/// library starts later where the bank keeps transactions for a shorter
/// time, and leaves the end open (the bank's today).
fn read_range(period: &Period, range: DateRange) -> DateRange {
    let from = period.from().and_then(mapping::date).map_or(range.from, |from| from.max(range.from));
    let to = period.to().and_then(mapping::date).map(|to| range.to.map_or(to, |end| to.min(end)));
    DateRange { from, to: to.filter(|to| *to >= from) }
}

#[cfg(test)]
mod tests {
    use kontofux_model::Date;

    use super::*;

    fn day(month: u32, day: u32) -> Date {
        Date::new(2026, month, day).unwrap()
    }

    fn bank(month: u32, day: u32) -> kontofux_fints_banking::Date {
        bank_date(self::day(month, day)).unwrap()
    }

    #[test]
    fn the_range_read_lies_within_the_one_asked_for() {
        let asked = DateRange { from: day(1, 1), to: Some(day(5, 20)) };
        let shortened = read_range(&Period::since(bank(3, 1)), asked);
        assert_eq!(shortened, DateRange { from: day(3, 1), to: None });
        assert!(shortened.lies_within(&asked));
        let closed = read_range(&Period::between(bank(1, 1), bank(5, 19)), asked);
        assert_eq!(closed, DateRange { from: day(1, 1), to: Some(day(5, 19)) });
        let beyond = read_range(&Period::between(bank(1, 1), bank(6, 1)), asked);
        assert_eq!(beyond.to, Some(day(5, 20)), "never beyond the end asked for");
        assert_eq!(read_range(&Period::all(), asked), DateRange { from: day(1, 1), to: None });
    }

    #[test]
    fn a_range_becomes_the_librarys_period() {
        assert_eq!(period(DateRange { from: day(1, 1), to: None }), Some(Period::since(bank(1, 1))));
        let closed = period(DateRange { from: day(1, 1), to: Some(day(5, 20)) });
        assert_eq!(closed, Some(Period::between(bank(1, 1), bank(5, 20))));
    }
}
