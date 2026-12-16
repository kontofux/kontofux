/* lifecycle.rs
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

// The decisions that keep data safe when a window closes or the database
// locks, as plain functions of the current state so they can be tested
// without a display. `App` (locking, the end of the desktop session) and
// the GNOME app's `KontofuxWindow` (closing) carry them out.
//
// Closing a window:
//   - A running bank operation is never left behind silently: a quick
//     query is stopped, anything else only after the user agreed (it may
//     leave something half done at the bank). The close completes once the
//     operation has ended.
//   - A running save is waited for; changes that could not be saved are
//     only dropped after the user chose to.
//
// Locking the database: never while the bank is being talked to (that
// could turn a payment's outcome into a wrong one), never before the
// latest changes are on disk, and never by dropping changes that could not
// be saved: those are saved once more first, and only if that fails too is
// the lock refused.
//
// The desktop session ending (logging out, shutting down) asks no window to
// close: GTK announces it and then quits the application at once. So the
// announcement starts the save and asks the session to wait for it; should
// the session end anyway, the last thing the process does is that save.
//
// An order on its way to the bank asks the session to wait all along, from
// before it is stored as being sent until its outcome is on disk (see
// `SessionInhibition`): cut off in between, it ends with an unknown outcome
// the user has to look up. Other bank operations only read, so they can be
// repeated and make nothing wait.

/// What a window is waiting for before it closes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PendingClose {
    #[default]
    Nothing,
    /// The running save; the close completes once it has finished.
    Save,
    /// The bank operation being cancelled; the close completes once it has
    /// ended.
    BankOperation,
}

/// Everything a close request depends on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CloseState {
    pub pending: PendingClose,
    /// The user chose to close despite changes that could not be saved.
    pub discard_unsaved: bool,
    /// The "cancel the bank operation?" question is showing.
    pub bank_question_open: bool,
    pub bank_busy: bool,
    /// The running bank operation is a quick query that may be stopped
    /// without asking.
    pub bank_stops_silently: bool,
    pub save_busy: bool,
    /// The newest changes failed to save and nothing is retrying.
    pub unsaved_changes: bool,
    /// The window shows a dialog (nothing is asked on top of it).
    pub dialog_visible: bool,
}

/// What to do about a close request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    Close,
    /// Stop the bank operation and close once it has ended.
    StopBankOperation,
    /// Ask whether to cancel the bank operation.
    AskToCancelBankOperation,
    /// Close once the running save has finished.
    WaitForSave,
    /// Ask whether to close without the unsaved changes.
    AskAboutUnsavedChanges,
    /// Don't close; something is already pending or being asked.
    Refuse,
}

/// Decides a close request.
pub fn close_decision(state: CloseState) -> CloseAction {
    if state.bank_busy {
        return if state.bank_stops_silently {
            CloseAction::StopBankOperation
        } else if state.pending != PendingClose::BankOperation && !state.bank_question_open {
            CloseAction::AskToCancelBankOperation
        } else {
            CloseAction::Refuse
        };
    }
    if state.discard_unsaved {
        return CloseAction::Close;
    }
    if state.save_busy {
        return CloseAction::WaitForSave;
    }
    if state.unsaved_changes {
        return if state.dialog_visible { CloseAction::Refuse } else { CloseAction::AskAboutUnsavedChanges };
    }
    CloseAction::Close
}

/// What a window that waited for a save does once it has finished.
pub fn close_after_save(succeeded: bool, dialog_visible: bool) -> CloseAction {
    if succeeded {
        CloseAction::Close
    } else if dialog_visible {
        CloseAction::Refuse
    } else {
        CloseAction::AskAboutUnsavedChanges
    }
}

/// What asked for the database to lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockTrigger {
    /// The "Lock" action.
    User,
    /// Kontofux went unused for the configured time.
    Inactivity,
    /// The screen locked.
    ScreenLocked,
    /// The computer is about to suspend.
    Suspend,
    /// A backup is being restored: the session ends, and starts again
    /// from the restored database (`App::restore_backup`).
    Restore,
}

/// What locking depends on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LockState {
    /// A bank operation runs, or a series of them (a synchronization,
    /// sending a payment, fetching statements) is under way.
    pub bank_busy: bool,
    /// A short internal operation needs the session (e.g. a password
    /// change deriving its new key).
    pub brief_hold: bool,
    pub save_busy: bool,
    /// The newest changes failed to save and nothing is retrying.
    pub unsaved_changes: bool,
    /// This lock request already saved the unsaved changes once more.
    pub save_retried: bool,
}

/// Whether the database may lock now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockDecision {
    Now,
    /// Once the bank activity has ended (it is never interrupted).
    AfterBankActivity,
    /// Once a short internal operation has ended; nothing to tell the user.
    AfterBriefOperation,
    /// Once the running save has finished.
    AfterSave,
    /// Save the unsaved changes once more now, then decide again.
    SaveFirst,
    /// Not at all: locking would drop changes that exist only in memory,
    /// and saving them once more failed too.
    NotWhileUnsaved,
}

/// Decides whether the database may lock now.
pub fn lock_decision(state: LockState) -> LockDecision {
    if state.bank_busy {
        LockDecision::AfterBankActivity
    } else if state.brief_hold {
        LockDecision::AfterBriefOperation
    } else if state.save_busy {
        LockDecision::AfterSave
    } else if state.unsaved_changes {
        if state.save_retried {
            LockDecision::NotWhileUnsaved
        } else {
            LockDecision::SaveFirst
        }
    } else {
        LockDecision::Now
    }
}

/// What to do when the desktop session is about to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEndAction {
    /// Everything is on disk: nothing to wait for.
    Allow,
    /// Save the pending changes now; the session waits until that ended.
    Save,
    /// The last save failed: try once more, as for [`Self::Save`].
    SaveAgain,
}

/// Decides what the announced end of the desktop session does: a save is
/// running or due (`save_busy`), or the newest changes failed to save and
/// nothing is retrying (`unsaved_changes`).
pub fn session_end_decision(save_busy: bool, unsaved_changes: bool) -> SessionEndAction {
    if save_busy {
        SessionEndAction::Save
    } else if unsaved_changes {
        SessionEndAction::SaveAgain
    } else {
        SessionEndAction::Allow
    }
}

/// What the end of the desktop session waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionWait {
    /// An order is on its way to the bank and its outcome not known.
    Order,
    /// Changes are on their way to the disk.
    Save,
}

/// What [`SessionInhibition`] needs to hear about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent {
    /// An order is about to be stored as being sent.
    OrderBegins,
    /// An order's outcome is stored in the database (but maybe not saved),
    /// however it ended.
    OrderEnded,
    /// The end of the session was announced and pending changes are being
    /// saved (see [`session_end_decision`]).
    SessionEnding,
    /// A save ended, successful or not.
    SaveEnded,
}

/// What to do about the inhibitor after a [`SessionEvent`].
#[derive(Debug, PartialEq, Eq)]
pub enum InhibitorStep<C> {
    Nothing,
    /// Ask the desktop for one, then tell the answer with
    /// [`SessionInhibition::asked`].
    Ask(SessionWait),
    /// Give this one back.
    Release(C),
}

/// Decides when the desktop session is asked to wait before it ends, and
/// keeps the one inhibitor (`C`, the desktop's cookie) that does. It covers
/// an order and the save of its outcome without a gap, and goes as soon as
/// nothing needs it: a save that failed isn't waited for, or a full disk
/// would keep the user from logging out (the announced end tries it once
/// more, as for any change).
#[derive(Debug)]
pub struct SessionInhibition<C> {
    /// Orders on their way to the bank (the bank service runs one at a
    /// time; another one fails as busy).
    orders: usize,
    awaits_save: bool,
    inhibitor: Option<C>,
}

impl<C> Default for SessionInhibition<C> {
    fn default() -> Self {
        SessionInhibition { orders: 0, awaits_save: false, inhibitor: None }
    }
}

impl<C> SessionInhibition<C> {
    /// Takes note of `event`; `save_busy`: a save runs or is due.
    pub fn on(&mut self, event: SessionEvent, save_busy: bool) -> InhibitorStep<C> {
        match event {
            SessionEvent::OrderBegins => self.orders += 1,
            SessionEvent::OrderEnded => {
                debug_assert!(self.orders > 0, "an order ended that never began");
                self.orders = self.orders.saturating_sub(1);
                self.awaits_save = true;
            }
            SessionEvent::SessionEnding => self.awaits_save = true,
            SessionEvent::SaveEnded => {}
        }
        self.awaits_save &= save_busy;
        let wait =
            if self.orders > 0 { Some(SessionWait::Order) } else { self.awaits_save.then_some(SessionWait::Save) };
        match (wait, &self.inhibitor) {
            (Some(wait), None) => InhibitorStep::Ask(wait),
            (None, Some(_)) => self.inhibitor.take().map_or(InhibitorStep::Nothing, InhibitorStep::Release),
            (Some(_), Some(_)) | (None, None) => InhibitorStep::Nothing,
        }
    }

    /// The desktop's answer to [`InhibitorStep::Ask`]; `None`: it offers no
    /// way to wait (it is asked again at the next event).
    pub fn asked(&mut self, inhibitor: Option<C>) {
        debug_assert!(self.inhibitor.is_none(), "a second inhibitor");
        self.inhibitor = inhibitor;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::saver::{Flushed, Next, SaverState};

    /// [`SessionInhibition`] with a desktop that hands out inhibitors and
    /// the real saver's state.
    #[derive(Default)]
    struct Desktop {
        inhibition: SessionInhibition<u32>,
        saver: SaverState<()>,
        /// The desktop has no session manager.
        offers_none: bool,
        /// The inhibitors handed out and not given back.
        held: Vec<u32>,
        /// What each inhibitor handed out was for.
        reasons: Vec<SessionWait>,
    }

    impl Desktop {
        fn on(&mut self, event: SessionEvent) {
            match self.inhibition.on(event, self.saver.is_busy()) {
                InhibitorStep::Nothing => {}
                InhibitorStep::Ask(wait) => {
                    self.reasons.push(wait);
                    let cookie = self.reasons.len() as u32;
                    self.inhibition.asked((!self.offers_none).then_some(cookie));
                    if !self.offers_none {
                        self.held.push(cookie);
                    }
                }
                InhibitorStep::Release(cookie) => {
                    let position = self.held.iter().position(|held| *held == cookie);
                    self.held.remove(position.expect("only an inhibitor held is given back"));
                }
            }
            assert!(self.held.len() <= 1, "never two: {:?}", self.held);
        }

        /// The running save ends.
        fn saved(&mut self, succeeded: bool) {
            self.saver.finish(succeeded, Instant::now());
            self.on(SessionEvent::SaveEnded);
        }

        /// An order up to where its helper runs: stored as being sent, and
        /// that saved.
        fn send(&mut self) {
            self.on(SessionEvent::OrderBegins);
            assert_eq!(self.held.len(), 1, "before anything changed");
            self.saver.change(Instant::now());
            assert!(matches!(self.saver.flush((), Instant::now()), Flushed::Later(Next::Save(_))));
            self.saved(true);
            assert_eq!(self.held.len(), 1, "the order isn't over with its first save");
        }

        /// The order's outcome is stored, its save begins.
        fn store_outcome(&mut self) {
            self.saver.change(Instant::now());
            assert!(matches!(self.saver.hurry(Instant::now()), Next::Save(_)));
        }
    }

    /// However an order ends, the session waits until that is on disk, and
    /// with one inhibitor all along.
    #[test]
    fn the_session_waits_for_an_order_until_its_outcome_is_on_disk() {
        use SessionEvent::{OrderEnded, SessionEnding};
        type Path = (&'static str, fn(&mut Desktop));
        let paths: &[Path] = &[
            ("answered, refused or cancelled: saved after the helper ended", |desktop| {
                desktop.send();
                desktop.store_outcome();
                desktop.on(OrderEnded);
                assert_eq!(desktop.held.len(), 1, "handed over to the save");
                desktop.saved(true);
            }),
            ("answered, refused or cancelled: saved while the helper ends", |desktop| {
                desktop.send();
                desktop.store_outcome();
                desktop.saved(true);
                assert_eq!(desktop.held.len(), 1);
                desktop.on(OrderEnded);
            }),
            ("the outcome couldn't be saved: a full disk doesn't hold the session up", |desktop| {
                desktop.send();
                desktop.store_outcome();
                desktop.on(OrderEnded);
                desktop.saved(false);
                assert!(desktop.saver.has_unsaved_changes());
            }),
            ("not sent: it couldn't be saved before", |desktop| {
                desktop.on(SessionEvent::OrderBegins);
                desktop.saver.change(Instant::now());
                desktop.saver.flush((), Instant::now());
                desktop.saved(false);
                assert_eq!(desktop.held.len(), 1);
                desktop.store_outcome();
                desktop.on(OrderEnded);
                desktop.saved(true);
            }),
            ("not sent: refused before it was stored", |desktop| {
                desktop.on(SessionEvent::OrderBegins);
                desktop.on(OrderEnded);
            }),
            ("another change is saved meanwhile", |desktop| {
                desktop.send();
                desktop.saver.change(Instant::now());
                desktop.saver.hurry(Instant::now());
                desktop.saved(true);
                assert_eq!(desktop.held.len(), 1);
                desktop.store_outcome();
                desktop.on(OrderEnded);
                desktop.saved(true);
            }),
            ("the user logs out meanwhile and stays after all", |desktop| {
                desktop.send();
                desktop.on(SessionEnding);
                assert_eq!(desktop.held.len(), 1);
                desktop.store_outcome();
                desktop.on(SessionEnding);
                desktop.on(OrderEnded);
                desktop.on(SessionEnding);
                assert_eq!(desktop.held.len(), 1);
                desktop.saved(true);
            }),
            ("a second order is refused as busy", |desktop| {
                desktop.send();
                desktop.on(SessionEvent::OrderBegins);
                desktop.store_outcome();
                desktop.on(OrderEnded);
                desktop.saved(true);
                assert_eq!(desktop.held.len(), 1, "the first one still runs");
                desktop.store_outcome();
                desktop.on(OrderEnded);
                desktop.saved(true);
            }),
        ];
        for (path, run) in paths {
            let mut desktop = Desktop::default();
            run(&mut desktop);
            assert_eq!(desktop.held, [0; 0], "{path}: given back");
            assert_eq!(desktop.reasons, [SessionWait::Order], "{path}: one inhibitor, never let go in between");
            // The next order is waited for again.
            run(&mut desktop);
            assert_eq!(desktop.held, [0; 0], "{path}, twice");
            assert_eq!(desktop.reasons.len(), 2, "{path}, twice");
        }
    }

    #[test]
    fn without_an_order_the_session_waits_only_for_a_save_when_it_ends() {
        let mut desktop = Desktop::default();
        desktop.store_outcome();
        desktop.saved(true);
        desktop.on(SessionEvent::SessionEnding);
        assert_eq!(desktop.reasons, [], "nothing to wait for");

        for succeeded in [true, false] {
            desktop.reasons.clear();
            desktop.store_outcome();
            desktop.on(SessionEvent::SessionEnding);
            desktop.on(SessionEvent::SessionEnding);
            assert_eq!((desktop.held.len(), &desktop.reasons[..]), (1, &[SessionWait::Save][..]));
            desktop.saved(succeeded);
            assert_eq!(desktop.held, [0; 0]);
        }
    }

    #[test]
    fn a_desktop_that_offers_no_inhibitor_is_asked_again_and_gets_none_back() {
        let mut desktop = Desktop { offers_none: true, ..Desktop::default() };
        desktop.on(SessionEvent::OrderBegins);
        desktop.offers_none = false;
        desktop.on(SessionEvent::SessionEnding);
        assert_eq!(desktop.held.len(), 1, "the session manager is there now");
        desktop.offers_none = true;
        desktop.on(SessionEvent::OrderEnded);
        assert_eq!(desktop.held, [0; 0]);
    }

    #[test]
    fn the_end_of_the_session_waits_only_for_changes_not_on_disk() {
        let cases = [
            ((false, false), SessionEndAction::Allow),
            ((true, false), SessionEndAction::Save),
            ((true, true), SessionEndAction::Save),
            ((false, true), SessionEndAction::SaveAgain),
        ];
        for ((save_busy, unsaved_changes), expected) in cases {
            let decision = session_end_decision(save_busy, unsaved_changes);
            assert_eq!(decision, expected, "busy: {save_busy}, unsaved: {unsaved_changes}");
        }
    }

    #[test]
    fn close_decisions() {
        let idle = CloseState::default();
        let bank = CloseState { bank_busy: true, ..idle };
        let cases = [
            (idle, CloseAction::Close),
            (CloseState { bank_stops_silently: true, ..bank }, CloseAction::StopBankOperation),
            (bank, CloseAction::AskToCancelBankOperation),
            (CloseState { bank_question_open: true, ..bank }, CloseAction::Refuse),
            (CloseState { pending: PendingClose::BankOperation, ..bank }, CloseAction::Refuse),
            // A bank operation is dealt with before anything else, even an
            // explicit choice to discard unsaved changes.
            (CloseState { discard_unsaved: true, ..bank }, CloseAction::AskToCancelBankOperation),
            (CloseState { save_busy: true, ..idle }, CloseAction::WaitForSave),
            (CloseState { save_busy: true, unsaved_changes: true, ..idle }, CloseAction::WaitForSave),
            (CloseState { unsaved_changes: true, ..idle }, CloseAction::AskAboutUnsavedChanges),
            (CloseState { unsaved_changes: true, dialog_visible: true, ..idle }, CloseAction::Refuse),
            (CloseState { unsaved_changes: true, discard_unsaved: true, ..idle }, CloseAction::Close),
            (CloseState { save_busy: true, discard_unsaved: true, ..idle }, CloseAction::Close),
        ];
        for (state, expected) in cases {
            assert_eq!(close_decision(state), expected, "{state:?}");
        }
    }

    #[test]
    fn a_close_waiting_for_a_save_completes_only_if_it_succeeded() {
        assert_eq!(close_after_save(true, false), CloseAction::Close);
        assert_eq!(close_after_save(true, true), CloseAction::Close);
        assert_eq!(close_after_save(false, false), CloseAction::AskAboutUnsavedChanges);
        assert_eq!(close_after_save(false, true), CloseAction::Refuse);
    }

    #[test]
    fn lock_decisions() {
        let idle = LockState::default();
        let cases = [
            (idle, LockDecision::Now),
            (LockState { bank_busy: true, ..idle }, LockDecision::AfterBankActivity),
            (
                LockState {
                    bank_busy: true,
                    brief_hold: true,
                    save_busy: true,
                    unsaved_changes: true,
                    save_retried: false,
                },
                LockDecision::AfterBankActivity,
            ),
            // A password change's new key isn't lost to a lock.
            (LockState { brief_hold: true, save_busy: true, ..idle }, LockDecision::AfterBriefOperation),
            (LockState { save_busy: true, ..idle }, LockDecision::AfterSave),
            (LockState { save_busy: true, unsaved_changes: true, ..idle }, LockDecision::AfterSave),
            // Unsaved changes are saved once more before giving up.
            (LockState { unsaved_changes: true, ..idle }, LockDecision::SaveFirst),
            (LockState { unsaved_changes: true, save_retried: true, ..idle }, LockDecision::NotWhileUnsaved),
            (LockState { save_retried: true, ..idle }, LockDecision::Now),
        ];
        for (state, expected) in cases {
            assert_eq!(lock_decision(state), expected, "{state:?}");
        }
    }
}
