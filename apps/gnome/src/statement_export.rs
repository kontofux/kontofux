/* statement_export.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Export All…" on the Statements tab and "Export Statements…" in "Delete
// Account?": says that the files aren't encrypted, lets the user choose a
// folder (through the file portal in the Flatpak, which grants exactly that
// folder) and exports into it, with a progress dialog to cancel it once it
// takes a while. What is exported, how and what is said is
// `kontofux_app::statement_export`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_app::statement_export::{
    export_folder_title, export_items, export_question, exporting_text, ExportItem, ExportStop, Exported,
};
use kontofux_app::statements_view::Scope;
use kontofux_core::Database;

use crate::widgets::{self, CONFIRM};
use crate::KontofuxWindow;
use kontofux_app::accounts::AccountFilter;

/// How long work may take before its progress is shown.
const BEFORE_PROGRESS: Duration = Duration::from_millis(400);

/// Exports the statements of `filter` and says what that brought: a toast if
/// the folder has them all, else a message naming what is missing.
pub(crate) async fn export_and_tell(window: &KontofuxWindow, filter: AccountFilter) {
    let Some(exported) = export(window, filter).await else { return };
    // Locked meanwhile: the password page shows nothing of the data.
    if window.app().session().is_none() {
        return;
    }
    if exported.is_complete() {
        window.show_toast(&exported.summary());
    } else {
        widgets::alert(window, &exported.failure_heading(), &exported.text());
    }
}

/// Asks for a folder and exports the statements of `filter` to it; `None` if
/// there are none or the user changed their mind.
pub(crate) async fn export(window: &KontofuxWindow, filter: AccountFilter) -> Option<Exported> {
    let app = window.app();
    let count = app.with_database(|db| items_of(db, filter).len())?;
    if count == 0 || widgets::question_dialog(&export_question(count)).choose_future(window).await != CONFIRM {
        return None;
    }
    let chooser = gtk::FileDialog::builder().title(export_folder_title()).modal(true).build();
    // Cancelled, or the chooser failed (it says so itself).
    let folder = chooser.select_folder_future(Some(window)).await.ok()?;
    // As they are now: choosing the folder took its time.
    let items = app.with_database(|db| items_of(db, filter))?;
    let Some(folder) = folder.path() else {
        return Some(Exported::nothing(ExportStop::NotLocal, items.len()));
    };
    let progress = ProgressDialog::present_later(window, &exporting_text(), items.len());
    let (told, asked) = (Rc::clone(&progress), Rc::clone(&progress));
    let exported =
        app.core().export_statements(items, folder, move |done| told.set_done(done), move || asked.is_cancelled());
    let exported = exported.await;
    progress.close();
    Some(exported)
}

fn items_of(database: &Database, filter: AccountFilter) -> Vec<ExportItem> {
    Scope::of(database, filter).map(|scope| export_items(database, &scope)).unwrap_or_default()
}

/// Shows how far the export is and cancels it. It appears only if the work
/// takes a while.
struct ProgressDialog {
    dialog: adw::AlertDialog,
    bar: gtk::ProgressBar,
    count: usize,
    cancelled: Cell<bool>,
    finished: Cell<bool>,
}

impl ProgressDialog {
    fn new(heading: &str, count: usize) -> Rc<Self> {
        let bar = gtk::ProgressBar::new();
        bar.update_property(&[gtk::accessible::Property::Label(heading)]);
        let dialog = adw::AlertDialog::new(Some(heading), None);
        dialog.set_heading_use_markup(false);
        dialog.set_extra_child(Some(&bar));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.set_close_response("cancel");
        let progress =
            Rc::new(ProgressDialog { dialog, bar, count, cancelled: Cell::new(false), finished: Cell::new(false) });
        // Weakly: the dialog lives in the progress.
        let weak = Rc::downgrade(&progress);
        progress.dialog.connect_response(None, move |_, _| {
            if let Some(progress) = weak.upgrade() {
                progress.cancelled.set(true);
            }
        });
        progress
    }

    /// The progress of work on `count` things, shown on `window` if it isn't
    /// finished soon.
    fn present_later(window: &KontofuxWindow, heading: &str, count: usize) -> Rc<Self> {
        let progress = Self::new(heading, count);
        let (weak, window) = (Rc::downgrade(&progress), window.downgrade());
        glib::timeout_add_local_once(BEFORE_PROGRESS, move || {
            if let (Some(progress), Some(window)) = (weak.upgrade(), window.upgrade()) {
                if !progress.finished.get() {
                    progress.dialog.present(Some(&window));
                }
            }
        });
        progress
    }

    fn set_done(&self, done: usize) {
        self.bar.set_fraction(fraction(done, self.count));
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }

    /// The work is over.
    fn close(&self) {
        self.finished.set(true);
        self.dialog.force_close();
    }
}

/// `done` of `count`, for a progress bar.
pub(crate) fn fraction(done: usize, count: usize) -> f64 {
    if count == 0 {
        return 0.0;
    }
    (done as f64 / count as f64).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_progress_never_leaves_the_bar() {
        assert_eq!([fraction(0, 0), fraction(1, 4), fraction(4, 4), fraction(5, 4)], [0.0, 0.25, 1.0, 1.0]);
    }

    #[test]
    fn cancelling_is_noticed_and_finishing_is_no_cancelling() {
        crate::display_test::with_gtk(|| {
            let progress = ProgressDialog::new("Exporting Statements…", 4);
            progress.set_done(1);
            assert!((progress.bar.fraction() - 0.25).abs() < 1e-9 && !progress.is_cancelled());
            progress.close();
            assert!(progress.finished.get());

            let progress = ProgressDialog::new("Exporting Statements…", 4);
            progress.dialog.emit_by_name::<()>("response", &[&"cancel"]);
            assert!(progress.is_cancelled());
        });
    }
}
