/* recipient_picker.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Choosing a payment's recipient instead of typing it: the "Choose…"
// button of a payment form's Recipient group opens a searchable list of
// the recipients `kontofux_core::recipients` offers, in sections ("Your
// Accounts", "Address Book"). Choosing one fills the form's rows
// (`fill_plan`); after that they are ordinary text, sent and reviewed as
// shown. "Edit Address Book…" at the bottom opens the address book.
//
// The list is built from the database each time the popover opens and
// dropped when it closes: at most about 1,100 rows, so no cache to keep
// up to date. It is a virtualised `GtkListView` over one model per section
// (`GtkFlattenListModel` gives the sections), filtered in its model. What
// it shows and how a choice fills the form are plain functions, tested
// without a display.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gdk, gio, glib};
use kontofux_core::recipients::{RecipientChoice, RecipientSearch, RecipientSection, RecipientSource};
use kontofux_core::sepa;

// ---------------------------------------------------------------------------
// What the picker shows
// ---------------------------------------------------------------------------

/// A row's texts. Plain text: names can come from bank data.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RowTexts {
    pub(crate) title: String,
    pub(crate) subtitle: String,
}

/// What a row shows for `choice`. Whose account it is is said in words,
/// not only by the icon.
pub(crate) fn row_texts(choice: &RecipientChoice) -> RowTexts {
    let iban = sepa::format_iban(&choice.iban);
    let subtitle = match choice.source {
        // Translators: the subtitle of one of the user's accounts in the
        // recipient picker; {iban} is its IBAN.
        RecipientSource::Account(_) => gettext("Your account · {iban}").replace("{iban}", &iban),
        // Translators: the subtitle of one of the user's accounts that
        // isn't in Kontofux (e.g. at another bank); {iban} is its IBAN.
        RecipientSource::OtherAccount(_) => gettext("Your account outside Kontofux · {iban}").replace("{iban}", &iban),
        RecipientSource::Contact(_) => crate::address_book::contact_subtitle(&choice.iban, choice.note.as_deref()),
    };
    RowTexts { title: choice.label.clone(), subtitle }
}

fn row_icon(source: RecipientSource) -> &'static str {
    match source {
        RecipientSource::Account(_) | RecipientSource::OtherAccount(_) => "user-home-symbolic",
        RecipientSource::Contact(_) => "avatar-default-symbolic",
    }
}

/// The heading of a section of the picker.
pub(crate) fn section_title(section: RecipientSection) -> String {
    match section {
        RecipientSection::YourAccounts => gettext("Your Accounts"),
        RecipientSection::AddressBook => gettext("Address Book"),
    }
}

/// What the picker says when it shows nothing.
pub(crate) fn empty_text(searching: bool) -> String {
    if searching {
        gettext("No matches")
    } else {
        gettext("No other account with an IBAN for transfers, and no contacts in your address book.")
    }
}

/// `choices` grouped by section, in the order sections are shown; within
/// a section in the order given.
pub(crate) fn sections(mut choices: Vec<RecipientChoice>) -> Vec<Vec<RecipientChoice>> {
    // Stable: the order within a section stays.
    choices.sort_by_key(RecipientChoice::section);
    let mut sections: Vec<Vec<RecipientChoice>> = Vec::new();
    for choice in choices {
        match sections.last_mut() {
            Some(section) if section[0].section() == choice.section() => section.push(choice),
            _ => sections.push(vec![choice]),
        }
    }
    sections
}

// ---------------------------------------------------------------------------
// How a choice fills the form
// ---------------------------------------------------------------------------

/// The row to move the focus to after filling the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FillFocus {
    /// The name couldn't be filled in: the user enters it.
    Name,
    Amount,
}

/// What choosing a recipient puts into the form's rows.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FillPlan {
    /// Replaces the name (empty if the holder isn't known).
    pub(crate) name: String,
    /// Replaces the IBAN, formatted.
    pub(crate) iban: String,
    /// Replaces the BIC (empty if not known: a bank lookup may fill it).
    pub(crate) bic: String,
    /// Into the purpose row, which is empty; `None`: leave it.
    pub(crate) purpose: Option<String>,
    pub(crate) focus: FillFocus,
}

/// How choosing `choice` fills a form whose purpose row holds
/// `purpose_text`. The recipient is replaced as a whole; a proposed
/// purpose goes only into an empty row; amount, reference and dates are
/// never touched.
pub(crate) fn fill_plan(purpose_text: &str, choice: &RecipientChoice) -> FillPlan {
    let name = choice.holder.clone().unwrap_or_default();
    let focus = if name.is_empty() { FillFocus::Name } else { FillFocus::Amount };
    FillPlan {
        name,
        iban: sepa::format_iban(&choice.iban),
        bic: choice.bic.clone().unwrap_or_default(),
        purpose: choice.purpose.clone().filter(|_| purpose_text.trim().is_empty()),
        focus,
    }
}

/// What recognising a typed IBAN fills in: the holder's name, and the BIC
/// if known.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RecognizedFill {
    pub(crate) name: String,
    pub(crate) bic: Option<String>,
}

/// What to fill in after the user typed the IBAN of `known`, with the
/// name row holding `name_text` and the BIC row `bic_text`: only into
/// empty rows, and only with a holder's name to fill in. A typed name
/// never leads to an IBAN.
pub(crate) fn recognized_fill(
    name_text: &str,
    bic_text: &str,
    known: Option<&RecipientChoice>,
) -> Option<RecognizedFill> {
    let known = known.filter(|_| name_text.trim().is_empty())?;
    let name = known.holder.clone()?;
    let bic = known.bic.clone().filter(|_| bic_text.trim().is_empty());
    Some(RecognizedFill { name, bic })
}

/// Whether the IBAN `text` is one of the sending account's `sender_ibans`
/// (normalised).
pub(crate) fn is_sender_iban(sender_ibans: &[String], text: &str) -> bool {
    let iban = sepa::normalize_iban(text);
    !iban.is_empty() && sender_ibans.contains(&iban)
}

/// The text naming the account behind the IBAN entered (`known`, or the
/// sender's own with `is_sender`); empty for any other IBAN.
pub(crate) fn recipient_description(known: Option<&RecipientChoice>, is_sender: bool) -> String {
    if is_sender {
        return same_account_text();
    }
    let Some(known) = known else {
        return String::new();
    };
    let text = match known.source {
        // Translators: below a transfer's recipient; {name} is the name of
        // one of the user's accounts.
        RecipientSource::Account(_) => gettext("Your account “{name}”"),
        // Translators: below a transfer's recipient; {name} is the name the
        // user gave one of their accounts that isn't in Kontofux.
        RecipientSource::OtherAccount(_) => gettext("Your account “{name}” outside Kontofux"),
        // Translators: below a transfer's recipient; {name} is the name of
        // a contact in the user's address book.
        RecipientSource::Contact(_) => gettext("In your address book: {name}"),
    };
    text.replace("{name}", &known.label)
}

/// Why a payment can't go to the account it is sent from.
pub(crate) fn same_account_text() -> String {
    gettext("This is the account the money leaves from.")
}

// ---------------------------------------------------------------------------
// The picker
// ---------------------------------------------------------------------------

/// The "Choose…" button of a payment form's Recipient group, with its
/// popover. Its owner keeps it (the signal handlers only hold weak
/// references to the popover's state).
pub(crate) struct RecipientPicker {
    pub(crate) button: gtk::MenuButton,
    _picker: Rc<Picker>,
}

impl RecipientPicker {
    /// Each time the popover opens it lists `choices()`; `on_pick` gets the
    /// one chosen after the popover closed. "Edit Address Book…" closes
    /// the popover and calls `on_edit_address_book`.
    pub(crate) fn new(
        choices: impl Fn() -> Vec<RecipientChoice> + 'static,
        on_pick: impl Fn(RecipientChoice) + 'static,
        on_edit_address_book: impl Fn() + 'static,
    ) -> Self {
        let button = picker_button();
        let picker = Picker::new();
        button.set_popover(Some(&picker.popover));
        picker.connect_choosing(choices, on_pick);
        let popover = picker.popover.downgrade();
        picker.edit.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
            on_edit_address_book();
        });
        RecipientPicker { button, _picker: picker }
    }
}

fn picker_button() -> gtk::MenuButton {
    let label = gettext("Choose Recipient");
    let content = adw::ButtonContent::builder()
        .icon_name("x-office-address-book-symbolic")
        .label(gettext("C_hoose…"))
        .use_underline(true)
        .build();
    let button = gtk::MenuButton::builder().child(&content).valign(gtk::Align::Center).tooltip_text(&label).build();
    button.add_css_class("flat");
    button.update_property(&[gtk::accessible::Property::Label(&label)]);
    button
}

/// The popover's widgets and models.
struct Picker {
    popover: gtk::Popover,
    search: gtk::SearchEntry,
    list: gtk::ListView,
    /// One `gio::ListStore` of `RecipientChoice`s per section.
    sections: gio::ListStore,
    filtered: gtk::FilterListModel,
    filter: gtk::CustomFilter,
    query: Rc<RefCell<RecipientSearch>>,
    stack: gtk::Stack,
    empty: gtk::Label,
    /// "Edit Address Book…".
    edit: gtk::Button,
}

impl Picker {
    fn new() -> Rc<Self> {
        let query = Rc::new(RefCell::new(RecipientSearch::default()));
        let filter = {
            let query = Rc::clone(&query);
            gtk::CustomFilter::new(move |item| {
                item.downcast_ref::<glib::BoxedAnyObject>()
                    .is_some_and(|boxed| boxed.borrow::<RecipientChoice>().matches(&query.borrow()))
            })
        };
        let sections = gio::ListStore::new::<gio::ListModel>();
        let flat = gtk::FlattenListModel::new(Some(sections.clone()));
        let filtered = gtk::FilterListModel::new(Some(flat), Some(filter.clone()));
        let selection = gtk::SingleSelection::builder().model(&filtered).autoselect(false).can_unselect(true).build();
        let list = gtk::ListView::builder()
            .model(&selection)
            .factory(&row_factory())
            .header_factory(&header_factory())
            .single_click_activate(true)
            .css_classes(["navigation-sidebar"])
            .build();
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Recipients"))]);
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(420)
            .build();
        let empty = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .margin_top(24)
            .margin_bottom(24)
            .build();
        empty.add_css_class("dim-label");
        let stack = gtk::Stack::new();
        stack.add_named(&scrolled, Some("list"));
        stack.add_named(&empty, Some("empty"));

        let search = gtk::SearchEntry::builder().placeholder_text(gettext("Search name or IBAN")).build();
        search.update_property(&[gtk::accessible::Property::Label(&gettext("Search name or IBAN"))]);
        let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).width_request(360).build();
        let edit = gtk::Button::with_mnemonic(&gettext("_Edit Address Book…"));
        edit.add_css_class("flat");
        content.append(&search);
        content.append(&stack);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        content.append(&edit);
        let popover = gtk::Popover::builder().child(&content).build();

        let picker = Rc::new(Self { popover, search, list, sections, filtered, filter, query, stack, empty, edit });
        picker.connect_signals();
        picker
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(move |entry| {
            if let Some(picker) = weak.upgrade() {
                picker.query.replace(RecipientSearch::new(&entry.text()));
                picker.filter.changed(gtk::FilterChange::Different);
            }
        });
        let weak = Rc::downgrade(self);
        self.filtered.connect_items_changed(move |_, _, _, _| {
            if let Some(picker) = weak.upgrade() {
                picker.update_empty();
            }
        });
        let popover = self.popover.downgrade();
        self.search.connect_stop_search(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        });
        // Down moves from the search into the list.
        let keys = gtk::EventControllerKey::new();
        // Before the entry's text moves the cursor with it.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let list = self.list.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(list) = list.upgrade().filter(|_| key == gdk::Key::Down) else {
                return glib::Propagation::Proceed;
            };
            if list.model().is_some_and(|model| model.n_items() > 0) {
                list.scroll_to(0, gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT, None);
            }
            glib::Propagation::Stop
        });
        self.search.add_controller(keys);
    }

    /// Lists `choices()` whenever the popover opens, and hands the one
    /// activated to `on_pick` after closing it.
    fn connect_choosing(
        self: &Rc<Self>,
        choices: impl Fn() -> Vec<RecipientChoice> + 'static,
        on_pick: impl Fn(RecipientChoice) + 'static,
    ) {
        let weak = Rc::downgrade(self);
        self.popover.connect_show(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.fill(choices());
            }
        });
        let weak = Rc::downgrade(self);
        self.popover.connect_closed(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.clear();
            }
        });
        let weak = Rc::downgrade(self);
        let pick = Rc::new(move |position: u32| {
            let Some(picker) = weak.upgrade() else { return };
            let Some(choice) = picker.choice_at(position) else { return };
            picker.popover.popdown();
            on_pick(choice);
        });
        let activated = Rc::clone(&pick);
        self.list.connect_activate(move |_, position| activated(position));
        self.search.connect_activate(move |_| pick(0));
    }

    /// Lists `choices` afresh, unfiltered.
    fn fill(&self, choices: Vec<RecipientChoice>) {
        self.search.set_text("");
        self.query.replace(RecipientSearch::default());
        let models: Vec<gio::ListModel> = sections(choices)
            .into_iter()
            .map(|section| {
                let store = gio::ListStore::new::<glib::BoxedAnyObject>();
                let items: Vec<glib::BoxedAnyObject> = section.into_iter().map(glib::BoxedAnyObject::new).collect();
                store.extend_from_slice(&items);
                store.upcast()
            })
            .collect();
        self.sections.splice(0, self.sections.n_items(), &models);
        self.filter.changed(gtk::FilterChange::LessStrict);
        self.update_empty();
        self.search.grab_focus();
    }

    /// Drops the list (it holds names and IBANs) once the popover closed.
    fn clear(&self) {
        self.sections.remove_all();
        self.search.set_text("");
    }

    fn choice_at(&self, position: u32) -> Option<RecipientChoice> {
        self.filtered
            .item(position)
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|boxed| boxed.borrow::<RecipientChoice>().clone())
    }

    fn update_empty(&self) {
        let empty = self.filtered.n_items() == 0;
        if empty {
            self.empty.set_text(&empty_text(!self.search.text().trim().is_empty()));
        }
        self.stack.set_visible_child_name(if empty { "empty" } else { "list" });
    }
}

/// The rows: icon, name and what the account is.
fn row_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let icon = gtk::Image::new();
        // The subtitle says it in words.
        icon.set_accessible_role(gtk::AccessibleRole::Presentation);
        let title = gtk::Label::builder().xalign(0.0).wrap(true).build();
        let subtitle = gtk::Label::builder().xalign(0.0).wrap(true).build();
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");
        let labels = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).build();
        labels.append(&title);
        labels.append(&subtitle);
        let row = gtk::Box::builder().spacing(10).margin_start(6).margin_top(6).margin_bottom(6).build();
        row.append(&icon);
        row.append(&labels);
        item.set_child(Some(&row));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
        let choice = boxed.borrow::<RecipientChoice>();
        let Some(row) = item.child() else { return };
        let icon = row.first_child().and_downcast::<gtk::Image>();
        let labels = row.last_child();
        let title = labels.as_ref().and_then(|labels| labels.first_child()).and_downcast::<gtk::Label>();
        let subtitle = labels.as_ref().and_then(|labels| labels.last_child()).and_downcast::<gtk::Label>();
        let (Some(icon), Some(title), Some(subtitle)) = (icon, title, subtitle) else { return };
        let texts = row_texts(&choice);
        icon.set_icon_name(Some(row_icon(choice.source)));
        title.set_text(&texts.title);
        subtitle.set_text(&texts.subtitle);
    });
    factory
}

/// The section headings.
fn header_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, header| {
        let Some(header) = header.downcast_ref::<gtk::ListHeader>() else { return };
        let label = gtk::Label::builder().xalign(0.0).margin_start(6).margin_top(6).build();
        label.add_css_class("heading");
        header.set_child(Some(&label));
    });
    factory.connect_bind(|_, header| {
        let Some(header) = header.downcast_ref::<gtk::ListHeader>() else { return };
        let Some(label) = header.child().and_downcast::<gtk::Label>() else { return };
        let section = header
            .item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|boxed| boxed.borrow::<RecipientChoice>().section());
        label.set_text(&section.map(section_title).unwrap_or_default());
    });
    factory
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBAN: &str = "DE02120300000000202051";

    fn choice(source: RecipientSource, holder: Option<&str>) -> RecipientChoice {
        RecipientChoice {
            source,
            label: "Tagesgeld".into(),
            holder: holder.map(str::to_owned),
            iban: IBAN.into(),
            bic: Some("BYLADEM1001".into()),
            purpose: None,
            note: None,
        }
    }

    #[test]
    fn rows_say_whose_account_it_is() {
        let own = row_texts(&choice(RecipientSource::Account(1), None));
        assert_eq!(own.title, "Tagesgeld");
        assert_eq!(own.subtitle, "Your account · DE02 1203 0000 0000 2020 51");
        let other = row_texts(&choice(RecipientSource::OtherAccount(1), None));
        assert_eq!(other.subtitle, "Your account outside Kontofux · DE02 1203 0000 0000 2020 51");
        let contact = RecipientChoice { note: Some("Vermieter".into()), ..choice(RecipientSource::Contact(1), None) };
        assert_eq!(row_texts(&contact).subtitle, "DE02 1203 0000 0000 2020 51 · Vermieter");
        let without_note = choice(RecipientSource::Contact(1), None);
        assert_eq!(row_texts(&without_note).subtitle, "DE02 1203 0000 0000 2020 51");
        assert_eq!(section_title(RecipientSection::YourAccounts), "Your Accounts");
        assert_eq!(section_title(RecipientSection::AddressBook), "Address Book");
        assert_ne!(row_icon(RecipientSource::Account(1)), row_icon(RecipientSource::Contact(1)));
        assert_ne!(empty_text(true), empty_text(false));
    }

    #[test]
    fn sections_keep_the_order_within_them() {
        let choices = vec![
            choice(RecipientSource::Contact(5), None),
            choice(RecipientSource::Account(2), None),
            choice(RecipientSource::OtherAccount(1), None),
            choice(RecipientSource::Contact(3), None),
            choice(RecipientSource::Account(1), None),
        ];
        let grouped = sections(choices);
        assert_eq!(grouped.len(), 2);
        let sources: Vec<RecipientSource> = grouped[0].iter().map(|choice| choice.source).collect();
        assert_eq!(
            sources,
            [RecipientSource::Account(2), RecipientSource::OtherAccount(1), RecipientSource::Account(1)]
        );
        let contacts: Vec<RecipientSource> = grouped[1].iter().map(|choice| choice.source).collect();
        assert_eq!(contacts, [RecipientSource::Contact(5), RecipientSource::Contact(3)]);
        assert!(sections(Vec::new()).is_empty());
    }

    #[test]
    fn choosing_replaces_the_recipient_and_leaves_the_payment_alone() {
        let account = choice(RecipientSource::Account(1), Some("Erika Mustermann"));
        let with_purpose = RecipientChoice { purpose: Some("Rent".into()), ..account.clone() };
        let without_bic = RecipientChoice { bic: None, ..account.clone() };
        let unnamed = choice(RecipientSource::OtherAccount(1), None);

        for (purpose_text, choice, expected) in [
            (
                "",
                &account,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02 1203 0000 0000 2020 51".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: None,
                    focus: FillFocus::Amount,
                },
            ),
            (
                "",
                &with_purpose,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02 1203 0000 0000 2020 51".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: Some("Rent".into()),
                    focus: FillFocus::Amount,
                },
            ),
            (
                "Savings plan",
                &with_purpose,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02 1203 0000 0000 2020 51".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: None,
                    focus: FillFocus::Amount,
                },
            ),
            (
                "",
                &without_bic,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02 1203 0000 0000 2020 51".into(),
                    bic: String::new(),
                    purpose: None,
                    focus: FillFocus::Amount,
                },
            ),
            (
                "Savings plan",
                &unnamed,
                FillPlan {
                    name: String::new(),
                    iban: "DE02 1203 0000 0000 2020 51".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: None,
                    focus: FillFocus::Name,
                },
            ),
        ] {
            assert_eq!(fill_plan(purpose_text, choice), expected, "{purpose_text:?} {choice:?}");
        }
    }

    #[test]
    fn a_typed_known_iban_fills_only_empty_rows() {
        let known = choice(RecipientSource::Account(1), Some("Erika Mustermann"));
        let filled = |name: &str, bic: &str, known: Option<&RecipientChoice>| recognized_fill(name, bic, known);

        assert_eq!(
            filled("", "", Some(&known)),
            Some(RecognizedFill { name: "Erika Mustermann".into(), bic: Some("BYLADEM1001".into()) })
        );
        assert_eq!(
            filled(" ", "COBADEFFXXX", Some(&known)),
            Some(RecognizedFill { name: "Erika Mustermann".into(), bic: None }),
            "a typed BIC stays"
        );
        assert_eq!(filled("Max Mustermann", "", Some(&known)), None, "a typed name stays");
        assert_eq!(filled("", "", None), None, "unknown IBAN");
        assert_eq!(filled("", "", Some(&choice(RecipientSource::Account(1), None))), None, "no holder known");
    }

    #[test]
    fn the_description_names_the_account_behind_the_iban() {
        let own = choice(RecipientSource::Account(1), None);
        let other = RecipientChoice { label: "Bausparen".into(), ..choice(RecipientSource::OtherAccount(1), None) };
        assert_eq!(recipient_description(Some(&own), false), "Your account “Tagesgeld”");
        assert_eq!(recipient_description(Some(&other), false), "Your account “Bausparen” outside Kontofux");
        let contact = RecipientChoice { label: "Erika Mustermann".into(), ..choice(RecipientSource::Contact(1), None) };
        assert_eq!(recipient_description(Some(&contact), false), "In your address book: Erika Mustermann");
        assert_eq!(recipient_description(None, false), "");
        assert_eq!(recipient_description(None, true), "This is the account the money leaves from.");
    }

    #[test]
    fn the_senders_iban_is_recognised_however_typed() {
        let sender = vec![IBAN.to_owned(), "AT611904300234573201".to_owned()];
        assert!(is_sender_iban(&sender, "de02 1203 0000 0000 2020 51"));
        assert!(is_sender_iban(&sender, "AT61 1904 3002 3457 3201"));
        assert!(!is_sender_iban(&sender, "DE89370400440532013000"));
        assert!(!is_sender_iban(&sender, ""));
        assert!(!is_sender_iban(&[], IBAN));
    }
}
