/* saver.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// When the database is saved: the scheduling rules of the GNOME app's
// `saver::Saver` (see there for the whole saving model), free of GTK and
// of the clock so that they can be tested.

use std::time::{Duration, Instant};

/// How long a change waits for further changes before it is saved: a
/// burst of edits (reviewing one transaction after another) becomes one
/// save. Short enough that a crash loses little (see the module
/// documentation).
pub const SAVE_DELAY: Duration = Duration::from_millis(750);

/// The longest a change waits for its save while further changes keep
/// arriving: a long burst still saves every few seconds.
pub const MAX_SAVE_DELAY: Duration = Duration::from_secs(3);

/// Scheduling state of the saver, independent of GTK (and of the clock:
/// every call that depends on time is told the time) so it can be unit
/// tested. Generations count changes: a save of generation `g` writes every
/// change up to `g`.
#[derive(Debug)]
pub struct SaverState<W> {
    /// Generation of the newest change.
    changed: u64,
    /// Generation of the newest version known to be on disk.
    saved: u64,
    /// Generation the running save writes.
    in_flight: Option<u64>,
    /// Changes no save has started for yet wait until this is due.
    due: Option<Due>,
    /// Someone waits for everything to be saved (a flush, a window closing,
    /// the database locking): saves start without waiting until it is.
    urgent: bool,
    /// Whether the most recent completed save failed.
    failed: bool,
    waiters: Waiters<W>,
}

impl<W> Default for SaverState<W> {
    fn default() -> Self {
        SaverState {
            changed: 0,
            saved: 0,
            in_flight: None,
            due: None,
            urgent: false,
            failed: false,
            waiters: Waiters::default(),
        }
    }
}

/// When the changes no save has started for yet were made.
#[derive(Debug, Clone, Copy)]
struct Due {
    first: Instant,
    last: Instant,
}

impl Due {
    /// When their save starts: once no change came for [`SAVE_DELAY`], at
    /// the latest [`MAX_SAVE_DELAY`] after the first.
    fn at(self) -> Instant {
        (self.last + SAVE_DELAY).min(self.first + MAX_SAVE_DELAY)
    }
}

/// What the saver does next, as [`SaverState`] decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Nothing to start now (a save runs, everything is on disk, or a
    /// failed save waits for its retry).
    Nothing,
    /// Start saving this generation now.
    Save(u64),
    /// Ask again ([`SaverState::tick`]) at this time.
    WakeAt(Instant),
}

/// The outcome of a finished save, as [`SaverState::finish`] decides it.
#[derive(Debug)]
pub struct Finished<W> {
    /// Waiters this save settles, with whether their changes are on disk.
    pub settled: Vec<W>,
    /// What to do about the changes that arrived meanwhile.
    pub next: Next,
}

/// The answer to [`SaverState::flush`].
#[derive(Debug, PartialEq, Eq)]
pub enum Flushed<W> {
    /// Nothing is being saved: the waiter back, with whether every change
    /// is on disk.
    Now(W, bool),
    /// The waiter is settled by a later [`SaverState::finish`].
    Later(Next),
}

impl<W> SaverState<W> {
    /// Records a change made at `now`; it is saved once no further change
    /// came for a moment (see [`SAVE_DELAY`]).
    pub fn change(&mut self, now: Instant) -> Next {
        self.changed += 1;
        let first = self.due.map_or(now, |due| due.first);
        self.due = Some(Due { first, last: now });
        self.next(now)
    }

    /// The time asked for by [`Next::WakeAt`] has come.
    pub fn tick(&mut self, now: Instant) -> Next {
        self.next(now)
    }

    /// Saves pending changes without waiting any longer, and those that
    /// arrive until everything is on disk (a window closes, the database
    /// locks, a bank operation's results came in). Doesn't retry a failed
    /// save with nothing new to save: that is [`Self::retry`].
    pub fn hurry(&mut self, now: Instant) -> Next {
        if self.is_busy() {
            self.urgent = true;
        }
        self.next(now)
    }

    /// Saves everything not on disk now, also after a failure. `Nothing`
    /// if a save runs already (what it doesn't cover follows at once) or
    /// everything is on disk.
    pub fn retry(&mut self, now: Instant) -> Next {
        self.urgent = true;
        self.next(now)
    }

    /// Marks the running save as finished at `now`.
    pub fn finish(&mut self, succeeded: bool, now: Instant) -> Finished<W> {
        debug_assert!(self.in_flight.is_some(), "finish() without a save in flight");
        let generation = self.in_flight.take().unwrap_or(self.saved);
        if succeeded {
            self.saved = self.saved.max(generation);
        } else if self.due.is_none() {
            // Saving the same version again right away would fail the
            // same way: that is for the retry timer or the user.
            self.urgent = false;
        }
        self.failed = !succeeded;
        let settled = self.waiters.settled_by(generation);
        Finished { settled, next: self.next(now) }
    }

    /// Registers `waiter` for everything changed so far, and saves it
    /// without waiting any longer.
    pub fn flush(&mut self, waiter: W, now: Instant) -> Flushed<W> {
        if !self.is_busy() {
            return Flushed::Now(waiter, self.saved == self.changed);
        }
        self.waiters.add(self.changed, waiter);
        self.urgent = true;
        Flushed::Later(self.next(now))
    }

    /// Starts the save that is due, if any.
    fn next(&mut self, now: Instant) -> Next {
        if self.in_flight.is_some() {
            return Next::Nothing;
        }
        if self.saved >= self.changed {
            self.urgent = false;
            self.due = None;
            return Next::Nothing;
        }
        let due_at = self.due.map(Due::at);
        if self.urgent || due_at.is_some_and(|at| at <= now) {
            self.due = None;
            self.in_flight = Some(self.changed);
            Next::Save(self.changed)
        } else {
            due_at.map_or(Next::Nothing, Next::WakeAt)
        }
    }

    /// A new session starts from what is on disk: nothing is unsaved.
    pub fn begin_session(&mut self) {
        debug_assert!(!self.is_busy(), "a new session while a save runs or is due");
        self.saved = self.changed;
        self.due = None;
        self.urgent = false;
        self.failed = false;
    }

    /// Whether a save runs or is due: the newest changes are on their way
    /// to the disk.
    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some() || self.due.is_some()
    }

    /// Whether the most recent completed save failed.
    pub fn last_failed(&self) -> bool {
        self.failed
    }

    /// Whether changes exist only in memory and no save runs or is due
    /// (the last one failed).
    pub fn has_unsaved_changes(&self) -> bool {
        !self.is_busy() && self.saved < self.changed
    }

    /// Generation of the newest change.
    pub fn generation(&self) -> u64 {
        self.changed
    }
}

/// Callers waiting for their change to be written, by the generation that
/// contains it.
#[derive(Debug)]
pub(crate) struct Waiters<T> {
    waiting: Vec<(u64, T)>,
}

impl<T> Default for Waiters<T> {
    fn default() -> Self {
        Waiters { waiting: Vec::new() }
    }
}

impl<T> Waiters<T> {
    pub(crate) fn add(&mut self, generation: u64, waiter: T) {
        self.waiting.push((generation, waiter));
    }

    /// Removes and returns the waiters a finished save of `generation`
    /// settles: everyone waiting for it or an older one.
    pub(crate) fn settled_by(&mut self, generation: u64) -> Vec<T> {
        let (settled, rest) = std::mem::take(&mut self.waiting).into_iter().partition(|(g, _)| *g <= generation);
        self.waiting = rest;
        settled.into_iter().map(|(_, waiter)| waiter).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Times as milliseconds after an arbitrary start.
    fn at(ms: u64) -> Instant {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *START.get_or_init(Instant::now) + Duration::from_millis(ms)
    }

    const DELAY: u64 = SAVE_DELAY.as_millis() as u64;
    const MAX: u64 = MAX_SAVE_DELAY.as_millis() as u64;

    /// The saver after one change at 0 whose save runs (generation 1).
    fn saving() -> SaverState<&'static str> {
        let mut state = SaverState::default();
        state.change(at(0));
        assert_eq!(state.tick(at(DELAY)), Next::Save(1));
        state
    }

    #[test]
    fn a_change_is_saved_once_no_further_change_came_for_the_delay() {
        let mut state = SaverState::<()>::default();

        assert_eq!(state.change(at(0)), Next::WakeAt(at(DELAY)));
        assert!(state.is_busy(), "a save is due");
        assert!(!state.has_unsaved_changes(), "nothing failed");
        assert_eq!(state.tick(at(DELAY - 1)), Next::WakeAt(at(DELAY)), "woken early");
        assert_eq!(state.tick(at(DELAY)), Next::Save(1));
        assert_eq!(state.tick(at(DELAY + 1)), Next::Nothing, "already running");

        assert_eq!(state.finish(true, at(DELAY + 50)).next, Next::Nothing);
        assert!(!state.is_busy());
        assert!(!state.has_unsaved_changes());
    }

    /// Changes at `times` (ms) and then the timer, as the app drives it;
    /// which generation is saved when.
    fn saves_of(times: &[u64]) -> Vec<(u64, u64)> {
        let mut state = SaverState::<()>::default();
        let mut wake = None;
        let mut saves = Vec::new();
        let follow = |next, now, saves: &mut Vec<_>, wake: &mut Option<u64>| match next {
            Next::Save(generation) => saves.push((now, generation)),
            Next::WakeAt(instant) => *wake = Some(instant.duration_since(at(0)).as_millis() as u64),
            Next::Nothing => {}
        };
        let mut events: Vec<u64> = times.to_vec();
        events.push(u64::MAX);
        for change in events {
            while let Some(time) = wake.filter(|&time| time <= change) {
                wake = None;
                let next = state.tick(at(time));
                follow(next, time, &mut saves, &mut wake);
                if let Next::Save(_) = next {
                    // Saving takes 10 ms.
                    let finished = state.finish(true, at(time + 10));
                    follow(finished.next, time + 10, &mut saves, &mut wake);
                }
            }
            if change != u64::MAX {
                let next = state.change(at(change));
                follow(next, change, &mut saves, &mut wake);
            }
        }
        saves
    }

    #[test]
    fn bursts_of_changes_are_saved_together_and_never_wait_longer_than_the_maximum() {
        /// Changes at these times (ms); the saves: when, which generation.
        type Case = (&'static [u64], &'static [(u64, u64)]);
        let cases: [Case; 4] = [
            // One change: saved after the delay.
            (&[0], &[(DELAY, 1)]),
            // Changes within the delay of each other: one save, after the last.
            (&[0, 300, 600], &[(600 + DELAY, 3)]),
            // A pause longer than the delay: two saves.
            (&[0, DELAY + 100], &[(DELAY, 1), (2 * DELAY + 100, 2)]),
            // A continuous burst: saved at the maximum delay (with the
            // changes up to then), then again.
            (&[0, 500, 1000, 1500, 2000, 2500, 3000, 3500], &[(MAX, 6), (3500 + DELAY, 8)]),
        ];
        for (changes, expected) in cases {
            assert_eq!(saves_of(changes), expected, "changes at {changes:?}");
        }
    }

    #[test]
    fn hurrying_starts_a_due_save_and_its_follow_ups_at_once() {
        let mut state = SaverState::<()>::default();
        state.change(at(0));

        assert_eq!(state.hurry(at(10)), Next::Save(1));
        assert_eq!(state.change(at(20)), Next::Nothing, "the running save comes first");
        assert_eq!(state.finish(true, at(30)).next, Next::Save(2), "no waiting until everything is on disk");
        assert_eq!(state.finish(true, at(40)).next, Next::Nothing);

        assert_eq!(state.change(at(50)), Next::WakeAt(at(50 + DELAY)), "then changes wait again");
    }

    #[test]
    fn hurrying_with_everything_saved_or_a_failed_save_does_nothing() {
        let mut state = SaverState::<()>::default();
        assert_eq!(state.hurry(at(0)), Next::Nothing);

        let mut state = saving();
        state.finish(false, at(DELAY + 10));
        assert!(state.has_unsaved_changes());

        assert_eq!(state.hurry(at(DELAY + 20)), Next::Nothing, "that is for the retry");
    }

    #[test]
    fn changes_during_a_save_are_coalesced_into_one_follow_up_save_of_the_newest() {
        let mut state = saving();

        state.change(at(DELAY + 1));
        state.change(at(DELAY + 2));

        let first = state.finish(true, at(DELAY + 10));
        assert_eq!(first.next, Next::WakeAt(at(2 * DELAY + 2)));
        assert_eq!(state.tick(at(2 * DELAY + 2)), Next::Save(3), "the newest change is saved next");
        assert_eq!(state.finish(true, at(2 * DELAY + 20)).next, Next::Nothing);
        assert!(!state.is_busy());
        assert!(!state.has_unsaved_changes());
    }

    #[test]
    fn a_failed_save_leaves_unsaved_changes_until_a_retry_succeeds() {
        let mut state = saving();

        let failed = state.finish(false, at(DELAY + 10));
        assert_eq!(failed.next, Next::Nothing, "not again at once");
        assert!(state.last_failed());
        assert!(state.has_unsaved_changes());

        assert_eq!(state.retry(at(DELAY + 20)), Next::Save(1));
        assert_eq!(state.retry(at(DELAY + 30)), Next::Nothing, "already running");
        assert_eq!(state.finish(true, at(DELAY + 40)).next, Next::Nothing);
        assert!(!state.last_failed());
        assert!(!state.has_unsaved_changes());
        assert_eq!(state.retry(at(DELAY + 50)), Next::Nothing, "nothing left to save");
    }

    #[test]
    fn a_retry_also_starts_a_due_save_at_once() {
        let mut state = SaverState::<()>::default();
        state.change(at(0));

        assert_eq!(state.retry(at(1)), Next::Save(1));
    }

    #[test]
    fn a_failed_hurried_save_is_not_repeated_at_once() {
        let mut state = SaverState::<()>::default();
        state.change(at(0));
        state.hurry(at(1));

        assert_eq!(state.finish(false, at(2)).next, Next::Nothing);
        assert_eq!(state.change(at(3)), Next::WakeAt(at(3 + DELAY)), "the next change waits again");
    }

    #[test]
    fn save_1_fails_while_2_is_pending_and_2_succeeds() {
        let mut state = saving();
        state.change(at(DELAY + 1));
        assert_eq!(state.flush("waits for 2", at(DELAY + 2)), Flushed::Later(Next::Nothing));

        let failed = state.finish(false, at(DELAY + 10));
        assert!(failed.settled.is_empty(), "the waiter needs change 2");
        assert_eq!(failed.next, Next::Save(2), "a waiter doesn't wait for the delay");
        let saved = state.finish(true, at(DELAY + 20));

        assert_eq!(saved.settled, ["waits for 2"]);
        assert!(!state.has_unsaved_changes(), "save 2 contains change 1");
        assert!(!state.last_failed());
    }

    #[test]
    fn flushing_a_due_change_saves_it_at_once() {
        let mut state = SaverState::default();
        state.change(at(0));

        assert_eq!(state.flush("waiter", at(1)), Flushed::Later(Next::Save(1)));
        assert!(state.is_busy());
        let saved = state.finish(true, at(2));

        assert_eq!(saved.settled, ["waiter"]);
        assert_eq!(saved.next, Next::Nothing);
    }

    #[test]
    fn a_flush_during_a_coalesced_save_waits_for_the_follow_up() {
        let mut state = saving();
        assert_eq!(state.flush("old", at(DELAY + 1)), Flushed::Later(Next::Nothing));
        state.change(at(DELAY + 2));
        assert_eq!(state.flush("new", at(DELAY + 3)), Flushed::Later(Next::Nothing));

        let first = state.finish(true, at(DELAY + 10));
        assert_eq!(first.settled, ["old"]);
        assert_eq!(first.next, Next::Save(2));
        let second = state.finish(true, at(DELAY + 20));
        assert_eq!(second.settled, ["new"]);
    }

    #[test]
    fn a_failed_save_settles_its_waiters_as_not_saved() {
        let mut state = SaverState::default();
        state.change(at(0));
        assert_eq!(state.flush("waiter", at(1)), Flushed::Later(Next::Save(1)));

        let failed = state.finish(false, at(2));

        assert_eq!(failed.settled, ["waiter"]);
        assert_eq!(state.flush("later", at(3)), Flushed::Now("later", false), "idle with unsaved changes");
    }

    #[test]
    fn flushing_an_idle_saver_answers_at_once() {
        let mut state = SaverState::default();
        assert_eq!(state.flush(1, at(0)), Flushed::Now(1, true));
        state.change(at(1));
        state.retry(at(2));
        state.finish(true, at(3));
        assert_eq!(state.flush(2, at(4)), Flushed::Now(2, true));
    }

    #[test]
    fn a_new_session_starts_without_unsaved_changes() {
        let mut state = saving();
        state.finish(false, at(DELAY + 10));
        assert!(state.has_unsaved_changes());

        state.begin_session();

        assert!(!state.has_unsaved_changes());
        assert!(!state.last_failed());
        assert_eq!(state.change(at(DELAY + 20)), Next::WakeAt(at(2 * DELAY + 20)));
        assert_eq!(state.retry(at(DELAY + 30)), Next::Save(2), "generations keep counting");
    }

    #[test]
    fn a_save_settles_the_waiters_of_its_generation_and_older_ones() {
        let mut waiters = Waiters::default();
        waiters.add(1, "a");
        waiters.add(3, "b");
        waiters.add(2, "c");

        assert_eq!(waiters.settled_by(2), ["a", "c"]);
        assert!(waiters.settled_by(2).is_empty(), "settled only once");
        assert_eq!(waiters.settled_by(5), ["b"]);
    }
}
