/* row_list/tests.rs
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

use std::time::{Duration, Instant};

use kontofux_core::reports::{CategoryColor, CategoryPlacement, CategoryRole};
use kontofux_core::test_support::{big_database, BigDatabase, BIG, HUGE};
use kontofux_core::{AccountType, Currency, Money};

use super::*;

/// What the list view has: the shown rows, changed only by the splices it
/// was told about.
struct Screen(Vec<Row>);

impl Screen {
    fn apply(&mut self, list: &RowList, splices: &[Splice]) {
        for &Splice { position, removed, added } in splices {
            let new = (position..position + added).map(|position| list.shown(position).unwrap().clone());
            self.0.splice(position..position + removed, new);
        }
    }
}

fn shown(list: &RowList) -> Vec<Row> {
    (0..list.len()).map(|position| list.shown(position).unwrap().clone()).collect()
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

fn in_scope(scope: Option<&[u64]>) -> impl Fn(&Transaction) -> bool + '_ {
    move |tx| scope.is_none_or(|ids| ids.contains(&tx.account_id))
}

fn loaded(database: &Database, scope: Option<&[u64]>) -> RowList {
    let mut list = RowList::default();
    list.reload(&database.transactions_newest_first(scope), RowNames::of(database), None);
    list
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// Two accounts; account 1 has transactions 1 and 2 on 3 May, 3 on
/// 2 May and 4 alone in April; account 2 has 5 on 2 May.
fn small() -> Database {
    let mut database = Database::default();
    database
        .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Test Category", CategoryColor::Green)
        .unwrap();
    let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    let savings = database.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
    for (account, day, counterparty) in [
        (giro, (2026, 5, 3), "REWE"),
        (giro, (2026, 5, 3), "Aral"),
        (giro, (2026, 5, 2), "Bahn"),
        (giro, (2026, 4, 1), "Rent"),
    ]
    .into_iter()
    .chain([(savings, (2026, 5, 2), "Interest")])
    {
        let tx = Transaction {
            counterparty: counterparty.into(),
            booking_date: Date::new(day.0, day.1, day.2).unwrap(),
            amount: eur(-100),
            ..Transaction::default()
        };
        database.add_transaction(account, tx).unwrap();
    }
    database
}

#[test]
fn the_amount_column_has_room_for_the_amounts_loaded_or_edited_since() {
    let settings = kontofux_core::Settings::default();
    let mut database = small();
    let mut list = loaded(&database, None);
    let least = list.amounts().chars(settings);

    database.transaction_mut(5).unwrap().amount = eur(-1_234_567_890);
    list.update(&database, in_scope(None), &[5].into(), RowNames::of(&database), None).unwrap();
    let widest = i32::try_from("-12.345.678,90 €".chars().count()).unwrap();
    assert_eq!(list.amounts().chars(settings), widest, "edited in place");
    let mut filter = RowFilter::default();
    filter.set_search("rewe");
    list.set_filter(filter);
    assert_eq!(list.amounts().chars(settings), widest, "a search moves no column");
    list.reload(&database.transactions_newest_first(Some(&[1])), RowNames::of(&database), None);
    assert_eq!(list.amounts().chars(settings), least, "another account");
}

#[test]
fn rows_are_found_by_date_in_either_order() {
    let database = small();
    let mut list = loaded(&database, None);

    assert_eq!(shape(list.rows()), ["M2026-5", "D3", "T1", "T2", "D2", "T3", "T5", "M2026-4", "D1", "T4"]);
    assert_eq!([1, 2, 3, 5, 4].map(|id| list.position_of(id)), [2, 3, 5, 6, 9].map(Some));
    list.set_order(SortOrder::OldestFirst);
    assert_eq!(shape(list.rows()), ["M2026-4", "D1", "T4", "M2026-5", "D2", "T5", "T3", "D3", "T2", "T1"]);
    assert_eq!([4, 5, 3, 2, 1].map(|id| list.position_of(id)), [2, 5, 6, 8, 9].map(Some));
    list.set_collapsed((2026, 4), true);
    assert_eq!(list.position_of(4), None, "hidden");
    assert_eq!(list.position_of(1), Some(7));
    assert_eq!(list.position_of(99), None);
}

/// Changes transaction `id` with `f`; it touched `id`.
fn edit(database: &mut Database, id: u64, f: fn(&mut Transaction)) -> Vec<u64> {
    f(database.transaction_mut(id).unwrap());
    vec![id]
}

/// A change to transaction(s) of `small()`, and what updating the list
/// of `scope` must do: the splices, or ask for a reload.
struct Case {
    name: &'static str,
    scope: Option<&'static [u64]>,
    change: fn(&mut Database) -> Vec<u64>,
    expected: Result<Vec<Splice>, NeedsReload>,
}

fn one(position: usize, removed: usize, added: usize) -> Result<Vec<Splice>, NeedsReload> {
    Ok(vec![Splice { position, removed, added }])
}

#[test]
fn each_change_updates_exactly_the_rows_it_touched() {
    let cases = [
        Case {
            name: "marked reviewed",
            scope: None,
            change: |db| edit(db, 3, |tx| tx.checkmark = true),
            expected: one(5, 1, 1),
        },
        Case {
            name: "a note",
            scope: None,
            change: |db| edit(db, 2, |tx| tx.comment = Some("note".into())),
            expected: one(3, 1, 1),
        },
        Case {
            name: "a category",
            scope: None,
            change: |db| {
                let id = db.categories().last().unwrap().id;
                db.set_transaction_category(1, Some(id)).unwrap();
                vec![1]
            },
            expected: one(2, 1, 1),
        },
        Case {
            name: "two neighbours",
            scope: None,
            change: |db| {
                db.set_transactions_reviewed(&[1, 2].into(), true);
                vec![1, 2]
            },
            expected: one(2, 2, 2),
        },
        Case {
            name: "two apart",
            scope: None,
            change: |db| {
                db.set_transactions_reviewed(&[1, 4].into(), true);
                vec![1, 4]
            },
            expected: Ok(vec![
                Splice { position: 2, removed: 1, added: 1 },
                Splice { position: 9, removed: 1, added: 1 },
            ]),
        },
        Case {
            name: "deleted, its day stays",
            scope: None,
            change: |db| {
                db.remove_transaction(2).unwrap();
                vec![2]
            },
            expected: one(3, 1, 0),
        },
        Case {
            name: "the last of its month deleted",
            scope: None,
            change: |db| {
                db.remove_transaction(4).unwrap();
                vec![4]
            },
            expected: one(7, 3, 0),
        },
        Case {
            name: "moved to an account not shown",
            scope: Some(&[1]),
            change: |db| {
                let tx = db.transaction(3).unwrap().clone();
                db.update_transaction(3, 2, tx).unwrap();
                vec![3]
            },
            expected: one(4, 2, 0),
        },
        Case {
            name: "moved to an account shown",
            scope: Some(&[1]),
            change: |db| {
                let tx = db.transaction(5).unwrap().clone();
                db.update_transaction(5, 1, tx).unwrap();
                vec![5]
            },
            expected: Err(NeedsReload),
        },
        Case {
            name: "another date",
            scope: None,
            change: |db| edit(db, 1, |tx| tx.booking_date = Date::new(2026, 5, 1).unwrap()),
            expected: Err(NeedsReload),
        },
        Case {
            name: "added",
            scope: None,
            change: |db| vec![db.add_transaction(1, Transaction::default()).unwrap()],
            expected: Err(NeedsReload),
        },
        Case { name: "not changed after all", scope: None, change: |_| vec![1], expected: Ok(Vec::new()) },
        Case { name: "unknown", scope: None, change: |_| vec![99], expected: Ok(Vec::new()) },
        Case {
            name: "of an account not shown",
            scope: Some(&[1]),
            change: |db| edit(db, 5, |tx| tx.checkmark = true),
            expected: Ok(Vec::new()),
        },
    ];
    for case in cases {
        let mut database = small();
        let mut list = loaded(&database, case.scope);
        let before = list.rows().to_vec();
        let ids: HashSet<u64> = (case.change)(&mut database).into_iter().collect();

        let result = list.update(&database, in_scope(case.scope), &ids, RowNames::of(&database), None);

        assert_eq!(result, case.expected, "{}", case.name);
        if result.is_err() {
            assert_eq!(list.rows(), before, "{}: nothing changed", case.name);
            continue;
        }
        let fresh = loaded(&database, case.scope);
        assert_eq!(list.rows(), fresh.rows(), "{}: as if loaded", case.name);
        let kept = before.iter().filter_map(Row::transaction).filter(|row| !ids.contains(&row.id));
        for row in kept {
            let now = list.rows().iter().filter_map(Row::transaction).find(|now| now.id == row.id).unwrap();
            assert!(Rc::ptr_eq(row, now), "{}: row {} kept", case.name, row.id);
        }
    }
}

#[test]
fn an_update_under_a_filter_shows_and_hides_rows_and_their_headings() {
    let mut database = small();
    let mut list = loaded(&database, None);
    let mut filter = RowFilter::default();
    filter.unreviewed_only = true;
    list.set_filter(filter);
    let mut screen = Screen(shown(&list));

    database.transaction_mut(4).unwrap().checkmark = true;
    let splices = list.update(&database, in_scope(None), &[4].into(), RowNames::of(&database), None).unwrap();
    screen.apply(&list, &splices);

    assert_eq!(shape(&screen.0), ["M2026-5", "D3", "T1", "T2", "D2", "T3", "T5"]);
    database.transaction_mut(4).unwrap().checkmark = false;
    let splices = list.update(&database, in_scope(None), &[4].into(), RowNames::of(&database), None).unwrap();
    screen.apply(&list, &splices);
    assert_eq!(shape(&screen.0), shape(list.rows()));
}

#[test]
fn new_names_relabel_every_row_at_once() {
    let mut database = small();
    let category = database.categories().last().unwrap().id;
    database.set_transaction_category(1, Some(category)).unwrap();
    let mut list = loaded(&database, None);
    database.update_category(category, Some("Renamed"), CategoryColor::Blue).unwrap();
    let mut screen = Screen(shown(&list));

    let splices = list.update(&database, in_scope(None), &HashSet::new(), RowNames::of(&database), None).unwrap();
    screen.apply(&list, &splices);

    assert_eq!(splices, [Splice { position: 2, removed: 1, added: 1 }]);
    assert_eq!(list.rows(), loaded(&database, None).rows());
    assert_eq!(screen.0, shown(&list));
}

#[test]
fn a_stricter_search_looks_only_at_what_matched_and_gives_the_same() {
    let database = small();
    let mut list = loaded(&database, None);
    let search = |text: &str| {
        let mut filter = RowFilter::default();
        filter.set_search(text);
        filter
    };
    let mut screen = Screen(shown(&list));

    for text in ["r", "re", "rew", "re", "", "a", "ar", "aral"] {
        let splices = list.set_filter(search(text));
        screen.apply(&list, &splices);
        let mut fresh = loaded(&database, None);
        fresh.set_filter(search(text));
        assert_eq!(shown(&list), shown(&fresh), "{text}");
        assert_eq!(screen.0, shown(&list), "{text}");
        assert!(splices.len() <= 1, "a filter change is one splice");
    }
    assert_eq!(shape(&screen.0), ["M2026-5", "D3", "T2"]);
}

#[test]
fn collapsing_a_month_hides_its_rows_as_one_splice() {
    let database = small();
    let mut list = loaded(&database, None);

    assert_eq!(list.set_collapsed((2026, 5), true), [Splice { position: 1, removed: 6, added: 0 }]);
    assert_eq!(list.set_collapsed((2026, 5), true), [], "already");
    assert_eq!(shape(&shown(&list)), ["M2026-5", "M2026-4", "D1", "T4"]);
    assert_eq!(list.collapse_all(), [Splice { position: 2, removed: 2, added: 0 }]);
    assert_eq!(list.expand_all(), [Splice { position: 1, removed: 1, added: 9 }]);
    assert_eq!(list.expand_all(), []);
}

#[test]
fn many_scattered_edits_are_one_splice() {
    let mut database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 28 * 3 });
    let mut list = loaded(&database, None);
    let ids: HashSet<u64> = database.transactions.iter().map(|tx| tx.id).step_by(5).collect();
    for &id in &ids {
        database.transaction_mut(id).unwrap().comment = Some("seen".into());
    }

    let splices = list.update(&database, in_scope(None), &ids, RowNames::of(&database), None).unwrap();

    assert_eq!(splices.len(), 1);
    assert_eq!(splices[0].removed, splices[0].added);
    assert_eq!(list.rows(), loaded(&database, None).rows());
}

#[test]
fn the_list_knows_when_rows_lack_their_search_text() {
    let mut database = small();
    let mut list = loaded(&database, None);
    assert!(list.lacks_search_texts());
    assert_eq!(list.without_search_text().count(), 5);

    let mut filter = RowFilter::default();
    filter.set_search("re");
    list.set_filter(filter);
    assert!(!list.lacks_search_texts(), "a search over every row built them all");
    assert!(!list.lacks_search_texts(), "and knows it");

    // Edited without a search: its new row waits for the next one.
    list.set_filter(RowFilter::default());
    let ids = edit(&mut database, 2, |tx| tx.purpose = "Tanken".into());
    list.update(&database, in_scope(None), &ids.into_iter().collect(), RowNames::of(&database), None).unwrap();
    assert_eq!(list.without_search_text().map(|row| row.id).collect::<Vec<_>>(), [2], "the edited row's new one");
    assert!(list.lacks_search_texts());

    let mut filter = RowFilter::default();
    filter.set_search("tank");
    list.set_filter(filter);
    assert!(!list.lacks_search_texts());
    assert_eq!(list.position_of(2), Some(2), "found by its new purpose");

    list.forget_search_texts();
    assert_eq!(list.without_search_text().count(), 5);
    assert!(list.lacks_search_texts());
}

#[test]
fn a_reload_takes_search_texts_built_elsewhere_for_its_new_rows() {
    let database = small();
    let mut list = loaded(&database, Some(&[1]));
    let mut filter = RowFilter::default();
    filter.set_search("interest");
    list.set_filter(filter);
    let all = database.transactions_newest_first(None);

    let lacking = list.lacking_search_texts(&all);

    assert_eq!(lacking.iter().map(|tx| tx.id).collect::<Vec<_>>(), [5], "the rows shown keep theirs");
    let texts: SearchTexts = lacking
        .into_iter()
        .map(|tx| {
            let text = crate::search_text::transaction_text(&tx);
            (tx.id, (tx, text))
        })
        .collect();
    list.reload_with_search_texts(&all, RowNames::of(&database), None, &texts);
    assert!(!list.lacks_search_texts(), "every row has its text");
    assert_eq!(shape(&shown(&list)), ["M2026-5", "D2", "T5"]);
    assert!(list.lacking_search_texts(&all).is_empty());

    // A text built from another version of the transaction isn't taken.
    let mut edited = database.clone();
    let ids = edit(&mut edited, 5, |tx| tx.counterparty = "Zinsen".into());
    assert_eq!(ids, [5]);
    let all = edited.transactions_newest_first(None);
    assert_eq!(list.lacking_search_texts(&all).iter().map(|tx| tx.id).collect::<Vec<_>>(), [5]);
    list.reload_with_search_texts(&all, RowNames::of(&edited), None, &texts);
    assert_eq!(list.position_of(5), None, "its own text, built for the search, no longer matches");
}

#[test]
fn clearing_forgets_rows_filter_and_collapsed_months() {
    let database = small();
    let mut list = loaded(&database, None);
    list.set_collapsed((2026, 4), true);
    let mut filter = RowFilter::default();
    filter.set_search("re");
    list.set_filter(filter);
    let shown_before = list.len();

    assert_eq!(list.clear(), [Splice { position: 0, removed: shown_before, added: 0 }]);
    assert!(list.has_no_rows() && list.is_empty());
    assert_eq!(*list.filter(), RowFilter::default());
    assert!(!list.is_collapsed((2026, 4)));
    assert_eq!(list.clear(), []);
}

#[test]
fn the_tab_catches_up_with_everything_that_happened_while_hidden() {
    let ids = |ids: &[u64]| Touched::Only(Rc::new(ids.iter().copied().collect()));
    let update = |relabel, rows: &[u64]| CatchUp::Update { relabel, rows: rows.iter().copied().collect() };
    type Event = fn(&mut Pending, &Touched);
    let changed: Event = Pending::changed;
    let analysed: Event = Pending::analysis_changed;
    type Case = (&'static str, Vec<(Event, Touched)>, CatchUp);
    let cases: [Case; 6] = [
        ("nothing", vec![], CatchUp::Nothing),
        ("edits", vec![(changed, ids(&[1])), (changed, ids(&[2]))], update(false, &[1, 2])),
        ("an edit and its analysis", vec![(changed, ids(&[1])), (analysed, ids(&[1, 3]))], update(false, &[1, 3])),
        ("a first analysis", vec![(changed, ids(&[1])), (analysed, Touched::Any)], update(true, &[1])),
        ("anything", vec![(changed, ids(&[1])), (changed, Touched::Any), (changed, ids(&[2]))], CatchUp::Reload),
        ("anything, then analysed", vec![(changed, Touched::Any), (analysed, Touched::Any)], CatchUp::Reload),
    ];
    for (name, events, expected) in cases {
        let mut pending = Pending::none();
        for (event, touched) in &events {
            event(&mut pending, touched);
        }

        assert_eq!(pending.take(), expected, "{name}");
        assert!(pending.is_none(), "{name}: taken");
    }
    assert_eq!(Pending::default().take(), CatchUp::Reload, "nothing shown yet");
}

/// A small deterministic pseudo-random sequence.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next()).unwrap_or(0) % n.max(1)
    }
}

/// The list of a generated database through random changes, filters,
/// collapsed months and orders, checked after each step against a list
/// loaded from scratch, and the list view's copy kept by the splices.
struct Run {
    database: Database,
    scope: Option<Vec<u64>>,
    list: RowList,
    screen: Screen,
    filter: RowFilter,
    collapsed: HashSet<MonthKey>,
    random: Lcg,
    reloads: usize,
}

impl Run {
    fn new(shape: BigDatabase, scope: Option<Vec<u64>>, seed: u64) -> Self {
        let mut database = big_database(shape);
        database
            .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Test Category", CategoryColor::Green)
            .unwrap();
        let list = loaded(&database, scope.as_deref());
        let screen = Screen(shown(&list));
        Run {
            database,
            scope,
            list,
            screen,
            filter: RowFilter::default(),
            collapsed: HashSet::new(),
            random: Lcg(seed),
            reloads: 0,
        }
    }

    fn any_id(&mut self) -> u64 {
        let index = self.random.below(self.database.transactions.len());
        self.database.transactions[index].id
    }

    fn apply(&mut self, splices: &[Splice]) {
        self.screen.apply(&self.list, splices);
    }

    fn changed(&mut self, ids: HashSet<u64>) {
        let names = RowNames::of(&self.database);
        let scope = self.scope.clone();
        match self.list.update(&self.database, in_scope(scope.as_deref()), &ids, names, None) {
            Ok(splices) => self.apply(&splices),
            Err(NeedsReload) => self.reload(),
        }
    }

    fn reload(&mut self) {
        self.reloads += 1;
        let transactions = self.database.transactions_newest_first(self.scope.as_deref());
        let splices = self.list.reload(&transactions, RowNames::of(&self.database), None);
        self.apply(&splices);
    }

    fn edit(&mut self, f: impl FnOnce(&mut Transaction, &mut Lcg)) {
        let id = self.any_id();
        let mut random = Lcg(self.random.next());
        if let Some(tx) = self.database.transaction_mut(id) {
            f(tx, &mut random);
        }
        self.changed([id].into());
    }

    fn step(&mut self) {
        const NEEDLES: [&str; 9] = ["", "r", "re", "rew", "rewe", "a", "ar", "aral", "danke 1"];
        match self.random.below(16) {
            0..=2 => self.edit(|tx, _| tx.checkmark = !tx.checkmark),
            3 => self.edit(|tx, random| tx.comment = Some(format!("rewe {}", random.next()))),
            4 => {
                let category = self.database.categories().last().unwrap().id;
                let id = self.any_id();
                let choice = (self.random.below(2) == 0).then_some(category);
                self.database.set_transaction_category(id, choice).unwrap();
                self.changed([id].into());
            }
            5 => {
                let ids: HashSet<u64> = (0..5).map(|_| self.any_id()).collect();
                self.database.remove_transactions(&ids).unwrap();
                self.changed(ids);
            }
            6 => self.edit(|tx, random| {
                tx.booking_date = tx.booking_date.add_days(i64::try_from(random.below(40)).unwrap() - 20);
            }),
            7 => {
                let id = self.any_id();
                let account = 1 + u64::try_from(self.random.below(3)).unwrap();
                let tx = self.database.transaction(id).unwrap().clone();
                self.database.update_transaction(id, account, tx).unwrap();
                self.changed([id].into());
            }
            8 => {
                let date = self.database.transactions[self.random.below(10)].booking_date;
                let tx = Transaction { counterparty: "Aral".into(), booking_date: date, ..Transaction::default() };
                let id = self.database.add_transaction(1, tx).unwrap();
                self.changed([id].into());
            }
            9 | 10 => {
                self.filter.set_search(NEEDLES[self.random.below(NEEDLES.len())]);
                let splices = self.list.set_filter(self.filter.clone());
                self.apply(&splices);
            }
            11 => {
                self.filter.unreviewed_only = !self.filter.unreviewed_only;
                let splices = self.list.set_filter(self.filter.clone());
                self.apply(&splices);
            }
            12 => {
                self.filter.selection = match self.random.below(3) {
                    0 => None,
                    _ => Some(Rc::new((0..200).map(|_| self.any_id()).collect())),
                };
                let splices = self.list.set_filter(self.filter.clone());
                self.apply(&splices);
            }
            13 => {
                let month = month_of(
                    self.database.transactions[self.random.below(self.database.transactions.len())].booking_date,
                );
                let collapse = !self.collapsed.remove(&month);
                if collapse {
                    self.collapsed.insert(month);
                }
                let splices = self.list.set_collapsed(month, collapse);
                self.apply(&splices);
            }
            14 => {
                let order = match self.list.order() {
                    SortOrder::NewestFirst => SortOrder::OldestFirst,
                    SortOrder::OldestFirst => SortOrder::NewestFirst,
                };
                let splices = self.list.set_order(order);
                self.apply(&splices);
            }
            _ => self.reload(),
        }
    }

    fn check(&self, step: usize) {
        let mut fresh = RowList::default();
        fresh.set_order(self.list.order());
        fresh.reload(
            &self.database.transactions_newest_first(self.scope.as_deref()),
            RowNames::of(&self.database),
            None,
        );
        fresh.set_filter(self.filter.clone());
        for &month in &self.collapsed {
            fresh.set_collapsed(month, true);
        }

        assert!(self.list.rows() == fresh.rows(), "step {step}: the rows are those of a fresh load");
        let shown = shown(&self.list);
        assert!(shown == crate::row_list::tests::shown(&fresh), "step {step}: the same rows are shown");
        assert!(self.screen.0 == shown, "step {step}: the list view was told every change");
        for (position, row) in shown.iter().enumerate() {
            if let Row::Transaction(row) = row {
                assert_eq!(self.list.position_of(row.id), Some(position), "step {step}: {} found", row.id);
            }
        }
    }
}

#[test]
fn updates_in_place_give_the_list_a_fresh_load_gives() {
    let shape = BigDatabase { accounts: 3, years: 2, per_month: 8 };
    for (scope, seed) in [(None, 1), (Some(vec![1, 2]), 2), (Some(vec![3]), 3)] {
        let mut run = Run::new(shape, scope, seed);
        for step in 0..300 {
            run.step();
            run.check(step);
        }
        assert!(run.reloads < 150, "most changes are made in place ({} reloads)", run.reloads);
    }
}

/// How long the common operations take on the list of `shape`.
#[derive(Debug)]
struct Timings {
    load: Duration,
    mark_one: Duration,
    delete_one: Duration,
    /// Opening the search: on the GTK thread, finding the rows without a
    /// search text and later handing them their texts.
    warmup_gtk: Duration,
    /// Opening the search: building every row's search text, on a worker.
    warmup_worker: Duration,
    /// The first letter of a search, after the warm-up.
    first_letter: Duration,
    /// A second letter that still matches almost everything.
    broad_letter: Duration,
    /// A letter that narrows a search to a few hundred.
    narrow_letter: Duration,
    collapse: Duration,
    unreviewed_only: Duration,
    one_account_and_back: Duration,
}

fn timings(shape: BigDatabase) -> Timings {
    let mut database = big_database(shape);
    let time = |f: &mut dyn FnMut()| {
        let started = Instant::now();
        f();
        started.elapsed()
    };
    let mut list = RowList::default();
    let load = time(&mut || {
        list.reload(&database.transactions_newest_first(None), RowNames::of(&database), None);
    });

    let id = database.transactions[database.transactions.len() / 2].id;
    database.transaction_mut(id).unwrap().checkmark ^= true;
    let mark_one = time(&mut || {
        let splices = list.update(&database, in_scope(None), &[id].into(), RowNames::of(&database), None).unwrap();
        assert_eq!(splices.len(), 1);
    });
    database.remove_transaction(id).unwrap();
    let delete_one = time(&mut || {
        list.update(&database, in_scope(None), &[id].into(), RowNames::of(&database), None).unwrap();
    });

    let mut job = (Vec::new(), Vec::new());
    let collect = time(&mut || {
        job = list
            .without_search_text()
            .map(|row| (Rc::downgrade(row), Arc::clone(&row.tx)))
            .unzip::<_, _, Vec<std::rc::Weak<TransactionRow>>, Vec<Arc<Transaction>>>();
    });
    let (rows, transactions) = job;
    let mut texts = None;
    let warmup_worker = time(&mut || {
        texts = crate::search_warmup::build_texts(&transactions, &std::sync::atomic::AtomicBool::new(false));
    });
    let hand_over = time(&mut || {
        for (row, text) in rows.iter().zip(texts.take().unwrap()) {
            if let Some(row) = row.upgrade() {
                row.set_search_text(text);
            }
        }
    });
    assert!(!list.lacks_search_texts());
    let warmup_gtk = collect + hand_over;

    let mut search = |text: &str| {
        let mut filter = RowFilter::default();
        filter.set_search(text);
        time(&mut || {
            list.set_filter(filter.clone());
        })
    };
    let first_letter = search("r");
    let broad_letter = search("re");
    search("rew");
    search("rewe");
    search("rewe markt gmbh sagt danke 1");
    let narrow_letter = search("rewe markt gmbh sagt danke 12");
    search("");

    let collapse = time(&mut || {
        list.set_collapsed((2020, 6), true);
    });
    let mut filter = RowFilter::default();
    filter.unreviewed_only = true;
    let unreviewed_only = time(&mut || {
        list.set_filter(filter.clone());
    });
    list.set_filter(RowFilter::default());

    let one_account_and_back = time(&mut || {
        list.reload(&database.transactions_newest_first(Some(&[1])), RowNames::of(&database), None);
        list.reload(&database.transactions_newest_first(None), RowNames::of(&database), None);
    });
    Timings {
        load,
        mark_one,
        delete_one,
        warmup_gtk,
        warmup_worker,
        first_letter,
        broad_letter,
        narrow_letter,
        collapse,
        unreviewed_only,
        one_account_and_back,
    }
}

/// The generous limits of the default suite (a debug build on a busy
/// machine): costs that grow with the history show here first.
#[test]
fn the_list_of_a_big_history_changes_quickly() {
    let timings = timings(BIG);
    eprintln!("{} transactions: {timings:?}", BIG.transactions());
    let (one, pass) = if cfg!(debug_assertions) {
        (Duration::from_millis(100), Duration::from_secs(3))
    } else {
        (Duration::from_millis(10), Duration::from_millis(300))
    };

    assert!(timings.mark_one < one, "{timings:?}");
    for pass_time in [
        timings.load,
        timings.delete_one,
        timings.warmup_gtk,
        timings.warmup_worker,
        timings.first_letter,
        timings.broad_letter,
        timings.narrow_letter,
        timings.collapse,
        timings.unreviewed_only,
        timings.one_account_and_back,
    ] {
        assert!(pass_time < pass, "{timings:?}");
    }
}

/// The history the performance work aims at; run in release with
/// `cargo test --release -p kontofux-gnome -- --ignored huge`.
#[test]
#[ignore]
fn the_list_of_a_huge_history_changes_quickly() {
    let timings = timings(HUGE);
    eprintln!("{} transactions: {timings:?}", HUGE.transactions());

    let ms = Duration::from_millis;
    assert!(timings.mark_one < ms(5) && timings.narrow_letter < ms(5), "{timings:?}");
    assert!(
        timings.collapse < ms(30) && timings.unreviewed_only < ms(60) && timings.delete_one < ms(30),
        "{timings:?}"
    );
    assert!(timings.broad_letter < ms(150) && timings.first_letter < ms(150), "{timings:?}");
    assert!(timings.warmup_gtk < ms(60) && timings.warmup_worker < ms(500), "{timings:?}");
    assert!(timings.load < ms(200) && timings.one_account_and_back < ms(300), "{timings:?}");
}

/// What binding a row to a widget costs while scrolling: its texts are
/// made the first time it is shown, and binding it again (scrolling back,
/// a recycled widget) only takes them.
#[test]
fn a_rows_texts_are_made_once_however_often_it_is_bound() {
    let database = big_database(BIG);
    let list = loaded(&database, None);
    let settings = kontofux_core::Settings::default();
    // A fast fling or a drag of the scrollbar shows a few thousand rows.
    let rows: Vec<&Rc<TransactionRow>> = list.rows().iter().filter_map(Row::transaction).take(5_000).collect();
    let bind = |row: &Rc<TransactionRow>| (row.summary().len(), row.texts(settings));

    let started = Instant::now();
    let first: Vec<_> = rows.iter().map(|row| bind(row)).collect();
    let made = started.elapsed();
    let started = Instant::now();
    let again: Vec<_> = rows.iter().map(|row| bind(row)).collect();
    let taken = started.elapsed();
    eprintln!("texts of {} rows: made in {made:?}, taken again in {taken:?}", rows.len());

    assert!(first.iter().zip(&again).all(|((_, a), (_, b))| Rc::ptr_eq(a, b)), "made once");
    let other_format = kontofux_core::Settings {
        decimal_separator: match settings.decimal_separator {
            kontofux_core::DecimalSeparator::Comma => kontofux_core::DecimalSeparator::Period,
            kontofux_core::DecimalSeparator::Period => kontofux_core::DecimalSeparator::Comma,
        },
        ..settings
    };
    assert!(!Rc::ptr_eq(&rows[0].texts(other_format), &first[0].1), "again in another number format");
    let per_row = if cfg!(debug_assertions) { Duration::from_micros(200) } else { Duration::from_micros(20) };
    assert!(made < per_row * 5_000, "{made:?}");
    assert!(taken < made, "{taken:?} vs {made:?}");
}
