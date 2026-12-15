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

// When the report analysis is rebuilt: the scheduling rules of the GNOME
// app's `analysis::AnalysisService` (see there for the whole service),
// free of GTK so that they can be tested.

use std::time::Duration;

/// How long a change waits for more before the analysis is rebuilt.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// One build: of which session and database version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    pub epoch: u64,
    pub generation: u64,
}

/// What to do once a build ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished {
    /// Show its result.
    pub publish: bool,
    /// Start this build now.
    pub next: Option<Job>,
}

/// Scheduling state of the analysis service, independent of GTK so it can
/// be unit tested.
#[derive(Debug, Default)]
pub struct AnalysisState {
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
    pub fn begin_session(&mut self) {
        self.epoch += 1;
        self.active = true;
        self.wanted = None;
        self.published = None;
    }

    /// The database locked: no build starts, and none still running is
    /// published.
    pub fn end_session(&mut self) {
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
    pub fn request(&mut self, generation: u64) -> bool {
        if !self.active {
            return false;
        }
        self.wanted = Some(self.wanted.map_or(generation, |wanted| wanted.max(generation)));
        !std::mem::replace(&mut self.timer_pending, true)
    }

    /// The debounce timer fired: the build to start now, if none runs.
    pub fn timer_fired(&mut self) -> Option<Job> {
        self.timer_pending = false;
        self.start_if_idle()
    }

    /// The build `job` ended.
    pub fn finished(&mut self, job: Job) -> Finished {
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
