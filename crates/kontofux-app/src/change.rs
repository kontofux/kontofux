/* change.rs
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

// What a change to the session database touched, so that each window
// refreshes only the views that show it (see `App::mutate`), and, where
// the change knows them, which transactions: the Transactions tab then
// updates only their rows (see `crate::row_list`).

use std::collections::HashSet;
use std::rc::Rc;

use kontofux_core::extras::keys;
use kontofux_core::{Database, Transaction};

/// The kind of a change to the session database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Accounts, groups, transactions or securities account data, and with
    /// them balances: everything the main window shows may differ.
    Ledger,
    /// What transactions count under in reports: categories, rules, a
    /// transaction's chosen category, switched-off built-in rules.
    Categorisation,
    /// How reports are laid out: the period mode and the salary choice.
    ReportSettings,
    /// Only marks on transactions that the transaction list shows (the
    /// "Reviewed" mark), or their details: no balance or total changes.
    TransactionMarks,
    /// Only what the account sidebar and the Statements tab show besides
    /// balances: stored statements, bank links, remembered deletions, the
    /// order of accounts and groups, groups without accounts, whether a
    /// group shows its total. The Holdings tab shows the order of its
    /// depots.
    Sidebar,
    /// Nothing the main window shows: payment orders, connection settings,
    /// banking backend state, the address book's contacts (changed only
    /// as `Hidden`, see [`Changed::may_touch_contacts`]).
    Hidden,
}

/// Which transactions a change touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Touched {
    /// Not known: any transaction, and what rows show besides them
    /// (category and account names), may differ.
    Any,
    /// Only these transactions were added, edited or removed; nothing
    /// else a transaction row shows changed.
    Only(Rc<HashSet<u64>>),
}

/// A change to the session database: its kind and the transactions it
/// touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub kind: Change,
    pub transactions: Touched,
}

impl From<Change> for Changed {
    fn from(kind: Change) -> Self {
        Changed { kind, transactions: Touched::Any }
    }
}

impl Changed {
    /// Whether the address book's contacts may differ after this change:
    /// they are changed only as [`Change::Hidden`], and a change of the
    /// whole ledger (an undo restores everything) may bring them back.
    /// An open address book lists them anew only then.
    pub fn may_touch_contacts(&self) -> bool {
        match self.kind {
            Change::Hidden => true,
            Change::Ledger => self.transactions == Touched::Any,
            Change::Categorisation | Change::ReportSettings | Change::TransactionMarks | Change::Sidebar => false,
        }
    }
}

/// Which parts of the main window need refreshing.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Views {
    pub sidebar: bool,
    /// The summary and the balance chart.
    pub overview: bool,
    pub transactions: bool,
    /// The Holdings tab, which also shows its depots' names and order.
    pub holdings: bool,
    /// The Reports tab, which shows the analysis (the GNOME app's
    /// `analysis`): a
    /// change it shows needs a new one.
    pub reports: bool,
    /// The Statements tab.
    pub statements: bool,
}

impl Views {
    pub const ALL: Views =
        Views { sidebar: true, overview: true, transactions: true, holdings: true, reports: true, statements: true };
}

impl Change {
    /// The change of marking transactions as transfers or as none: with a
    /// securities account, a mark can also link or unlink the payment of
    /// one of its entries (`Database::match_depot_payments`), which its
    /// Holdings tab shows.
    pub fn of_transfer_marks(has_depots: bool) -> Change {
        if has_depots {
            Change::Ledger
        } else {
            Change::Categorisation
        }
    }

    /// The change of marking the transactions `ids` as reviewed or not: where
    /// one may be there twice, that also decides since when its account's
    /// balance is known (`Database::balance_traces`).
    pub fn of_review(database: &Database, ids: &HashSet<u64>, reviewed: bool) -> Change {
        let confirms = |tx: &Transaction| tx.extras.has(keys::POSSIBLE_DUPLICATE);
        if (reviewed && database.transactions_with_ids(ids).any(confirms)) || database.review_decides_pairs(ids) {
            Change::Ledger
        } else {
            Change::TransactionMarks
        }
    }

    /// This change, made to the transactions `ids` only (see
    /// [`Touched::Only`]).
    pub fn on(self, ids: impl IntoIterator<Item = u64>) -> Changed {
        Changed { kind: self, transactions: Touched::Only(Rc::new(ids.into_iter().collect())) }
    }

    /// The views that show what this change touched.
    pub fn views(self) -> Views {
        match self {
            Change::Ledger => Views::ALL,
            // The transaction list shows each transaction's category.
            Change::Categorisation => Views { transactions: true, reports: true, ..Views::default() },
            Change::ReportSettings => Views { reports: true, ..Views::default() },
            Change::TransactionMarks => Views { transactions: true, ..Views::default() },
            Change::Sidebar => Views { sidebar: true, holdings: true, statements: true, ..Views::default() },
            Change::Hidden => Views::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_change_refreshes_exactly_the_views_that_show_it() {
        assert_eq!(Change::Ledger.views(), Views::ALL);
        let views = |sidebar, overview, transactions, reports| Views {
            sidebar,
            overview,
            transactions,
            // Depot data changes with the ledger only, the depots' names and
            // order with the sidebar.
            holdings: sidebar,
            reports,
            // What the sidebar tells about accounts but their balances.
            statements: sidebar,
        };
        assert_eq!(Change::Ledger.views(), views(true, true, true, true));
        assert_eq!(Change::Categorisation.views(), views(false, false, true, true));
        assert_eq!(Change::ReportSettings.views(), views(false, false, false, true));
        assert_eq!(Change::TransactionMarks.views(), views(false, false, true, false));
        assert_eq!(Change::Sidebar.views(), views(true, false, false, false));
        assert_eq!(Change::Hidden.views(), Views::default());
    }

    #[test]
    fn a_change_names_the_transactions_it_touched_only_when_asked_to() {
        assert_eq!(Changed::from(Change::Ledger), Changed { kind: Change::Ledger, transactions: Touched::Any });
        assert_eq!(
            Change::TransactionMarks.on([3, 1, 3]),
            Changed { kind: Change::TransactionMarks, transactions: Touched::Only(Rc::new([1, 3].into())) }
        );
    }

    #[test]
    fn only_hidden_changes_and_changes_of_everything_may_touch_contacts() {
        let touching = [
            (Changed::from(Change::Hidden), true),
            (Changed::from(Change::Ledger), true),
            (Change::Ledger.on([1]), false),
            (Changed::from(Change::Categorisation), false),
            (Change::TransactionMarks.on([1]), false),
            (Changed::from(Change::TransactionMarks), false),
            (Changed::from(Change::ReportSettings), false),
            (Changed::from(Change::Sidebar), false),
        ];
        for (change, may) in touching {
            assert_eq!(change.may_touch_contacts(), may, "{change:?}");
        }
    }

    #[test]
    fn transfer_marks_refresh_the_holdings_only_with_a_securities_account() {
        assert_eq!(Change::of_transfer_marks(false), Change::Categorisation);
        assert_eq!(Change::of_transfer_marks(true), Change::Ledger);
    }

    #[test]
    fn confirming_a_possible_duplicate_refreshes_the_balances() {
        let mut database = kontofux_core::test_support::demo_database(kontofux_core::Date::new(2026, 12, 17).unwrap());
        let ids: Vec<u64> = database.transactions.iter().map(|tx| tx.id).take(2).collect();
        let mut marked = database.transaction(ids[0]).unwrap().extras.edit();
        marked.mark(keys::POSSIBLE_DUPLICATE, true);
        database.transaction_mut(ids[0]).unwrap().extras = marked.build();
        let of = |ids: &[u64], reviewed| Change::of_review(&database, &ids.iter().copied().collect(), reviewed);
        assert_eq!(of(&ids, true), Change::Ledger);
        assert_eq!(of(&ids, false), Change::TransactionMarks, "the mark stays");
        assert_eq!(of(&ids[1..], true), Change::TransactionMarks);
    }

    /// Two bookings of one amount from two sources: whether one was reviewed
    /// decides since when the balance is known, both when it is marked and
    /// when the mark goes.
    #[test]
    fn reviewing_what_may_be_there_twice_refreshes_the_balances_either_way() {
        use kontofux_core::{ImportFormat, TransactionSource};
        let mut database = kontofux_core::test_support::demo_database(kontofux_core::Date::new(2026, 12, 17).unwrap());
        let ids: Vec<u64> = database.transactions.iter().map(|tx| tx.id).take(3).collect();
        let (first, sources) = (
            database.transaction(ids[0]).unwrap().clone(),
            [TransactionSource::FileImport(ImportFormat::Csv), TransactionSource::BankSync { connection_id: 1 }],
        );
        for (id, source) in ids.iter().zip(sources) {
            let tx = database.transaction_mut(*id).unwrap();
            *tx = Transaction { id: *id, ..first.clone() };
            tx.provenance.source = source;
        }
        for reviewed in [true, false] {
            for id in &ids[..2] {
                assert_eq!(Change::of_review(&database, &[*id].into(), reviewed), Change::Ledger, "{reviewed}");
            }
            assert_eq!(Change::of_review(&database, &[ids[2]].into(), reviewed), Change::TransactionMarks);
        }
    }
}
