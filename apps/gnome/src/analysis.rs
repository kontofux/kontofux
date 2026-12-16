/* analysis.rs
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

// The application's report analysis (`kontofux_core::reports::Analysis`),
// rebuilt in the background whenever the session database changes in a way
// reports show (see `kontofux_app::change`):
//
//   - A change only asks for a rebuild; the first request starts a short
//     timer (`DEBOUNCE`), and every request until it fires is coalesced
//     into one build of the newest version.
//   - At most one build runs at a time, on a worker thread, from an `Arc`
//     clone of the database (like a save, it can cost one extra copy if the
//     database changes meanwhile). Requests arriving meanwhile start one
//     follow-up build when it ends.
//   - A build is keyed by the saver's generation and the session epoch. Its
//     result is published only if the session it was made for is still
//     open and nothing newer was published; the application then tells every
//     window (`KontofuxApplication::analysis_published`).
//   - The build also finds which transactions' categories, transfers or
//     recurring payments differ from the published analysis, so the
//     Transactions tab updates only their rows.
//   - Locking ends the session: the published analysis is dropped and a
//     build still running is ignored when it ends (its worker drops the
//     database it holds right then).
//
// The scheduling rules are in `AnalysisState`, which knows nothing about
// GTK and is unit tested; `AnalysisService` only runs the jobs it asks for.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use kontofux_core::reports::Analysis;

use crate::application::KontofuxApplication;
use kontofux_app::change::Touched;

/// How long a change waits for more before the analysis is rebuilt.
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(150);

/// One build: of which session and database version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Job {
    pub(crate) epoch: u64,
    pub(crate) generation: u64,
}

/// What to do once a build ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Finished {
    /// Show its result.
    pub(crate) publish: bool,
    /// Start this build now.
    pub(crate) next: Option<Job>,
}

/// Scheduling state of the analysis service, independent of GTK so it can
/// be unit tested.
#[derive(Debug, Default)]
pub(crate) struct AnalysisState {
    /// Counts sessions, so a build of an ended one is recognised.
    epoch: u64,
    /// A database is unlocked.
    active: bool,
    /// The newest generation asked for and not yet started.
    wanted: Option<u64>,
    /// The debounce timer runs.
    timer_pending: bool,
    in_flight: Option<Job>,
    /// The generation of the published analysis.
    published: Option<u64>,
}

impl AnalysisState {
    /// A database was unlocked: nothing of an earlier session counts.
    pub(crate) fn begin_session(&mut self) {
        self.epoch += 1;
        self.active = true;
        self.wanted = None;
        self.published = None;
    }

    /// The database locked: no build starts, and none still running is
    /// published.
    pub(crate) fn end_session(&mut self) {
        self.epoch += 1;
        self.active = false;
        self.wanted = None;
        self.published = None;
        self.timer_pending = false;
        // Still running, but no longer this session's: a new session may
        // start its own build right away.
        self.in_flight = None;
    }

    /// The database is now at `generation` (or the day changed): asks for
    /// a build. Returns whether to start the debounce timer (one is not
    /// running yet).
    pub(crate) fn request(&mut self, generation: u64) -> bool {
        if !self.active {
            return false;
        }
        self.wanted = Some(self.wanted.map_or(generation, |wanted| wanted.max(generation)));
        !std::mem::replace(&mut self.timer_pending, true)
    }

    /// The debounce timer fired: the build to start now, if none runs.
    pub(crate) fn timer_fired(&mut self) -> Option<Job> {
        self.timer_pending = false;
        self.start_if_idle()
    }

    /// The build `job` ended.
    pub(crate) fn finished(&mut self, job: Job) -> Finished {
        if self.in_flight == Some(job) {
            self.in_flight = None;
        }
        // The same generation again is a rebuild for a new day.
        let publish = self.active
            && job.epoch == self.epoch
            && self.published.is_none_or(|published| job.generation >= published);
        if publish {
            self.published = Some(job.generation);
        }
        // Requests made during the build wait for their timer, if it
        // still runs; else they start now.
        let next = if self.timer_pending { None } else { self.start_if_idle() };
        Finished { publish, next }
    }

    fn start_if_idle(&mut self) -> Option<Job> {
        if !self.active || self.in_flight.is_some() {
            return None;
        }
        let generation = self.wanted.take()?;
        let job = Job { epoch: self.epoch, generation };
        self.in_flight = Some(job);
        Some(job)
    }
}

/// The result of a build: the analysis and, if one was published before,
/// that one and the transactions whose rows may show differently now (see
/// `kontofux_app::transaction_rows::analysis_changes`).
struct Built {
    analysis: Arc<Analysis>,
    changes: Option<(Arc<Analysis>, HashSet<u64>)>,
}

/// Owned by [`KontofuxApplication`]; see the module documentation.
#[derive(Default)]
pub(crate) struct AnalysisService {
    state: RefCell<AnalysisState>,
    timer: RefCell<Option<glib::SourceId>>,
    current: RefCell<Option<Arc<Analysis>>>,
}

impl AnalysisService {
    /// A database was unlocked: builds its analysis.
    pub(crate) fn begin_session(&self, app: &KontofuxApplication) {
        self.state.borrow_mut().begin_session();
        self.request(app);
    }

    /// The database locked: forgets the analysis.
    pub(crate) fn end_session(&self) {
        self.state.borrow_mut().end_session();
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        self.current.take();
    }

    /// The database changed in a way reports show (or the day changed):
    /// rebuilds the analysis soon.
    pub(crate) fn request(&self, app: &KontofuxApplication) {
        let start_timer = self.state.borrow_mut().request(app.saver().generation());
        if !start_timer {
            return;
        }
        let weak = app.downgrade();
        let timer = glib::timeout_add_local_once(DEBOUNCE, move || {
            if let Some(app) = weak.upgrade() {
                let service = app.analysis_service();
                // The timer is spent; forget it before acting.
                service.timer.take();
                let job = service.state.borrow_mut().timer_fired();
                if let Some(job) = job {
                    service.start(&app, job);
                }
            }
        });
        if let Some(previous) = self.timer.replace(Some(timer)) {
            previous.remove();
        }
    }

    /// The published analysis, if there is one.
    pub(crate) fn current(&self) -> Option<Arc<Analysis>> {
        self.current.borrow().clone()
    }

    /// Asks for a rebuild if the published analysis was made for another
    /// day than `today` (the app stayed open past midnight).
    pub(crate) fn refresh_if_outdated(&self, app: &KontofuxApplication, today: kontofux_core::Date) {
        let outdated = self.current.borrow().as_ref().is_some_and(|analysis| analysis.today() != today);
        if outdated {
            self.request(app);
        }
    }

    fn start(&self, app: &KontofuxApplication, job: Job) {
        let database = app.session().as_ref().map(|session| Arc::clone(&session.database));
        let Some(database) = database else {
            // Locked meanwhile; the state already ignores the job.
            let _ = self.state.borrow_mut().finished(job);
            return;
        };
        let today = kontofux_app::dates::today();
        let previous = self.current();
        // A strong reference is fine: the application object lives until
        // the process exits.
        let app = app.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let analysis = Arc::new(Analysis::build(&database, today));
                // What the new analysis changes for the transaction list,
                // found here rather than on the main thread.
                let changes = previous.map(|previous| {
                    let changes = kontofux_app::transaction_rows::analysis_changes(&database, &previous, &analysis);
                    (previous, changes)
                });
                Built { analysis, changes }
            })
            .await;
            let built = match result {
                Ok(built) => Some(built),
                Err(_) => {
                    log::error!("Analysing the transactions failed: the worker thread panicked");
                    None
                }
            };
            app.analysis_service().finished(&app, job, built);
        });
    }

    fn finished(&self, app: &KontofuxApplication, job: Job, built: Option<Built>) {
        let Finished { publish, next } = self.state.borrow_mut().finished(job);
        if let Some(Built { analysis, changes }) = built.filter(|_| publish) {
            // The changes count only against the analysis the windows
            // show now.
            let touched = match changes {
                Some((previous, ids)) if self.current.borrow().as_ref().is_some_and(|c| Arc::ptr_eq(c, &previous)) => {
                    Touched::Only(Rc::new(ids))
                }
                _ => Touched::Any,
            };
            self.current.replace(Some(analysis));
            app.analysis_published(&touched);
        }
        if let Some(next) = next {
            self.start(app, next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> AnalysisState {
        let mut state = AnalysisState::default();
        state.begin_session();
        state
    }

    #[test]
    fn a_request_starts_the_timer_once_and_its_end_starts_one_build_of_the_newest() {
        let mut state = session();

        assert!(state.request(1), "the first request starts the timer");
        assert!(!state.request(2), "later ones join it");
        assert!(!state.request(3));
        let job = state.timer_fired().expect("a build starts");

        assert_eq!(job.generation, 3);
        assert_eq!(state.timer_fired(), None, "nothing else is wanted");
    }

    #[test]
    fn requests_during_a_build_are_coalesced_into_one_follow_up() {
        let mut state = session();
        state.request(1);
        let first = state.timer_fired().unwrap();
        assert!(state.request(2));
        assert!(!state.request(3));
        assert_eq!(state.timer_fired(), None, "one build at a time");

        let finished = state.finished(first);

        assert!(finished.publish);
        assert_eq!(finished.next.map(|job| job.generation), Some(3));
    }

    #[test]
    fn a_follow_up_waits_for_a_timer_still_running() {
        let mut state = session();
        state.request(1);
        let first = state.timer_fired().unwrap();
        assert!(state.request(2), "a new timer");

        assert_eq!(state.finished(first).next, None, "the timer starts it");
        assert_eq!(state.timer_fired().map(|job| job.generation), Some(2));
    }

    #[test]
    fn a_build_of_an_ended_session_is_not_published() {
        let mut state = session();
        state.request(1);
        let old = state.timer_fired().unwrap();
        state.end_session();
        state.begin_session();
        assert!(state.request(2));
        let new = state.timer_fired().expect("a new session builds right away");

        assert!(!state.finished(old).publish, "an earlier session's");
        assert!(state.finished(new).publish);
    }

    #[test]
    fn nothing_is_built_or_published_while_locked() {
        let mut state = session();
        state.request(1);
        let job = state.timer_fired().unwrap();
        state.end_session();

        assert!(!state.request(2));
        assert_eq!(state.timer_fired(), None);
        assert_eq!(state.finished(job), Finished { publish: false, next: None });
    }

    #[test]
    fn an_older_generation_is_never_published_over_a_newer_one() {
        let mut state = session();
        state.request(5);
        let newer = state.timer_fired().unwrap();
        assert!(state.finished(newer).publish);
        let stale = Job { epoch: newer.epoch, generation: 4 };

        assert!(!state.finished(stale).publish);
    }

    #[test]
    fn the_same_generation_is_published_again_for_a_new_day() {
        let mut state = session();
        state.request(5);
        let first = state.timer_fired().unwrap();
        assert!(state.finished(first).publish);
        state.request(5);
        let again = state.timer_fired().unwrap();

        assert!(state.finished(again).publish);
    }
}
