/* bank_progress.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The progress dialog of a running bank operation: what the backend is
// doing, its messages, and a button to cancel (Escape cancels too). A
// series of operations (see `kontofux_app::bank_service::ProgressScope`)
// shares one dialog, which names the current bank. Its status says what
// the operation is doing, e.g. "Fetching statements for Giro". Bank text is shown as
// plain text only; what the backend itself reports comes as typed events,
// worded in the user's language by `kontofux_app::bank_progress`.
//
// When the dialog is presented and closed is decided by
// `kontofux_app::bank_service` (its `ProgressGate`): once an operation takes
// noticeable time or reports something, and never on top of what the user
// has to deal with (a question of the operation, a notice between the
// operations of a series, the window's question whether to cancel). A
// question asked while the dialog is shown opens on top of it (dialogs on a
// window stack, the newest on top), so the question is always the one the
// user can reach, and its Cancel cancels the operation.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_app::bank_progress::{default_status, CancelWarning};
use kontofux_app::bank_service::ProgressView;
use kontofux_banking::Severity;

use crate::application::KontofuxApplication;

/// Most log lines kept in the dialog.
const MAX_LOG_LINES: usize = 200;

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

    /// Says what the operation does now; `None`: the default status. Not
    /// once cancelling, which stays shown.
    fn set_status(&self, text: Option<&str>) {
        if self.cancel.is_sensitive() {
            self.status.set_text(&text.map_or_else(default_status, str::to_owned));
        }
    }

    /// Names the operation of a series that runs, or nothing.
    fn set_subtitle(&self, text: Option<&str>) {
        self.subtitle.set_text(text.unwrap_or_default());
        self.subtitle.set_visible(text.is_some_and(|text| !text.is_empty()));
    }

    /// Shows that cancellation was requested.
    fn set_cancelling(&self) {
        self.cancel.set_sensitive(false);
        self.status.set_text(&gettext("Cancelling…"));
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

/// The progress dialog as the bank operation driver presents it (see
/// [`ProgressView`]): on the application's active window.
pub(crate) struct GtkProgress {
    app: glib::WeakRef<KontofuxApplication>,
    dialog: Rc<ProgressDialog>,
}

impl GtkProgress {
    /// A dialog that calls `on_cancel` when the user asks to cancel (see
    /// [`ProgressDialog::new`]).
    pub(crate) fn new(
        app: &glib::WeakRef<KontofuxApplication>,
        warning: CancelWarning,
        on_cancel: impl Fn() + 'static,
    ) -> Rc<Self> {
        Rc::new(Self { app: app.clone(), dialog: ProgressDialog::new(warning, on_cancel) })
    }
}

impl ProgressView for GtkProgress {
    fn present(&self) {
        let parent = self.app.upgrade().and_then(|app| app.active_window());
        self.dialog.present(parent.as_ref());
    }

    fn close(&self) {
        self.dialog.close();
    }

    fn begin_run(&self, warning: CancelWarning) {
        self.dialog.begin_run(warning);
    }

    fn set_subtitle(&self, text: Option<String>) {
        self.dialog.set_subtitle(text.as_deref());
    }

    fn set_status(&self, text: Option<String>) {
        self.dialog.set_status(text.as_deref());
    }

    fn set_cancelling(&self) {
        self.dialog.set_cancelling();
    }

    fn add_line(&self, severity: Severity, text: String) {
        self.dialog.add_log_line(severity, &text);
    }
}
