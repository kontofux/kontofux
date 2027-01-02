/* exemption_orders_view.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Exemption Orders" of a bank connection: the exemption orders of the login,
// with what was used of them, fetched on request and not kept, and the orders
// that submit, change or delete one, each prepared, reviewed and sent like a
// transfer (`crate::held_orders`). Opened from the connection's page, where the
// bank says that it has the list (`Database::lists_exemption_orders`). Changed
// and deleted is the latest entry of an order: the bank does it to all entries
// of it together.
//
// A joint order needs the partner's consent, which only the user can state: its
// switch is there only for such an order, off at first, and off again whenever
// the marital status is changed. What the view says about the entries and what
// the forms take: `kontofux_app::exemption_orders`.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Request, Response};
use kontofux_core::{
    Currency, ExemptionChange, ExemptionDetails, HeldExemptionOrder, ListedExemptionOrder, LoginOrderRefusal,
    MaritalStatus, Money, NumberFormat, OtherOrderKind, PaymentOrder, Settings, Timestamp,
};

use crate::amount_entry::connect_amount_formatting;
use crate::application::KontofuxApplication;
use crate::date_row::DateRow;
use crate::held_orders::{self, row_button, HeldOrdersView, NotFetched, ViewTexts, OF_LOGIN};
use crate::payment_form::{problems_label, show_problems};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::{alert, mark_invalid};
use crate::KontofuxWindow;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::date_row::DateRules;
use kontofux_app::exemption_orders::{
    current_list, deletion, deletion_needs_form, entry_line, entry_title, orderable, status_label, ExemptionForm,
    FormRow, Problems,
};
use kontofux_app::held_orders::ListState;
use kontofux_app::payment_dialog::PaymentFeature;
use kontofux_app::payment_form::format_amount;
use kontofux_app::trusted_payees::{open_order_text, refusal_text};

/// Opens the exemption orders of the bank connection `connection_id`.
pub(crate) fn present(window: &KontofuxWindow, connection_id: u64) {
    let Some(opened) = held_orders::open_for_login(window, connection_id, PaymentFeature::ExemptionOrders, texts())
    else {
        return;
    };
    let app = opened.app.clone();
    let base = HeldOrdersView::new(window, opened, OF_LOGIN, None);
    let view = Rc::new(View { base: Rc::clone(&base), entries: RefCell::default(), connection_id });
    let new = view.takes(&app, OtherOrderKind::ExemptionOrderCreation).then(|| {
        row_button("list-add-symbolic", &gettext("New Exemption Order"), Rc::downgrade(&view), (), |view, ()| {
            view.open(Opened::Form(None))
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
        // connection, e.g. "Exemption Orders – Sparkasse".
        title: gettext("Exemption Orders – {account}"),
        intro: gettext(
            "With an exemption order your bank pays interest and other investment income without deducting tax, up to the amount you set. Fetching the list may ask for your PIN and a TAN.",
        ),
        fetch: gettext("_Fetch Exemption Orders"),
        empty_title: gettext("No Exemption Orders"),
        empty: gettext("Your bank has no exemption orders for this login."),
        maybe_empty_title: gettext("No Exemption Orders Shown"),
        maybe_empty: gettext("The list has no exemption orders, but your bank may have some."),
        not_listed: gettext("Your bank doesn't list exemption orders for this login."),
        fetch_failed: gettext("Could Not Fetch the Exemption Orders"),
    }
}

/// What a button opens.
enum Opened {
    /// The form of a new order, or of a change.
    Form(Option<HeldExemptionOrder>),
    /// What the bank must be told to delete the order.
    Deletion(HeldExemptionOrder),
}

impl Opened {
    /// That it came to nothing.
    fn failed(&self) -> String {
        match self {
            Self::Form(None) => not_submitted(),
            Self::Form(Some(_)) => not_changed(),
            Self::Deletion(_) => not_deleted(),
        }
    }
}

fn not_submitted() -> String {
    gettext("Exemption Order Not Submitted")
}

fn not_changed() -> String {
    gettext("Exemption Order Not Changed")
}

fn not_deleted() -> String {
    gettext("Exemption Order Not Deleted")
}

struct View {
    base: Rc<HeldOrdersView>,
    entries: RefCell<ListState<ListedExemptionOrder>>,
    connection_id: u64,
}

impl View {
    fn takes(&self, app: &KontofuxApplication, kind: OtherOrderKind) -> bool {
        app.with_database(|db| db.takes_login_order(self.connection_id, kind)) == Some(true)
    }

    /// Fetches the list and shows it.
    async fn fetch(self: &Rc<Self>) {
        let request = Request::ListExemptionOrders { connection: self.base.target.connection.clone() };
        match self.base.fetch(request).await {
            Ok(Response::ExemptionOrders(listing)) => {
                if let Some(app) = self.base.app.upgrade() {
                    app.core().note_listed_exemption_orders(self.connection_id, &listing);
                }
                self.entries.replace(ListState::fetched(listing, Timestamp::now()));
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
        let open = app.with_database(|db| db.has_open_exemption_order(self.connection_id)) == Some(true);
        let doubts = open.then(open_order_text).into_iter().collect();
        let entries = self.entries.borrow();
        self.base.show_with(&entries, doubts, |entry| self.row(&app, entry, entries.orders()));
    }

    fn row(
        self: &Rc<Self>,
        app: &KontofuxApplication,
        entry: &ListedExemptionOrder,
        list: &[ListedExemptionOrder],
    ) -> adw::ActionRow {
        let settings = app.settings();
        let show = |amount: Money| format_amount(settings, amount);
        let title = entry_title(entry, &show);
        let row = plain_text::action_row(&title, &entry_line(entry, &show));
        row.set_subtitle_selectable(true);
        let Some(held) = orderable(entry, list) else { return row };
        let weak = Rc::downgrade(self);
        if self.takes(app, OtherOrderKind::ExemptionOrderChange) {
            // Translators: {entry} is an exemption order, e.g. "400,00 € a year".
            let label = gettext("Change Exemption Order: {entry}").replace("{entry}", &title);
            row.add_suffix(&row_button("document-edit-symbolic", &label, weak.clone(), held.clone(), |view, held| {
                view.open(Opened::Form(Some(held)))
            }));
        }
        if self.takes(app, OtherOrderKind::ExemptionOrderRemoval) {
            // Translators: {entry} is an exemption order, e.g. "400,00 € a year".
            let label = gettext("Delete Exemption Order: {entry}").replace("{entry}", &title);
            row.add_suffix(&row_button("user-trash-symbolic", &label, weak, held, |view, held| {
                view.open(Opened::Deletion(held));
            }));
        }
        row
    }

    /// Opens a form, if the backend offers it; a deletion that needs none is
    /// reviewed at once.
    fn open(self: &Rc<Self>, what: Opened) {
        // Said before a form is filled in rather than after.
        if current_list(&self.entries.borrow()).is_none() {
            alert(&self.base.dialog, &what.failed(), &refusal_text(LoginOrderRefusal::NoList));
            return;
        }
        let view = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Some(busy) = view.base.begin_busy() else { return };
            let available = view.base.is_available(PaymentFeature::ExemptionOrders).await;
            drop(busy);
            match what {
                _ if !available => {}
                Opened::Form(held) => view.open_form(held),
                Opened::Deletion(held) if deletion_needs_form(&held) => view.open_deletion(held),
                Opened::Deletion(held) => match deletion(held, None, false) {
                    Ok(order) => view.review(order).await,
                    Err(problems) => alert(&view.base.dialog, &not_deleted(), &texts_of(&problems).join("\n")),
                },
            }
        });
    }

    fn open_form(self: &Rc<Self>, held: Option<HeldExemptionOrder>) {
        let Some(app) = self.base.app.upgrade() else { return };
        let form = Form::new(app.settings(), held.as_ref());
        let title = if held.is_some() { gettext("Change Exemption Order") } else { gettext("New Exemption Order") };
        let weak = Rc::downgrade(self);
        self.base.push_form(&title, &form.content(), move || {
            let (view, form, held) = (weak.upgrade(), Rc::clone(&form), held.clone());
            async move {
                let Some(view) = view else { return };
                let Some(details) = form.read(held.as_ref()) else { return };
                let order = match held {
                    Some(held) => ExemptionChange::Change { held, details },
                    None => ExemptionChange::Create(details),
                };
                view.review(order).await;
            }
        });
    }

    fn open_deletion(self: &Rc<Self>, held: HeldExemptionOrder) {
        let declaration = Declaration::for_deletion(&held);
        let group = plain_text::preferences_group(
            &gettext("Deletion"),
            &gettext("Your bank wants to know this to delete the exemption order."),
        );
        declaration.add_to(&group);
        let problems = problems_label();
        let content = form_content(&problems, &group);
        let weak = Rc::downgrade(self);
        self.base.push_form(&gettext("Delete Exemption Order"), &content, move || {
            let (view, held) = (weak.upgrade(), held.clone());
            let (declaration, problems) = (Rc::clone(&declaration), problems.clone());
            async move {
                let Some(view) = view else { return };
                match deletion(held, declaration.status(), declaration.partner_consent()) {
                    Ok(order) => {
                        show_problems(&problems, &[]);
                        view.review(order).await;
                    }
                    Err(found) => {
                        declaration.focus(&found);
                        show_problems(&problems, &texts_of(&found));
                    }
                }
            }
        });
    }

    async fn review(self: &Rc<Self>, order: ExemptionChange) {
        let heading = match order {
            ExemptionChange::Create(_) => not_submitted(),
            ExemptionChange::Change { .. } => not_changed(),
            ExemptionChange::Delete { .. } => not_deleted(),
        };
        let made = {
            let state = self.entries.borrow();
            PaymentOrder::for_exemption(self.connection_id, &order, current_list(&state), Timestamp::now())
        };
        match made {
            Ok(order) => self.base.review(order, &heading).await,
            Err(refusal) => alert(&self.base.dialog, &heading, &refusal_text(refusal)),
        }
    }
}

fn texts_of(problems: &Problems) -> Vec<String> {
    problems.iter().map(|(_, text)| text.clone()).collect()
}

fn form_content(problems: &gtk::Label, group: &adw::PreferencesGroup) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.append(problems);
    content.append(group);
    content
}

/// The marital status an order is given for, and for a joint order the
/// partner's consent.
struct Declaration {
    /// `None`: the bank listed the status.
    status: Option<adw::ComboRow>,
    consent: adw::SwitchRow,
}

impl Declaration {
    /// With the status the bank listed chosen, or none.
    fn new(listed: Option<MaritalStatus>) -> Rc<Self> {
        let status = plain_text::combo_row(&gettext("Marital Status"));
        // Translators: of a list to choose from: nothing was chosen yet.
        let names: Vec<String> =
            std::iter::once(gettext("Not Chosen")).chain(MaritalStatus::ALL.map(status_label)).collect();
        status.set_model(Some(&gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>())));
        status.set_expression(Some(crate::widgets::string_expression()));
        let chosen = MaritalStatus::ALL.iter().position(|status| Some(*status) == listed);
        status.set_selected(chosen.map_or(0, |position| position as u32 + 1));
        let consent = consent_row();
        consent.set_visible(listed.is_some_and(MaritalStatus::is_joint));
        let weak = consent.downgrade();
        status.connect_selected_notify(move |row| {
            if let Some(consent) = weak.upgrade() {
                // Stated for the order as it was: to be stated again.
                consent.set_active(false);
                consent.set_visible(status_at(row.selected()).is_some_and(MaritalStatus::is_joint));
            }
        });
        Rc::new(Self { status: Some(status), consent })
    }

    /// What is needed to delete `held`: the status only where the bank doesn't
    /// say it.
    fn for_deletion(held: &HeldExemptionOrder) -> Rc<Self> {
        match held.marital_status {
            None => Self::new(None),
            Some(_) => Rc::new(Self { status: None, consent: consent_row() }),
        }
    }

    fn add_to(&self, group: &adw::PreferencesGroup) {
        if let Some(status) = &self.status {
            group.add(status);
        }
        group.add(&self.consent);
    }

    fn status(&self) -> Option<MaritalStatus> {
        status_at(self.status.as_ref()?.selected())
    }

    fn partner_consent(&self) -> bool {
        self.consent.get_visible() && self.consent.is_active()
    }

    /// Moves the focus to the first row with a problem, if it is one of these.
    fn focus(&self, problems: &Problems) {
        match (problems.first().and_then(|(row, _)| *row), &self.status) {
            (Some(FormRow::MaritalStatus), Some(status)) => {
                status.grab_focus();
            }
            (Some(FormRow::PartnerConsent), _) => {
                self.consent.grab_focus();
            }
            _ => {}
        }
    }
}

/// The status at `position` of the row; the first says that none was chosen.
fn status_at(position: u32) -> Option<MaritalStatus> {
    MaritalStatus::ALL.get(usize::try_from(position.checked_sub(1)?).ok()?).copied()
}

/// Off: nothing but the user turning it on says that the partner agrees.
fn consent_row() -> adw::SwitchRow {
    let row = plain_text::switch_row(&gettext("My Partner Agrees"));
    row.set_subtitle(&gettext(
        "A joint exemption order needs the consent of both partners. Turn this on only if you have it.",
    ));
    row
}

/// The form of a new order or a change.
struct Form {
    problems: gtk::Label,
    amount: adw::EntryRow,
    valid_from: Rc<DateRow>,
    valid_to: Rc<DateRow>,
    declaration: Rc<Declaration>,
    format: NumberFormat,
}

impl Form {
    /// For a new order, or to change `held`.
    fn new(settings: Settings, held: Option<&HeldExemptionOrder>) -> Rc<Self> {
        let format = settings.number_format();
        let amount = plain_text::entry_row(
            // Translators: {currency} e.g. "€".
            &gettext("Amount a Year ({currency})")
                .replace("{currency}", &kontofux_app::i18n::currency_symbol(Currency::EUR.as_str())),
        );
        amount.set_input_purpose(gtk::InputPurpose::Number);
        connect_amount_formatting(&amount, format, || Some(Currency::EUR));
        amount.connect_changed(|row| mark_invalid(row, false));
        let valid_from = DateRow::new(&gettext("Valid From"), DateRules::new(&gettext("First day")), "");
        let valid_to =
            DateRow::new(&gettext("Valid Until"), DateRules::new(&gettext("Last day")), &gettext("Until Revoked"));
        if let Some(held) = held {
            amount.set_text(&format.format_amount(held.amount));
            valid_from.set_date(Some(held.valid_from));
            valid_to.set_date(held.valid_to);
        }
        let declaration = Declaration::new(held.and_then(|held| held.marital_status));
        Rc::new(Self { problems: problems_label(), amount, valid_from, valid_to, declaration, format })
    }

    fn content(&self) -> gtk::Box {
        let group = adw::PreferencesGroup::new();
        group.set_plain_description(&gettext(
            "Your exemption orders at all banks together may not exceed the legal limit. Kontofux doesn't know your orders at other banks.",
        ));
        group.add(&self.amount);
        self.valid_from.add_to(&group);
        self.valid_to.add_to(&group);
        self.declaration.add_to(&group);
        form_content(&self.problems, &group)
    }

    /// What was entered, if it is valid; else shows what is wrong.
    fn read(&self, changed: Option<&HeldExemptionOrder>) -> Option<ExemptionDetails> {
        let form = ExemptionForm {
            amount: self.amount.text().into(),
            valid_from: self.valid_from.read_required(),
            valid_to: self.valid_to.read(),
            marital_status: self.declaration.status(),
            partner_consent: self.declaration.partner_consent(),
        };
        match form.check(changed, self.format) {
            Ok(details) => {
                show_problems(&self.problems, &[]);
                Some(details)
            }
            Err(found) => {
                if found.iter().any(|(row, _)| *row == Some(FormRow::Amount)) {
                    mark_invalid(&self.amount, true);
                    self.amount.grab_focus();
                }
                self.declaration.focus(&found);
                show_problems(&self.problems, &texts_of(&found));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::Date;

    fn held(status: Option<MaritalStatus>) -> HeldExemptionOrder {
        let listed = kontofux_core::offline_demo::exemption_orders(Date::new(2027, 1, 2).unwrap()).remove(0);
        HeldExemptionOrder { marital_status: status, ..listed.held().unwrap() }
    }

    fn choose(declaration: &Declaration, status: MaritalStatus) {
        let position = MaritalStatus::ALL.iter().position(|other| *other == status).unwrap() as u32 + 1;
        declaration.status.as_ref().unwrap().set_selected(position);
    }

    /// Nothing is chosen for the user, and the consent is stated anew for
    /// every joint order.
    #[test]
    fn only_the_user_chooses_a_status_and_states_the_consent() {
        crate::display_test::with_gtk(|| {
            use MaritalStatus::{MarriedJointly, MarriedSeparately};
            let new = Declaration::new(None);
            assert_eq!((new.status(), new.partner_consent(), new.consent.get_visible()), (None, false, false));
            choose(&new, MarriedJointly);
            assert_eq!((new.status(), new.partner_consent()), (Some(MarriedJointly), false));
            assert!(new.consent.get_visible());
            new.consent.set_active(true);
            assert!(new.partner_consent());
            choose(&new, MarriedSeparately);
            assert!(!new.partner_consent() && !new.consent.get_visible());
            choose(&new, MarriedJointly);
            assert!(!new.partner_consent(), "stated for another order");

            let listed = Declaration::new(Some(MarriedJointly));
            assert_eq!((listed.status(), listed.partner_consent()), (Some(MarriedJointly), false));
            assert!(listed.consent.get_visible());
        });
    }

    #[test]
    fn a_deletion_asks_for_the_status_only_if_the_bank_doesnt_say_it() {
        crate::display_test::with_gtk(|| {
            let unsaid = Declaration::for_deletion(&held(None));
            assert!(unsaid.status.is_some() && !unsaid.consent.get_visible());
            let joint = Declaration::for_deletion(&held(Some(MaritalStatus::MarriedJointly)));
            assert!(joint.status.is_none() && joint.consent.get_visible() && !joint.partner_consent());
        });
    }

    /// A change starts with what the bank has, so that only what the user
    /// changes is changed.
    #[test]
    fn a_change_starts_with_what_the_bank_listed() {
        crate::display_test::with_gtk(|| {
            let held = held(Some(MaritalStatus::Widowed));
            let form = Form::new(Settings::default(), Some(&held));
            assert!(form.read(Some(&held)).is_none(), "nothing changed");
            assert!(form.problems.get_visible());
            form.amount.set_text("1");
            let details = form.read(Some(&held)).unwrap();
            assert_eq!(details.amount, Money::from_minor(100, Currency::EUR));
            assert_eq!((details.valid_from, details.valid_to), (held.valid_from, held.valid_to));
            assert_eq!(details.marital_status, MaritalStatus::Widowed);

            let new = Form::new(Settings::default(), None);
            assert!(new.read(None).is_none());
            assert_eq!(new.problems.text().lines().count(), 3, "amount, first day, marital status");
        });
    }
}
