/* backups_page.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The backups of the database in the GNOME app: the Backups page of the
// Preferences (the automatic backups' settings, "Back Up Now", the list
// with restore and delete), the same list as a dialog on the pages before
// the database is unlocked, and the restore flow (the backup's password if
// needed, the question, the restore). What is decided and said is
// `kontofux_app::backups` and `App`'s commands; the list is a few dozen
// rows at most, so a preferences group, not a list view.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::SystemTime;

use adw::prelude::*;
use gtk::{gio, glib};
use kontofux_app::application::CheckedBackup;
use kontofux_app::backups::{
    backed_up_message, delete_failed_message, delete_other_question, delete_question, deleted_other_message,
    interval_label, list_failed_message, password_question, BackupList, BackupRow, BackupsPageTexts, RestoreError,
};
use kontofux_core::{BackupId, BackupInterval, BackupSettings, PasswordEra, Settings};

use crate::application::KontofuxApplication;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::settings_dialog::KontofuxSettingsDialog;
use crate::KontofuxWindow;

/// Adds the Backups page to the Preferences `dialog`.
pub(crate) fn add_page(dialog: &KontofuxSettingsDialog, app: &KontofuxApplication) {
    let texts = BackupsPageTexts::new();
    let page = adw::PreferencesPage::builder().name("backups").icon_name("document-save-symbolic").build();
    page.set_title(&texts.title);
    let weak_dialog = dialog.downgrade();
    let list = BackupsList::new(app, true, move |message| {
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.show_toast(message);
        }
    });
    page.add(&settings_group(app, &list, &texts));
    page.add(&list.group);
    page.add(&list.other_password_group);
    list.refresh();
    let weak = Rc::downgrade(&list);
    dialog.connect_date_format(move || {
        if let Some(list) = weak.upgrade() {
            list.refresh();
        }
    });
    dialog.add(&page);
    crate::widgets::keep_until_closed(dialog, list);
}

/// Shows the backups in a dialog over `window` to restore one: for a
/// database that is damaged or missing.
pub(crate) fn present_restore_dialog(window: &KontofuxWindow) {
    let overlay = adw::ToastOverlay::new();
    let weak_overlay = overlay.downgrade();
    let list = BackupsList::new(&window.app(), false, move |message| {
        if let Some(overlay) = weak_overlay.upgrade() {
            overlay.add_toast(plain_text::toast(message));
        }
    });
    let page = adw::PreferencesPage::new();
    page.add(&list.group);
    overlay.set_child(Some(&page));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&overlay));
    let dialog = adw::Dialog::builder().content_width(520).content_height(560).child(&view).build();
    dialog.set_title(&BackupsPageTexts::new().restore_dialog_title);
    list.refresh();
    crate::widgets::keep_until_closed(&dialog, list);
    dialog.present(Some(window));
}

/// The settings of the automatic backups, where they are, and "Back Up
/// Now" (which shows the new backup in `list`).
fn settings_group(
    app: &KontofuxApplication,
    list: &Rc<BackupsList>,
    texts: &BackupsPageTexts,
) -> adw::PreferencesGroup {
    let group = plain_text::preferences_group(&texts.automatic_group, "");
    let current = app.settings().backups;

    let automatic = plain_text::switch_row(&texts.automatic);
    automatic.set_subtitle(&texts.automatic_subtitle);
    automatic.set_active(current.automatic);
    let interval = plain_text::combo_row(&texts.interval);
    let labels: Vec<String> = BackupInterval::ALL.into_iter().map(interval_label).collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    interval.set_model(Some(&gtk::StringList::new(&label_refs)));
    let selected = BackupInterval::ALL.iter().position(|choice| *choice == current.interval).unwrap_or(0);
    interval.set_selected(u32::try_from(selected).unwrap_or(0));
    let keep = plain_text::spin_row(
        &texts.keep,
        f64::from(BackupSettings::MIN_KEEP),
        f64::from(BackupSettings::MAX_KEEP),
        1.0,
    );
    keep.set_value(f64::from(current.keep));
    for row in [interval.upcast_ref::<gtk::Widget>(), keep.upcast_ref()] {
        automatic.bind_property("active", row, "sensitive").sync_create().build();
    }
    let update: Rc<dyn Fn()> = {
        let app = app.downgrade();
        let (automatic, interval, keep) = (automatic.downgrade(), interval.downgrade(), keep.downgrade());
        Rc::new(move || {
            let (Some(app), Some(automatic), Some(interval), Some(keep)) =
                (app.upgrade(), automatic.upgrade(), interval.upgrade(), keep.upgrade())
            else {
                return;
            };
            let backups = BackupSettings {
                automatic: automatic.is_active(),
                interval: BackupInterval::ALL.get(interval.selected() as usize).copied().unwrap_or_default(),
                // In range: the spin row's bounds are the settings'.
                keep: keep.value().round().clamp(0.0, f64::from(u8::MAX)) as u8,
            }
            .clamped();
            let settings = app.settings();
            app.core().update_settings(Settings { backups, ..settings });
        })
    };
    let changed = Rc::clone(&update);
    automatic.connect_active_notify(move |_| changed());
    let changed = Rc::clone(&update);
    interval.connect_selected_notify(move |_| changed());
    keep.connect_value_notify(move |_| update());

    let backups_dir = app.core().dirs().app_data_dir().join("backups");
    let location = plain_text::action_row(&texts.location, &backups_dir.display().to_string());
    let open = gtk::Button::builder().icon_name("folder-open-symbolic").valign(gtk::Align::Center).build();
    open.add_css_class("flat");
    crate::widgets::set_tooltip_of_new(&open, &texts.open_folder);
    let data_dir = app.core().dirs().app_data_dir().to_path_buf();
    open.connect_clicked(move |button| {
        // The folder exists once the first backup was made.
        let folder = if backups_dir.is_dir() { backups_dir.clone() } else { data_dir.clone() };
        let window = button.root().and_downcast::<gtk::Window>();
        gtk::FileLauncher::new(Some(&gio::File::for_path(folder))).launch(
            window.as_ref(),
            gio::Cancellable::NONE,
            |result| {
                if let Err(e) = result {
                    log::warn!("Could not open the backups folder: {e}");
                }
            },
        );
    });
    location.add_suffix(&open);

    let back_up_now = plain_text::button_row(&texts.back_up_now);
    back_up_now.set_start_icon_name(Some("document-save-symbolic"));
    back_up_now.set_visible(app.session().is_some());
    let weak_list = Rc::downgrade(list);
    back_up_now.connect_activated(move |row| {
        let Some(list) = weak_list.upgrade() else { return };
        let Some(app) = list.app.upgrade() else { return };
        row.set_sensitive(false);
        let making = app.core().back_up_now();
        let row = row.downgrade();
        let weak_list = Rc::downgrade(&list);
        glib::spawn_future_local(async move {
            let made = making.await;
            if let Some(row) = row.upgrade() {
                row.set_sensitive(true);
            }
            let Some(list) = weak_list.upgrade() else { return };
            match made {
                Ok(()) => (list.toast)(&backed_up_message().body),
                Err(error) => (list.toast)(&error.message().body),
            }
            list.refresh();
        });
    });

    group.add(&automatic);
    group.add(&interval);
    group.add(&keep);
    group.add(&location);
    group.add(&back_up_now);
    group
}

/// The list of backups: a row per backup with "Restore…" and, when
/// `manage`, a delete button, and the deletion of those with another
/// password.
struct BackupsList {
    app: glib::WeakRef<KontofuxApplication>,
    texts: BackupsPageTexts,
    /// The backups.
    group: adw::PreferencesGroup,
    /// "Delete Backups With Another Password…", shown when there are.
    other_password_group: adw::PreferencesGroup,
    delete_other: adw::ButtonRow,
    spinner: adw::Spinner,
    rows: RefCell<Vec<adw::ActionRow>>,
    /// Backups can be made and deleted here (the Preferences), not only
    /// restored (the dialog before unlocking).
    manage: bool,
    toast: Box<dyn Fn(&str)>,
    /// Counts the loads: only the newest one's result is shown.
    loads: Cell<u64>,
}

impl BackupsList {
    fn new(app: &KontofuxApplication, manage: bool, toast: impl Fn(&str) + 'static) -> Rc<Self> {
        let texts = BackupsPageTexts::new();
        let group = plain_text::preferences_group(&texts.title, "");
        let spinner = adw::Spinner::new();
        group.set_header_suffix(Some(&spinner));
        let other_password_group = adw::PreferencesGroup::new();
        let delete_other = plain_text::button_row(&texts.delete_with_other_password);
        delete_other.add_css_class("destructive-action");
        other_password_group.add(&delete_other);
        other_password_group.set_visible(false);
        let list = Rc::new(BackupsList {
            app: app.downgrade(),
            texts,
            group,
            other_password_group,
            delete_other,
            spinner,
            rows: RefCell::default(),
            manage,
            toast: Box::new(toast),
            loads: Cell::new(0),
        });
        let weak = Rc::downgrade(&list);
        list.delete_other.connect_activated(move |_| {
            if let Some(list) = weak.upgrade() {
                list.confirm_delete_other();
            }
        });
        list
    }

    /// Loads the list on a worker and shows it.
    fn refresh(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        if self.manage && app.session().is_none() {
            self.group.set_plain_description(&self.texts.unlock_to_manage);
            self.spinner.set_visible(false);
            return;
        }
        let load = self.loads.get() + 1;
        self.loads.set(load);
        self.spinner.set_visible(true);
        let loading = app.core().backups();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let listed = loading.await;
            let Some(list) = weak.upgrade() else { return };
            if list.loads.get() != load {
                return;
            }
            list.spinner.set_visible(false);
            match listed {
                Ok(backups) => list.show(&backups),
                Err(()) => list.group.set_plain_description(&list_failed_message().body),
            }
        });
    }

    fn show(self: &Rc<Self>, backups: &BackupList) {
        for row in self.rows.take() {
            self.group.remove(&row);
        }
        self.group.set_plain_description(&backups.summary);
        let rows: Vec<adw::ActionRow> = backups.rows.iter().map(|backup| self.row(backup)).collect();
        for row in &rows {
            self.group.add(row);
        }
        self.rows.replace(rows);
        self.other_password_group.set_visible(self.manage && backups.with_other_password > 0);
    }

    fn row(self: &Rc<Self>, backup: &BackupRow) -> adw::ActionRow {
        let row = plain_text::action_row(&backup.title, &backup.subtitle);
        if backup.restorable {
            let restore_button = gtk::Button::builder().valign(gtk::Align::Center).use_underline(true).build();
            restore_button.set_label(&self.texts.restore);
            let weak = Rc::downgrade(self);
            let target = Target {
                id: backup.id.clone(),
                made: backup.made,
                needs_password: backup.password != PasswordEra::Current,
            };
            restore_button.connect_clicked(move |button| {
                let Some(app) = weak.upgrade().and_then(|list| list.app.upgrade()) else { return };
                restore(button.upcast_ref(), &app, target.clone(), true);
            });
            row.add_suffix(&restore_button);
        }
        if self.manage {
            let delete = gtk::Button::builder().icon_name("user-trash-symbolic").valign(gtk::Align::Center).build();
            delete.add_css_class("flat");
            crate::widgets::set_tooltip_of_new(&delete, &self.texts.delete);
            let weak = Rc::downgrade(self);
            let id = backup.id.clone();
            delete.connect_clicked(move |button| {
                let weak = weak.clone();
                let id = id.clone();
                crate::widgets::ask(button, &delete_question(), move || {
                    if let Some(list) = weak.upgrade() {
                        list.delete(id.clone());
                    }
                });
            });
            row.add_suffix(&delete);
        }
        row
    }

    fn delete(self: &Rc<Self>, id: BackupId) {
        let Some(app) = self.app.upgrade() else { return };
        let deleting = app.core().delete_backup(id);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let deleted = deleting.await;
            let Some(list) = weak.upgrade() else { return };
            if deleted.is_err() {
                (list.toast)(&delete_failed_message().body);
            }
            list.refresh();
        });
    }

    /// Asks before deleting the backups with another password, counted
    /// anew (the list shown may be old).
    fn confirm_delete_other(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let counting = app.core().backups();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(backups) = counting.await else { return };
            let Some(list) = weak.upgrade() else { return };
            let weak = Rc::downgrade(&list);
            let question = delete_other_question(backups.with_other_password, backups.other_password_kept);
            crate::widgets::ask(&list.group, &question, move || {
                if let Some(list) = weak.upgrade() {
                    list.delete_other();
                }
            });
        });
    }

    fn delete_other(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let deleting = app.core().delete_backups_with_other_password();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let deleted = deleting.await;
            let Some(list) = weak.upgrade() else { return };
            match deleted {
                Ok(count) => (list.toast)(&deleted_other_message(count).body),
                Err(()) => (list.toast)(&delete_failed_message().body),
            }
            list.refresh();
        });
    }
}

/// A backup to restore.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    pub(crate) id: BackupId,
    pub(crate) made: SystemTime,
    /// It opens only with its own password (another one, or the
    /// database is locked): ask for it first.
    pub(crate) needs_password: bool,
}

/// Restores `target` (asking over `parent`): its password if needed, then,
/// if `ask_first`, whether to restore it (what it holds, what changes).
pub(crate) fn restore(parent: &gtk::Widget, app: &KontofuxApplication, target: Target, ask_first: bool) {
    if target.needs_password {
        ask_password(parent, app, target, ask_first);
    } else {
        check(parent, app, target, None, ask_first);
    }
}

/// Asks for the password `target` was made with, then checks it.
fn ask_password(parent: &gtk::Widget, app: &KontofuxApplication, target: Target, ask_first: bool) {
    let question = password_question();
    let dialog = adw::AlertDialog::new(question.message.heading.as_deref(), Some(&question.message.body));
    dialog.set_heading_use_markup(false);
    dialog.set_body_use_markup(false);
    let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).build();
    entry.update_property(&[gtk::accessible::Property::Label(&BackupsPageTexts::new().password)]);
    dialog.set_extra_child(Some(&entry));
    dialog.add_response("cancel", &question.cancel);
    dialog.add_response("confirm", &question.confirm);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("confirm"));
    dialog.set_close_response("cancel");
    let (parent_weak, app_weak) = (parent.downgrade(), app.downgrade());
    let entry_weak = entry.downgrade();
    dialog.connect_response(Some("confirm"), move |_, _| {
        let (Some(parent), Some(app), Some(entry)) = (parent_weak.upgrade(), app_weak.upgrade(), entry_weak.upgrade())
        else {
            return;
        };
        let password = crate::secure_text::read_text(&entry);
        entry.set_text("");
        check(&parent, &app, target.clone(), Some(password), ask_first);
    });
    dialog.present(Some(parent));
}

/// Opens `target` (with `password`, else the session's key) and goes on
/// with the question or the restore; says why not over `parent`.
fn check(
    parent: &gtk::Widget,
    app: &KontofuxApplication,
    target: Target,
    password: Option<zeroize::Zeroizing<String>>,
    ask_first: bool,
) {
    let checking = app.core().check_backup(target.id.clone(), target.made, password);
    let (parent, app) = (parent.downgrade(), app.downgrade());
    glib::spawn_future_local(async move {
        let checked = checking.await;
        let (Some(parent), Some(app)) = (parent.upgrade(), app.upgrade()) else { return };
        match checked {
            Ok(checked) if ask_first => confirm(&parent, &app, checked),
            Ok(checked) => start(&app, checked),
            Err(RestoreError::NeedsPassword) => {
                ask_password(&parent, &app, Target { needs_password: true, ..target }, ask_first);
            }
            Err(error) => show_error(&parent, error),
        }
    });
}

/// Asks whether to restore the checked backup.
fn confirm(parent: &gtk::Widget, app: &KontofuxApplication, checked: CheckedBackup) {
    let question = checked.summary().question();
    let checked = RefCell::new(Some(checked));
    let app = app.downgrade();
    crate::widgets::ask(parent, &question, move || {
        if let (Some(app), Some(checked)) = (app.upgrade(), checked.take()) {
            start(&app, checked);
        }
    });
}

/// Restores the checked backup: the windows show "Restoring Backup…"
/// until the session starts again (or say why not).
fn start(app: &KontofuxApplication, checked: CheckedBackup) {
    if app.session().is_none() {
        // While unlocked, the windows show it when the session ends.
        for window in app.kontofux_windows() {
            window.close_dialogs();
            window.show_restoring(true);
        }
    }
    // Started only while a window shows it (the last one may close
    // meanwhile): else the restored database stays closed.
    let still_wanted = {
        let app = app.downgrade();
        move || app.upgrade().is_some_and(|app| !app.kontofux_windows().is_empty())
    };
    let restoring = app.core().restore_backup(checked, still_wanted);
    let app = app.downgrade();
    glib::spawn_future_local(async move {
        let restored = restoring.await;
        let Some(app) = app.upgrade() else { return };
        for window in app.kontofux_windows() {
            window.show_restoring(false);
        }
        let Err(error) = restored else { return };
        if app.session().is_none() {
            for window in app.kontofux_windows() {
                window.show_first_page();
            }
        }
        if let Some(window) = app.active_window() {
            show_error(window.upcast_ref(), error);
        }
    });
}

fn show_error(parent: &gtk::Widget, error: RestoreError) {
    let message = error.message();
    crate::widgets::alert(parent, message.heading.as_deref().unwrap_or_default(), &message.body);
}

/// Restores the database a restore replaced (the toast's "Undo"): asks
/// only for its password, if it has another one.
pub(crate) fn undo_restore(window: &KontofuxWindow, before_restore: BackupId) {
    let target = Target { id: before_restore, made: SystemTime::now(), needs_password: false };
    restore(window.upcast_ref(), &window.app(), target, false);
}
