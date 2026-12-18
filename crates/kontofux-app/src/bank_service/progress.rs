/* progress.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The progress of a running bank operation, or of a series of them: one
//! owner ([`ProgressDisplay`]) presents and closes the shell's dialog
//! ([`ProgressView`]) only when its `ProgressGate` says so, never on top of
//! what the user has to deal with; or the caller shows the progress itself
//! ([`InlineProgress`]).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use kontofux_banking::Event;

use super::driver::ProgressCancel;
use super::shell::{BankShell, InlineStatus, ProgressView};
use crate::bank_progress::{log_line, CancelWarning, GateStep, ProgressGate, UserTurn};

/// Progress shown by the caller instead of a dialog: what the backend
/// reports (not the bank's own log lines) goes to `status`.
pub(crate) struct InlineProgress {
    status: Rc<dyn InlineStatus>,
}

impl InlineProgress {
    pub(crate) fn new(status: Rc<dyn InlineStatus>) -> Self {
        Self { status }
    }

    pub(crate) fn apply(&self, event: &Event) {
        if matches!(event, Event::LeftOut(_) | Event::AnswerNotDelivered) {
            if let Some((_, text)) = log_line(event) {
                self.status.show(text);
            }
        }
    }
}

/// The progress of an operation, or of a series of them: the one owner of
/// its [`ProgressView`], which it presents and closes as its
/// [`ProgressGate`] says.
pub(crate) struct ProgressDisplay {
    gate: RefCell<ProgressGate>,
    view: Rc<dyn ProgressView>,
    next_dialog: Cell<u64>,
}

impl ProgressDisplay {
    /// A display whose dialog `shell` makes; it calls `cancel` when the
    /// user asks to cancel (see [`BankShell::progress_view`]).
    pub(crate) fn new(shell: &dyn BankShell, warning: CancelWarning, cancel: ProgressCancel) -> Rc<Self> {
        Rc::new(Self {
            gate: RefCell::default(),
            view: shell.progress_view(warning, cancel),
            next_dialog: Cell::new(0),
        })
    }

    /// See [`ProgressGate::make_due`].
    pub(crate) fn make_due(&self) {
        let step = self.gate.borrow_mut().make_due();
        self.take(step);
    }

    /// See [`ProgressGate::begin_turn`].
    pub(crate) fn begin_turn(&self, turn: UserTurn) {
        self.gate.borrow_mut().begin_turn(turn);
    }

    /// See [`ProgressGate::end_turn`].
    pub(crate) fn end_turn(&self, turn: UserTurn) {
        let step = self.gate.borrow_mut().end_turn(turn);
        self.take(step);
    }

    /// See [`ProgressGate::end_operation`].
    pub(crate) fn end_operation(&self) {
        self.gate.borrow_mut().end_operation();
    }

    /// Another operation of a series begins: shown as running again,
    /// cancelled with `warning`'s confirmation (unless the series is being
    /// cancelled, which keeps showing "Cancelling…").
    pub(crate) fn begin_run(&self, warning: Option<CancelWarning>) {
        if let Some(warning) = warning {
            self.view.begin_run(warning);
        }
        let step = self.gate.borrow_mut().begin_run();
        self.take(step);
    }

    /// A dialog is shown to the user: the progress is not presented on top
    /// of it until the returned hold is dropped (when it is closed).
    pub(crate) fn hold(self: &Rc<Self>) -> ProgressHold {
        let turn = UserTurn::Dialog(self.next_dialog.get());
        self.next_dialog.set(self.next_dialog.get().wrapping_add(1));
        self.begin_turn(turn);
        ProgressHold { display: Rc::downgrade(self), turn }
    }

    /// See [`ProgressGate::end`].
    pub(crate) fn end(&self) {
        let step = self.gate.borrow_mut().end();
        self.take(step);
    }

    /// Names the operation of a series that runs.
    pub(crate) fn set_subtitle(&self, text: Option<String>) {
        self.view.set_subtitle(text);
    }

    /// Says what the running operation does now (see
    /// [`ProgressView::set_status`]).
    pub(crate) fn set_status(&self, text: Option<String>) {
        self.view.set_status(text);
    }

    /// Shows that cancellation was requested.
    pub(crate) fn set_cancelling(&self) {
        self.view.set_cancelling();
    }

    /// Adds what `event` reports to the log; "Cancelling…" stays shown.
    pub(crate) fn apply(&self, event: &Event) {
        if let Some((severity, text)) = log_line(event) {
            self.view.add_line(severity, text);
        }
    }

    fn take(&self, step: GateStep) {
        match step {
            GateStep::Keep => {}
            GateStep::Present => self.view.present(),
            GateStep::Close => self.view.close(),
        }
    }
}

impl Drop for ProgressDisplay {
    fn drop(&mut self) {
        // Whoever forgot to end it: the dialog must not outlive its
        // operation.
        if self.gate.get_mut().end() == GateStep::Close {
            self.view.close();
        }
    }
}

/// Keeps the progress from being presented on top of a dialog the user
/// deals with, until dropped (when that dialog closes); see
/// `BankService::hold_progress`.
pub struct ProgressHold {
    display: Weak<ProgressDisplay>,
    turn: UserTurn,
}

impl Drop for ProgressHold {
    fn drop(&mut self) {
        if let Some(display) = self.display.upgrade() {
            display.end_turn(self.turn);
        }
    }
}
