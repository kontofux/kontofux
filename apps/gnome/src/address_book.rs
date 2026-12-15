/* address_book.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Address Book" (main menu, and "Edit Address Book…" in a payment form's
// recipient picker): the people and companies the user pays, or is paid
// by, regularly (`kontofux_core::contacts`). A searchable list sorted by
// name, an editor to add, change and remove contacts, and an empty state.
// The editor also adds the payee of a transfer just sent ("Save to Address
// Book…" on its result page) or of a transaction ("Add Payee to Address
// Book…" in its menu), filled in for the user to check: it never saves on
// its own.
//
// Every change can be undone from its toast. The list is a virtualised
// `GtkListView` over the contacts (up to `MAX_CONTACTS`, too many for a
// `GtkListBox`), filtered in its model, and is listed anew after every
// change to the database (including an undo) while the dialog is open. It
// is styled as a `rich-list` with separators spanning the dialog's width:
// `boxed-list` styles only `GtkListBox`. Names, IBANs and notes are third parties' personal data:
// they are shown as plain text and never logged. What the address book
// says is `kontofux_app::address_book`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_core::contacts::{Contact, ContactError, ContactField, ContactInput};
use kontofux_core::recipients::{self, RecipientSearch};
use kontofux_core::sepa;

use crate::application::UndoToken;
use crate::iban_rows::{IbanHooks, IbanRows};
use crate::iban_text;
use crate::payment_form::{problems_label, show_problems};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::mark_invalid;
use crate::window::KontofuxWindow;
use kontofux_app::address_book::{contact_error_text, contact_subtitle, list_state, ContactDraft, ListState};
use kontofux_app::change::Change;

// ---------------------------------------------------------------------------
// Texts
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The address book
// ---------------------------------------------------------------------------

/// The open "Address Book" dialog.
pub(crate) struct AddressBook {
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    search: gtk::SearchEntry,
    /// The contacts, sorted by name, as `glib::BoxedAnyObject`s of
    /// `Contact`.
    store: gio::ListStore,
    filtered: gtk::FilterListModel,
    filter: gtk::CustomFilter,
    query: Rc<RefCell<RecipientSearch>>,
    stack: gtk::Stack,
}

/// Lists the open address book of `window` anew, if any (after a change
/// to the database that may have touched the contacts, including an
/// undo).
pub(crate) fn database_changed(window: &KontofuxWindow) {
    let book = window.imp().address_book.borrow().upgrade();
    if let Some(book) = book {
        book.load();
    }
}

/// Opens the address book of `window`, over `parent`; returns its dialog
/// (for telling when it closes).
pub(crate) fn present(window: &KontofuxWindow, parent: &impl IsA<gtk::Widget>) -> adw::Dialog {
    let book = AddressBook::new(window);
    window.imp().address_book.replace(Rc::downgrade(&book));
    book.load();
    // Closing drops the address book and the contacts it lists.
    crate::widgets::keep_until_closed(&book.dialog, Rc::clone(&book));
    book.dialog.present(Some(parent));
    book.dialog.clone()
}

impl AddressBook {
    fn new(window: &KontofuxWindow) -> Rc<Self> {
        let query = Rc::new(RefCell::new(RecipientSearch::default()));
        let filter = {
            let query = Rc::clone(&query);
            gtk::CustomFilter::new(move |item| {
                item.downcast_ref::<glib::BoxedAnyObject>()
                    .is_some_and(|boxed| query.borrow().finds_contact(&boxed.borrow::<Contact>()))
            })
        };
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let list = gtk::ListView::builder()
            .model(&gtk::NoSelection::new(Some(filtered.clone())))
            .factory(&row_factory())
            .single_click_activate(true)
            .show_separators(true)
            .css_classes(["rich-list"])
            .build();
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Contacts"))]);
        let scrolled =
            gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();

        let add_first = gtk::Button::builder()
            .label(gettext("_Add Contact"))
            .use_underline(true)
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("x-office-address-book-symbolic")
            .title(gettext("No Contacts"))
            .child(&add_first)
            .build();
        empty.set_plain_description(&gettext(
            "Add the people and companies you pay regularly, then choose them as the recipient of a transfer.",
        ));
        let no_matches =
            adw::StatusPage::builder().icon_name("edit-find-symbolic").title(gettext("No Matching Contacts")).build();
        no_matches.add_css_class("compact");
        no_matches.set_plain_description(&gettext("Search for a name, a note or an IBAN."));
        let stack = gtk::Stack::new();
        stack.add_named(&scrolled, Some("list"));
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&no_matches, Some("no-matches"));

        let search = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search name, note or IBAN"))
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .margin_bottom(12)
            .build();
        search.update_property(&[gtk::accessible::Property::Label(&gettext("Search Contacts"))]);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&search);
        content.append(&stack);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&content));

        let add_label = gettext("Add Contact");
        let add = gtk::Button::builder().icon_name("list-add-symbolic").tooltip_text(&add_label).build();
        add.update_property(&[gtk::accessible::Property::Label(&add_label)]);
        let header = adw::HeaderBar::new();
        header.pack_start(&add);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&toasts));
        let dialog = adw::Dialog::builder()
            .title(gettext("Address Book"))
            .content_width(480)
            .content_height(600)
            .child(&toolbar)
            .build();
        // Typing anywhere in the dialog searches.
        search.set_key_capture_widget(Some(&dialog));

        let book = Rc::new(AddressBook {
            window: window.downgrade(),
            dialog,
            toasts,
            search,
            store,
            filtered,
            filter,
            query,
            stack,
        });
        book.connect_signals(&list, &[add, add_first]);
        book
    }

    fn connect_signals(self: &Rc<Self>, list: &gtk::ListView, adds: &[gtk::Button]) {
        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(move |entry| {
            if let Some(book) = weak.upgrade() {
                book.query.replace(RecipientSearch::new(&entry.text()));
                book.filter.changed(gtk::FilterChange::Different);
            }
        });
        let weak = Rc::downgrade(self);
        self.filtered.connect_items_changed(move |_, _, _, _| {
            if let Some(book) = weak.upgrade() {
                book.update_state();
            }
        });
        let weak = Rc::downgrade(self);
        list.connect_activate(move |_, position| {
            if let Some(book) = weak.upgrade() {
                book.edit_at(position);
            }
        });
        for add in adds {
            let weak = Rc::downgrade(self);
            add.connect_clicked(move |_| {
                if let Some(book) = weak.upgrade() {
                    book.edit(Editing::New(ContactDraft::default()));
                }
            });
        }
    }

    /// Lists the address book as it is now.
    fn load(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let contacts = window.app().with_database(|database| {
            recipients::contacts_by_name(database)
                .into_iter()
                .map(|contact| glib::BoxedAnyObject::new(contact.clone()))
                .collect::<Vec<_>>()
        });
        let Some(contacts) = contacts else { return };
        self.store.splice(0, self.store.n_items(), &contacts);
        self.update_state();
    }

    fn update_state(&self) {
        let name = match list_state(self.store.n_items(), self.filtered.n_items()) {
            ListState::Empty => "empty",
            ListState::NoMatches => "no-matches",
            ListState::List => "list",
        };
        self.stack.set_visible_child_name(name);
    }

    fn edit_at(self: &Rc<Self>, position: u32) {
        let contact = self.filtered.item(position).and_downcast::<glib::BoxedAnyObject>();
        if let Some(contact) = contact {
            let contact = contact.borrow::<Contact>().clone();
            self.edit(Editing::Existing(contact));
        }
    }

    fn edit(self: &Rc<Self>, editing: Editing) {
        let Some(window) = self.window.upgrade() else { return };
        let weak: Weak<Self> = Rc::downgrade(self);
        present_editor(&window, &self.dialog, editing, move |message, token| {
            let Some(book) = weak.upgrade() else { return };
            if let Some(window) = book.window.upgrade() {
                book.toasts.add_toast(window.undo_toast(&message, token));
            }
        });
    }
}

/// The rows: name, and IBAN with the note.
fn row_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let title = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let subtitle = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");
        let labels = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(3).hexpand(true).build();
        labels.append(&title);
        labels.append(&subtitle);
        let arrow = gtk::Image::from_icon_name("go-next-symbolic");
        arrow.set_accessible_role(gtk::AccessibleRole::Presentation);
        // `rich-list` gives the row its padding.
        let row = gtk::Box::builder().spacing(12).build();
        row.append(&labels);
        row.append(&arrow);
        item.set_child(Some(&row));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
        let contact = boxed.borrow::<Contact>();
        let labels = item.child().and_then(|row| row.first_child());
        let title = labels.as_ref().and_then(|labels| labels.first_child()).and_downcast::<gtk::Label>();
        let subtitle = labels.as_ref().and_then(|labels| labels.last_child()).and_downcast::<gtk::Label>();
        let (Some(title), Some(subtitle)) = (title, subtitle) else { return };
        let text = contact_subtitle(&contact.iban, contact.note.as_deref());
        title.set_text(&contact.name);
        iban_text::set_label(&subtitle, &text);
        item.set_accessible_label(&contact.name);
        item.set_accessible_description(&text.spoken());
    });
    factory
}

// ---------------------------------------------------------------------------
// The editor
// ---------------------------------------------------------------------------

/// What the editor works on.
pub(crate) enum Editing {
    /// A new contact, filled in with the draft.
    New(ContactDraft),
    Existing(Contact),
}

/// The editor's rows.
struct Editor {
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    problems: gtk::Label,
    name: adw::EntryRow,
    account: Rc<IbanRows>,
    purpose: adw::EntryRow,
    note: adw::EntryRow,
    /// The contact changed, or `None` for a new one.
    id: Option<u64>,
}

/// Opens the contact editor over `parent`. After a change was saved (or a
/// contact removed) it closes and calls `on_saved` with the message for an
/// undo toast and the change's token.
pub(crate) fn present_editor(
    window: &KontofuxWindow,
    parent: &impl IsA<gtk::Widget>,
    editing: Editing,
    on_saved: impl Fn(String, UndoToken) + 'static,
) {
    let app = window.app();
    let (id, draft) = match &editing {
        Editing::New(draft) => (None, draft.clone()),
        Editing::Existing(contact) => (Some(contact.id), ContactDraft::of(contact)),
    };
    let name = plain_text::entry_row(&gettext("Account Holder"));
    name.set_text(&draft.name);
    name.set_max_length(sepa::MAX_NAME_LEN as i32);
    let account = IbanRows::new(&app, &draft.iban, &draft.bic, IbanHooks::default());
    let purpose = plain_text::entry_row(&gettext("Default Purpose (Optional)"));
    purpose.set_text(&draft.purpose);
    purpose.set_max_length(sepa::MAX_PURPOSE_LEN as i32);
    let note = plain_text::entry_row(&gettext("Note (Optional)"));
    note.set_text(&draft.note);
    note.set_max_length(kontofux_core::contacts::MAX_NOTE_CHARS as i32);

    let payee = plain_text::preferences_group(
        "",
        &gettext("The name exactly as the account holder's, so that your bank's check of the payee's name matches."),
    );
    payee.add(&name);
    account.add_to(&payee);
    let extra = plain_text::preferences_group(
        "",
        &gettext("A new transfer to this contact starts with the default purpose. The note is only for you."),
    );
    extra.add(&purpose);
    extra.add(&note);
    let problems = problems_label();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.append(&problems);
    content.append(&payee);
    content.append(&extra);

    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let save = gtk::Button::with_mnemonic(&if id.is_some() { gettext("_Save") } else { gettext("_Add") });
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&crate::payment_dialog::scrolled(&content)));
    let title = if id.is_some() { gettext("Edit Contact") } else { gettext("Add Contact") };
    let dialog = adw::Dialog::builder().title(title).content_width(460).content_height(560).child(&toolbar).build();
    dialog.set_default_widget(Some(&save));

    let editor = Rc::new(Editor {
        window: window.downgrade(),
        dialog: dialog.clone(),
        problems,
        name,
        account,
        purpose,
        note,
        id,
    });
    for row in editor.rows() {
        row.connect_changed(|row| mark_invalid(row, false));
        // Enter saves, as the default button.
        row.set_activates_default(true);
    }
    let on_saved: Rc<dyn Fn(String, UndoToken)> = Rc::new(on_saved);
    if id.is_some() {
        let remove = plain_text::button_row(&gettext("_Remove Contact"));
        remove.set_use_underline(true);
        remove.add_css_class("destructive-action");
        let group = adw::PreferencesGroup::new();
        group.add(&remove);
        content.append(&group);
        let (weak, on_removed) = (Rc::downgrade(&editor), Rc::clone(&on_saved));
        remove.connect_activated(move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.remove(&*on_removed);
            }
        });
    }
    let close = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = close.upgrade() {
            dialog.close();
        }
    });
    let weak = Rc::downgrade(&editor);
    save.connect_clicked(move |_| {
        if let Some(editor) = weak.upgrade() {
            editor.save(&*on_saved);
        }
    });
    crate::widgets::keep_until_closed(&dialog, Rc::clone(&editor));
    dialog.present(Some(parent));
    editor.name.grab_focus();
}

impl Editor {
    /// The entry rows, in the order shown.
    fn rows(&self) -> [&adw::EntryRow; 5] {
        [&self.name, &self.account.iban, &self.account.bic, &self.purpose, &self.note]
    }

    fn row(&self, field: ContactField) -> &adw::EntryRow {
        match field {
            ContactField::Name => &self.name,
            ContactField::Iban => &self.account.iban,
            ContactField::Bic => &self.account.bic,
            ContactField::Purpose => &self.purpose,
            ContactField::Note => &self.note,
        }
    }

    fn save(&self, on_saved: &dyn Fn(String, UndoToken)) {
        let Some(window) = self.window.upgrade() else { return };
        let texts = self.rows().map(|row| row.text());
        let [name, iban, bic, purpose, note] = &texts;
        let input = ContactInput { name, iban, bic, purpose, note };
        let id = self.id;
        let result = window.app().core().mutate_with_undo(Change::Hidden, |db| match id {
            Some(id) => db.update_contact(id, &input).map(|()| id),
            None => db.add_contact(&input),
        });
        match result {
            Some(Ok((id, token))) => {
                let name = contact_name(&window, id).unwrap_or_default();
                // Translators: {name} is a contact of the address book.
                let message =
                    if self.id.is_some() { gettext("“{name}” changed") } else { gettext("“{name}” added") };
                self.dialog.close();
                on_saved(message.replace("{name}", &name), token);
            }
            Some(Err(error)) => self.show_error(&window, error),
            // Locked meanwhile.
            None => {
                self.dialog.close();
            }
        }
    }

    fn remove(&self, on_removed: &dyn Fn(String, UndoToken)) {
        let (Some(window), Some(id)) = (self.window.upgrade(), self.id) else { return };
        let result = window
            .app()
            .core()
            .mutate_with_undo(Change::Hidden, |db| db.remove_contact(id).ok_or(ContactError::UnknownContact));
        match result {
            Some(Ok((removed, token))) => {
                self.dialog.close();
                // Translators: {name} is a contact of the address book.
                on_removed(gettext("“{name}” removed").replace("{name}", &removed.name), token);
            }
            Some(Err(error)) => self.show_error(&window, error),
            None => {
                self.dialog.close();
            }
        }
    }

    /// Says why `error` refused the change and marks its row.
    fn show_error(&self, window: &KontofuxWindow, error: ContactError) {
        let existing = match error {
            ContactError::DuplicateIban { existing } => contact_name(window, existing),
            _ => None,
        };
        show_problems(&self.problems, &[contact_error_text(error, existing.as_deref())]);
        if let Some(row) = error.field().map(|field| self.row(field)) {
            mark_invalid(row, true);
            row.grab_focus();
        }
    }
}

/// The name of the contact `id`, if it is in the address book.
fn contact_name(window: &KontofuxWindow, id: u64) -> Option<String> {
    let app = window.app();
    let session = app.session();
    session.as_ref()?.database.contact(id).map(|contact| contact.name.clone())
}
