/* import_profiles.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The "Import Profiles" page of the import dialog: the user's saved ways of
// reading table files, each to export (after showing what the file will
// contain) or delete (undone from its toast), and a profile file someone
// exported to add (read by the bank helper, never in the app). The rules
// and texts are `kontofux_app::import_profiles`.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::application::KontofuxApplication;
use crate::bank_setup::page;
use crate::plain_text;
use crate::widgets;
use crate::KontofuxWindow;
use kontofux_app::import_profiles::{
    added_text, deleted_text, export_file_name, export_text, profile_entries, read_profile, ProfileEntry,
};
use kontofux_banking::validate::MAX_PROFILE_FILE_LEN;
use kontofux_banking_app::import::profile_request;

pub(crate) struct ProfilesPage {
    pub(crate) page: adw::NavigationPage,
    app: glib::WeakRef<KontofuxApplication>,
    window: glib::WeakRef<KontofuxWindow>,
    toasts: adw::ToastOverlay,
    group: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
    add: adw::ButtonRow,
}

impl ProfilesPage {
    /// The page; its toasts go to `toasts` (the dialog's).
    pub(crate) fn new(app: &KontofuxApplication, window: &KontofuxWindow, toasts: &adw::ToastOverlay) -> Rc<Self> {
        let group = plain_text::preferences_group(
            &gettext("Your Profiles"),
            &gettext(
                "Saved when you import a table file. They hold only how a format is read, never values from a file.",
            ),
        );
        let add = plain_text::button_row(&gettext("_Add a Profile File…"));
        add.set_use_underline(true);
        add.set_start_icon_name(Some("document-open-symbolic"));
        let add_group = adw::PreferencesGroup::new();
        add_group.add(&add);
        let content = adw::PreferencesPage::new();
        content.add(&group);
        content.add(&add_group);
        let profiles = Rc::new(ProfilesPage {
            page: page(&gettext("Import Profiles"), &content, None),
            app: app.downgrade(),
            window: window.downgrade(),
            toasts: toasts.clone(),
            group,
            rows: RefCell::default(),
            add,
        });
        let weak = Rc::downgrade(&profiles);
        profiles.add.connect_activated(move |_| {
            if let Some(profiles) = weak.upgrade() {
                glib::spawn_future_local(async move { profiles.add_file().await });
            }
        });
        profiles.refresh();
        profiles
    }

    fn refresh(self: &Rc<Self>) {
        for row in self.rows.take() {
            self.group.remove(&row);
        }
        let entries = self.app.upgrade().and_then(|app| app.with_database(profile_entries)).unwrap_or_default();
        if entries.is_empty() {
            let none = plain_text::action_row(&gettext("No profiles yet"), "");
            none.add_css_class("dim-label");
            self.group.add(&none);
            self.rows.replace(vec![none]);
            return;
        }
        let rows = entries.iter().map(|entry| self.entry_row(entry)).collect();
        self.rows.replace(rows);
    }

    fn entry_row(self: &Rc<Self>, entry: &ProfileEntry) -> adw::ActionRow {
        let row = plain_text::action_row(&entry.name, &entry.subtitle);
        let button = |icon: &str, label: &str| {
            let button = gtk::Button::builder().icon_name(icon).valign(gtk::Align::Center).build();
            button.add_css_class("flat");
            button.set_tooltip_text(Some(label));
            button.update_property(&[
                gtk::accessible::Property::Label(label),
                gtk::accessible::Property::Description(&entry.name),
            ]);
            row.add_suffix(&button);
            button
        };
        let export = button("document-save-as-symbolic", &gettext("Export…"));
        let delete = button("user-trash-symbolic", &gettext("Delete"));
        let (id, name) = (entry.id, entry.name.clone());
        let weak = Rc::downgrade(self);
        export.connect_clicked(move |_| {
            if let Some(profiles) = weak.upgrade() {
                profiles.export(id);
            }
        });
        let weak = Rc::downgrade(self);
        delete.connect_clicked(move |_| {
            if let Some(profiles) = weak.upgrade() {
                profiles.delete(id, &name);
            }
        });
        self.group.add(&row);
        row
    }

    fn delete(self: &Rc<Self>, id: u64, name: &str) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else { return };
        if let Some(token) = app.core().delete_import_profile(id) {
            let toast = window.undo_toast(&deleted_text(name), token);
            let weak = Rc::downgrade(self);
            toast.connect_button_clicked(move |_| {
                if let Some(profiles) = weak.upgrade() {
                    profiles.refresh();
                }
            });
            self.toasts.add_toast(toast);
        }
        self.refresh();
        // Its row, which had the focus, is gone.
        self.add.grab_focus();
    }

    /// Shows what the file of profile `id` will contain, then saves it
    /// where the user chooses.
    fn export(self: &Rc<Self>, id: u64) {
        let Some(app) = self.app.upgrade() else { return };
        let found = app.with_database(|db| {
            db.import_profile(id).map(|saved| saved.profile.name.clone()).zip(Some(export_text(db, id)))
        });
        let Some(Some((name, text))) = found else { return };
        let text = match text {
            Ok(text) => text,
            Err(problem) => return widgets::alert(&self.page, &gettext("Export Profile"), &problem),
        };
        let view = gtk::TextView::builder()
            .editable(false)
            .monospace(true)
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(6)
            .bottom_margin(6)
            .left_margin(6)
            .right_margin(6)
            .build();
        view.buffer().set_text(&text);
        view.update_property(&[gtk::accessible::Property::Label(&gettext("The profile file"))]);
        let scrolled =
            gtk::ScrolledWindow::builder().min_content_height(200).max_content_height(320).child(&view).build();
        scrolled.add_css_class("card");
        let alert = adw::AlertDialog::builder()
            .heading(gettext("Export Profile?"))
            .body(gettext("The file will contain this, and nothing else:"))
            .extra_child(&scrolled)
            .build();
        alert.set_body_use_markup(false);
        alert.add_responses(&[("cancel", &gettext("_Cancel")), ("export", &gettext("_Export…"))]);
        alert.set_response_appearance("export", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("export"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        alert.connect_response(None, move |_, response| {
            if response != "export" {
                return;
            }
            let (Some(profiles), text, name) = (weak.upgrade(), text.clone(), name.clone()) else { return };
            glib::spawn_future_local(async move { profiles.save_file(&name, text).await });
        });
        alert.present(Some(&self.page));
    }

    async fn save_file(self: Rc<Self>, name: &str, text: String) {
        let dialog =
            gtk::FileDialog::builder().title(gettext("Export Profile")).initial_name(export_file_name(name)).build();
        let parent = self.page.root().and_downcast::<gtk::Window>();
        let Ok(file) = dialog.save_future(parent.as_ref()).await else { return };
        // Replaced as a whole (GIO writes a new file and renames it).
        let written = file
            .replace_contents_future(text.into_bytes(), None, false, gio::FileCreateFlags::REPLACE_DESTINATION)
            .await;
        match written {
            Ok(_) => self.toasts.add_toast(plain_text::toast(&gettext("Profile exported"))),
            Err((_, error)) => {
                log::warn!("Could not export an import profile: {error}");
                widgets::alert(&self.page, &gettext("Export Profile"), &gettext("The file could not be written."));
            }
        }
    }

    /// Adds a profile from a file the user chooses, read by the bank
    /// helper.
    async fn add_file(self: Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&gettext("Import Profiles")));
        filter.add_pattern("*.toml");
        filter.add_pattern("*.TOML");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Add a Profile File"))
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let parent = self.page.root().and_downcast::<gtk::Window>();
        let Ok(file) = dialog.open_future(parent.as_ref()).await else { return };
        let Some(path) = file.path() else {
            return widgets::alert(
                &self.page,
                &gettext("Add a Profile File"),
                &gettext("Only local files can be imported."),
            );
        };
        let data = gio::spawn_blocking(move || kontofux_app::import_dialog::read_at_most(&path, MAX_PROFILE_FILE_LEN))
            .await
            .unwrap_or_else(|_| Err("worker thread panicked".into()));
        let data = match data {
            Ok(data) => data,
            Err(problem) => {
                log::warn!("Could not read an import profile file: {problem}");
                return widgets::alert(
                    &self.page,
                    &gettext("Add a Profile File"),
                    &gettext("The file could not be read."),
                );
            }
        };
        let Some(app) = self.app.upgrade() else { return };
        let read = app.bank_service().run(profile_request(data)).await;
        match read_profile(read) {
            Ok(profile) => {
                if let Some(name) = app.core().add_import_profile(profile) {
                    self.toasts.add_toast(plain_text::toast(&added_text(&name)));
                }
                self.refresh();
            }
            Err(problem) => widgets::alert(&self.page, &gettext("Add a Profile File"), &problem),
        }
    }
}
