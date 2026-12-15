/* bank_progress.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The progress dialog of a running bank operation: what the backend is
// doing, its messages, and a button to cancel (Escape cancels too). Shown
// once an operation takes noticeable time or reports something. A series of
// operations (see `bank_service::ProgressScope`) shares one dialog, which
// names the current step; or the caller shows the progress itself
// (`InlineProgress`). Bank text is shown as plain text only; what the
// backend itself reports comes as typed events, worded here in the user's
// language.
//
// The dialog never covers what the user has to deal with: a question of the
// operation (PIN, TAN, approval, payee warning), a notice between the
// operations of a series, or the window's question whether to cancel.
// `ProgressDisplay` alone presents and closes it, and only when its
// `ProgressGate` says so: never while such a dialog is open or about to
// open, whatever timer or event makes the progress due. A question asked
// while the dialog is shown opens on top of it (dialogs on a window stack,
// the newest on top), so the question is always the one the user can reach,
// and its Cancel cancels the operation.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_banking::protocol::PromptId;
use kontofux_banking::{Event, LeftOut, Severity};

/// Most log lines kept in the dialog.
const MAX_LOG_LINES: usize = 200;

/// The log line an event adds, if any: the bank's own text as it is, the
/// backend's reports worded in the user's language.
fn log_line(event: &Event) -> Option<(Severity, String)> {
    match event {
        Event::Log { severity, text } => Some((*severity, text.clone())),
        Event::LeftOut(left_out) => Some((Severity::Warning, left_out_text(*left_out))),
        Event::AnswerNotDelivered => {
            Some((Severity::Warning, gettext("Your last answer did not reach the bank. Please answer again.")))
        }
        Event::PinChecked { .. } | Event::BankMessage { .. } => None,
    }
}

/// What the backend left out of a list of the bank's, as a sentence.
fn left_out_text(left_out: LeftOut) -> String {
    match left_out {
        LeftOut::Accounts => gettext("Your bank listed accounts Kontofux can't use. They are left out."),
        LeftOut::OrdersBeyondLimit { count } => ngettext(
            "Your bank lists more orders than Kontofux shows: {n} is left out.",
            "Your bank lists more orders than Kontofux shows: {n} are left out.",
            count,
        )
        .replace("{n}", &count.to_string()),
        LeftOut::UnreadableOrders { count } => ngettext(
            "Your bank lists {n} order Kontofux can't read. It is left out.",
            "Your bank lists {n} orders Kontofux can't read. They are left out.",
            count,
        )
        .replace("{n}", &count.to_string()),
        LeftOut::OrdersCutShort => gettext("Your bank's list was cut short: it may hold more orders than shown."),
    }
}

/// What the dialog says while nothing more specific is known.
fn default_status() -> String {
    gettext("Communicating with your bank…")
}

/// "{name} ({n} of {total})": which of a series of operations runs, for
/// the dialog of a [`crate::bank_service::ProgressScope`].
pub(crate) fn step_subtitle(name: &str, number: usize, total: usize) -> String {
    let name = name.trim();
    if total <= 1 {
        return name.to_owned();
    }
    // Translators: e.g. "2 of 3": the second of three banks being contacted.
    let count = gettext("{n} of {total}").replace("{n}", &number.to_string()).replace("{total}", &total.to_string());
    if name.is_empty() {
        count
    } else {
        format!("{name} ({count})")
    }
}

/// Progress shown by the caller instead of a dialog: what the backend
/// reports (not the bank's own log lines) goes to `show`.
pub(crate) struct InlineProgress {
    show: Box<dyn Fn(&str)>,
}

impl InlineProgress {
    pub(crate) fn new(show: impl Fn(&str) + 'static) -> Self {
        Self { show: Box::new(show) }
    }

    pub(crate) fn apply(&self, event: &Event) {
        if matches!(event, Event::LeftOut(_) | Event::AnswerNotDelivered) {
            if let Some((_, text)) = log_line(event) {
                (self.show)(&text);
            }
        }
    }
}

/// What to warn about before an operation is cancelled from the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelWarning {
    /// Cancel right away.
    None,
    /// The operation sends an order the bank may already have received:
    /// cancelling leaves its outcome unknown, so the user confirms first.
    OrderOutcome,
}

pub(crate) struct ProgressDialog {
    dialog: adw::Dialog,
    status: gtk::Label,
    /// Which of a series of operations runs, if it is one.
    subtitle: gtk::Label,
    log_scroller: gtk::ScrolledWindow,
    log: gtk::ListBox,
    log_lines: Cell<usize>,
    cancel: gtk::Button,
    warning: Cell<CancelWarning>,
    on_cancel: Rc<dyn Fn()>,
    /// The open "cancel while sending?" question, closed with the dialog.
    cancel_question: RefCell<Option<adw::AlertDialog>>,
}

impl ProgressDialog {
    /// A dialog that calls `on_cancel` when the user asks to cancel (after
    /// confirming, if `warning` says so).
    fn new(warning: CancelWarning, on_cancel: impl Fn() + 'static) -> Rc<Self> {
        let dialog = adw::Dialog::new();
        dialog.set_title(&gettext("Online Banking"));
        dialog.set_content_width(420);
        // Closing (Escape) means cancelling, see `close-attempt` below.
        dialog.set_can_close(false);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.set_margin_top(12);
        content.set_margin_bottom(24);
        content.set_margin_start(24);
        content.set_margin_end(24);

        let status = gtk::Label::new(Some(&gettext("Communicating with your bank…")));
        status.set_use_markup(false);
        status.set_wrap(true);
        status.set_justify(gtk::Justification::Center);
        status.add_css_class("title-4");
        content.append(&status);

        let subtitle = gtk::Label::new(None);
        subtitle.set_use_markup(false);
        subtitle.set_wrap(true);
        subtitle.set_justify(gtk::Justification::Center);
        subtitle.add_css_class("dim-label");
        subtitle.set_visible(false);
        content.append(&subtitle);

        let spinner = adw::Spinner::new();
        spinner.set_size_request(32, 32);
        spinner.set_halign(gtk::Align::Center);
        content.append(&spinner);

        let log = gtk::ListBox::new();
        log.set_selection_mode(gtk::SelectionMode::None);
        log.add_css_class("boxed-list");
        let log_scroller = gtk::ScrolledWindow::new();
        log_scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
        log_scroller.set_min_content_height(120);
        log_scroller.set_max_content_height(240);
        log_scroller.set_propagate_natural_height(true);
        log_scroller.set_child(Some(&log));
        log_scroller.set_visible(false);
        follow_new_lines(&log_scroller);
        content.append(&log_scroller);

        let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
        cancel.add_css_class("pill");
        cancel.set_halign(gtk::Align::Center);
        content.append(&cancel);

        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.set_show_end_title_buttons(false);
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        dialog.set_child(Some(&toolbar));

        let this = Rc::new(Self {
            dialog,
            status,
            subtitle,
            log_scroller,
            log,
            log_lines: Cell::new(0),
            cancel,
            warning: Cell::new(warning),
            on_cancel: Rc::new(on_cancel),
            cancel_question: RefCell::default(),
        });
        let weak = Rc::downgrade(&this);
        this.cancel.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.request_cancel();
            }
        });
        let weak = Rc::downgrade(&this);
        this.dialog.connect_close_attempt(move |_| {
            if let Some(this) = weak.upgrade() {
                this.request_cancel();
            }
        });
        this
    }

    /// The user asked to cancel (button or Escape): cancels, after
    /// confirming where the warning says so. Ignored once cancelling.
    fn request_cancel(self: &Rc<Self>) {
        if !self.cancel.is_sensitive() || self.cancel_question.borrow().is_some() {
            return;
        }
        match self.warning.get() {
            CancelWarning::None => {
                self.set_cancelling();
                (self.on_cancel)();
            }
            CancelWarning::OrderOutcome => self.confirm_cancel_order(),
        }
    }

    /// Asks before cancelling an operation that sends an order. Nothing
    /// changes unless the user confirms; the operation goes on meanwhile.
    fn confirm_cancel_order(self: &Rc<Self>) {
        let alert = adw::AlertDialog::new(
            Some(&gettext("Cancel While Sending?")),
            Some(&gettext(
                "Your bank may already have received the order. If you cancel now, Kontofux can't tell whether it will be carried out: check your account before you send it again.",
            )),
        );
        alert.add_response("keep", &gettext("_Keep Waiting"));
        alert.add_response("cancel-order", &gettext("_Cancel Anyway"));
        alert.set_response_appearance("cancel-order", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("keep"));
        alert.set_close_response("keep");
        let weak = Rc::downgrade(self);
        alert.connect_response(None, move |_, response| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.cancel_question.take();
            if response == "cancel-order" && this.cancel.is_sensitive() {
                this.set_cancelling();
                (this.on_cancel)();
            }
        });
        alert.present(Some(&self.dialog));
        self.cancel_question.replace(Some(alert));
    }

    fn present(&self, parent: Option<&impl IsA<gtk::Widget>>) {
        self.dialog.present(parent);
    }

    fn close(&self) {
        if let Some(question) = self.cancel_question.take() {
            question.force_close();
        }
        self.dialog.force_close();
    }

    /// Another operation of a series starts in this dialog: shown as
    /// running again, cancelled with `warning`'s confirmation. The log
    /// stays.
    fn begin_run(&self, warning: CancelWarning) {
        if let Some(question) = self.cancel_question.take() {
            question.force_close();
        }
        self.warning.set(warning);
        self.cancel.set_sensitive(true);
        self.status.set_text(&default_status());
    }

    /// Names the operation of a series that runs, or nothing.
    pub(crate) fn set_subtitle(&self, text: Option<&str>) {
        self.subtitle.set_text(text.unwrap_or_default());
        self.subtitle.set_visible(text.is_some_and(|text| !text.is_empty()));
    }

    /// Shows that cancellation was requested.
    pub(crate) fn set_cancelling(&self) {
        self.cancel.set_sensitive(false);
        self.status.set_text(&gettext("Cancelling…"));
    }

    /// Adds what `event` reports to the log; "Cancelling…" stays shown.
    pub(crate) fn apply(&self, event: &Event) {
        if let Some((severity, text)) = log_line(event) {
            self.add_log_line(severity, &text);
        }
    }

    fn add_log_line(&self, severity: Severity, text: &str) {
        let label = gtk::Label::new(Some(text));
        label.set_use_markup(false);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_xalign(0.0);
        label.set_selectable(true);
        label.set_margin_top(6);
        label.set_margin_bottom(6);
        label.set_margin_start(12);
        label.set_margin_end(12);
        match severity {
            Severity::Info => {}
            Severity::Warning => label.add_css_class("warning"),
            Severity::Error => label.add_css_class("error"),
        }
        self.log.append(&label);
        let lines = self.log_lines.get() + 1;
        if lines > MAX_LOG_LINES {
            if let Some(first) = self.log.row_at_index(0) {
                self.log.remove(&first);
            }
        }
        self.log_lines.set(lines.min(MAX_LOG_LINES));
        self.log_scroller.set_visible(true);
    }
}

/// Keeps the newest log line in view: scrolls to the end whenever lines
/// are added, unless the user scrolled away from the end.
fn follow_new_lines(scroller: &gtk::ScrolledWindow) {
    let adjustment = scroller.vadjustment();
    let following = Rc::new(Cell::new(true));
    {
        let following = Rc::clone(&following);
        adjustment.connect_value_changed(move |adjustment| following.set(is_at_end(adjustment)));
    }
    // A new line grows the content: `upper` changes, the value doesn't.
    adjustment.connect_upper_notify(move |adjustment| {
        if following.get() {
            let adjustment = adjustment.downgrade();
            // After the change is complete (the page size may follow).
            glib::idle_add_local_once(move || {
                if let Some(adjustment) = adjustment.upgrade() {
                    adjustment.set_value(adjustment.upper() - adjustment.page_size());
                }
            });
        }
    });
}

/// Whether the adjustment shows the end of its content (within a pixel).
fn is_at_end(adjustment: &gtk::Adjustment) -> bool {
    adjustment.value() + adjustment.page_size() >= adjustment.upper() - 1.0
}

/// Something the user has to deal with while an operation, or a series of
/// them, runs; the progress dialog must not cover it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum UserTurn {
    /// A question of the running operation, from the moment it arrives
    /// (before its dialog is shown) until it is answered or closed.
    Prompt(PromptId),
    /// Another dialog of the app, open until closed: a notice between the
    /// operations of a series, or the window's question whether to cancel.
    Dialog(u64),
}

/// What the progress display does after a change of its [`ProgressGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub(crate) enum GateStep {
    /// Nothing changes.
    Keep,
    /// Present the dialog now.
    Present,
    /// Close the dialog for good.
    Close,
}

/// When the progress dialog is presented: the one decision, so that no
/// timer, event or answer can put it on top of what the user has to deal
/// with.
///
/// The progress is due once the operation has taken noticeable time or
/// reported something; the dialog is presented once it is due and nothing
/// is the user's turn. Once presented it stays until the end: what the user
/// is asked afterwards opens on top of it. Between the operations of a
/// series nothing is presented until the next one begins, and after the end
/// nothing is presented any more.
#[derive(Debug, Default)]
pub(crate) struct ProgressGate {
    due: bool,
    turns: HashSet<UserTurn>,
    presented: bool,
    /// An operation of a series ended and the next one hasn't begun: a
    /// question of the ended one closing late must not present the
    /// progress of an operation that no longer runs.
    between_runs: bool,
    ended: bool,
}

impl ProgressGate {
    /// The progress is due: the operation has taken noticeable time or
    /// reported something.
    pub(crate) fn make_due(&mut self) -> GateStep {
        self.due = true;
        self.settle()
    }

    /// `turn` is the user's: nothing is presented until it ends.
    pub(crate) fn begin_turn(&mut self, turn: UserTurn) {
        if !self.ended {
            self.turns.insert(turn);
        }
    }

    /// `turn` is over (ending it again changes nothing).
    pub(crate) fn end_turn(&mut self, turn: UserTurn) -> GateStep {
        self.turns.remove(&turn);
        self.settle()
    }

    /// The running operation is over: its questions are moot. Presents
    /// nothing until the series' next operation begins with
    /// [`ProgressGate::begin_run`]: the series may be over as well.
    pub(crate) fn end_operation(&mut self) {
        self.turns.retain(|turn| !matches!(turn, UserTurn::Prompt(_)));
        self.between_runs = true;
    }

    /// Another operation of a series begins: the progress shows if it was
    /// due already.
    pub(crate) fn begin_run(&mut self) -> GateStep {
        self.between_runs = false;
        self.settle()
    }

    /// The operation, or the series, is over: the dialog closes if it was
    /// presented, and nothing is presented any more.
    pub(crate) fn end(&mut self) -> GateStep {
        self.ended = true;
        self.turns.clear();
        if std::mem::take(&mut self.presented) {
            GateStep::Close
        } else {
            GateStep::Keep
        }
    }

    fn settle(&mut self) -> GateStep {
        if self.ended || self.between_runs || self.presented || !self.due || !self.turns.is_empty() {
            return GateStep::Keep;
        }
        self.presented = true;
        GateStep::Present
    }
}

/// The progress of an operation, or of a series of them: the one owner of
/// its [`ProgressDialog`], which it presents and closes as its
/// [`ProgressGate`] says.
pub(crate) struct ProgressDisplay {
    app: glib::WeakRef<gtk::Application>,
    gate: RefCell<ProgressGate>,
    dialog: Rc<ProgressDialog>,
    next_dialog: Cell<u64>,
}

impl ProgressDisplay {
    /// A display whose dialog is presented on `app`'s active window and
    /// calls `on_cancel` when the user asks to cancel (see
    /// [`ProgressDialog::new`]).
    pub(crate) fn new(
        app: &impl IsA<gtk::Application>,
        warning: CancelWarning,
        on_cancel: impl Fn() + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            app: app.upcast_ref::<gtk::Application>().downgrade(),
            gate: RefCell::default(),
            dialog: ProgressDialog::new(warning, on_cancel),
            next_dialog: Cell::new(0),
        })
    }

    /// The dialog, for what it says; presenting and closing it is the
    /// display's alone.
    pub(crate) fn dialog(&self) -> &ProgressDialog {
        &self.dialog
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
            self.dialog.begin_run(warning);
        }
        let step = self.gate.borrow_mut().begin_run();
        self.take(step);
    }

    /// `dialog` is shown to the user: the progress is not presented on top
    /// of it until it is closed.
    pub(crate) fn hold_while_open(self: &Rc<Self>, dialog: &impl IsA<adw::Dialog>) {
        let turn = UserTurn::Dialog(self.next_dialog.get());
        self.next_dialog.set(self.next_dialog.get().wrapping_add(1));
        self.begin_turn(turn);
        let weak: Weak<Self> = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.end_turn(turn);
            }
        });
    }

    /// See [`ProgressGate::end`].
    pub(crate) fn end(&self) {
        let step = self.gate.borrow_mut().end();
        self.take(step);
    }

    fn take(&self, step: GateStep) {
        match step {
            GateStep::Keep => {}
            GateStep::Present => {
                let parent = self.app.upgrade().and_then(|app| app.active_window());
                self.dialog.present(parent.as_ref());
            }
            GateStep::Close => self.dialog.close(),
        }
    }
}

impl Drop for ProgressDisplay {
    fn drop(&mut self) {
        // Whoever forgot to end it: the dialog must not outlive its
        // operation.
        if self.gate.get_mut().end() == GateStep::Close {
            self.dialog.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backends_reports_are_worded_here_the_banks_text_kept() {
        let bank = Event::Log { severity: Severity::Info, text: "Kontoauszug bereit".into() };
        assert_eq!(log_line(&bank), Some((Severity::Info, "Kontoauszug bereit".into())));
        let (severity, text) = log_line(&Event::LeftOut(LeftOut::UnreadableOrders { count: 2 })).unwrap();
        assert_eq!(severity, Severity::Warning);
        assert!(text.contains('2'), "{text}");
        for left_out in [LeftOut::Accounts, LeftOut::OrdersBeyondLimit { count: 1 }, LeftOut::OrdersCutShort] {
            assert!(log_line(&Event::LeftOut(left_out)).is_some_and(|(_, text)| !text.is_empty()));
        }
        assert!(log_line(&Event::AnswerNotDelivered).is_some());
        assert_eq!(log_line(&Event::PinChecked { login: "1".into(), accepted: true }), None);
        let message = Event::BankMessage { subject: "s".into(), text: "t".into() };
        assert_eq!(log_line(&message), None, "shown after the operation");
    }

    #[test]
    fn a_series_names_its_current_step() {
        assert_eq!(step_subtitle("Sparkasse", 2, 3), "Sparkasse (2 of 3)");
        assert_eq!(step_subtitle("Sparkasse", 1, 1), "Sparkasse");
        assert_eq!(step_subtitle(" ", 1, 2), "1 of 2");
    }

    fn prompt(id: u64) -> UserTurn {
        UserTurn::Prompt(PromptId(id))
    }

    #[test]
    fn the_progress_is_presented_once_due_and_then_stays() {
        let mut gate = ProgressGate::default();
        assert_eq!(gate.begin_run(), GateStep::Keep, "not due yet");
        assert_eq!(gate.make_due(), GateStep::Present);
        assert_eq!(gate.make_due(), GateStep::Keep, "presented already");
        assert_eq!(gate.end(), GateStep::Close);
    }

    #[test]
    fn progress_due_while_a_question_is_open_waits_for_its_answer() {
        // The reported bug: the PIN dialog opened, then the progress delay
        // ran out and the progress dialog covered the PIN dialog.
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep, "the delay ran out");
        assert_eq!(gate.make_due(), GateStep::Keep, "the backend logged something");
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Present, "answered: waiting on the bank again");
    }

    #[test]
    fn a_question_asked_while_the_progress_shows_opens_on_top_of_it() {
        let mut gate = ProgressGate::default();
        assert_eq!(gate.make_due(), GateStep::Present);
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep, "never presented again on top of the question");
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "still shown beneath it");
    }

    #[test]
    fn a_waiting_approval_is_never_covered_while_the_bank_is_polled() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(2));
        for _ in 0..10 {
            // Log lines while the backend asks the bank about the approval.
            assert_eq!(gate.make_due(), GateStep::Keep);
        }
        // The backend closes the approval once the bank has it.
        assert_eq!(gate.end_turn(prompt(2)), GateStep::Present);
    }

    #[test]
    fn the_progress_waits_until_every_question_and_notice_is_over() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(UserTurn::Dialog(0));
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "the notice is still open");
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "ending a turn twice changes nothing");
        assert_eq!(gate.end_turn(UserTurn::Dialog(0)), GateStep::Present);
    }

    #[test]
    fn the_end_of_an_operation_drops_its_questions_but_not_other_dialogs() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        gate.begin_turn(UserTurn::Dialog(0));
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.end_operation();
        // The next operation numbers its prompts from 1 again.
        assert_eq!(gate.begin_run(), GateStep::Keep, "the notice is still open");
        assert_eq!(gate.end_turn(UserTurn::Dialog(0)), GateStep::Present);
    }

    #[test]
    fn the_next_operation_of_a_series_shows_progress_that_was_due() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        // The operation ends (cancelled from its question, say): nothing is
        // presented that the end of the series would close right away.
        gate.end_operation();
        assert_eq!(gate.begin_run(), GateStep::Present, "the next operation begins");
    }

    #[test]
    fn a_question_closing_after_its_operation_ended_presents_nothing() {
        // The ended operation's question dialog is closed with it; its
        // answer arrives later and ends a turn that is gone already.
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.end_operation();
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "no operation runs");
        assert_eq!(gate.make_due(), GateStep::Keep, "no operation runs");
        gate.begin_turn(UserTurn::Dialog(0));
        assert_eq!(gate.end_turn(UserTurn::Dialog(0)), GateStep::Keep, "a notice between operations closed");
        assert_eq!(gate.end(), GateStep::Keep, "the series ended: nothing flashed");
    }

    #[test]
    fn a_question_closing_late_waits_for_the_next_operation_of_the_series() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.end_operation();
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep);
        assert_eq!(gate.begin_run(), GateStep::Present, "the next operation begins");
    }

    #[test]
    fn nothing_is_presented_after_the_end() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.end(), GateStep::Keep, "never presented: nothing to close");
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.begin_turn(prompt(2));
        assert_eq!(gate.end_turn(prompt(2)), GateStep::Keep);
        assert_eq!(gate.begin_run(), GateStep::Keep);
        assert_eq!(gate.end(), GateStep::Keep, "closed once only");
    }
}
