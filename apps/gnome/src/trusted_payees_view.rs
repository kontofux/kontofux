/* trusted_payees_view.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Trusted Recipients" of a bank connection: the recipients the login trusts,
// for whom its bank may ask no TAN, fetched on request and not kept, and the
// orders that add, change or remove one, each prepared, reviewed and sent like
// a transfer (`crate::held_orders`). Opened only from the connection's page,
// and only where the bank says that it has the list
// (`Database::lists_trusted_payees`): nothing else in the app suggests to
// trust anybody. What a bank doesn't let change is shown, but not editable;
// Kontofux never removes an entry and adds another instead by itself.
// What it says about the entries: `kontofux_app::trusted_payees`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Request, Response};
use kontofux_core::{
    OtherOrderKind, PaymentOrder, Timestamp, TrustedPayee, TrustedPayeeOrder, TrustedPayeeParts, TrustedPayeeRefusal,
    MAX_ENTRY_NAME_LEN,
};

use crate::application::KontofuxApplication;
use crate::held_orders::{self, row_button, HeldOrdersView, NotFetched, ViewTexts, OF_LOGIN};
use crate::iban_rows::{IbanHooks, IbanRows};
use crate::iban_text;
use crate::payment_form::{problems_label, show_problems};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::{alert, mark_invalid};
use crate::KontofuxWindow;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::held_orders::ListState;
use kontofux_app::iban_text::IbanText;
use kontofux_app::payment_dialog::PaymentFeature;
use kontofux_app::trusted_payees::{
    can_change, current_list, entry_line, entry_title, open_order_text, refusal_text, restriction_text, FormRow,
    TrustedPayeeForm,
};

/// Opens the trusted recipients of the bank connection `connection_id`.
pub(crate) fn present(window: &KontofuxWindow, connection_id: u64) {
    let Some(opened) = held_orders::open_for_login(window, connection_id, PaymentFeature::TrustedPayees, texts())
    else {
        return;
    };
    let app = opened.app.clone();
    let base = HeldOrdersView::new(window, opened, OF_LOGIN, None);
    let view = Rc::new(View {
        base: Rc::clone(&base),
        entries: RefCell::default(),
        changeable: Cell::default(),
        connection_id,
    });
    let new = view.takes(&app, OtherOrderKind::TrustedPayeeAddition).then(|| {
        row_button("list-add-symbolic", &gettext("New Trusted Recipient"), Rc::downgrade(&view), (), |view, ()| {
            view.edit(None)
        })
    });
    let weak = Rc::downgrade(&view);
    let fetch = move || {
        if let Some(view) = weak.upgrade() {
            glib::spawn_future_local(async move { view.fetch().await });
        }
    };
    let weak = Rc::downgrade(&view);
    let on_sent = move || {
        if let Some(view) = weak.upgrade() {
            view.entries.borrow_mut().order_sent();
            view.refresh();
        }
    };
    base.present(window, new, fetch, on_sent, Rc::clone(&view) as Rc<dyn std::any::Any>);
    view.refresh();
}

fn texts() -> ViewTexts {
    ViewTexts {
        // Translators: dialog title; {account} is the name of a bank
        // connection, e.g. "Trusted Recipients – Sparkasse".
        title: gettext("Trusted Recipients – {account}"),
        intro: gettext(
            "Your bank may carry out transfers to recipients you trust without asking for a TAN. Fetching the list may ask for your PIN and a TAN.",
        ),
        fetch: gettext("_Fetch Trusted Recipients"),
        empty_title: gettext("No Trusted Recipients"),
        empty: gettext("Your bank has no trusted recipients for this login."),
        maybe_empty_title: gettext("No Recipients Shown"),
        maybe_empty: gettext("The list has no trusted recipients, but your bank may have some."),
        not_listed: gettext("Your bank doesn't list trusted recipients for this login."),
        fetch_failed: gettext("Could Not Fetch the Trusted Recipients"),
    }
}

fn not_added() -> String {
    gettext("Recipient Not Trusted")
}

fn not_changed() -> String {
    gettext("Trusted Recipient Not Changed")
}

struct View {
    base: Rc<HeldOrdersView>,
    entries: RefCell<ListState<TrustedPayee>>,
    /// What of an entry the bank lets a change touch, as it said with the
    /// list.
    changeable: Cell<Option<TrustedPayeeParts>>,
    connection_id: u64,
}

impl View {
    fn takes(&self, app: &KontofuxApplication, kind: OtherOrderKind) -> bool {
        app.with_database(|db| db.takes_trusted_payee_order(self.connection_id, kind)) == Some(true)
    }

    /// Fetches the list and shows it.
    async fn fetch(self: &Rc<Self>) {
        let request = Request::ListTrustedPayees { connection: self.base.target.connection.clone() };
        match self.base.fetch(request).await {
            Ok(Response::TrustedPayees(listed)) => {
                if let Some(app) = self.base.app.upgrade() {
                    app.core().note_listed_trusted_payees(self.connection_id, &listed.listing);
                }
                self.changeable.set(listed.changeable);
                self.entries.replace(ListState::fetched(listed.listing, Timestamp::now()));
                self.refresh();
            }
            Ok(_) => self.base.show_fetch_failure(&BankFailure::Interrupted("unexpected response".into())),
            Err(NotFetched::NotListed) => {
                let mut none = ListState::default();
                none.not_offered();
                self.entries.replace(none);
                self.refresh();
            }
            Err(NotFetched::Failed) => {}
        }
    }

    fn refresh(self: &Rc<Self>) {
        let Some(app) = self.base.app.upgrade() else { return };
        let open = app.with_database(|db| db.has_open_trusted_payee_order(self.connection_id)) == Some(true);
        let doubts = open.then(open_order_text).into_iter().collect();
        self.base.show_with(&self.entries.borrow(), doubts, |entry| self.row(&app, entry));
    }

    fn row(self: &Rc<Self>, app: &KontofuxApplication, entry: &TrustedPayee) -> adw::ActionRow {
        let title = entry_title(entry);
        let row = plain_text::action_row(&title, "");
        iban_text::set_subtitle(&row, &IbanText::detect(&entry_line(entry)));
        row.set_subtitle_selectable(true);
        let weak = Rc::downgrade(self);
        if self.takes(app, OtherOrderKind::TrustedPayeeChange) && can_change(entry, self.changeable.get()) {
            // Translators: {entry} is the name of a trusted recipient's entry.
            let label = gettext("Change {entry}").replace("{entry}", &title);
            row.add_suffix(&row_button(
                "document-edit-symbolic",
                &label,
                weak.clone(),
                entry.clone(),
                |view, entry| view.edit(Some(entry)),
            ));
        }
        if self.takes(app, OtherOrderKind::TrustedPayeeRemoval) {
            // Translators: {entry} is the name of a trusted recipient's entry.
            let label = gettext("Remove {entry}").replace("{entry}", &title);
            row.add_suffix(&row_button("user-trash-symbolic", &label, weak, entry.clone(), |view, entry| {
                let view = Rc::clone(view);
                glib::spawn_future_local(async move { view.review(TrustedPayeeOrder::Remove(entry)).await });
            }));
        }
        row
    }

    /// Opens the form to change `entry` or for a new one, if the backend
    /// offers it.
    fn edit(self: &Rc<Self>, entry: Option<TrustedPayee>) {
        // Said before the form is filled in rather than after.
        if current_list(&self.entries.borrow()).is_none() {
            let heading = if entry.is_some() { not_changed() } else { not_added() };
            alert(&self.base.dialog, &heading, &refusal_text(TrustedPayeeRefusal::NoList));
            return;
        }
        let view = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Some(busy) = view.base.begin_busy() else { return };
            let available = view.base.is_available(PaymentFeature::TrustedPayees).await;
            drop(busy);
            if available {
                view.open_form(entry);
            }
        });
    }

    fn open_form(self: &Rc<Self>, entry: Option<TrustedPayee>) {
        let Some(app) = self.base.app.upgrade() else { return };
        let changed = entry.map(|entry| (entry, self.changeable.get().unwrap_or_default()));
        let form = Form::new(&app, changed.as_ref().map(|(entry, parts)| (entry, *parts)));
        let title =
            if changed.is_some() { gettext("Change Trusted Recipient") } else { gettext("New Trusted Recipient") };
        let weak = Rc::downgrade(self);
        self.base.push_form(&title, &form.content(), move || {
            let (view, form, changed) = (weak.upgrade(), Rc::clone(&form), changed.clone());
            async move {
                let Some(view) = view else { return };
                let Some(details) = form.read(changed.as_ref().map(|(entry, parts)| (entry, *parts))) else { return };
                let order = match changed {
                    Some((entry, _)) => TrustedPayeeOrder::Change { entry, details },
                    None => TrustedPayeeOrder::Add(details),
                };
                view.review(order).await;
            }
        });
    }

    async fn review(self: &Rc<Self>, order: TrustedPayeeOrder) {
        let heading = match order {
            TrustedPayeeOrder::Add(_) => not_added(),
            TrustedPayeeOrder::Change { .. } => not_changed(),
            TrustedPayeeOrder::Remove(_) => gettext("Trusted Recipient Not Removed"),
        };
        let made = {
            let state = self.entries.borrow();
            PaymentOrder::for_trusted_payee(self.connection_id, &order, current_list(&state), Timestamp::now())
        };
        match made {
            Ok(order) => self.base.review(order, &heading).await,
            Err(refusal) => alert(&self.base.dialog, &heading, &refusal_text(refusal)),
        }
    }
}

/// The form of a new entry or a change.
struct Form {
    problems: gtk::Label,
    entry_name: adw::EntryRow,
    name: adw::EntryRow,
    account: Rc<IbanRows>,
    /// Why some rows can't be edited.
    restriction: Option<String>,
}

impl Form {
    /// For a new entry, or to change `changed`, of which the bank lets these
    /// parts change.
    fn new(app: &KontofuxApplication, changed: Option<(&TrustedPayee, TrustedPayeeParts)>) -> Rc<Self> {
        let values = changed.map(|(entry, _)| TrustedPayeeForm::of(entry)).unwrap_or_default();
        let entry_name = plain_text::entry_row(&gettext("Name of the Entry"));
        entry_name.set_text(&values.entry_name);
        entry_name.set_max_length(MAX_ENTRY_NAME_LEN as i32);
        let name = plain_text::entry_row(&gettext("Recipient"));
        name.set_text(&values.name);
        let account = IbanRows::new(app, &values.iban, "", IbanHooks::default());
        // The account's own: it goes with the IBAN.
        account.fill_bic(&values.bic);
        // The bank's to say, and the user's to change: looking it up is no
        // change of an entry without one.
        account.look_up_no_bic_for(&values.iban);
        if let Some((_, parts)) = changed {
            entry_name.set_sensitive(parts.entry_name);
            name.set_sensitive(parts.name);
            account.iban.set_sensitive(parts.account);
            account.bic.set_sensitive(parts.account);
        }
        for row in [&entry_name, &name, &account.iban, &account.bic] {
            row.connect_changed(|row| mark_invalid(row, false));
        }
        let restriction = changed.and_then(|(_, parts)| restriction_text(parts));
        Rc::new(Self { problems: problems_label(), entry_name, name, account, restriction })
    }

    fn content(&self) -> gtk::Box {
        let group = adw::PreferencesGroup::new();
        if let Some(text) = &self.restriction {
            group.set_plain_description(text);
        }
        group.add(&self.entry_name);
        group.add(&self.name);
        self.account.add_to(&group);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&self.problems);
        content.append(&group);
        content
    }

    /// What was entered, if it is valid; else shows what is wrong.
    fn read(&self, changed: Option<(&TrustedPayee, TrustedPayeeParts)>) -> Option<kontofux_core::TrustedPayeeDetails> {
        let form = TrustedPayeeForm {
            entry_name: self.entry_name.text().into(),
            name: self.name.text().into(),
            iban: self.account.iban.text().into(),
            bic: self.account.bic.text().into(),
        };
        let found = match form.check(changed) {
            Ok(details) => {
                show_problems(&self.problems, &[]);
                return Some(details);
            }
            Err(found) => found,
        };
        let rows: Vec<&adw::EntryRow> = found.iter().filter_map(|(row, _)| Some(self.row(*row.as_ref()?))).collect();
        rows.iter().for_each(|row| mark_invalid(*row, true));
        if let Some(first) = rows.first() {
            first.grab_focus();
        }
        show_problems(&self.problems, &found.into_iter().map(|(_, text)| text).collect::<Vec<_>>());
        None
    }

    fn row(&self, row: FormRow) -> &adw::EntryRow {
        match row {
            FormRow::EntryName => &self.entry_name,
            FormRow::Name => &self.name,
            FormRow::Iban => &self.account.iban,
            FormRow::Bic => &self.account.bic,
        }
    }
}
