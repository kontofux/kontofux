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
// The scheduling rules are in `kontofux_app::analysis::AnalysisState`,
// which knows nothing about GTK and is unit tested; `AnalysisService` only runs the jobs it asks for.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gio, glib};
use kontofux_core::reports::Analysis;

use crate::application::KontofuxApplication;
use kontofux_app::analysis::{AnalysisState, Finished, Job, DEBOUNCE};
use kontofux_app::change::Touched;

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
