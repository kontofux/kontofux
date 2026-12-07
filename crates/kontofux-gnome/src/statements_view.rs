/* statements_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Electronic statements: the "Statements" dialog of an account (list,
// open in the default viewer, save a copy) and "Fetch New Statements"
// (see `kontofux_banking_app::statements`). Documents are stored encrypted
// (`kontofux_core::BlobStore`); encryption, decryption and file I/O run on
// worker threads. New statements are highlighted until opened or saved.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_banking::Response;
use kontofux_banking_app::statements::{self, ReceivedStatement, StatementScope};
use kontofux_core::{Attachment, AttachmentError, StatementInfo, Timestamp};

use crate::application::KontofuxApplication;
use crate::bank_service::{self, BankFailure};
use crate::change::Change;
use crate::dates::{format_date, format_timestamp, today};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::KontofuxWindow;

/// How a statement is listed: by number, else period, else arrival.
pub(crate) fn statement_title(info: Option<&StatementInfo>, received: Timestamp) -> String {
    let info = info.cloned().unwrap_or_default();
    match (info.number, info.year, info.period_start, info.period_end) {
        (Some(number), Some(year), ..) => {
            // Translators: an account statement's number and year, e.g. "Statement 5/2026".
            gettext("Statement {number}/{year}")
                .replace("{number}", &number.to_string())
                .replace("{year}", &year.to_string())
        }
        (_, _, Some(start), Some(end)) => {
            // Translators: an account statement's period, e.g. "Statement 01.05.2026 – 31.05.2026".
            gettext("Statement {start} – {end}")
                .replace("{start}", &format_date(start))
                .replace("{end}", &format_date(end))
        }
        _ => {
            // Translators: a statement without number or period, by when it arrived.
            gettext("Statement of {date}").replace("{date}", &format_timestamp(received))
        }
    }
}

/// Opens the "Statements" dialog of `account_id`.
pub(crate) fn present(window: &KontofuxWindow, account_id: u64) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    let (name, linked) = {
        let session = app.session();
        let Some(session) = session.as_ref() else {
            return;
        };
        let Some(account) = session.database.account(account_id) else {
            return;
        };
        (account.name.clone(), session.database.account_link(account_id).is_some())
    };

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    let empty = adw::StatusPage::builder()
        .icon_name("x-office-document-symbolic")
        .title(gettext("No Statements"))
        .vexpand(true)
        .build();
    empty.set_plain_description(&if linked {
        gettext("Electronic statements from your bank appear here once they have been fetched.")
    } else {
        gettext("Link this account to a bank connection to fetch its electronic statements.")
    });
    let clamp =
        adw::Clamp::builder().child(&list).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
    let scrolled = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
    let stack = gtk::Stack::new();
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&scrolled, Some("list"));

    let header = adw::HeaderBar::new();
    let fetch_button = gtk::Button::with_mnemonic(&gettext("_Fetch New"));
    fetch_button.set_tooltip_text(Some(&gettext("Fetch new statements from the bank")));
    fetch_button.set_visible(linked);
    header.pack_start(&fetch_button);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&stack));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&toolbar));

    let dialog = adw::Dialog::builder()
        // Translators: dialog title, e.g. "Statements – Girokonto".
        .title(gettext("Statements – {account}").replace("{account}", &name))
        .content_width(520)
        .content_height(560)
        .child(&toasts)
        .build();

    let view = Rc::new(View { app: app.downgrade(), window: window.downgrade(), account_id, list, stack, toasts });
    view.refresh();

    let weak = Rc::downgrade(&view);
    fetch_button.connect_clicked(move |button| {
        let Some(view) = weak.upgrade() else {
            return;
        };
        let Some(window) = view.window.upgrade() else {
            return;
        };
        button.set_sensitive(false);
        let button = button.clone();
        glib::spawn_future_local(async move {
            if let Some(message) = fetch_new_statements(&window, StatementScope::Account(view.account_id)).await {
                view.toasts.add_toast(plain_text::toast(&message));
            }
            view.refresh();
            button.set_sensitive(true);
        });
    });
    // The view lives as long as the dialog.
    let keep = RefCell::new(Some(view));
    dialog.connect_closed(move |_| {
        keep.take();
    });
    dialog.present(Some(window));
}

struct View {
    app: glib::WeakRef<KontofuxApplication>,
    window: glib::WeakRef<KontofuxWindow>,
    account_id: u64,
    list: gtk::ListBox,
    stack: gtk::Stack,
    toasts: adw::ToastOverlay,
}

impl View {
    fn refresh(self: &Rc<Self>) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let statements: Vec<Attachment> = app
            .session()
            .as_ref()
            .map(|s| s.database.statements_of(self.account_id).into_iter().cloned().collect())
            .unwrap_or_default();
        self.stack.set_visible_child_name(if statements.is_empty() { "empty" } else { "list" });
        for statement in statements {
            self.list.append(&self.row(statement));
        }
    }

    fn row(self: &Rc<Self>, statement: Attachment) -> adw::ActionRow {
        let row = plain_text::action_row(&statement_title(statement.statement.as_ref(), statement.created_at), "");
        // Translators: "Received <date and time> · <file size>".
        row.set_subtitle(
            &gettext("Received {date} · {size}")
                .replace("{date}", &format_timestamp(statement.created_at))
                .replace("{size}", &glib::format_size(statement.size)),
        );
        if statement.statement.as_ref().is_some_and(|info| !info.viewed) {
            let badge = gtk::Label::new(Some(&gettext("New")));
            badge.add_css_class("accent");
            badge.add_css_class("caption-heading");
            badge.set_valign(gtk::Align::Center);
            row.add_suffix(&badge);
        }
        let open = gtk::Button::from_icon_name("document-open-symbolic");
        open.set_tooltip_text(Some(&gettext("Open")));
        open.update_property(&[gtk::accessible::Property::Label(&gettext("Open"))]);
        let save = gtk::Button::from_icon_name("document-save-as-symbolic");
        save.set_tooltip_text(Some(&gettext("Save As…")));
        save.update_property(&[gtk::accessible::Property::Label(&gettext("Save As…"))]);
        for button in [&open, &save] {
            button.set_valign(gtk::Align::Center);
            button.add_css_class("flat");
            row.add_suffix(button);
        }
        row.set_activatable_widget(Some(&open));

        let weak = Rc::downgrade(self);
        let attachment = statement.clone();
        open.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                let attachment = attachment.clone();
                glib::spawn_future_local(async move { view.open(attachment).await });
            }
        });
        let weak = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                let attachment = statement.clone();
                glib::spawn_future_local(async move { view.save_as(attachment).await });
            }
        });
        row
    }

    fn toast(&self, message: &str) {
        self.toasts.add_toast(plain_text::toast(message));
    }

    /// Decrypts the statement into a private temporary file and opens it
    /// with the default app.
    async fn open(self: Rc<Self>, attachment: Attachment) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else {
            return;
        };
        let Some(dir) = crate::paths::opened_documents_dir() else {
            self.toast(&gettext("The statement could not be opened."));
            return;
        };
        if app.session().is_none() {
            return;
        }
        let (id, name) = (attachment.id, attachment.file_name.clone());
        let target = dir.clone();
        let result = gio::spawn_blocking(move || -> Result<std::path::PathBuf, String> {
            let data = crate::paths::attachment_store().read(&attachment).map_err(|e| e.to_string())?;
            crate::documents::write_private_copy(&target, &name, &data).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|_| Err("worker thread panicked".into()));
        let path = match result {
            Ok(path) => path,
            Err(e) => {
                log::warn!("Could not open a statement: {e}");
                self.toast(&gettext("The statement could not be opened."));
                return;
            }
        };
        self.mark_viewed(&app, id);
        {
            // The viewer has the document by then (see `crate::documents`).
            let path = path.clone();
            glib::timeout_add_local_once(crate::documents::COPY_LIFETIME, move || {
                crate::documents::remove_copy(&dir, &path);
            });
        }
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        if let Err(e) = launcher.launch_future(Some(&window)).await {
            log::warn!("Could not launch a viewer for a statement: {e}");
            self.toast(&gettext("No app to show the statement was found."));
        }
    }

    /// Saves a decrypted copy where the user chooses.
    async fn save_as(self: Rc<Self>, attachment: Attachment) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else {
            return;
        };
        let file_dialog = gtk::FileDialog::builder()
            .title(gettext("Save Statement"))
            .initial_name(crate::documents::safe_file_name(&attachment.file_name))
            .build();
        let Ok(file) = file_dialog.save_future(Some(&window)).await else {
            return;
        };
        if app.session().is_none() {
            return;
        }
        let id = attachment.id;
        let data = gio::spawn_blocking(move || crate::paths::attachment_store().read(&attachment))
            .await
            .map_err(|_| "worker thread panicked".to_string())
            .and_then(|result| result.map_err(|e| e.to_string()));
        let written = match data {
            Ok(data) => file
                .replace_contents_future(data.to_vec(), None, false, gio::FileCreateFlags::REPLACE_DESTINATION)
                .await
                .map(|_| ())
                .map_err(|(_, e)| e.to_string()),
            Err(e) => Err(e),
        };
        match written {
            Ok(()) => {
                self.mark_viewed(&app, id);
                self.toast(&gettext("Statement saved"));
            }
            Err(e) => {
                log::warn!("Could not save a statement: {e}");
                self.toast(&gettext("The statement could not be saved."));
            }
        }
    }

    /// Marks a statement as seen (no longer "New") and saves.
    fn mark_viewed(self: &Rc<Self>, app: &KontofuxApplication, id: u64) {
        let marked = app.try_mutate(Change::Sidebar, |db| if db.mark_statement_viewed(id) { Ok(()) } else { Err(()) });
        if marked == Some(Ok(())) {
            self.refresh();
        }
    }
}

/// Fetches new statements for `scope`; each batch is stored encrypted and
/// saved before the bank may count it as delivered ([`Receiver`]).
/// Returns a summary for a toast; failures are shown in a dialog.
pub(crate) async fn fetch_new_statements(window: &KontofuxWindow, scope: StatementScope) -> Option<String> {
    let app = window.application().and_downcast::<KontofuxApplication>()?;
    // What the bank sends is stored before the database may lock.
    let _unlocked = app.hold_unlocked();
    let capabilities = match bank_service::capabilities(&app).await {
        Ok(capabilities) => capabilities,
        Err(failure) => {
            crate::bank_setup::show_failure(window, &gettext("Could Not Fetch Statements"), &failure);
            return None;
        }
    };
    let plans = app.session().as_ref().map(|s| statements::plan(&s.database, scope, capabilities.operations))?;
    if plans.is_empty() {
        return Some(gettext("Your bank offers no electronic statements for this account."));
    }
    let mut stored = 0usize;
    // Documents the bank offers that Kontofux can't take: they stay new
    // at the bank.
    let mut left_at_bank = 0u32;
    let mut failures: Vec<BankFailure> = Vec::new();
    let progress = bank_service::ProgressScope::dialog(&app);
    let total = plans.len();
    for (index, plan) in plans.into_iter().enumerate() {
        if progress.is_cancelled() {
            break;
        }
        let name = crate::bank_sync::connection_name(&app, plan.connection_id);
        progress.set_step(&name, index + 1, total);
        let receiver = Receiver { plan, stored: Default::default() };
        let response = bank_service::run_storing(&app, receiver.plan.request(), &receiver).await;
        stored += receiver.stored.get();
        let outcomes = match response {
            Ok(Response::Statements(results)) => {
                statements::outcomes(&receiver.plan, results).map_err(BankFailure::Bank)
            }
            Ok(_) => Err(BankFailure::Interrupted("unexpected response to a statements request".into())),
            Err(failure) => Err(failure),
        };
        match outcomes {
            Ok(outcomes) => {
                for outcome in outcomes {
                    match outcome.result {
                        Ok(result) => left_at_bank = left_at_bank.saturating_add(result.left_at_bank),
                        Err(error) => failures.push(BankFailure::Bank(error)),
                    }
                }
            }
            Err(failure) => {
                let stop = failure.is_cancelled();
                failures.push(failure);
                if stop {
                    break;
                }
            }
        }
    }
    drop(progress);
    if let Some(failure) = failures.first() {
        crate::bank_setup::show_failure(window, &gettext("Could Not Fetch All Statements"), failure);
    }
    if left_at_bank > 0 {
        show_left_at_bank(window, left_at_bank);
    }
    Some(if stored == 0 {
        gettext("No new statements")
    } else {
        ngettext("{n} new statement", "{n} new statements", u32::try_from(stored).unwrap_or(u32::MAX))
            .replace("{n}", &stored.to_string())
    })
}

/// Stores the statements of one plan's request as they arrive, at its
/// checkpoints.
struct Receiver {
    plan: statements::StatementPlan,
    /// How many new statements were stored.
    stored: std::cell::Cell<usize>,
}

impl bank_service::DocumentStore for Receiver {
    fn store<'a>(
        &'a self,
        app: &'a KontofuxApplication,
        documents: Vec<(u32, kontofux_banking::Statement)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + 'a>> {
        Box::pin(async move {
            // Hashing up to hundreds of MiB of documents: not on the main
            // thread.
            let plan = self.plan.clone();
            let paired = match gio::spawn_blocking(move || statements::pair(&plan, documents)).await {
                Ok(Ok(paired)) => paired,
                Ok(Err(error)) => {
                    log::error!("Statements that can't be stored arrived: {error}");
                    return false;
                }
                Err(_) => {
                    log::error!("Hashing the statements failed");
                    return false;
                }
            };
            let received = match app.session().as_ref() {
                Some(session) => statements::receive(&session.database, paired, today()),
                // Locked meanwhile: nothing is stored, so nothing counts as
                // delivered.
                None => return false,
            };
            let (new, failed) = store(app, received.new).await;
            self.stored.set(self.stored.get() + new);
            failed == 0
        })
    }
}

/// Tells the user that statements their bank offers can't be taken into
/// Kontofux (not a PDF, too large): the bank keeps offering them.
fn show_left_at_bank(window: &KontofuxWindow, count: u32) {
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Some Statements Stay at Your Bank")),
        Some(
            &ngettext(
                "Your bank offers {n} statement Kontofux can't store. It stays available in your online banking: download it there.",
                "Your bank offers {n} statements Kontofux can't store. They stay available in your online banking: download them there.",
                count,
            )
            .replace("{n}", &count.to_string()),
        ),
    );
    dialog.add_response("close", &gettext("_Close"));
    dialog.present(Some(window));
}

/// Encrypts each statement into a blob (worker thread), then records it;
/// the checkpoint that handed them over saves the database. Returns how
/// many were stored, and how many could not be (one stored already with the
/// same content counts as neither).
async fn store(app: &KontofuxApplication, received: Vec<ReceivedStatement>) -> (usize, usize) {
    let mut stored = 0;
    let mut failed = 0;
    let total = received.len();
    for (index, statement) in received.into_iter().enumerate() {
        if app.session().is_none() {
            // Locked meanwhile: the rest can't be stored.
            return (stored, failed + (total - index));
        }
        let ReceivedStatement { statement, data } = statement;
        let blob = gio::spawn_blocking(move || crate::paths::attachment_store().write(&data)).await;
        let blob = match blob {
            Ok(Ok(blob)) => blob,
            Ok(Err(e)) => {
                log::error!("Could not store a statement: {e}");
                failed += 1;
                continue;
            }
            Err(_) => {
                log::error!("Could not store a statement: worker thread panicked");
                failed += 1;
                continue;
            }
        };
        let blob_id = blob.id;
        let added = app.try_mutate(Change::Sidebar, |db| db.add_statement(statement, blob, Timestamp::now()));
        match recorded(added) {
            Recorded::Stored => {
                stored += 1;
                continue;
            }
            Recorded::AlreadyStored => {}
            Recorded::NotKept => failed += 1,
        }
        if let Err(e) = crate::paths::attachment_store().remove(blob_id) {
            log::warn!("Could not remove an unused statement file: {e}");
        }
    }
    (stored, failed)
}

/// What became of a statement the database was asked to record.
#[derive(Debug, PartialEq, Eq)]
enum Recorded {
    Stored,
    /// The same document is stored already.
    AlreadyStored,
    /// Its account was deleted meanwhile, or the database locked: not
    /// kept, so the bank must offer it again.
    NotKept,
}

fn recorded(added: Option<Result<u64, AttachmentError>>) -> Recorded {
    match added {
        Some(Ok(_)) => Recorded::Stored,
        Some(Err(AttachmentError::Duplicate(_))) => Recorded::AlreadyStored,
        Some(Err(AttachmentError::UnknownAccount(_))) | None => Recorded::NotKept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a statement of an account deleted while the fetch ran
    /// counted as neither stored nor failed, so the bank was told it had
    /// arrived.
    #[test]
    fn a_statement_of_a_deleted_account_is_not_kept() {
        assert_eq!(recorded(Some(Err(AttachmentError::UnknownAccount(3)))), Recorded::NotKept);
        assert_eq!(recorded(None), Recorded::NotKept);
        assert_eq!(recorded(Some(Err(AttachmentError::Duplicate(1)))), Recorded::AlreadyStored);
        assert_eq!(recorded(Some(Ok(1))), Recorded::Stored);
    }

    #[test]
    fn statements_are_titled_by_what_is_known() {
        let numbered = StatementInfo { year: Some(2026), number: Some(5), ..StatementInfo::default() };
        assert_eq!(statement_title(Some(&numbered), Timestamp(0)), "Statement 5/2026");
        let received = statement_title(None, Timestamp(1_780_000_000));
        assert!(received.starts_with("Statement of "), "{received}");
    }
}
