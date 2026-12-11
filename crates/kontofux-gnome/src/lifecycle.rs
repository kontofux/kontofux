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
// without a display. `KontofuxWindow` and `KontofuxApplication` carry them
// out.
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

/// What a window is waiting for before it closes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingClose {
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
pub(crate) struct CloseState {
    pub(crate) pending: PendingClose,
    /// The user chose to close despite changes that could not be saved.
    pub(crate) discard_unsaved: bool,
    /// The "cancel the bank operation?" question is showing.
    pub(crate) bank_question_open: bool,
    pub(crate) bank_busy: bool,
    /// The running bank operation is a quick query that may be stopped
    /// without asking.
    pub(crate) bank_stops_silently: bool,
    pub(crate) save_busy: bool,
    /// The newest changes failed to save and nothing is retrying.
    pub(crate) unsaved_changes: bool,
    /// The window shows a dialog (nothing is asked on top of it).
    pub(crate) dialog_visible: bool,
}

/// What to do about a close request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseAction {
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
pub(crate) fn close_decision(state: CloseState) -> CloseAction {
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
pub(crate) fn close_after_save(succeeded: bool, dialog_visible: bool) -> CloseAction {
    if succeeded {
        CloseAction::Close
    } else if dialog_visible {
        CloseAction::Refuse
    } else {
        CloseAction::AskAboutUnsavedChanges
    }
}

/// What locking depends on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LockState {
    /// A bank operation runs, or a series of them (a synchronization,
    /// sending a payment, fetching statements) is under way.
    pub(crate) bank_busy: bool,
    /// A short internal operation needs the session (e.g. a password
    /// change deriving its new key).
    pub(crate) brief_hold: bool,
    pub(crate) save_busy: bool,
    /// The newest changes failed to save and nothing is retrying.
    pub(crate) unsaved_changes: bool,
    /// This lock request already saved the unsaved changes once more.
    pub(crate) save_retried: bool,
}

/// Whether the database may lock now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockDecision {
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
pub(crate) fn lock_decision(state: LockState) -> LockDecision {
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
pub(crate) enum SessionEndAction {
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
pub(crate) fn session_end_decision(save_busy: bool, unsaved_changes: bool) -> SessionEndAction {
    if save_busy {
        SessionEndAction::Save
    } else if unsaved_changes {
        SessionEndAction::SaveAgain
    } else {
        SessionEndAction::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
