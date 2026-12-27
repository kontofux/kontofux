/* lock.rs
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

// Locking the database and the end of the desktop session.
//
// A lock is asked for (`App::request_lock`: the user, inactivity, the
// screen locking, a suspend) and happens as soon as no bank activity runs
// and every change is on disk (`lifecycle::lock_decision`). Locking tells
// the observers, then drops the decrypted data and the key.
//
// The end of the desktop session can't be refused, only asked to wait:
// for an order on its way to the bank and for the save of what is stored
// (`lifecycle::SessionInhibition`).

use std::cell::Cell;

use super::{session_wait_reason, App, Notice, WeakApp};
use crate::lifecycle::{
    lock_decision, session_end_decision, InhibitorStep, LockDecision, LockState, LockTrigger, SessionEndAction,
    SessionEvent,
};

/// Where a requested lock stands.
#[derive(Default)]
pub(super) struct LockRequest {
    /// A lock that waits for bank activity or a save to end.
    requested: Cell<Option<LockTrigger>>,
    /// The requested lock already saved unsaved changes once more.
    save_retried: Cell<bool>,
    /// The notice that an automatic lock was refused shows, and the user
    /// did nothing since.
    refusal_shown: Cell<bool>,
    /// Bank activities under way (see [`UnlockHold`]).
    unlock_holds: Cell<usize>,
    /// Short internal operations that must finish before the database
    /// locks (see [`App::hold_unlocked_briefly`]).
    brief_holds: Cell<usize>,
    /// Observers hear of the lock: the session still exists, but a change
    /// now could not be saved any more.
    locking: Cell<bool>,
}

/// Keeps the database from locking while bank activity is under way (an
/// operation, or a series of them: a synchronization, sending a payment,
/// fetching statements): its results must be stored, and a payment's
/// outcome recorded, before the data goes away. A lock asked for meanwhile
/// happens once the last hold is dropped.
pub struct UnlockHold {
    app: WeakApp,
    brief: bool,
}

impl Drop for UnlockHold {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            let request = &app.0.lock;
            let holds = if self.brief { &request.brief_holds } else { &request.unlock_holds };
            holds.set(holds.get().saturating_sub(1));
            app.schedule_lock_attempt();
        }
    }
}

/// Makes the end of the desktop session wait while an order is on its way
/// to the bank; from its drop on for the save of what was stored until then
/// (see `lifecycle::SessionInhibition`).
pub struct OrderHold {
    app: WeakApp,
}

impl Drop for OrderHold {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            // The outcome is saved at once, not after the delay for edits,
            // also if no answer of the helper brought it.
            app.hurry_save();
            app.session_event(SessionEvent::OrderEnded);
        }
    }
}

impl App {
    /// Keeps the database unlocked until the returned hold is dropped; see
    /// [`UnlockHold`].
    #[must_use = "the database may lock as soon as the hold is dropped"]
    pub fn hold_unlocked(&self) -> UnlockHold {
        let holds = &self.0.lock.unlock_holds;
        holds.set(holds.get() + 1);
        UnlockHold { app: self.downgrade(), brief: false }
    }

    /// Like [`Self::hold_unlocked`], for a short internal operation whose
    /// result needs the session (a password change deriving its new key):
    /// a lock waits for it without telling the user about bank activity.
    pub(crate) fn hold_unlocked_briefly(&self) -> UnlockHold {
        let holds = &self.0.lock.brief_holds;
        holds.set(holds.get() + 1);
        UnlockHold { app: self.downgrade(), brief: true }
    }

    /// Makes the end of the desktop session wait for an order about to be
    /// sent, until the returned hold is dropped, and then until everything
    /// stored by then is on disk; see [`OrderHold`].
    #[must_use = "the desktop session stops waiting as soon as the hold is dropped"]
    pub fn hold_session_for_order(&self) -> OrderHold {
        self.session_event(SessionEvent::OrderBegins);
        OrderHold { app: self.downgrade() }
    }

    /// Notes that the user did something: postpones locking for
    /// inactivity (and drops such a lock that waits for bank activity).
    pub fn note_activity(&self) {
        let request = &self.0.lock;
        self.0.idle.note_activity(self.host().now());
        request.refusal_shown.set(false);
        if request.requested.get() == Some(LockTrigger::Inactivity) {
            request.requested.set(None);
        }
    }

    /// Locks the database: as soon as no bank activity runs and every
    /// change is on disk (see `lifecycle`). Observers then close what shows
    /// the data and show the password page; the decrypted data and the key
    /// are dropped.
    pub fn request_lock(&self, trigger: LockTrigger) {
        if self.session().is_none() {
            return;
        }
        let request = &self.0.lock;
        if request.requested.get().is_none() {
            request.save_retried.set(false);
        }
        // A request the user made outranks an automatic one.
        if request.requested.get() != Some(LockTrigger::User) {
            request.requested.set(Some(trigger));
        }
        if trigger == LockTrigger::User && lock_decision(self.lock_state()) == LockDecision::AfterBankActivity {
            self.notify_notice(Notice::LocksAfterBankActivity);
        }
        // Requests come straight from the UI thread's loop (an action, a
        // timer, a signal), so locking right away interrupts nothing;
        // before a suspend there may be no time to wait for an idle moment.
        self.try_lock();
    }

    /// Whether observers are hearing of a lock (see [`App::mutate`]).
    pub(super) fn is_locking(&self) -> bool {
        self.0.lock.locking.get()
    }

    pub(super) fn lock_state(&self) -> LockState {
        let request = &self.0.lock;
        LockState {
            bank_busy: request.unlock_holds.get() > 0,
            brief_hold: request.brief_holds.get() > 0,
            save_busy: self.0.saver.is_busy(),
            unsaved_changes: self.0.saver.has_unsaved_changes(),
            save_retried: request.save_retried.get(),
        }
    }

    /// Tries a requested lock once the UI thread is idle: never in the
    /// middle of whatever just finished (a bank operation's caller stores
    /// its results first).
    pub(crate) fn schedule_lock_attempt(&self) {
        if self.0.lock.requested.get().is_none() {
            return;
        }
        let weak = self.downgrade();
        self.host().call_when_idle(Box::new(move || {
            if let Some(app) = weak.upgrade() {
                app.try_lock();
            }
        }));
    }

    fn try_lock(&self) {
        let request = &self.0.lock;
        let Some(trigger) = request.requested.get() else {
            return;
        };
        if self.session().is_none() {
            request.requested.set(None);
            return;
        }
        // Changes waiting for their save are saved now, not after a delay.
        self.hurry_save();
        match lock_decision(self.lock_state()) {
            LockDecision::Now => {
                request.requested.set(None);
                self.lock_now(trigger);
            }
            // Tried again when that ends (see the callers of
            // `schedule_lock_attempt`).
            LockDecision::AfterBankActivity | LockDecision::AfterBriefOperation | LockDecision::AfterSave => {}
            LockDecision::SaveFirst => {
                // Flush instead of waiting for the next automatic retry;
                // the lock is tried again once that save has finished.
                request.save_retried.set(true);
                self.retry_save();
                if !self.save_busy() {
                    self.schedule_lock_attempt();
                }
            }
            LockDecision::NotWhileUnsaved => {
                request.requested.set(None);
                request.save_retried.set(false);
                log::warn!("Not locking ({trigger:?}): the latest changes could not be saved");
                if trigger == LockTrigger::User {
                    self.notify_notice(Notice::CantLockWhileUnsaved);
                    return;
                }
                if trigger == LockTrigger::Inactivity {
                    // Tried again after another full period, not at every
                    // check of the inactivity timer.
                    self.0.idle.note_activity(self.host().now());
                }
                // An automatic lock was refused while the user may have been
                // away: the notice stays until they dismiss it (once, until
                // they are back), next to what names the cause.
                if !request.refusal_shown.replace(true) {
                    self.0.observers.tell(|observer| observer.lock_refused());
                }
            }
        }
    }

    pub(super) fn lock_now(&self, trigger: LockTrigger) {
        self.0.lock.save_retried.set(false);
        self.0.undo.borrow_mut().clear();
        // Also before a restore, which ends the session this way.
        self.forget_statement_backup();
        self.0.idle.stop(self);
        self.0.saver.cancel_timers(self);
        // No figure derived from the data outlives the session.
        self.0.analysis.end_session(self);
        self.0.lock.locking.set(true);
        self.0.observers.tell(|observer| observer.locked(trigger));
        // The last reference to the key and the database: dropping them
        // zeroizes the key and releases the file lock.
        let session = self.0.session.take();
        self.0.lock.locking.set(false);
        drop(session);
        log::info!("Database locked ({trigger:?})");
    }

    /// The desktop session is about to end (the user logs out or shuts
    /// down), which would end the process without closing its windows:
    /// saves pending changes now and asks the session to wait until that
    /// ended, successful or not.
    pub fn session_ending(&self) {
        match session_end_decision(self.save_busy(), self.has_unsaved_changes()) {
            SessionEndAction::Allow => {}
            SessionEndAction::Save => self.hurry_save(),
            SessionEndAction::SaveAgain => self.retry_save(),
        }
        self.session_event(SessionEvent::SessionEnding);
    }

    /// Asks the desktop session to wait before it ends, or lets it, as
    /// `event` asks for. The user can always end it anyway.
    pub(crate) fn session_event(&self, event: SessionEvent) {
        let step = self.0.session_inhibition.borrow_mut().on(event, self.0.saver.is_busy());
        match step {
            InhibitorStep::Nothing => {}
            InhibitorStep::Ask(wait) => {
                let inhibitor = self.host().inhibit_session_end(session_wait_reason(wait));
                self.0.session_inhibition.borrow_mut().asked(inhibitor);
            }
            InhibitorStep::Release(inhibitor) => self.host().release_session_end(inhibitor),
        }
    }
}
