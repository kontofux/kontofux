/* search_warmup.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// When the Transactions tab's search texts are built, free of GTK so it
// can be tested. Building every row's text (`crate::search_text`) takes a
// noticeable moment with a long history; on the GTK thread, the first
// letter typed would freeze the window for it. So:
//
//   - Opening the search bar builds the texts the rows lack on a worker
//     thread (`build_texts`); the GTK thread only hands them to the rows.
//   - A search that needs texts while rows lack them is held back until the
//     build is done, then applied; typing on replaces the held search.
//     Other filter changes wait with it, so they apply in order.
//   - Closing the search (no search text left) stops a build and frees the
//     texts: tens of megabytes with a long history.
//   - Rows replaced meanwhile (another account selection, an edit) are
//     built by the next build; a build's texts go only to the rows it was
//     started for, so a stale one does no harm.
//   - A reload while a search is applied (another account selection)
//     whose new rows lack many texts (`defers_reload`) builds them on a
//     worker first; the list shows its rows until then. A change arriving
//     meanwhile starts that reload anew from what is there now.
//
// `SearchWarmup` decides; the view does what the returned `Steps` say.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use kontofux_core::Transaction;

use crate::search_text::transaction_text;
use crate::transaction_rows::RowFilter;

/// How many texts a build makes between two looks at whether it was
/// cancelled: a fraction of a millisecond's work.
const CANCEL_CHECK_EVERY: usize = 512;

/// Up to this many search texts a reload builds on the GTK thread: a
/// millisecond or two (150,000 take about 130 ms in a release build).
pub(crate) const INLINE_TEXTS: usize = 2_000;

/// Whether a reload while the list is searched (`searching`), whose new
/// rows lack `missing` search texts, waits for them to be built on a
/// worker thread first.
pub(crate) fn defers_reload(searching: bool, missing: usize) -> bool {
    searching && missing > INLINE_TEXTS
}

/// The search texts of `transactions`, in their order; `None` once
/// `cancelled` is set. Runs on a worker thread.
pub(crate) fn build_texts(transactions: &[Arc<Transaction>], cancelled: &AtomicBool) -> Option<Vec<Arc<str>>> {
    let mut texts = Vec::with_capacity(transactions.len());
    for chunk in transactions.chunks(CANCEL_CHECK_EVERY) {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        texts.extend(chunk.iter().map(|tx| transaction_text(tx)));
    }
    Some(texts)
}

/// One build of search texts, by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Job(u64);

/// What the view does after an event, in this order.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Steps {
    /// Stop this build: its texts are no longer wanted.
    pub(crate) cancel: Option<Job>,
    /// Narrow the list with this filter.
    pub(crate) apply: Option<RowFilter>,
    /// Free every row's search text.
    pub(crate) forget: bool,
    /// Start this build of the texts the rows lack.
    pub(crate) build: Option<Job>,
}

/// The rows as the warm-up needs to know them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RowsState {
    /// Some row lacks its search text.
    pub(crate) missing: bool,
}

/// When the rows' search texts are built and a search applied; see the
/// module documentation.
#[derive(Debug, Default)]
pub(crate) struct SearchWarmup {
    /// The search bar is open: a search is likely to follow.
    open: bool,
    /// The build running.
    running: Option<Job>,
    last_job: u64,
    /// The filter the user asked for, waiting for a build to be applied.
    held: Option<RowFilter>,
    /// The filter applied to the list has a search text (so the rows need
    /// their texts).
    applied_search: bool,
    /// Rows may have search texts (to free once no longer wanted).
    texts_kept: bool,
}

impl SearchWarmup {
    /// The filter a change starts from: the one held back, if any (else
    /// the list's).
    pub(crate) fn held(&self) -> Option<&RowFilter> {
        self.held.as_ref()
    }

    /// Whether `job` is the build running (not cancelled or replaced).
    pub(crate) fn is_running(&self, job: Job) -> bool {
        self.running == Some(job)
    }

    /// The search bar opened or closed.
    pub(crate) fn set_open(&mut self, open: bool, rows: RowsState) -> Steps {
        self.open = open;
        self.settle(rows, Steps::default())
    }

    /// The user changed the filter to `filter`.
    pub(crate) fn change(&mut self, filter: RowFilter, rows: RowsState) -> Steps {
        let mut steps = Steps::default();
        if filter.has_search() && rows.missing {
            self.held = Some(filter);
        } else {
            self.held = None;
            self.apply(filter, &mut steps);
        }
        self.settle(rows, steps)
    }

    /// The rows changed (a reload may have added rows without texts).
    pub(crate) fn rows_changed(&mut self, rows: RowsState) -> Steps {
        self.settle(rows, Steps::default())
    }

    /// Build `job` ended: its texts are on the rows (`done`), or it failed.
    /// After a failure a held search is applied anyway: the list builds
    /// the texts it needs itself, slowly but correctly.
    pub(crate) fn built(&mut self, job: Job, done: bool, rows: RowsState) -> Steps {
        if !self.is_running(job) {
            return Steps::default();
        }
        self.running = None;
        let mut steps = Steps::default();
        if !done {
            if let Some(held) = self.held.take() {
                self.apply(held, &mut steps);
            }
            return steps;
        }
        self.settle(rows, steps)
    }

    /// The list was cleared (the database locked): no rows, no filter.
    pub(crate) fn reset(&mut self) -> Steps {
        let steps = Steps { cancel: self.running.take(), ..Steps::default() };
        *self = SearchWarmup { last_job: self.last_job, ..SearchWarmup::default() };
        steps
    }

    fn apply(&mut self, filter: RowFilter, steps: &mut Steps) {
        self.applied_search = filter.has_search();
        self.texts_kept |= self.applied_search;
        steps.apply = Some(filter);
    }

    /// What follows from the state now: a held search applied once every
    /// row has its text, a build started while texts are wanted and
    /// missing, the texts freed once they are no longer wanted.
    fn settle(&mut self, rows: RowsState, mut steps: Steps) -> Steps {
        let held_search = self.held.as_ref().is_some_and(RowFilter::has_search);
        if !self.open && !held_search && !self.applied_search {
            if let Some(held) = self.held.take() {
                self.apply(held, &mut steps);
            }
            steps.cancel = self.running.take();
            steps.forget = std::mem::take(&mut self.texts_kept);
            return steps;
        }
        if !rows.missing {
            if let Some(held) = self.held.take() {
                self.apply(held, &mut steps);
            }
        } else if self.running.is_none() && (self.open || held_search) {
            self.last_job += 1;
            let job = Job(self.last_job);
            self.running = Some(job);
            self.texts_kept = true;
            steps.build = Some(job);
        }
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MISSING: RowsState = RowsState { missing: true };
    const COMPLETE: RowsState = RowsState { missing: false };

    fn search(text: &str) -> RowFilter {
        let mut filter = RowFilter::default();
        filter.set_search(text);
        filter
    }

    fn apply(filter: RowFilter) -> Steps {
        Steps { apply: Some(filter), ..Steps::default() }
    }

    fn build(job: u64) -> Steps {
        Steps { build: Some(Job(job)), ..Steps::default() }
    }

    #[test]
    fn a_reload_waits_only_for_many_texts_of_a_search() {
        let cases = [
            (true, 0, false),
            (true, INLINE_TEXTS, false),
            (true, INLINE_TEXTS + 1, true),
            (true, 150_000, true),
            (false, 150_000, false),
        ];
        for (searching, missing, defers) in cases {
            assert_eq!(defers_reload(searching, missing), defers, "{searching} {missing}");
        }
    }

    #[test]
    fn opening_the_search_builds_the_texts_and_the_first_search_waits_for_them() {
        let mut warmup = SearchWarmup::default();

        assert_eq!(warmup.set_open(true, MISSING), build(1));
        assert_eq!(warmup.change(search("r"), MISSING), Steps::default(), "held back");
        assert_eq!(warmup.change(search("re"), MISSING), Steps::default(), "the held one replaced");
        assert_eq!(warmup.held(), Some(&search("re")));

        assert_eq!(warmup.built(Job(1), true, COMPLETE), apply(search("re")));
        assert_eq!(warmup.held(), None);
        assert_eq!(warmup.change(search("rew"), COMPLETE), apply(search("rew")), "texts there: at once");
    }

    #[test]
    fn a_search_after_the_build_applies_at_once() {
        let mut warmup = SearchWarmup::default();
        assert_eq!(warmup.set_open(true, MISSING), build(1));
        assert_eq!(warmup.built(Job(1), true, COMPLETE), Steps::default());

        assert_eq!(warmup.change(search("r"), COMPLETE), apply(search("r")));
    }

    #[test]
    fn a_search_without_the_bar_starts_a_build_itself() {
        // E.g. a search text set while the bar's state notification is
        // still to come.
        let mut warmup = SearchWarmup::default();

        assert_eq!(warmup.change(search("r"), MISSING), build(1));
        assert_eq!(warmup.built(Job(1), true, COMPLETE), apply(search("r")));
    }

    #[test]
    fn other_filter_changes_wait_behind_a_held_search() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.change(search("r"), MISSING);

        // The view starts the next change from the held filter.
        let mut unreviewed = warmup.held().cloned().unwrap();
        unreviewed.unreviewed_only = true;
        assert_eq!(warmup.change(unreviewed.clone(), MISSING), Steps::default());

        assert_eq!(warmup.built(Job(1), true, COMPLETE), apply(unreviewed));
    }

    #[test]
    fn a_filter_without_search_text_applies_at_once_and_drops_the_held_search() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.change(search("r"), MISSING);

        assert_eq!(warmup.change(search(""), MISSING), apply(search("")));
        assert_eq!(warmup.held(), None);
        assert_eq!(warmup.built(Job(1), true, COMPLETE), Steps::default(), "nothing left to apply");
    }

    #[test]
    fn rows_without_texts_from_a_reload_get_another_build() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.change(search("r"), MISSING);

        // Another account selection added rows while the build ran.
        assert_eq!(warmup.rows_changed(MISSING), Steps::default(), "one build at a time");
        assert_eq!(warmup.built(Job(1), true, MISSING), build(2), "still held");
        assert_eq!(warmup.built(Job(2), true, COMPLETE), apply(search("r")));
    }

    #[test]
    fn a_reload_while_the_bar_is_open_builds_the_new_rows() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.built(Job(1), true, COMPLETE);

        assert_eq!(warmup.rows_changed(MISSING), build(2));
        assert_eq!(warmup.rows_changed(COMPLETE), Steps::default());
    }

    #[test]
    fn closing_the_search_stops_the_build_and_frees_the_texts() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);

        assert_eq!(warmup.set_open(false, MISSING), Steps { cancel: Some(Job(1)), forget: true, ..Steps::default() });
        assert!(!warmup.is_running(Job(1)));
        assert_eq!(warmup.built(Job(1), true, COMPLETE), Steps::default(), "a cancelled build is ignored");
        assert_eq!(warmup.rows_changed(MISSING), Steps::default(), "nothing built while closed");
    }

    #[test]
    fn the_texts_stay_while_a_search_is_applied_and_go_with_it() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.built(Job(1), true, COMPLETE);
        warmup.change(search("r"), COMPLETE);

        // The bar's notification may come before or after the cleared
        // text: the texts go once both happened.
        assert_eq!(warmup.set_open(false, COMPLETE), Steps::default());
        assert_eq!(
            warmup.change(search(""), COMPLETE),
            Steps { apply: Some(search("")), forget: true, ..Steps::default() }
        );
        assert_eq!(warmup.change(RowFilter::default(), COMPLETE), apply(RowFilter::default()), "freed once");
    }

    #[test]
    fn closing_with_a_held_search_keeps_building_until_the_text_is_cleared() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.change(search("r"), MISSING);

        assert_eq!(warmup.set_open(false, MISSING), Steps::default(), "the held search still needs it");
        assert_eq!(
            warmup.change(search(""), MISSING),
            Steps { cancel: Some(Job(1)), apply: Some(search("")), forget: true, build: None }
        );
    }

    #[test]
    fn a_failed_build_applies_the_held_search_anyway() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.change(search("r"), MISSING);

        assert_eq!(warmup.built(Job(1), false, MISSING), apply(search("r")));
        assert_eq!(warmup.rows_changed(COMPLETE), Steps::default());
    }

    #[test]
    fn resetting_cancels_the_build_and_forgets_the_held_search() {
        let mut warmup = SearchWarmup::default();
        warmup.set_open(true, MISSING);
        warmup.change(search("r"), MISSING);

        assert_eq!(warmup.reset(), Steps { cancel: Some(Job(1)), ..Steps::default() });
        assert_eq!(warmup.held(), None);
        assert_eq!(warmup.set_open(true, MISSING), build(2), "a new number: the old build's end is ignored");
        assert_eq!(warmup.built(Job(1), true, COMPLETE), Steps::default());
    }

    #[test]
    fn a_build_makes_every_text_in_order_unless_cancelled() {
        let transactions: Vec<Arc<Transaction>> = (0..1_200)
            .map(|id| Arc::new(Transaction { id, counterparty: format!("Payee {id}"), ..Transaction::default() }))
            .collect();

        let texts = build_texts(&transactions, &AtomicBool::new(false)).unwrap();
        assert_eq!(texts.len(), transactions.len());
        assert!(texts[1_100].starts_with("payee 1100\n"), "{}", texts[1_100]);

        assert_eq!(build_texts(&transactions, &AtomicBool::new(true)), None);
    }
}
