/* row_list.rs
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

// The Transactions tab's rows and which of them are shown, free of GTK so
// it can be tested; `crate::row_model` puts it into a `GListModel` whose
// items are made only for the positions on screen.
//
// `RowList` keeps every row of the selected accounts in display order
// (`crate::transaction_rows`), the transaction rows by id, what the filter
// matches and the months the user collapsed, and the indices of the rows
// shown. Every operation returns the splices that turn the shown rows the
// list view has into the new ones:
//
//   - Changes the caller names by transaction id (a mark, a category, an
//     edit, a deletion; see `crate::change::Touched`) touch only their
//     rows: an edit in place costs a lookup by date, not a pass over the
//     list. A change that would move a row (its date, a new transaction)
//     asks for a reload instead (`NeedsReload`).
//   - A reload (another account selection, a change that names no ids)
//     rebuilds the rows, reusing those that still show their transaction.
//   - A new analysis relabels only the transactions it changed.
//   - A stricter search (a longer text) only looks at what matched before;
//     collapsing a month only hides rows.
//
// The splices returned by one operation either all keep their size (rows
// replaced in place, so the list's length and every other position stay
// valid between them) or are a single splice: a list model must be
// consistent after every `items-changed` it emits.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use kontofux_core::reports::Analysis;
use kontofux_core::{Database, Date, Transaction};

use crate::change::Touched;
use crate::row_columns::AmountRange;
use crate::transaction_rows::{
    build_rows, group, is_visible, month_of, reversed, row_for, rows_by_id, strictness, IdMap, IdSet, Matches,
    MonthKey, Row, RowFilter, RowNames, SortOrder, Strictness, TransactionRow,
};

/// At `position` (of the shown rows), `removed` rows are replaced by
/// `added` new ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Splice {
    pub(crate) position: usize,
    pub(crate) removed: usize,
    pub(crate) added: usize,
}

/// Search texts built elsewhere, by transaction id, each with the
/// transaction it was built from.
pub(crate) type SearchTexts = IdMap<u64, (Arc<Transaction>, Arc<str>)>;

/// More rows replaced in place than this many separate runs are announced
/// as one splice: each one costs the list view a little.
const MAX_SPLICES: usize = 32;

/// A change [`RowList::update`] can't make in place: a row moves (its date
/// changed) or one is added. The caller reloads instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NeedsReload;

/// What a change does to one transaction's row.
#[derive(Debug, Clone, PartialEq)]
enum RowChange {
    /// Gone, or no longer of the selected accounts.
    Remove,
    /// Shows something else, in the same place.
    Replace(Rc<TransactionRow>),
}

/// Whether the transaction rows by id and the filter's matches still hold
/// for new rows (see `RowList::replace_rows`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    Nothing,
    Everything,
}

/// The rows of the list and which are shown; see the module documentation.
#[derive(Debug, Default)]
pub(crate) struct RowList {
    rows: Vec<Row>,
    /// The transaction rows of `rows`, by id.
    by_id: IdMap<u64, Rc<TransactionRow>>,
    /// The names the rows were labelled with.
    names: RowNames,
    order: SortOrder,
    filter: RowFilter,
    /// What `filter` matches; `None` while it is inactive.
    matches: Option<Matches>,
    collapsed: IdSet<MonthKey>,
    /// Indices into `rows` of the rows shown, ascending.
    visible: Vec<usize>,
    /// The extremes of the rows' amounts (at least: one edited in place
    /// only widens them until the rows are next rebuilt), for the amount
    /// column's width.
    amounts: AmountRange,
    /// Every transaction row has its search text: known since the last
    /// look, and no row replaced or text forgotten since. Saves the look
    /// (a pass over the rows) on every letter typed.
    search_texts_complete: Cell<bool>,
}

impl RowList {
    /// Every row, shown or not, in display order.
    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// How many rows are shown.
    pub(crate) fn len(&self) -> usize {
        self.visible.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// Whether there are no rows at all (shown or not).
    pub(crate) fn has_no_rows(&self) -> bool {
        self.rows.is_empty()
    }

    /// The shown row at `position`.
    pub(crate) fn shown(&self, position: usize) -> Option<&Row> {
        self.visible.get(position).and_then(|&index| self.rows.get(index))
    }

    /// Whether `row` (one of [`Self::rows`]) is shown.
    pub(crate) fn is_shown(&self, row: &Row) -> bool {
        is_visible(row, self.matches.as_ref(), &self.collapsed)
    }

    /// Whether transaction `id` has a row (shown or not).
    pub(crate) fn contains(&self, id: u64) -> bool {
        self.by_id.contains_key(&id)
    }

    /// Where transaction `id` is shown, if it is.
    pub(crate) fn position_of(&self, id: u64) -> Option<usize> {
        let index = self.index_of(self.by_id.get(&id)?)?;
        self.visible.binary_search(&index).ok()
    }

    pub(crate) fn order(&self) -> SortOrder {
        self.order
    }

    pub(crate) fn filter(&self) -> &RowFilter {
        &self.filter
    }

    pub(crate) fn is_collapsed(&self, month: MonthKey) -> bool {
        self.collapsed.contains(&month)
    }

    /// The transaction rows whose search text isn't built yet (see
    /// `crate::search_warmup`).
    pub(crate) fn without_search_text(&self) -> impl Iterator<Item = &Rc<TransactionRow>> {
        self.rows.iter().filter_map(Row::transaction).filter(|row| !row.has_search_text())
    }

    /// Whether some transaction row lacks its search text.
    pub(crate) fn lacks_search_texts(&self) -> bool {
        if self.search_texts_complete.get() {
            return false;
        }
        let lacks = self.without_search_text().next().is_some();
        self.search_texts_complete.set(!lacks);
        lacks
    }

    /// Frees the rows' search texts (no search needs them).
    pub(crate) fn forget_search_texts(&self) {
        self.search_texts_complete.set(false);
        for row in self.rows.iter().filter_map(Row::transaction) {
            row.forget_search_text();
        }
    }

    /// Every shown row changed (e.g. the number format did): to show
    /// again as they are.
    pub(crate) fn everything(&self) -> Vec<Splice> {
        match self.len() {
            0 => Vec::new(),
            len => vec![Splice { position: 0, removed: len, added: len }],
        }
    }

    /// Shows `transactions` (of the selected accounts, newest first, see
    /// `Database::transactions_newest_first`) labelled with `names` and
    /// `analysis`, keeping the rows that still show their transaction.
    pub(crate) fn reload(
        &mut self,
        transactions: &[&Arc<Transaction>],
        names: RowNames,
        analysis: Option<&Analysis>,
    ) -> Vec<Splice> {
        self.reload_with_search_texts(transactions, names, analysis, &SearchTexts::default())
    }

    /// [`Self::reload`] with search texts built elsewhere (see
    /// `crate::search_warmup`): a new row whose transaction has its text in
    /// `texts` takes it there instead of building it for the filter.
    pub(crate) fn reload_with_search_texts(
        &mut self,
        transactions: &[&Arc<Transaction>],
        names: RowNames,
        analysis: Option<&Analysis>,
        texts: &SearchTexts,
    ) -> Vec<Splice> {
        let rows = build_rows(transactions, self.order, &names, analysis, &self.by_id);
        if !texts.is_empty() {
            for row in rows.iter().filter_map(Row::transaction).filter(|row| !row.has_search_text()) {
                if let Some((tx, text)) = texts.get(&row.id) {
                    if Arc::ptr_eq(tx, &row.tx) {
                        row.set_search_text(Arc::clone(text));
                    }
                }
            }
        }
        self.names = names;
        self.replace_rows(rows, Kept::Nothing)
    }

    /// The least and greatest amounts in the list, filtered out or not.
    pub(crate) fn amounts(&self) -> &AmountRange {
        &self.amounts
    }

    /// The transactions of `transactions` whose rows a reload would make
    /// without their search text: a row keeps its text only while it shows
    /// the same transaction.
    pub(crate) fn lacking_search_texts(&self, transactions: &[&Arc<Transaction>]) -> Vec<Arc<Transaction>> {
        let kept = |tx: &Arc<Transaction>| {
            self.by_id.get(&tx.id).is_some_and(|row| Arc::ptr_eq(&row.tx, tx) && row.has_search_text())
        };
        transactions.iter().filter(|tx| !kept(tx)).map(|tx| Arc::clone(tx)).collect()
    }

    /// Updates the rows of the transactions `ids` from `database`, where
    /// `in_scope` says which transactions the list shows: edits in place,
    /// removes the gone ones (and headings left empty). Relabels every
    /// row first if `names` differ from the ones the rows show. Changes
    /// nothing and asks for a reload if a row would move or be added.
    pub(crate) fn update(
        &mut self,
        database: &Database,
        in_scope: impl Fn(&Transaction) -> bool,
        ids: &HashSet<u64>,
        names: RowNames,
        analysis: Option<&Analysis>,
    ) -> Result<Vec<Splice>, NeedsReload> {
        let current: HashMap<u64, &Arc<Transaction>> = if ids.is_empty() {
            HashMap::new()
        } else {
            database.transactions.iter_shared().filter(|tx| ids.contains(&tx.id)).map(|tx| (tx.id, tx)).collect()
        };
        let mut changes = Vec::new();
        for &id in ids {
            let tx = current.get(&id).copied().filter(|tx| in_scope(tx));
            match (self.by_id.get(&id), tx) {
                (None, None) => {}
                (None, Some(_)) => return Err(NeedsReload),
                (Some(_), None) => changes.push((id, RowChange::Remove)),
                (Some(row), Some(tx)) if row.date != tx.booking_date => return Err(NeedsReload),
                (Some(row), Some(tx)) => {
                    let new = row_for(tx, &names, analysis, Some(row));
                    if !Rc::ptr_eq(row, &new) {
                        changes.push((id, RowChange::Replace(new)));
                    }
                }
            }
        }
        if names != self.names {
            // Other names may change any row: one pass relabels them all
            // (with the changes above), announced as one splice.
            let changes: HashMap<u64, RowChange> = changes.into_iter().collect();
            let rows = self.rows.iter().filter_map(Row::transaction).filter_map(|row| match changes.get(&row.id) {
                Some(RowChange::Remove) => None,
                Some(RowChange::Replace(new)) => Some(Rc::clone(new)),
                None => Some(row_for(&row.tx, &names, analysis, Some(row))),
            });
            let rows = group(rows, self.by_id.len());
            self.names = names;
            return Ok(self.replace_rows(rows, Kept::Nothing));
        }
        if changes.iter().any(|(_, change)| matches!(change, RowChange::Remove)) {
            let changes: HashMap<u64, RowChange> = changes.into_iter().collect();
            let rows = self.rows.iter().filter_map(Row::transaction).filter_map(|row| match changes.get(&row.id) {
                Some(RowChange::Remove) => None,
                Some(RowChange::Replace(new)) => Some(Rc::clone(new)),
                None => Some(Rc::clone(row)),
            });
            let rows = group(rows, self.by_id.len());
            for (id, change) in changes {
                let old = self.by_id.remove(&id);
                if let (Some(matches), Some(old)) = (&mut self.matches, &old) {
                    matches.remove(old);
                }
                if let RowChange::Replace(new) = change {
                    if let Some(matches) = &mut self.matches {
                        matches.add(&new, &self.filter);
                    }
                    self.by_id.insert(id, new);
                }
            }
            return Ok(self.replace_rows(rows, Kept::Everything));
        }
        let replacements = changes.into_iter().filter_map(|(_, change)| match change {
            RowChange::Replace(new) => Some(new),
            RowChange::Remove => None,
        });
        Ok(self.replace_in_place(replacements))
    }

    /// Labels every row with what `analysis` and `names` say now; the
    /// transactions are unchanged (e.g. the first analysis arrived).
    pub(crate) fn relabel(&mut self, names: RowNames, analysis: Option<&Analysis>) -> Vec<Splice> {
        if names != self.names {
            let rows =
                self.rows.iter().filter_map(Row::transaction).map(|row| row_for(&row.tx, &names, analysis, Some(row)));
            let rows = group(rows, self.by_id.len());
            self.names = names;
            return self.replace_rows(rows, Kept::Nothing);
        }
        let replacements: Vec<Rc<TransactionRow>> = self
            .rows
            .iter()
            .filter_map(Row::transaction)
            .filter_map(|row| {
                let new = row_for(&row.tx, &names, analysis, Some(row));
                (!Rc::ptr_eq(row, &new)).then_some(new)
            })
            .collect();
        self.replace_in_place(replacements)
    }

    /// Narrows the list to what `filter` matches.
    pub(crate) fn set_filter(&mut self, filter: RowFilter) -> Vec<Splice> {
        let strictness = strictness(&self.filter, &filter);
        self.filter = filter;
        if strictness == Strictness::Same {
            return Vec::new();
        }
        self.matches = match (self.filter.is_active(), self.matches.take()) {
            (false, _) => None,
            (true, Some(old)) if strictness == Strictness::Stricter => {
                // Only what matched before can match now: few of them
                // looked up by id, many in the rows' order (which keeps the
                // pass through memory in order).
                let narrowed = if old.len() < self.by_id.len() / 16 {
                    Matches::of_rows(old.ids().filter_map(|id| self.by_id.get(&id)), &self.filter)
                } else {
                    let rows = self.rows.iter().filter_map(Row::transaction);
                    Matches::of_rows(rows.filter(|row| old.contains(row.id)), &self.filter)
                };
                Some(narrowed)
            }
            (true, _) => Some(Matches::of(&self.rows, &self.filter)),
        };
        self.refresh_visible(&[])
    }

    /// Collapses month `month` (only its heading shows) or expands it.
    pub(crate) fn set_collapsed(&mut self, month: MonthKey, collapsed: bool) -> Vec<Splice> {
        let changed = if collapsed { self.collapsed.insert(month) } else { self.collapsed.remove(&month) };
        if !changed {
            return Vec::new();
        }
        self.refresh_visible(&[])
    }

    /// Collapses every month.
    pub(crate) fn collapse_all(&mut self) -> Vec<Splice> {
        let months: Vec<MonthKey> = self
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Month(key) => Some(*key),
                _ => None,
            })
            .collect();
        self.collapsed.extend(months);
        self.refresh_visible(&[])
    }

    /// Expands every month.
    pub(crate) fn expand_all(&mut self) -> Vec<Splice> {
        if self.collapsed.is_empty() {
            return Vec::new();
        }
        self.collapsed.clear();
        self.refresh_visible(&[])
    }

    /// Shows the rows in `order`.
    pub(crate) fn set_order(&mut self, order: SortOrder) -> Vec<Splice> {
        if self.order == order {
            return Vec::new();
        }
        self.order = order;
        let rows = reversed(&self.rows);
        self.replace_rows(rows, Kept::Everything)
    }

    /// Forgets every row, the filter and the collapsed months.
    pub(crate) fn clear(&mut self) -> Vec<Splice> {
        let removed = self.len();
        *self = RowList { order: self.order, ..RowList::default() };
        if removed == 0 {
            Vec::new()
        } else {
            vec![Splice { position: 0, removed, added: 0 }]
        }
    }

    /// Where the row of `row`'s transaction is in `rows`: after the
    /// heading of its day, found by date.
    fn index_of(&self, row: &TransactionRow) -> Option<usize> {
        let date = row.date;
        let month = month_of(date);
        let before = |candidate: &Row| match (self.order, candidate) {
            (SortOrder::NewestFirst, Row::Month(key)) => *key >= month,
            (SortOrder::NewestFirst, Row::Day(day)) => *day > date,
            (SortOrder::NewestFirst, Row::Transaction(other)) => other.date > date,
            (SortOrder::OldestFirst, Row::Month(key)) => *key <= month,
            (SortOrder::OldestFirst, Row::Day(day)) => *day < date,
            (SortOrder::OldestFirst, Row::Transaction(other)) => other.date < date,
        };
        let start = self.rows.partition_point(before);
        let mut day = self.rows.get(start..)?.iter().skip(1).take_while(|candidate| is_on(candidate, date));
        day.position(|candidate| matches!(candidate, Row::Transaction(other) if other.id == row.id))
            .map(|offset| start + 1 + offset)
    }

    /// Replaces the rows of `replacements`' transactions, which keep their
    /// dates, in place.
    fn replace_in_place(&mut self, replacements: impl IntoIterator<Item = Rc<TransactionRow>>) -> Vec<Splice> {
        self.search_texts_complete.set(false);
        let mut replaced = Vec::new();
        let mut visibility_changed = false;
        for new in replacements {
            let Some(old) = self.by_id.get(&new.id).cloned() else { continue };
            let Some(index) = self.index_of(&old) else {
                debug_assert!(false, "row {} not found by its date", new.id);
                continue;
            };
            if let Some(matches) = &mut self.matches {
                let was = matches.remove(&old);
                visibility_changed |= was != matches.add(&new, &self.filter);
            }
            self.amounts.include(new.tx.amount);
            self.rows[index] = Row::Transaction(Rc::clone(&new));
            self.by_id.insert(new.id, new);
            replaced.push(index);
        }
        replaced.sort_unstable();
        if visibility_changed {
            self.refresh_visible(&replaced)
        } else {
            self.replaced_splices(&replaced)
        }
    }

    /// Takes `rows` instead of the current ones (any change), and returns
    /// the one splice of the shown rows that differs. With
    /// `Kept::Everything` the caller already updated `by_id` and `matches`
    /// for them.
    fn replace_rows(&mut self, rows: Vec<Row>, kept: Kept) -> Vec<Splice> {
        self.search_texts_complete.set(false);
        self.amounts = AmountRange::of(rows.iter().filter_map(Row::transaction).map(|row| row.tx.amount));
        let old_rows = std::mem::replace(&mut self.rows, rows);
        let old_visible = std::mem::take(&mut self.visible);
        if kept == Kept::Nothing {
            self.by_id = rows_by_id(&self.rows);
            self.matches = self.filter.is_active().then(|| Matches::of(&self.rows, &self.filter));
        }
        self.visible = self.compute_visible();
        let old = old_visible.iter().map(|&index| &old_rows[index]);
        let new = self.visible.iter().map(|&index| &self.rows[index]);
        single_splice(old, new, old_visible.len(), self.visible.len()).into_iter().collect()
    }

    /// Recomputes which rows are shown (the rows at the indices `replaced`
    /// changed in place, the others are the same), and returns the
    /// splices that differ.
    fn refresh_visible(&mut self, replaced: &[usize]) -> Vec<Splice> {
        let new = self.compute_visible();
        if new == self.visible {
            return self.replaced_splices(replaced);
        }
        let old = std::mem::replace(&mut self.visible, new);
        let new = &self.visible;
        let same = |a: &usize, b: &usize| a == b && replaced.binary_search(b).is_err();
        let prefix = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
        let max_suffix = old.len().min(new.len()) - prefix;
        let suffix = old.iter().rev().zip(new.iter().rev()).take(max_suffix).take_while(|(a, b)| same(a, b)).count();
        vec![Splice { position: prefix, removed: old.len() - prefix - suffix, added: new.len() - prefix - suffix }]
    }

    /// The splices of the shown rows at the (sorted) indices `replaced`,
    /// shown rows staying the same: one per run of neighbours, or one
    /// over all of them if there are many runs.
    fn replaced_splices(&self, replaced: &[usize]) -> Vec<Splice> {
        let positions = replaced.iter().filter_map(|index| self.visible.binary_search(index).ok());
        let mut runs: Vec<Splice> = Vec::new();
        for position in positions {
            match runs.last_mut() {
                Some(run) if run.position + run.added == position => {
                    run.removed += 1;
                    run.added += 1;
                }
                Some(run) if run.position + run.added > position => {}
                _ => runs.push(Splice { position, removed: 1, added: 1 }),
            }
        }
        if runs.len() > MAX_SPLICES {
            let (first, last) = (runs[0].position, runs[runs.len() - 1]);
            let len = last.position + last.added - first;
            return vec![Splice { position: first, removed: len, added: len }];
        }
        runs
    }

    fn compute_visible(&self) -> Vec<usize> {
        if self.matches.is_none() && self.collapsed.is_empty() {
            return (0..self.rows.len()).collect();
        }
        let shown = |(_, row): &(usize, &Row)| is_visible(row, self.matches.as_ref(), &self.collapsed);
        self.rows.iter().enumerate().filter(shown).map(|(index, _)| index).collect()
    }
}

/// What the Transactions tab has yet to catch up with: it updates only
/// while it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pending {
    /// Read every row from the database again.
    reload: bool,
    /// Label every row again (the analysis was replaced as a whole).
    relabel: bool,
    /// Update the rows of these transactions.
    rows: HashSet<u64>,
}

/// How the Transactions tab catches up; see [`Pending::take`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CatchUp {
    Nothing,
    Reload,
    /// Relabel every row (if `relabel`), then update those of `rows`.
    Update {
        relabel: bool,
        rows: HashSet<u64>,
    },
}

impl Default for Pending {
    /// Nothing shown yet: everything to load.
    fn default() -> Self {
        Pending::reload()
    }
}

impl Pending {
    /// Everything to load again.
    pub(crate) fn reload() -> Self {
        Pending { reload: true, relabel: false, rows: HashSet::new() }
    }

    /// The database changed, touching `touched`.
    pub(crate) fn changed(&mut self, touched: &Touched) {
        match touched {
            Touched::Any => *self = Pending::reload(),
            Touched::Only(ids) => self.add_rows(ids),
        }
    }

    /// A new analysis was published that changed `touched`.
    pub(crate) fn analysis_changed(&mut self, touched: &Touched) {
        match touched {
            Touched::Any => self.relabel = true,
            Touched::Only(ids) => self.add_rows(ids),
        }
    }

    fn add_rows(&mut self, ids: &HashSet<u64>) {
        if !self.reload {
            self.rows.extend(ids);
        }
    }

    /// What to do now, leaving nothing pending.
    pub(crate) fn take(&mut self) -> CatchUp {
        let Pending { reload, relabel, rows } = std::mem::replace(self, Pending::none());
        if reload {
            CatchUp::Reload
        } else if relabel || !rows.is_empty() {
            CatchUp::Update { relabel, rows }
        } else {
            CatchUp::Nothing
        }
    }

    /// Nothing to catch up with.
    pub(crate) fn none() -> Self {
        Pending { reload: false, relabel: false, rows: HashSet::new() }
    }

    pub(crate) fn is_none(&self) -> bool {
        *self == Pending::none()
    }
}

/// Whether `row` belongs to the day `date`: its heading or one of its
/// transactions.
fn is_on(row: &Row, date: Date) -> bool {
    match row {
        Row::Day(day) => *day == date,
        Row::Transaction(row) => row.date == date,
        Row::Month(_) => false,
    }
}

/// The one contiguous range in which the rows `old` and `new` differ, or
/// `None` if they are equal.
fn single_splice<'a>(
    old: impl DoubleEndedIterator<Item = &'a Row> + Clone,
    new: impl DoubleEndedIterator<Item = &'a Row> + Clone,
    old_len: usize,
    new_len: usize,
) -> Option<Splice> {
    let prefix = old.clone().zip(new.clone()).take_while(|(a, b)| a == b).count();
    if prefix == old_len && prefix == new_len {
        return None;
    }
    let max_suffix = old_len.min(new_len) - prefix;
    let suffix = old.rev().zip(new.rev()).take(max_suffix).take_while(|(a, b)| a == b).count();
    Some(Splice { position: prefix, removed: old_len - prefix - suffix, added: new_len - prefix - suffix })
}

#[cfg(test)]
mod tests;
