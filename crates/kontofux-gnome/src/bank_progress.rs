/* bank_progress.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The progress dialog of a running bank operation: what the backend is
// doing, its messages, and a button to cancel (Escape cancels too). Shown
// once an operation takes noticeable time or reports something; prompts
// open on top of it. A series of operations (see
// `bank_service::ProgressScope`) shares one dialog, which names the current
// step; or the caller shows the progress itself (`InlineProgress`). Bank
// text is shown as plain text only; what the backend itself reports comes
// as typed events, worded here in the user's language.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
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
    pub(crate) fn new(warning: CancelWarning, on_cancel: impl Fn() + 'static) -> Rc<Self> {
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

    pub(crate) fn present(&self, parent: Option<&impl IsA<gtk::Widget>>) {
        self.dialog.present(parent);
    }

    pub(crate) fn close(&self) {
        if let Some(question) = self.cancel_question.take() {
            question.force_close();
        }
        self.dialog.force_close();
    }

    /// Another operation of a series starts in this dialog: shown as
    /// running again, cancelled with `warning`'s confirmation. The log
    /// stays.
    pub(crate) fn begin_run(&self, warning: CancelWarning) {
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
}
