/* transaction_rows.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The data behind the Transactions tab's list, free of GTK so it can be
// tested: one flat sequence of rows (a heading per month, a heading per
// day, then that day's transactions), the search and filters, and which
// rows they show. `crate::row_list` keeps them and works out what changes
// on screen.
//
// Rows are light: a transaction row shares the stored transaction (an
// `Arc`, see `kontofux_core::Transactions`) and adds only the labels the
// analysis gives it; the details of an expanded row are looked up in the
// database by id. Unchanged transactions keep their row (`build_rows`
// reuses it: the database changes a transaction by replacing its `Arc`,
// so a row whose `Arc` is still the stored one still shows it).

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use crate::i18n::{gettext, pgettext};
use kontofux_core::extras::keys;
use kontofux_core::reports::{Analysis, AssignmentSource, Transfer, TransferCounterpart, TransferFound, TransferMark};
use kontofux_core::{BookingStatus, Category, Database, Date, Money, NumberFormat, Settings, Transaction};

use crate::purpose_text::purpose_summary;
use crate::report_text::{transfer_found_text, transfer_text, SeriesMembership};
use crate::search_text::{fold, transaction_text, SharedName};

/// A fast hasher for the list's own keys: transaction ids, dates and
/// months. They are Kontofux's own numbers, never chosen by someone who
/// could make them collide on purpose, so the list needs none of the
/// standard hasher's protection against that, and hashing them is most of
/// the cost of a pass over a long list (a multiply per value, as in
/// rustc's FxHash).
#[derive(Debug, Default, Clone, Copy)]
pub struct IdHasher(u64);

impl IdHasher {
    fn add(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.add(u64::from(byte));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_i32(&mut self, value: i32) {
        self.add(u64::from(value.cast_unsigned()));
    }

    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// A map keyed by ids, dates or months, hashed with [`IdHasher`].
pub(crate) type IdMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;
/// A set of ids, dates or months, hashed with [`IdHasher`].
pub(crate) type IdSet<K> = HashSet<K, BuildHasherDefault<IdHasher>>;

/// A month as (year, month).
pub type MonthKey = (i32, u32);

pub(crate) fn month_of(date: Date) -> MonthKey {
    (date.year(), date.month())
}

/// Why a transaction has its category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategorySource {
    /// The user chose it.
    Manual,
    /// A built-in rule, or the text of a securities trade.
    Automatic,
    /// One of the user's rules.
    Rule,
    /// Money moved between the user's own accounts.
    OwnTransfer,
}

/// The category a transaction counts under, as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryLabel {
    /// The full name, e.g. "Groceries › Supermarket" (shared by every row
    /// of the category).
    pub name: Rc<SharedName>,
    pub source: CategorySource,
}

/// The category `tx` counts under: the user's choice as stored now, else
/// what `analysis` found. An analysis older than the database is used only
/// for automatic categories (a choice the user since cleared shows as
/// none until the next analysis).
pub(crate) fn effective_category(
    tx: &Transaction,
    names: &HashMap<u64, Rc<SharedName>>,
    analysis: Option<&Analysis>,
) -> Option<CategoryLabel> {
    if let Some(name) = tx.category_id.and_then(|id| names.get(&id)) {
        return Some(CategoryLabel { name: Rc::clone(name), source: CategorySource::Manual });
    }
    let assignment = analysis?.assignment(tx.id)?;
    let source = match assignment.source {
        AssignmentSource::Builtin(_) | AssignmentSource::SecuritiesTrade => CategorySource::Automatic,
        AssignmentSource::Rule(_) => CategorySource::Rule,
        AssignmentSource::OwnTransfer => CategorySource::OwnTransfer,
        AssignmentSource::Manual { .. } | AssignmentSource::Uncategorised => return None,
    };
    let name = names.get(&assignment.category_id?)?;
    Some(CategoryLabel { name: Rc::clone(name), source })
}

/// Every category's full name by id, to share among rows.
pub(crate) fn shared_names(categories: &[Category]) -> HashMap<u64, Rc<SharedName>> {
    crate::categories::full_names(categories)
        .into_iter()
        .map(|(id, name)| (id, Rc::new(SharedName::new(&name))))
        .collect()
}

/// The names rows show, shared among them: categories' full names, and the
/// user's accounts (in Kontofux and outside it) for transfers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RowNames {
    pub(crate) categories: HashMap<u64, Rc<SharedName>>,
    pub(crate) accounts: HashMap<TransferCounterpart, Rc<SharedName>>,
    /// The database has a securities account.
    pub has_depots: bool,
}

impl RowNames {
    pub fn of(database: &Database) -> Self {
        RowNames {
            categories: shared_names(database.categories()),
            accounts: crate::report_text::account_names(database)
                .into_iter()
                .map(|(account, name)| (account, Rc::new(SharedName::new(&name))))
                .collect(),
            has_depots: Self::has_depots(database),
        }
    }

    /// Whether `database` has a securities account.
    pub fn has_depots(database: &Database) -> bool {
        database
            .account_groups
            .iter()
            .flat_map(|group| &group.accounts)
            .any(|account| account.account_type == kontofux_core::AccountType::Depot)
    }

    /// Names of `categories` only (no accounts).
    #[cfg(test)]
    pub(crate) fn of_categories(categories: &[Category]) -> Self {
        RowNames { categories: shared_names(categories), accounts: HashMap::new(), has_depots: false }
    }
}

/// A transfer between the user's accounts, as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferLabel {
    /// The other account's name; `None` when it isn't known.
    pub account: Option<Rc<SharedName>>,
    /// Money came in from the other account.
    pub incoming: bool,
    pub found: TransferFound,
}

/// Whether `tx` moved money between the user's accounts, as `analysis`
/// found (with the user's mark as stored now, so a mark shows before the
/// analysis catches up).
pub fn transfer_of(tx: &Transaction, analysis: Option<&Analysis>) -> Option<Transfer> {
    let found = analysis.and_then(|analysis| analysis.assignment(tx.id)).and_then(|a| a.transfer);
    match (tx.transfer, found) {
        (Some(TransferMark::NotTransfer), _) => None,
        (Some(TransferMark::Transfer), found) => Some(Transfer {
            counterpart: found.map_or(TransferCounterpart::Unknown, |t| t.counterpart),
            found: TransferFound::Marked,
        }),
        // A mark cleared since the analysis was made: detection decides
        // with the next one.
        (None, found) => found.filter(|transfer| transfer.found != TransferFound::Marked),
    }
}

/// [`transfer_of`] as the list shows it.
pub(crate) fn transfer_label(tx: &Transaction, names: &RowNames, analysis: Option<&Analysis>) -> Option<TransferLabel> {
    let Transfer { counterpart, found } = transfer_of(tx, analysis)?;
    Some(TransferLabel { account: names.accounts.get(&counterpart).cloned(), incoming: tx.amount.minor() > 0, found })
}

/// What a transaction row shows besides the transaction itself: what the
/// analysis (and the names of categories and accounts) make of it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RowLabels {
    pub category: Option<CategoryLabel>,
    /// It moved money between the user's accounts.
    pub transfer: Option<TransferLabel>,
    /// The recurring payment it belongs to (in its details).
    pub recurring: Option<SeriesMembership>,
    /// The recurring payment it may belong to, by name: the details ask.
    pub suggested: Option<String>,
}

impl RowLabels {
    /// The labels of `tx` as stored now, with what `analysis` found.
    pub(crate) fn of(tx: &Transaction, names: &RowNames, analysis: Option<&Analysis>) -> Self {
        RowLabels {
            category: effective_category(tx, &names.categories, analysis),
            transfer: transfer_label(tx, names, analysis),
            recurring: analysis.and_then(|analysis| analysis.series_of_transaction(tx.id)).map(SeriesMembership::of),
            suggested: analysis.and_then(|analysis| analysis.suggested_for(tx.id)).map(|series| series.name.clone()),
        }
    }
}

/// What the list shows of one transaction.
#[derive(Debug)]
pub struct TransactionRow {
    pub id: u64,
    /// The booking date (also in `tx`; here for ordering without
    /// following the pointer).
    pub(crate) date: Date,
    /// The transaction as stored when the row was made: shared with the
    /// database, never copied. The database replaces the `Arc` of a
    /// transaction it changes (the row's clone keeps it from changing in
    /// place), so `Arc::ptr_eq` with the stored one says it is unchanged.
    pub tx: Arc<Transaction>,
    pub labels: RowLabels,
    /// The purpose as the row shows it (`purpose_summary`), made the first
    /// time the row is shown or searched.
    summary: OnceCell<String>,
    /// What the row's widgets show, made the first time it is shown in a
    /// number format (see [`TransactionRow::texts`]).
    texts: RefCell<Option<(NumberFormat, Rc<RowTexts>)>>,
    /// The text the search looks in (`search_text::transaction_text`):
    /// built on a worker while the search bar is open (see
    /// `crate::search_warmup`), else when a search needs it; forgotten when
    /// the search closes.
    search_text: RefCell<Option<Arc<str>>>,
}

/// The texts of a transaction row's widgets besides its counterparty and
/// purpose: made once per row, not each time the list view binds it to a
/// widget while scrolling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowTexts {
    /// "-12,34 €".
    pub amount: String,
    pub category: Option<CategoryText>,
    /// "Pending" or "Future"; `None` for a booked one.
    pub provisional: Option<String>,
    /// "Possible duplicate" for an imported entry that may be a booking
    /// the account has from another source (`keys::POSSIBLE_DUPLICATE`):
    /// the row's subtitle starts with it, where nothing cuts it off (the
    /// small text below the amount has the amount's width).
    pub possible_duplicate: Option<String>,
    /// The row's states for screen readers ("Unreviewed, Pending").
    pub states: String,
    /// The accessible label of its check box ("Select “REWE”").
    pub select: String,
}

impl RowTexts {
    pub(crate) fn of(tx: &Transaction, labels: &RowLabels, settings: Settings) -> Self {
        let provisional = provisional_label(tx.status);
        let possible_duplicate = tx.extras.has(keys::POSSIBLE_DUPLICATE).then(possible_duplicate_label);
        let mut states = state_list(tx.checkmark, tx.status);
        states.extend(possible_duplicate.clone());
        RowTexts {
            amount: amount_text(tx.amount, settings),
            category: CategoryText::of(labels),
            possible_duplicate,
            provisional,
            states: join_states(states),
            // Translators: the check box selecting a transaction, e.g.
            // "Select “REWE Markt”".
            select: gettext("Select “{name}”").replace("{name}", row_title(tx)),
        }
    }
}

/// What a transaction's row is called: the counterparty, or where the bank
/// names none (a batch, a fee) what it calls the booking.
pub fn row_title(tx: &Transaction) -> &str {
    if tx.counterparty.trim().is_empty() {
        tx.booking_text.as_deref().unwrap_or_default()
    } else {
        &tx.counterparty
    }
}

/// An amount as the list shows it: "-1.234,56 €".
pub(crate) fn amount_text(amount: Money, settings: Settings) -> String {
    format!("{} {}", settings.format_money(amount), crate::i18n::currency_symbol(amount.currency().as_str()))
}

/// What a row's category column says: the category, or for a transfer
/// between the user's accounts its other account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryText {
    /// "Groceries › Supermarket", or "To “Tagesgeld”".
    pub text: String,
    /// Why it applies; `None` for a category the user chose.
    pub reason: Option<String>,
    pub is_transfer: bool,
}

impl CategoryText {
    /// `None` for a transaction without a category.
    pub(crate) fn of(labels: &RowLabels) -> Option<Self> {
        if let Some(transfer) = &labels.transfer {
            return Some(CategoryText {
                text: transfer_text(transfer.account.as_deref().map(SharedName::shown), transfer.incoming),
                reason: Some(transfer_found_text(transfer.found)),
                is_transfer: true,
            });
        }
        let category = labels.category.as_ref()?;
        Some(CategoryText {
            text: category.name.shown().to_owned(),
            reason: source_text(category.source),
            is_transfer: false,
        })
    }

    /// The tooltip of the text, with the whole text if the column cuts it
    /// off (`cut`).
    pub fn tooltip(&self, cut: bool) -> Option<String> {
        match (&self.reason, cut) {
            (Some(reason), true) => Some(format!("{}\n{reason}", self.text)),
            (Some(reason), false) => Some(reason.clone()),
            (None, true) => Some(self.text.clone()),
            (None, false) => None,
        }
    }
}

/// Why a category applies, in words; `None` for the user's own choice.
pub fn source_text(source: CategorySource) -> Option<String> {
    match source {
        CategorySource::Manual => None,
        CategorySource::Automatic => Some(gettext("Categorised automatically")),
        CategorySource::Rule => Some(gettext("Categorised by your rule")),
        CategorySource::OwnTransfer => Some(gettext("A transfer between your accounts")),
    }
}

/// What a transaction row says beyond its texts, for screen readers (the
/// dot and the stripes are only seen).
pub fn row_states(reviewed: bool, status: BookingStatus) -> String {
    join_states(state_list(reviewed, status))
}

fn state_list(reviewed: bool, status: BookingStatus) -> Vec<String> {
    let mut states = Vec::new();
    if !reviewed {
        states.push(gettext("Unreviewed"));
    }
    states.extend(provisional_label(status));
    states
}

fn join_states(states: Vec<String>) -> String {
    // Translators: separates states of a transaction, e.g. "Unreviewed,
    // Pending".
    states.join(&gettext(", "))
}

/// What a row says about an imported entry that may be a booking its
/// account has from another source, until the user confirms or changes it.
pub fn possible_duplicate_label() -> String {
    gettext("Possible duplicate")
}

/// The subtitle of a row: its purpose `summary`, after the mark of a
/// possible duplicate if it has one.
pub fn row_subtitle(texts: &RowTexts, summary: &str) -> String {
    match &texts.possible_duplicate {
        // Translators: a mark of a transaction, then its purpose.
        Some(mark) if !summary.is_empty() => {
            gettext("{mark} · {purpose}").replace("{mark}", mark).replace("{purpose}", summary)
        }
        Some(mark) => mark.clone(),
        None => summary.to_owned(),
    }
}

/// What a row says about an entry the bank hasn't booked yet; `None` for a
/// booked one.
pub fn provisional_label(status: BookingStatus) -> Option<String> {
    match status {
        BookingStatus::Booked => None,
        BookingStatus::Pending => Some(gettext("Pending")),
        // Translators: a transaction the bank has on its books for a later
        // date (not booked yet), shown like "Pending".
        BookingStatus::Future => Some(pgettext("transaction status", "Future")),
    }
}

impl PartialEq for TransactionRow {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.tx, &other.tx) && self.labels == other.labels
    }
}

impl TransactionRow {
    pub fn new(tx: &Arc<Transaction>, labels: RowLabels) -> Self {
        TransactionRow {
            id: tx.id,
            date: tx.booking_date,
            tx: Arc::clone(tx),
            labels,
            summary: OnceCell::new(),
            texts: RefCell::default(),
            search_text: RefCell::new(None),
        }
    }

    /// The purpose as the row shows it: at most two lines' worth of the
    /// bank's lines as one paragraph (see `purpose_text`), of the purpose
    /// the details show (`Transaction::whole_purpose`).
    pub fn summary(&self) -> &str {
        self.summary.get_or_init(|| purpose_summary(self.tx.whole_purpose()))
    }

    /// The texts of the row's widgets in `settings`' number format, made
    /// once (again only if the number format changes).
    pub fn texts(&self, settings: Settings) -> Rc<RowTexts> {
        let format = settings.number_format();
        if let Some((made_in, texts)) = &*self.texts.borrow() {
            if *made_in == format {
                return Rc::clone(texts);
            }
        }
        let texts = Rc::new(RowTexts::of(&self.tx, &self.labels, settings));
        self.texts.replace(Some((format, Rc::clone(&texts))));
        texts
    }

    /// Whether this row still shows `tx` as it is now, with `labels`.
    pub(crate) fn shows(&self, tx: &Arc<Transaction>, labels: &RowLabels) -> bool {
        Arc::ptr_eq(&self.tx, tx) && self.labels == *labels
    }

    pub fn reviewed(&self) -> bool {
        self.tx.checkmark
    }

    /// Whether the search finds `needle` (folded, see
    /// `search_text::fold`) in the transaction or in the name of its
    /// category or transfer account. Builds the transaction's text if it
    /// isn't there yet.
    fn contains(&self, needle: &str) -> bool {
        let in_text = self.search_text.borrow_mut().get_or_insert_with(|| transaction_text(&self.tx)).contains(needle);
        in_text
            || self.labels.category.as_ref().is_some_and(|category| category.name.contains(needle))
            || self
                .labels
                .transfer
                .as_ref()
                .and_then(|transfer| transfer.account.as_ref())
                .is_some_and(|name| name.contains(needle))
    }

    /// Whether the transaction's search text is built.
    pub(crate) fn has_search_text(&self) -> bool {
        self.search_text.borrow().is_some()
    }

    /// Takes `text` (built elsewhere from this row's transaction) as the
    /// search text, unless the row has one.
    pub fn set_search_text(&self, text: Arc<str>) {
        self.search_text.borrow_mut().get_or_insert(text);
    }

    /// Frees the search text.
    pub(crate) fn forget_search_text(&self) {
        self.search_text.take();
    }
}

/// One row of the list.
#[derive(Debug, Clone)]
pub enum Row {
    Month(MonthKey),
    Day(Date),
    Transaction(Rc<TransactionRow>),
}

impl PartialEq for Row {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Row::Month(a), Row::Month(b)) => a == b,
            (Row::Day(a), Row::Day(b)) => a == b,
            (Row::Transaction(a), Row::Transaction(b)) => Rc::ptr_eq(a, b) || a == b,
            _ => false,
        }
    }
}

impl Row {
    /// The transaction row, if it is one.
    pub fn transaction(&self) -> Option<&Rc<TransactionRow>> {
        match self {
            Row::Transaction(row) => Some(row),
            Row::Month(_) | Row::Day(_) => None,
        }
    }

    /// The month the row belongs to.
    pub(crate) fn month(&self) -> MonthKey {
        match self {
            Row::Month(key) => *key,
            Row::Day(date) => month_of(*date),
            Row::Transaction(row) => month_of(row.date),
        }
    }
}

/// What a day's heading shows besides the date.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DayHeading {
    /// The balance at the end of the day, "1.234,56 €"; `None` where it
    /// isn't known (`Database::balances_per_day`).
    pub balance: Option<String>,
    /// The heading for screen readers: "15 April 2026, balance 1.234,56 €".
    pub spoken: String,
}

impl DayHeading {
    /// The heading of the day written as `date` with this `balance`: of all
    /// accounts shown, whatever a search or filter leaves of its rows.
    pub fn of(date: &str, balance: Option<Money>, settings: Settings) -> Self {
        let balance = balance.map(|balance| amount_text(balance, settings));
        let spoken = match &balance {
            // Translators: a day's heading in the transactions list, for
            // screen readers: {date} e.g. "15 April 2026", {amount} the
            // balance at the end of that day.
            Some(amount) => gettext("{date}, balance {amount}").replace("{date}", date).replace("{amount}", amount),
            None => date.to_owned(),
        };
        DayHeading { balance, spoken }
    }
}

/// In which order the list shows days and months.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    NewestFirst,
    OldestFirst,
}

/// Builds the rows for `transactions` (newest first, see
/// `Database::transactions_newest_first`) in `order`, with the categories
/// `analysis` found (see [`effective_category`]) and the recurring payments
/// they belong to. Rows in `previous` (by transaction id) that still show
/// their transaction are reused.
pub(crate) fn build_rows(
    transactions: &[&Arc<Transaction>],
    order: SortOrder,
    names: &RowNames,
    analysis: Option<&Analysis>,
    previous: &IdMap<u64, Rc<TransactionRow>>,
) -> Vec<Row> {
    let row_of = |tx: &&Arc<Transaction>| row_for(tx, names, analysis, previous.get(&tx.id));
    match order {
        SortOrder::NewestFirst => group(transactions.iter().map(row_of), transactions.len()),
        SortOrder::OldestFirst => group(transactions.iter().rev().map(row_of), transactions.len()),
    }
}

/// The row of `tx`: `previous` if it still shows it, else a new one.
pub(crate) fn row_for(
    tx: &Arc<Transaction>,
    names: &RowNames,
    analysis: Option<&Analysis>,
    previous: Option<&Rc<TransactionRow>>,
) -> Rc<TransactionRow> {
    let labels = RowLabels::of(tx, names, analysis);
    match previous {
        Some(row) if row.shows(tx, &labels) => Rc::clone(row),
        Some(row) if Arc::ptr_eq(&row.tx, tx) => {
            // Only the labels changed: the transaction's search text holds.
            let new = TransactionRow::new(tx, labels);
            new.search_text.replace(row.search_text.borrow().clone());
            Rc::new(new)
        }
        _ => Rc::new(TransactionRow::new(tx, labels)),
    }
}

/// `rows` in the other order: every transaction row in reverse, grouped
/// again.
pub(crate) fn reversed(rows: &[Row]) -> Vec<Row> {
    let transactions: Vec<Rc<TransactionRow>> = rows
        .iter()
        .filter_map(|row| match row {
            Row::Transaction(row) => Some(Rc::clone(row)),
            _ => None,
        })
        .collect();
    let count = transactions.len();
    group(transactions.into_iter().rev(), count)
}

/// Puts a month heading and a day heading before the first transaction of
/// each month and day of `transactions` (already in display order).
pub(crate) fn group(transactions: impl Iterator<Item = Rc<TransactionRow>>, count: usize) -> Vec<Row> {
    let mut rows = Vec::with_capacity(count * 5 / 4 + 2);
    let mut last_date: Option<Date> = None;
    for row in transactions {
        let date = row.date;
        if last_date.map(month_of) != Some(month_of(date)) {
            rows.push(Row::Month(month_of(date)));
        }
        if last_date != Some(date) {
            rows.push(Row::Day(date));
        }
        last_date = Some(date);
        rows.push(Row::Transaction(row));
    }
    rows
}

/// The transaction rows of `rows` by id, for the next [`build_rows`].
pub(crate) fn rows_by_id(rows: &[Row]) -> IdMap<u64, Rc<TransactionRow>> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Transaction(row) => Some((row.id, Rc::clone(row))),
            _ => None,
        })
        .collect()
}

/// What the list is narrowed to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RowFilter {
    /// The search text folded like the text it is looked for in (see
    /// `search_text::fold`); empty matches everything.
    needle: String,
    pub unreviewed_only: bool,
    pub pending_only: bool,
    /// Only these transactions (a figure of the Reports tab).
    pub selection: Option<Rc<HashSet<u64>>>,
}

impl RowFilter {
    pub fn set_search(&mut self, text: &str) {
        self.needle = fold(text);
    }

    /// Whether a search text narrows the list (so the rows' search texts
    /// are needed).
    pub fn has_search(&self) -> bool {
        !self.needle.is_empty()
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.needle.is_empty() || self.unreviewed_only || self.pending_only || self.selection.is_some()
    }

    pub(crate) fn matches(&self, row: &TransactionRow) -> bool {
        (!self.unreviewed_only || !row.reviewed())
            && (!self.pending_only || !row.tx.status.is_booked())
            && self.selection.as_ref().is_none_or(|ids| ids.contains(&row.id))
            && (self.needle.is_empty() || row.contains(&self.needle))
    }
}

/// How a filter relates to the one before: what it matches can only have
/// shrunk (`Stricter`), only have grown (`Looser`), stayed the same, or
/// any of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strictness {
    Same,
    Stricter,
    Looser,
    Different,
}

impl Strictness {
    /// Both changes at once.
    fn and(self, other: Strictness) -> Strictness {
        match (self, other) {
            (Strictness::Same, other) | (other, Strictness::Same) => other,
            (a, b) if a == b => a,
            _ => Strictness::Different,
        }
    }

    /// Of turning a condition on (`Stricter`) or off.
    fn of_switch(old: bool, new: bool) -> Strictness {
        match (old, new) {
            (false, true) => Strictness::Stricter,
            (true, false) => Strictness::Looser,
            _ => Strictness::Same,
        }
    }
}

/// How `new` relates to `old`: a longer search text containing the old one
/// matches only rows the old one did, a filter or selection turned on
/// only hides rows, and so on.
pub(crate) fn strictness(old: &RowFilter, new: &RowFilter) -> Strictness {
    let needle = if old.needle == new.needle {
        Strictness::Same
    } else if new.needle.contains(&old.needle) {
        Strictness::Stricter
    } else if old.needle.contains(&new.needle) {
        Strictness::Looser
    } else {
        Strictness::Different
    };
    let selection = match (&old.selection, &new.selection) {
        (None, None) => Strictness::Same,
        (None, Some(_)) => Strictness::Stricter,
        (Some(_), None) => Strictness::Looser,
        (Some(old), Some(new)) if Rc::ptr_eq(old, new) || old == new => Strictness::Same,
        (Some(old), Some(new)) if new.is_subset(old) => Strictness::Stricter,
        (Some(old), Some(new)) if old.is_subset(new) => Strictness::Looser,
        _ => Strictness::Different,
    };
    needle
        .and(Strictness::of_switch(old.unreviewed_only, new.unreviewed_only))
        .and(Strictness::of_switch(old.pending_only, new.pending_only))
        .and(selection)
}

/// The transactions matching a filter, and how many of them each month and
/// day has: only headings with one are shown. Kept up to date row by row
/// (see [`Matches::add`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Matches {
    ids: IdSet<u64>,
    months: IdMap<MonthKey, u32>,
    days: IdMap<Date, u32>,
}

impl Matches {
    /// What `filter` matches of `rows`.
    pub(crate) fn of(rows: &[Row], filter: &RowFilter) -> Self {
        Self::of_rows(rows.iter().filter_map(Row::transaction), filter)
    }

    /// What `filter` matches of `rows` (transaction rows).
    pub(crate) fn of_rows<'a>(rows: impl Iterator<Item = &'a Rc<TransactionRow>>, filter: &RowFilter) -> Self {
        let mut matches = Matches::default();
        for row in rows {
            matches.add(row, filter);
        }
        matches
    }

    /// Counts `row` if `filter` matches it. Returns whether it does.
    pub(crate) fn add(&mut self, row: &TransactionRow, filter: &RowFilter) -> bool {
        if !filter.matches(row) {
            return false;
        }
        if self.ids.insert(row.id) {
            *self.months.entry(month_of(row.date)).or_insert(0) += 1;
            *self.days.entry(row.date).or_insert(0) += 1;
        }
        true
    }

    /// Stops counting `row` (gone or changed). Returns whether it was
    /// counted.
    pub(crate) fn remove(&mut self, row: &TransactionRow) -> bool {
        if !self.ids.remove(&row.id) {
            return false;
        }
        for count in [self.months.get_mut(&month_of(row.date)), self.days.get_mut(&row.date)].into_iter().flatten() {
            *count = count.saturating_sub(1);
        }
        if self.months.get(&month_of(row.date)) == Some(&0) {
            self.months.remove(&month_of(row.date));
        }
        if self.days.get(&row.date) == Some(&0) {
            self.days.remove(&row.date);
        }
        true
    }

    pub(crate) fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    /// How many transactions match.
    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    /// The matching ids.
    pub(crate) fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.ids.iter().copied()
    }
}

/// Whether `row` is shown: months whose rows the user collapsed show only
/// their heading, and with an active filter only matching transactions and
/// their headings are shown (`matches` is `None` without one).
pub(crate) fn is_visible(row: &Row, matches: Option<&Matches>, collapsed: &IdSet<MonthKey>) -> bool {
    let shown_by_filter = match (row, matches) {
        (_, None) => true,
        (Row::Month(key), Some(matches)) => matches.months.contains_key(key),
        (Row::Day(date), Some(matches)) => matches.days.contains_key(date),
        (Row::Transaction(row), Some(matches)) => matches.contains(row.id),
    };
    shown_by_filter && (matches!(row, Row::Month(_)) || collapsed.is_empty() || !collapsed.contains(&row.month()))
}

/// The transactions whose row may show differently with the analysis
/// `new` than with `old`: their category, transfer or recurring payment (or
/// the one suggested) differs. Made on the analysis worker, so the list updates only them.
pub fn analysis_changes(database: &Database, old: &Analysis, new: &Analysis) -> HashSet<u64> {
    let series = |analysis: &Analysis, id| analysis.series_of_transaction(id).map(SeriesMembership::of);
    let suggested = |id| {
        let name = |analysis: &Analysis| analysis.suggested_for(id).map(|series| series.name.clone());
        name(old) != name(new)
    };
    database
        .transactions
        .iter()
        .map(|tx| tx.id)
        .filter(|&id| old.assignment(id) != new.assignment(id) || series(old, id) != series(new, id) || suggested(id))
        .collect()
}

/// The transactions the user selected for a batch edit, by id, so the
/// selection survives every refresh of the list, and the anchor of a range
/// (the last one toggled). Only shown transactions stay selected (see
/// [`RowSelection::retain_shown`]): a batch edit never reaches a row the
/// user can't see.
///
/// Every operation is at most one pass over the rows; rows are bound by
/// looking an id up, so a selection costs nothing per row on screen.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RowSelection {
    ids: HashSet<u64>,
    anchor: Option<u64>,
}

impl RowSelection {
    /// A selection of `ids` (without an anchor).
    pub fn from_ids(ids: HashSet<u64>) -> Self {
        RowSelection { ids, anchor: None }
    }

    pub fn ids(&self) -> &HashSet<u64> {
        &self.ids
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    /// Whether the menu of transaction `id` acts on the whole selection:
    /// it is one of several selected. The menu of a transaction outside
    /// the selection, or of the only selected one, acts on it alone.
    pub fn menu_acts_on_selection(&self, id: u64) -> bool {
        self.ids.len() > 1 && self.ids.contains(&id)
    }

    /// Selects `id` or, if it is selected, deselects it; a range starts
    /// there.
    pub fn toggle(&mut self, id: u64) {
        if !self.ids.remove(&id) {
            self.ids.insert(id);
        }
        self.anchor = Some(id);
    }

    /// Selects or deselects `id`; a range starts there.
    pub fn set(&mut self, id: u64, selected: bool) {
        if selected {
            self.ids.insert(id);
        } else {
            self.ids.remove(&id);
        }
        self.anchor = Some(id);
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.anchor = None;
    }

    /// Selects the shown transactions from the anchor to `id`, both
    /// included, in list order: in addition to the rest if `add` (Ctrl and
    /// Shift), else instead (Shift). Without an anchor, the range starts at
    /// `from` (the row the keyboard is on), else at `id` itself.
    pub fn extend_to(&mut self, rows: &[Row], shown: impl Fn(&Row) -> bool, from: Option<u64>, id: u64, add: bool) {
        let position = |target: u64| rows.iter().position(|row| matches!(row, Row::Transaction(t) if t.id == target));
        let Some(to) = position(id) else { return };
        let (anchor, start) = match self.anchor.or(from).and_then(|anchor| Some((anchor, position(anchor)?))) {
            Some(found) => found,
            None => (id, to),
        };
        let range: Vec<u64> = rows[start.min(to)..=start.max(to)]
            .iter()
            .filter_map(|row| match row {
                Row::Transaction(transaction) if shown(row) => Some(transaction.id),
                _ => None,
            })
            .collect();
        if !add {
            self.ids.clear();
        }
        self.ids.extend(range);
        self.anchor = Some(anchor);
    }

    /// Selects every shown transaction.
    pub fn select_all(&mut self, rows: &[Row], shown: impl Fn(&Row) -> bool) {
        self.ids.extend(rows.iter().filter_map(|row| match row {
            Row::Transaction(transaction) if shown(row) => Some(transaction.id),
            _ => None,
        }));
    }

    /// Forgets the transactions that are gone or no longer shown (deleted,
    /// filtered out, in a collapsed month). Returns whether any were.
    pub fn retain_shown(&mut self, rows: &[Row], shown: impl Fn(&Row) -> bool) -> bool {
        if self.ids.is_empty() {
            self.anchor = None;
            return false;
        }
        let mut kept = HashSet::with_capacity(self.ids.len());
        let mut anchor_shown = false;
        for row in rows {
            let Row::Transaction(transaction) = row else { continue };
            let id = transaction.id;
            let wanted = self.ids.contains(&id) || self.anchor == Some(id);
            if wanted && shown(row) {
                if self.ids.contains(&id) {
                    kept.insert(id);
                }
                anchor_shown |= self.anchor == Some(id);
            }
        }
        if !anchor_shown {
            self.anchor = None;
        }
        let changed = kept.len() != self.ids.len();
        self.ids = kept;
        changed
    }

    /// What "Mark Reviewed or Unreviewed" does to the selection: marks
    /// every one reviewed, unless all of them already are.
    pub fn reviewed_target(&self, rows: &[Row]) -> bool {
        rows.iter().any(|row| matches!(row, Row::Transaction(t) if self.ids.contains(&t.id) && !t.reviewed()))
    }

    /// The category every selected transaction has as the user's choice,
    /// if they share one (`Some(None)`: none has one); `None` if they
    /// differ.
    pub fn common_choice(&self, choices: impl Iterator<Item = (u64, Option<u64>)>) -> Option<Option<u64>> {
        let mut common = None;
        for (id, choice) in choices {
            if !self.ids.contains(&id) {
                continue;
            }
            match common {
                None => common = Some(choice),
                Some(seen) if seen != choice => return None,
                Some(_) => {}
            }
        }
        common
    }
}

/// The shown transaction next to `id` in list order: after it if
/// `forward`, else before it.
pub fn neighbour(rows: &[Row], shown: impl Fn(&Row) -> bool, id: u64, forward: bool) -> Option<u64> {
    let mut previous = None;
    let mut passed = false;
    for row in rows {
        let Row::Transaction(transaction) = row else { continue };
        if transaction.id == id {
            if !forward {
                return previous;
            }
            passed = true;
        } else if shown(row) {
            if passed {
                return Some(transaction.id);
            }
            previous = Some(transaction.id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::{BookingStatus, Currency, Money};

    fn tx(id: u64, (year, month, day): (i32, u32, u32), counterparty: &str) -> Transaction {
        Transaction {
            id,
            counterparty: counterparty.into(),
            booking_date: Date::new(year, month, day).unwrap(),
            amount: Money::from_minor(-123_450, Currency::EUR),
            status: BookingStatus::Booked,
            ..Transaction::default()
        }
    }

    fn shared(transactions: &[Transaction]) -> Vec<Arc<Transaction>> {
        transactions.iter().cloned().map(Arc::new).collect()
    }

    fn build(transactions: &[Arc<Transaction>], previous: &IdMap<u64, Rc<TransactionRow>>) -> Vec<Row> {
        let refs: Vec<&Arc<Transaction>> = transactions.iter().collect();
        build_rows(&refs, SortOrder::NewestFirst, &RowNames::default(), None, previous)
    }

    fn rows_of(transactions: &[Transaction], order: SortOrder) -> Vec<Row> {
        let shared = shared(transactions);
        let refs: Vec<&Arc<Transaction>> = shared.iter().collect();
        build_rows(&refs, order, &RowNames::default(), None, &IdMap::default())
    }

    fn shape(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Month((y, m)) => format!("M{y}-{m}"),
                Row::Day(date) => format!("D{}", date.day()),
                Row::Transaction(row) => format!("T{}", row.id),
            })
            .collect()
    }

    #[test]
    fn rows_are_grouped_by_month_and_day() {
        let txs =
            [tx(1, (2026, 5, 3), "a"), tx(2, (2026, 5, 3), "b"), tx(3, (2026, 5, 1), "c"), tx(4, (2026, 4, 30), "d")];

        assert_eq!(
            shape(&rows_of(&txs, SortOrder::NewestFirst)),
            ["M2026-5", "D3", "T1", "T2", "D1", "T3", "M2026-4", "D30", "T4"]
        );
        assert_eq!(
            shape(&rows_of(&txs, SortOrder::OldestFirst)),
            ["M2026-4", "D30", "T4", "M2026-5", "D1", "T3", "D3", "T2", "T1"]
        );
    }

    #[test]
    fn reversing_the_rows_gives_the_other_order() {
        let txs = shared(&[tx(1, (2026, 5, 3), "a"), tx(2, (2026, 5, 3), "b"), tx(3, (2026, 4, 30), "c")]);
        let refs: Vec<&Arc<Transaction>> = txs.iter().collect();
        let names = RowNames::default();

        let newest = build_rows(&refs, SortOrder::NewestFirst, &names, None, &IdMap::default());

        assert_eq!(reversed(&newest), build_rows(&refs, SortOrder::OldestFirst, &names, None, &IdMap::default()));
        assert_eq!(reversed(&reversed(&newest)), newest);
    }

    #[test]
    fn unchanged_transactions_keep_their_rows() {
        let mut txs = shared(&[tx(1, (2026, 5, 3), "a"), tx(2, (2026, 5, 2), "b")]);
        let first = build(&txs, &IdMap::default());
        Arc::make_mut(&mut txs[1]).checkmark = true;

        let second = build(&txs, &rows_by_id(&first));

        let (Row::Transaction(a1), Row::Transaction(a2)) = (&first[2], &second[2]) else { panic!() };
        assert!(Rc::ptr_eq(a1, a2), "reused");
        let (Row::Transaction(b1), Row::Transaction(b2)) = (&first[4], &second[4]) else { panic!() };
        assert!(!Rc::ptr_eq(b1, b2), "rebuilt");
        assert!(b2.reviewed());
    }

    #[test]
    fn a_row_shows_its_transaction_while_it_holds_the_stored_one() {
        let mut txs = shared(&[tx(1, (2026, 5, 3), "a")]);
        let first = build(&txs, &IdMap::default());
        let Row::Transaction(row) = &first[2] else { panic!() };

        // The row's clone keeps the stored one from changing in place.
        Arc::make_mut(&mut txs[0]).value_date = Date::new(2026, 5, 4);

        assert!(!row.shows(&txs[0], &row.labels), "an edit of a detail only is seen too");
        assert_ne!(build(&txs, &rows_by_id(&first)), first);
        assert!(row.shows(&Arc::clone(&row.tx), &row.labels));
    }

    #[test]
    fn the_search_finds_padded_and_cut_purposes_without_changing_them() {
        let mut rent = tx(1, (2026, 1, 2), "Hausverwaltung");
        let padded = format!("{:<35}{:<35}", "Miete     Januar", "Wohnung 3");
        rent.purpose = format!("{padded}\nAbschlagszahlung Strom Janu\nar");
        let rows = rows_of(std::slice::from_ref(&rent), SortOrder::NewestFirst);
        let Row::Transaction(row) = &rows[2] else { panic!() };
        let search = |text: &str| {
            let mut filter = RowFilter::default();
            filter.set_search(text);
            filter.matches(row)
        };

        for needle in ["miete januar", "januar wohnung", "Miete  Januar", "strom januar", "strom janu ar", "wohnung"] {
            assert!(search(needle), "{needle}");
        }
        assert!(!search("hausverwaltung miete"), "a search doesn't span two fields");
        assert_eq!(row.tx.purpose, rent.purpose);
    }

    /// The row shows the purpose as the details do, also where an earlier
    /// version lost a part of it.
    #[test]
    fn the_row_and_the_search_have_the_purpose_learned_later() {
        let mut rent = tx(1, (2026, 1, 2), "Hausverwaltung");
        rent.purpose = "Rent".into();
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(kontofux_core::extras::keys::LEARNED_PURPOSE, "Rent\nFlat 7");
        rent.extras = extras.build();
        rent.provenance.fingerprint =
            Some(kontofux_core::TransactionFingerprint { key: rent.fingerprint_key(), occurrence: 0 });
        let rows = rows_of(std::slice::from_ref(&rent), SortOrder::NewestFirst);
        let Row::Transaction(row) = &rows[2] else { panic!() };
        assert_eq!(row.summary(), "Rent Flat 7");
        let mut filter = RowFilter::default();
        filter.set_search("flat 7");
        assert!(filter.matches(row));
    }

    #[test]
    fn the_search_looks_at_text_iban_category_and_amount() {
        let category = Category {
            id: 9,
            parent_id: None,
            builtin: Some(kontofux_core::reports::BuiltinCategory::Insurance),
            name: None,
            role: kontofux_core::reports::CategoryRole::Spending,
            color: kontofux_core::reports::CategoryColor::Brown,
        };
        let mut insurance = tx(1, (2026, 5, 3), "Allianz");
        insurance.purpose = "Policy 4711".into();
        insurance.counterparty_iban = Some("DE89 3704 0044 0532 0130 00".into());
        insurance.category_id = Some(9);
        let rows = build_rows(
            &[&Arc::new(insurance)],
            SortOrder::NewestFirst,
            &RowNames::of_categories(&[category]),
            None,
            &IdMap::default(),
        );
        let Row::Transaction(row) = &rows[2] else { panic!() };
        let search = |text: &str| {
            let mut filter = RowFilter::default();
            filter.set_search(text);
            filter.matches(row)
        };

        for needle in ["allianz", "POLICY", "de8937040044", "insurance", "1234,50", "1234.50", "  allianz "] {
            assert!(search(needle), "{needle}");
        }
        assert!(!search("rent"));
    }

    #[test]
    fn a_row_relabelled_keeps_its_search_text_and_is_found_by_its_new_names() {
        let category = |name: &str| Category {
            id: 9,
            parent_id: None,
            builtin: None,
            name: Some(name.into()),
            role: kontofux_core::reports::CategoryRole::Spending,
            color: kontofux_core::reports::CategoryColor::Brown,
        };
        let mut groceries = tx(1, (2026, 5, 3), "REWE");
        groceries.category_id = Some(9);
        let groceries = Arc::new(groceries);
        let search = |row: &TransactionRow, text: &str| {
            let mut filter = RowFilter::default();
            filter.set_search(text);
            filter.matches(row)
        };
        let row = row_for(&groceries, &RowNames::of_categories(&[category("Food")]), None, None);
        assert!(!row.has_search_text());
        assert!(search(&row, "food") && search(&row, "rewe"));
        assert!(row.has_search_text(), "built by the search");

        let renamed = row_for(&groceries, &RowNames::of_categories(&[category("Groceries")]), None, Some(&row));

        assert!(!Rc::ptr_eq(&row, &renamed), "another label, another row");
        assert!(renamed.has_search_text(), "the transaction's text is kept");
        assert!(search(&renamed, "groceries") && !search(&renamed, "food"));
        renamed.forget_search_text();
        assert!(!renamed.has_search_text());
        assert!(search(&renamed, "rewe"), "built again when needed");
    }

    /// An imported entry that may be a booking from another source says so
    /// first in its subtitle and to screen readers; "Pending" stays below
    /// the amount.
    #[test]
    fn a_possible_duplicate_says_so() {
        let mut marked = tx(1, (2026, 5, 3), "a");
        let mut extras = marked.extras.edit();
        extras.mark(keys::POSSIBLE_DUPLICATE, true);
        marked.extras = extras.build();
        let labels = RowLabels { category: None, transfer: None, recurring: None, suggested: None };
        let texts = |tx: &Transaction| RowTexts::of(tx, &labels, Settings::default());

        let shown = texts(&marked);
        assert_eq!(
            (shown.possible_duplicate.as_deref(), shown.provisional.as_deref()),
            (Some("Possible duplicate"), None)
        );
        assert_eq!(shown.states, "Unreviewed, Possible duplicate");
        assert_eq!(row_subtitle(&shown, "Miete"), "Possible duplicate · Miete");
        assert_eq!(row_subtitle(&shown, ""), "Possible duplicate");
        marked.status = BookingStatus::Pending;
        marked.checkmark = true;
        let shown = texts(&marked);
        assert_eq!(shown.provisional.as_deref(), Some("Pending"), "below the amount, as before");
        assert_eq!(shown.states, "Pending, Possible duplicate");
        let plain = texts(&tx(2, (2026, 5, 3), "b"));
        assert_eq!((plain.possible_duplicate.as_deref(), plain.states.as_str()), (None, "Unreviewed"));
        assert_eq!(row_subtitle(&plain, "Miete"), "Miete");
    }

    #[test]
    fn filters_narrow_to_unreviewed_and_pending_entries() {
        let mut reviewed = tx(1, (2026, 5, 3), "a");
        reviewed.checkmark = true;
        let mut pending = tx(2, (2026, 5, 2), "b");
        pending.status = BookingStatus::Pending;
        let rows = rows_of(&[reviewed, pending], SortOrder::NewestFirst);
        let ids = |filter: &RowFilter| -> Vec<u64> {
            rows.iter()
                .filter_map(|row| match row {
                    Row::Transaction(row) if filter.matches(row) => Some(row.id),
                    _ => None,
                })
                .collect()
        };

        assert_eq!(ids(&RowFilter { unreviewed_only: true, ..RowFilter::default() }), [2]);
        assert_eq!(ids(&RowFilter { pending_only: true, ..RowFilter::default() }), [2]);
        assert_eq!(ids(&RowFilter::default()), [1, 2]);
        assert!(!RowFilter::default().is_active());
        let selection = RowFilter { selection: Some(Rc::new([1].into())), ..RowFilter::default() };
        assert!(selection.is_active());
        assert_eq!(ids(&selection), [1], "a figure of the Reports tab");
        let none = RowFilter { selection: Some(Rc::default()), ..RowFilter::default() };
        assert_eq!(ids(&none), [0u64; 0], "an empty selection shows nothing");
    }

    #[test]
    fn the_list_shows_the_users_choice_else_what_the_analysis_found() {
        use kontofux_core::reports::{CategoryColor, CategoryPlacement, CategoryRole, CategoryRule, RuleCondition};
        use kontofux_core::{AccountType, Database};

        let mut database = Database::default();
        let groceries = database
            .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Groceries", CategoryColor::Green)
            .unwrap();
        let rule = CategoryRule {
            id: 0,
            category_id: groceries,
            conditions: vec![RuleCondition::CounterpartyContains("REWE".into())],
            enabled: true,
        };
        database.add_rule(rule).unwrap();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let mut add =
            |counterparty: &str| database.add_transaction(account, tx(0, (2026, 5, 3), counterparty)).unwrap();
        let (rewe, unknown) = (add("REWE Markt"), add("Erika Mustermann"));
        let names = shared_names(database.categories());
        let today = Date::new(2026, 5, 10).unwrap();
        let analysis = Analysis::build(&database, today);
        let tx_of = |id| database.transaction(id).unwrap().clone();

        assert_eq!(
            effective_category(&tx_of(rewe), &names, Some(&analysis)),
            Some(CategoryLabel { name: Rc::new(SharedName::new("Groceries")), source: CategorySource::Rule })
        );
        assert_eq!(effective_category(&tx_of(unknown), &names, Some(&analysis)), None);
        assert_eq!(effective_category(&tx_of(rewe), &names, None), None, "no analysis yet");

        let mut chosen = tx_of(unknown);
        chosen.category_id = Some(groceries);
        assert_eq!(
            effective_category(&chosen, &names, None),
            Some(CategoryLabel { name: Rc::new(SharedName::new("Groceries")), source: CategorySource::Manual }),
            "the user's choice shows before the analysis catches up"
        );

        let mut manual = database.clone();
        manual.set_transaction_category(unknown, Some(groceries)).unwrap();
        let stale = Analysis::build(&manual, today);
        assert_eq!(effective_category(&tx_of(unknown), &names, Some(&stale)), None, "a choice cleared since");
    }

    #[test]
    fn a_new_analysis_that_changes_a_transactions_recurring_payment_rebuilds_its_row() {
        use kontofux_core::reports::{Cadence, ManualRecurring};
        use kontofux_core::{AccountType, Database};

        let mut database = Database::default();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let netflix = database.add_transaction(account, tx(0, (2026, 5, 3), "Netflix")).unwrap();
        let today = Date::new(2026, 5, 10).unwrap();
        let rows = |database: &Database, previous: &IdMap<u64, Rc<TransactionRow>>| {
            let refs = database.transactions_newest_first(None);
            build_rows(
                &refs,
                SortOrder::NewestFirst,
                &RowNames::default(),
                Some(&Analysis::build(database, today)),
                previous,
            )
        };
        let transaction_row = |rows: &[Row]| match rows.last() {
            Some(Row::Transaction(row)) => Rc::clone(row),
            other => panic!("{other:?}"),
        };
        let before = rows(&database, &IdMap::default());
        assert_eq!(transaction_row(&before).labels.recurring, None);
        let same = rows(&database, &rows_by_id(&before));
        assert!(Rc::ptr_eq(&transaction_row(&before), &transaction_row(&same)), "unchanged rows are kept");

        let analysis = Analysis::build(&database, today);
        let proposal = analysis.recurring_proposal(&[database.transaction(netflix).unwrap()]).unwrap();
        let marked = ManualRecurring {
            key: proposal.key,
            cadence: Cadence::Monthly,
            next: None,
            transaction: netflix,
            earlier: vec![],
        };
        database.set_manual_recurring(None, marked).unwrap();
        let after = rows(&database, &rows_by_id(&before));

        let row = transaction_row(&after);
        assert_eq!(row.labels.recurring, Some(SeriesMembership { cadence: Cadence::Monthly, manual: true }));
        assert_ne!(before, after, "the row is rebound, so its details show the new series");
    }

    #[test]
    fn a_payment_suggested_for_a_recurring_one_asks_until_it_is_answered() {
        use kontofux_core::{AccountType, Database};

        let mut database = Database::default();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let rent = |minor, month| Transaction {
            amount: Money::from_minor(minor, Currency::EUR),
            ..tx(0, (2026, month, 3), "Rent")
        };
        for month in 1..=4 {
            database.add_transaction(account, rent(-50_000, month)).unwrap();
        }
        let dearer = database.add_transaction(account, rent(-65_000, 5)).unwrap();
        let today = Date::new(2026, 5, 10).unwrap();
        let before = Analysis::build(&database, today);
        let names = RowNames::default();
        let labels = |database: &Database, analysis: &Analysis| {
            RowLabels::of(database.transaction(dearer).unwrap(), &names, Some(analysis))
        };
        assert_eq!(labels(&database, &before).suggested.as_deref(), Some("Rent"));
        database.reject_suggested(&before, dearer).unwrap();
        let after = Analysis::build(&database, today);
        assert_eq!(labels(&database, &after).suggested, None);
        assert_eq!(analysis_changes(&database, &before, &after), HashSet::from([dearer]));
    }

    #[test]
    fn a_new_analysis_names_only_the_transactions_it_labels_differently() {
        use kontofux_core::reports::{CategoryColor, CategoryPlacement, CategoryRole, CategoryRule, RuleCondition};
        use kontofux_core::{AccountType, Database};

        let mut database = Database::default();
        let groceries = database
            .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Groceries", CategoryColor::Green)
            .unwrap();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let mut add =
            |counterparty: &str| database.add_transaction(account, tx(0, (2026, 5, 3), counterparty)).unwrap();
        let (rewe, _unknown) = (add("REWE Markt"), add("Erika Mustermann"));
        let today = Date::new(2026, 5, 10).unwrap();
        let before = Analysis::build(&database, today);

        assert!(analysis_changes(&database, &before, &Analysis::build(&database, today)).is_empty());
        let rule = CategoryRule {
            id: 0,
            category_id: groceries,
            conditions: vec![RuleCondition::CounterpartyContains("REWE".into())],
            enabled: true,
        };
        database.add_rule(rule).unwrap();
        let after = Analysis::build(&database, today);
        assert_eq!(analysis_changes(&database, &before, &after), [rewe].into());
    }

    #[test]
    fn a_day_s_heading_says_its_balance_where_it_is_known() {
        let settings = Settings::default();
        let of = |minor: Option<i64>| {
            DayHeading::of("15 April 2026", minor.map(|minor| Money::from_minor(minor, Currency::EUR)), settings)
        };
        let known = of(Some(-123_456));
        assert_eq!(known.balance.as_deref(), Some("-1.234,56 €"));
        assert_eq!(known.spoken, "15 April 2026, balance -1.234,56 €");
        assert_eq!(of(None), DayHeading { balance: None, spoken: "15 April 2026".into() });
    }

    #[test]
    fn headings_without_a_match_and_collapsed_months_are_hidden() {
        let txs = [tx(1, (2026, 5, 3), "rent"), tx(2, (2026, 5, 2), "food"), tx(3, (2026, 4, 1), "rent")];
        let rows = rows_of(&txs, SortOrder::NewestFirst);
        let mut filter = RowFilter::default();
        filter.set_search("food");
        let matches = Matches::of(&rows, &filter);
        let visible = |collapsed: &IdSet<MonthKey>, matches: Option<&Matches>| -> Vec<String> {
            let shown: Vec<Row> = rows.iter().filter(|row| is_visible(row, matches, collapsed)).cloned().collect();
            shape(&shown)
        };

        assert_eq!(matches.ids().collect::<Vec<_>>(), [2]);
        assert_eq!(visible(&IdSet::default(), Some(&matches)), ["M2026-5", "D2", "T2"]);
        let may: IdSet<MonthKey> = [(2026, 5)].into_iter().collect();
        assert_eq!(visible(&may, Some(&matches)), ["M2026-5"]);
        assert_eq!(visible(&may, None), ["M2026-5", "M2026-4", "D1", "T3"]);
    }

    #[test]
    fn matches_follow_rows_added_and_removed_one_by_one() {
        let txs = [tx(1, (2026, 5, 3), "food"), tx(2, (2026, 5, 3), "food"), tx(3, (2026, 4, 1), "food")];
        let rows = rows_of(&txs, SortOrder::NewestFirst);
        let transaction_rows: Vec<&Rc<TransactionRow>> = rows.iter().filter_map(Row::transaction).collect();
        let mut filter = RowFilter::default();
        filter.set_search("food");
        let mut matches = Matches::of(&rows, &filter);
        let shown = |matches: &Matches| -> Vec<String> {
            let shown: Vec<Row> =
                rows.iter().filter(|row| is_visible(row, Some(matches), &IdSet::default())).cloned().collect();
            shape(&shown)
        };

        assert!(matches.remove(transaction_rows[0]));
        assert!(!matches.remove(transaction_rows[0]), "counted once");
        assert_eq!(shown(&matches), ["M2026-5", "D3", "T2", "M2026-4", "D1", "T3"]);
        matches.remove(transaction_rows[1]);
        assert_eq!(shown(&matches), ["M2026-4", "D1", "T3"], "the day and month lost their last match");
        assert!(matches.add(transaction_rows[1], &filter));
        assert_eq!(matches, {
            let mut expected = Matches::of(&rows, &filter);
            expected.remove(transaction_rows[0]);
            expected
        });
    }

    /// `(old, new)` search texts, unreviewed and pending switches.
    fn filters(old: (&str, bool, bool), new: (&str, bool, bool)) -> Strictness {
        let filter = |(search, unreviewed_only, pending_only): (&str, bool, bool)| {
            let mut filter = RowFilter { unreviewed_only, pending_only, ..RowFilter::default() };
            filter.set_search(search);
            filter
        };
        strictness(&filter(old), &filter(new))
    }

    #[test]
    fn a_longer_search_or_another_condition_is_stricter_and_the_reverse_looser() {
        use Strictness::{Different, Looser, Same, Stricter};
        let cases = [
            (("rew", false, false), ("rew", false, false), Same),
            (("rew", false, false), ("rewe", false, false), Stricter),
            (("", false, false), ("r", false, false), Stricter),
            (("rewe", false, false), ("rew", false, false), Looser),
            (("rewe", false, false), ("", false, false), Looser),
            (("rewe", false, false), ("aral", false, false), Different),
            (("ewe", false, false), ("rewe", false, false), Stricter),
            (("Rewe  Markt", false, false), ("rewe markt", false, false), Same),
            (("", false, false), ("", true, false), Stricter),
            (("", true, false), ("", false, false), Looser),
            (("", true, false), ("", true, true), Stricter),
            (("rew", false, false), ("rewe", true, false), Stricter),
            (("rewe", false, false), ("rew", true, false), Different),
            (("", true, false), ("", false, true), Different),
        ];
        for (old, new, expected) in cases {
            assert_eq!(filters(old, new), expected, "{old:?} → {new:?}");
        }
    }

    #[test]
    fn a_smaller_selection_is_stricter() {
        use Strictness::{Different, Looser, Same, Stricter};
        let selection = |ids: Option<&[u64]>| RowFilter {
            selection: ids.map(|ids| Rc::new(ids.iter().copied().collect())),
            ..RowFilter::default()
        };
        type Selection = Option<&'static [u64]>;
        let cases: [(Selection, Selection, Strictness); 6] = [
            (None, Some(&[1]), Stricter),
            (Some(&[1]), None, Looser),
            (Some(&[1, 2]), Some(&[2, 1]), Same),
            (Some(&[1, 2]), Some(&[2]), Stricter),
            (Some(&[2]), Some(&[1, 2]), Looser),
            (Some(&[1]), Some(&[2]), Different),
        ];
        for (old, new, expected) in cases {
            assert_eq!(strictness(&selection(old), &selection(new)), expected, "{old:?} → {new:?}");
        }
    }

    /// Five transactions over two days: T1 T2 | T3 T4 T5.
    fn five() -> Vec<Row> {
        let txs = [
            tx(1, (2026, 5, 3), "a"),
            tx(2, (2026, 5, 3), "b"),
            tx(3, (2026, 5, 2), "c"),
            tx(4, (2026, 5, 2), "d"),
            tx(5, (2026, 5, 2), "e"),
        ];
        rows_of(&txs, SortOrder::NewestFirst)
    }

    fn all(_: &Row) -> bool {
        true
    }

    fn sorted(selection: &RowSelection) -> Vec<u64> {
        let mut ids: Vec<u64> = selection.ids().iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn a_shift_click_selects_the_range_from_the_last_toggled_row() {
        let rows = five();
        let mut selection = RowSelection::default();
        selection.toggle(2);

        selection.extend_to(&rows, all, None, 4, false);
        assert_eq!(sorted(&selection), [2, 3, 4], "across the day heading");

        selection.extend_to(&rows, all, None, 1, false);
        assert_eq!(sorted(&selection), [1, 2], "the range replaces the last one, from the same anchor");

        selection.toggle(5);
        selection.extend_to(&rows, all, None, 4, true);
        assert_eq!(sorted(&selection), [1, 2, 4, 5], "Ctrl+Shift adds to it");
    }

    #[test]
    fn a_range_skips_hidden_rows_and_starts_at_the_keyboard_row_without_an_anchor() {
        let rows = five();
        let not_three = |row: &Row| !matches!(row, Row::Transaction(t) if t.id == 3);
        let mut selection = RowSelection::default();

        selection.extend_to(&rows, not_three, Some(2), 4, false);
        assert_eq!(sorted(&selection), [2, 4]);

        let mut fresh = RowSelection::default();
        fresh.extend_to(&rows, all, None, 5, false);
        assert_eq!(sorted(&fresh), [5], "no anchor at all: just the row");
        fresh.extend_to(&rows, all, None, 999, false);
        assert_eq!(sorted(&fresh), [5], "an unknown row changes nothing");
    }

    #[test]
    fn select_all_and_toggle() {
        let rows = five();
        let mut selection = RowSelection::default();
        selection.select_all(&rows, |row| !matches!(row, Row::Transaction(t) if t.id == 1));
        assert_eq!(sorted(&selection), [2, 3, 4, 5]);
        selection.toggle(2);
        selection.set(1, true);
        assert_eq!(sorted(&selection), [1, 3, 4, 5]);
        selection.clear();
        assert!(selection.is_empty());
    }

    #[test]
    fn hidden_and_deleted_rows_leave_the_selection_but_edited_ones_stay() {
        let txs = [tx(1, (2026, 5, 3), "a"), tx(2, (2026, 5, 2), "b"), tx(3, (2026, 4, 30), "c")];
        let rows = rows_of(&txs, SortOrder::NewestFirst);
        let mut selection = RowSelection::default();
        selection.select_all(&rows, all);

        // Transaction 2 edited (a new row), 3 deleted.
        let mut edited = txs[1].clone();
        edited.checkmark = true;
        let rebuilt = build(&shared(&[txs[0].clone(), edited]), &rows_by_id(&rows));
        assert!(selection.retain_shown(&rebuilt, all));
        assert_eq!(sorted(&selection), [1, 2]);
        assert!(!selection.retain_shown(&rebuilt, all), "nothing more to drop");

        // "Only Unreviewed" hides the edited one; a collapsed month all.
        let filter = RowFilter { unreviewed_only: true, ..RowFilter::default() };
        let matches = Matches::of(&rebuilt, &filter);
        selection.retain_shown(&rebuilt, |row| is_visible(row, Some(&matches), &IdSet::default()));
        assert_eq!(sorted(&selection), [1]);
        let may: IdSet<MonthKey> = [(2026, 5)].into_iter().collect();
        selection.retain_shown(&rebuilt, |row| is_visible(row, None, &may));
        assert!(selection.is_empty());
    }

    #[test]
    fn the_anchor_survives_while_its_row_is_shown() {
        let rows = five();
        let mut selection = RowSelection::default();
        selection.toggle(2);
        selection.toggle(3);
        selection.toggle(3);
        selection.retain_shown(&rows, all);

        selection.extend_to(&rows, all, None, 5, true);
        assert_eq!(sorted(&selection), [2, 3, 4, 5], "from 3, deselected but still the anchor");
    }

    #[test]
    fn the_keyboard_moves_to_the_next_shown_transaction() {
        let rows = five();
        let not_three = |row: &Row| !matches!(row, Row::Transaction(t) if t.id == 3);

        assert_eq!(neighbour(&rows, all, 2, true), Some(3), "across the day heading");
        assert_eq!(neighbour(&rows, not_three, 2, true), Some(4));
        assert_eq!(neighbour(&rows, not_three, 4, false), Some(2));
        assert_eq!(neighbour(&rows, all, 1, false), None);
        assert_eq!(neighbour(&rows, all, 5, true), None);
    }

    #[test]
    fn batch_choices_follow_the_selection() {
        let mut txs = vec![tx(1, (2026, 5, 3), "a"), tx(2, (2026, 5, 2), "b"), tx(3, (2026, 5, 1), "c")];
        txs[0].checkmark = true;
        let rows = rows_of(&txs, SortOrder::NewestFirst);
        let mut selection = RowSelection::default();
        selection.toggle(1);
        assert!(!selection.reviewed_target(&rows), "all reviewed: mark them unreviewed");
        selection.toggle(2);
        assert!(selection.reviewed_target(&rows));

        let choices = [(1, Some(7)), (2, Some(7)), (3, None)];
        assert_eq!(selection.common_choice(choices.into_iter()), Some(Some(7)));
        selection.toggle(3);
        assert_eq!(selection.common_choice(choices.into_iter()), None, "they differ");
    }

    #[test]
    fn the_menu_of_one_of_several_selected_transactions_acts_on_all_of_them() {
        let mut selection = RowSelection::default();
        assert!(!selection.menu_acts_on_selection(1), "nothing selected");
        selection.toggle(1);
        assert!(!selection.menu_acts_on_selection(1), "the only selected one: itself");
        selection.toggle(2);
        assert!(selection.menu_acts_on_selection(1));
        assert!(selection.menu_acts_on_selection(2));
        assert!(!selection.menu_acts_on_selection(3), "not selected: itself");
    }

    #[test]
    fn a_transfer_shows_its_other_account_and_the_users_mark_shows_at_once() {
        use kontofux_core::{AccountType, Database};

        let mut database = Database::default();
        let zero = Money::zero(Currency::EUR);
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, zero);
        let savings = database.add_account("Bank", "Tagesgeld".into(), AccountType::Savings, zero);
        database.account_mut(savings).unwrap().iban = Some("DE02120300000000202051".into());
        let mut to_savings = tx(0, (2026, 5, 3), "Me");
        to_savings.counterparty_iban = Some("DE02 1203 0000 0000 2020 51".into());
        let moved = database.add_transaction(giro, to_savings).unwrap();
        let cash = database.add_transaction(giro, tx(0, (2026, 5, 4), "Cash")).unwrap();
        let today = Date::new(2026, 5, 10).unwrap();
        let analysis = Analysis::build(&database, today);
        let names = RowNames::of(&database);
        let label = |database: &Database, id, analysis: Option<&Analysis>| {
            transfer_label(database.transaction(id).unwrap(), &names, analysis)
        };

        assert_eq!(
            label(&database, moved, Some(&analysis)),
            Some(TransferLabel {
                account: Some(Rc::new(SharedName::new("Tagesgeld"))),
                incoming: false,
                found: TransferFound::Iban
            })
        );
        assert_eq!(label(&database, cash, Some(&analysis)), None);

        // Marked before the analysis caught up.
        database.set_transfer_marks(&[cash, moved].into(), Some(TransferMark::Transfer));
        database.set_transfer_marks(&[moved].into(), Some(TransferMark::NotTransfer));
        assert_eq!(
            label(&database, cash, Some(&analysis)),
            Some(TransferLabel { account: None, incoming: false, found: TransferFound::Marked })
        );
        assert_eq!(label(&database, moved, Some(&analysis)), None, "the user said no");

        // A mark cleared since the analysis: detection decides next time.
        let marked = Analysis::build(&database, today);
        database.set_transfer_marks(&[cash].into(), None);
        assert_eq!(label(&database, cash, Some(&marked)), None);

        let rows = build_rows(
            &database.transactions_newest_first(None),
            SortOrder::NewestFirst,
            &names,
            Some(&analysis),
            &IdMap::default(),
        );
        let found: Vec<bool> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Transaction(row) => Some(row.labels.transfer.is_some()),
                _ => None,
            })
            .collect();
        assert_eq!(found, [false, false], "both marked as no transfer or cleared");
    }

    #[test]
    fn the_category_column_names_the_category_or_the_transfer_and_its_tooltip_says_why() {
        let name = |name: &str| Rc::new(SharedName::new(name));
        let labels = |category: Option<CategorySource>, transfer: Option<Option<&str>>| RowLabels {
            category: category.map(|source| CategoryLabel { name: name("Food › Market"), source }),
            transfer: transfer.map(|account| TransferLabel {
                account: account.map(name),
                incoming: false,
                found: TransferFound::Marked,
            }),
            recurring: None,
            suggested: None,
        };
        let marked = "A transfer between your accounts, marked by you";
        let cases = [
            (labels(Some(CategorySource::Manual), None), "Food › Market", None, false),
            (labels(Some(CategorySource::Automatic), None), "Food › Market", Some("Categorised automatically"), false),
            (labels(Some(CategorySource::Rule), None), "Food › Market", Some("Categorised by your rule"), false),
            (labels(Some(CategorySource::Manual), Some(Some("Savings"))), "To “Savings”", Some(marked), true),
            (labels(None, Some(None)), "To your other account", Some(marked), true),
        ];
        for (labels, text, reason, is_transfer) in cases {
            let shown = CategoryText::of(&labels).unwrap();
            assert_eq!((shown.text.as_str(), shown.is_transfer), (text, is_transfer));
            assert_eq!(shown.tooltip(false).as_deref(), reason);
            let whole = reason.map_or_else(|| text.to_owned(), |reason| format!("{text}\n{reason}"));
            assert_eq!(shown.tooltip(true), Some(whole), "a text cut off is in its tooltip");
        }
        assert_eq!(CategoryText::of(&labels(None, None)), None);
    }
}
