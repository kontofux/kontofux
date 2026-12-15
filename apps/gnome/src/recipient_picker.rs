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
// What the app fills in (a choice's name, BIC and purpose, a recognised
// IBAN's name and BIC, a looked-up BIC) is remembered while the row still
// holds it: the next choice replaces it and another IBAN removes it, while
// whatever the user typed stays (`RowText`).
//
// The list is built from the database each time the popover is about to
// open (before GTK sizes it) and dropped when it closes: at most about 1,100 rows, so no cache to keep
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

use crate::iban_rows::is_auto_filled;
use crate::iban_text;
use kontofux_app::iban_text::IbanText;

// ---------------------------------------------------------------------------
// What the picker shows
// ---------------------------------------------------------------------------

/// A row's texts. Plain text: names can come from bank data.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RowTexts {
    pub(crate) title: String,
    pub(crate) subtitle: IbanText,
}

/// What a row shows for `choice`. Whose account it is is said in words,
/// not only by the icon.
pub(crate) fn row_texts(choice: &RecipientChoice) -> RowTexts {
    let subtitle = match choice.source {
        // Translators: the subtitle of one of the user's accounts in the
        // recipient picker; {iban} is its IBAN.
        RecipientSource::Account(_) => IbanText::fill(&gettext("Your account · {iban}"), "{iban}", &choice.iban),
        RecipientSource::OtherAccount(_) => {
            // Translators: the subtitle of one of the user's accounts that
            // isn't in Kontofux (e.g. at another bank); {iban} is its IBAN.
            IbanText::fill(&gettext("Your account outside Kontofux · {iban}"), "{iban}", &choice.iban)
        }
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

/// The first of `choices` (in the order shown) that `search` finds: what
/// Enter in the search picks. Matched against the text the entry holds
/// when Enter is pressed, not the list as last filtered (the entry tells
/// of changes with a delay).
pub(crate) fn first_match<'a>(choices: &'a [RecipientChoice], search: &RecipientSearch) -> Option<&'a RecipientChoice> {
    choices.iter().find(|choice| choice.matches(search))
}

/// Heights in the list at the default font size: a row (two lines), a
/// section's heading, and the list's own padding.
const ROW_HEIGHT: usize = 38;
const HEADING_HEIGHT: usize = 24;
const LIST_PADDING: usize = 12;
/// The least height, in the same unit: room for [`empty_text`].
const MIN_HEIGHT: usize = 110;
/// The most height, in pixels: the popover has to fit next to its button.
const MAX_HEIGHT: i32 = 420;

/// The height of the part of the picker with the list, in pixels, for
/// sections of `rows` choices each, with text `text_scale` times its
/// default size. It stays the same while searching, so the popover neither
/// jumps nor moves while the user types; names that take a second line
/// scroll.
pub(crate) fn list_height(rows: &[usize], text_scale: f64) -> i32 {
    let content = rows.iter().fold(LIST_PADDING, |height, rows| {
        height.saturating_add(HEADING_HEIGHT).saturating_add(rows.saturating_mul(ROW_HEIGHT))
    });
    let height = content.max(MIN_HEIGHT) as f64 * text_scale;
    // In range once capped.
    height.ceil().min(f64::from(MAX_HEIGHT)) as i32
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

/// A row the app may fill in: its text, and what the app last filled in
/// (`None` if nothing since the user could have typed in it).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RowText<'a> {
    pub(crate) text: &'a str,
    pub(crate) filled: Option<&'a str>,
}

impl RowText<'_> {
    /// Whether the user typed what the row holds: it is neither empty nor
    /// what the app filled in.
    pub(crate) fn is_typed(&self) -> bool {
        !self.text.trim().is_empty() && !self.is_app_filled()
    }

    /// Whether the row still holds what the app filled in: it goes when
    /// the IBAN changes, and the next choice replaces it.
    pub(crate) fn is_app_filled(&self) -> bool {
        is_auto_filled(self.text, self.filled)
    }
}

/// What choosing a recipient puts into the form's rows.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FillPlan {
    /// Replaces the name (empty if the holder isn't known).
    pub(crate) name: String,
    /// Replaces the IBAN (plain).
    pub(crate) iban: String,
    /// Replaces the BIC (empty if not known: a bank lookup may fill it).
    pub(crate) bic: String,
    /// The purpose row's new text, empty to remove what the app filled in
    /// before; `None`: leave the row as it is.
    pub(crate) purpose: Option<String>,
    pub(crate) focus: FillFocus,
}

/// How choosing `choice` fills a form whose purpose row is `purpose`, and
/// may be changed only with `purpose_editable` (a standing order's change
/// may not allow it). The recipient is replaced as a whole. The choice's
/// default purpose replaces an empty purpose or one the app filled in (a
/// choice without one removes the latter); a purpose the user typed stays.
/// Amount, reference and dates are never touched.
pub(crate) fn fill_plan(purpose: RowText<'_>, purpose_editable: bool, choice: &RecipientChoice) -> FillPlan {
    let name = choice.holder.clone().unwrap_or_default();
    let focus = if name.is_empty() { FillFocus::Name } else { FillFocus::Amount };
    let replaces_purpose = purpose_editable && !purpose.is_typed();
    let new_purpose = choice.purpose.clone().unwrap_or_default();
    // Nothing to do for an empty row that stays empty.
    let purpose =
        (replaces_purpose && !(purpose.text.trim().is_empty() && new_purpose.is_empty())).then_some(new_purpose);
    FillPlan {
        name,
        iban: sepa::normalize_iban(&choice.iban),
        bic: choice.bic.clone().unwrap_or_default(),
        purpose,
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
/// name row `name` and the BIC row `bic`: only into rows the user didn't
/// type in, and only with a holder's name to fill in. A typed name never
/// leads to an IBAN.
pub(crate) fn recognized_fill(
    name: RowText<'_>,
    bic: RowText<'_>,
    known: Option<&RecipientChoice>,
) -> Option<RecognizedFill> {
    let known = known.filter(|_| !name.is_typed())?;
    let holder = known.holder.clone()?;
    let bic = known.bic.clone().filter(|_| !bic.is_typed());
    Some(RecognizedFill { name: holder, bic })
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
        picker.connect_choosing(on_pick);
        // Asked each time before the popover shows. Its `show` signal would
        // be too late: GTK has placed the popover by then, in the size of
        // the empty list, and corrects that only with some later event.
        let weak = Rc::downgrade(&picker);
        button.set_create_popup_func(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.fill(choices());
            }
        });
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
    /// The same choices in the order shown, unfiltered (see
    /// [`first_match`]).
    shown: RefCell<Vec<RecipientChoice>>,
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
        let scrolled = gtk::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk::PolicyType::Never).build();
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

        let shown = RefCell::new(Vec::new());
        let picker =
            Rc::new(Self { popover, search, list, sections, shown, filtered, filter, query, stack, empty, edit });
        picker.connect_signals();
        picker
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(move |entry| {
            if let Some(picker) = weak.upgrade() {
                picker.apply_search(&entry.text());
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

    /// Hands the choice activated to `on_pick` after closing the popover.
    fn connect_choosing(self: &Rc<Self>, on_pick: impl Fn(RecipientChoice) + 'static) {
        let weak = Rc::downgrade(self);
        self.popover.connect_show(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.search.grab_focus();
            }
        });
        let weak = Rc::downgrade(self);
        self.popover.connect_closed(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.clear();
            }
        });
        let weak = Rc::downgrade(self);
        let pick = Rc::new(move |choice: RecipientChoice| {
            if let Some(picker) = weak.upgrade() {
                picker.popover.popdown();
            }
            on_pick(choice);
        });
        let (weak, picked) = (Rc::downgrade(self), Rc::clone(&pick));
        self.list.connect_activate(move |_, position| {
            if let Some(choice) = weak.upgrade().and_then(|picker| picker.choice_at(position)) {
                picked(choice);
            }
        });
        // Enter picks the first match of the text typed now: the entry's
        // `search-changed` for the last keystrokes may still be pending.
        let weak = Rc::downgrade(self);
        self.search.connect_activate(move |entry| {
            let Some(picker) = weak.upgrade() else { return };
            let text = entry.text();
            picker.apply_search(&text);
            let choice = first_match(&picker.shown.borrow(), &RecipientSearch::new(&text)).cloned();
            if let Some(choice) = choice {
                pick(choice);
            }
        });
    }

    /// Filters the list by the search `text`.
    fn apply_search(&self, text: &str) {
        self.query.replace(RecipientSearch::new(text));
        self.filter.changed(gtk::FilterChange::Different);
    }

    /// Lists `choices` afresh, unfiltered, and gives the list its height.
    fn fill(&self, choices: Vec<RecipientChoice>) {
        self.search.set_text("");
        self.query.replace(RecipientSearch::default());
        let grouped = sections(choices);
        let rows: Vec<usize> = grouped.iter().map(Vec::len).collect();
        let text_scale = adw::LengthUnit::Sp.to_px(1.0, Some(&self.stack.settings()));
        self.stack.set_height_request(list_height(&rows, text_scale));
        self.shown.replace(grouped.iter().flatten().cloned().collect());
        let models: Vec<gio::ListModel> = grouped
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
    }

    /// Drops the list (it holds names and IBANs) once the popover closed.
    fn clear(&self) {
        self.sections.remove_all();
        self.shown.take();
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
        iban_text::set_label(&subtitle, &texts.subtitle);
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
        assert_eq!(own.subtitle.text, "Your account · DE02120300000000202051");
        assert_eq!(own.subtitle.spoken(), "Your account · DE02 1203 0000 0000 2020 51");
        let other = row_texts(&choice(RecipientSource::OtherAccount(1), None));
        assert_eq!(other.subtitle.text, "Your account outside Kontofux · DE02120300000000202051");
        let contact = RecipientChoice { note: Some("Vermieter".into()), ..choice(RecipientSource::Contact(1), None) };
        assert_eq!(row_texts(&contact).subtitle.text, "DE02120300000000202051 · Vermieter");
        let without_note = choice(RecipientSource::Contact(1), None);
        assert_eq!(row_texts(&without_note).subtitle, IbanText::detect("DE02120300000000202051"));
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
                    iban: "DE02120300000000202051".into(),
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
                    iban: "DE02120300000000202051".into(),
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
                    iban: "DE02120300000000202051".into(),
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
                    iban: "DE02120300000000202051".into(),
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
                    iban: "DE02120300000000202051".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: None,
                    focus: FillFocus::Name,
                },
            ),
        ] {
            let purpose = RowText { text: purpose_text, filled: None };
            assert_eq!(fill_plan(purpose, true, choice), expected, "{purpose_text:?} {choice:?}");
        }
    }

    fn contact(id: u64, purpose: Option<&str>) -> RecipientChoice {
        RecipientChoice { purpose: purpose.map(str::to_owned), ..choice(RecipientSource::Contact(id), Some("Erika")) }
    }

    #[test]
    fn the_next_choice_replaces_the_purpose_the_app_filled_in() {
        const A: &str = "Kundennr. 4711 / Miete Whg. 3";
        let b = contact(2, Some("Mitgliedsbeitrag"));
        let without = contact(3, None);
        let filled_a = RowText { text: A, filled: Some(A) };

        for (name, purpose, editable, chosen, expected) in [
            ("A's purpose, then B: B's", filled_a, true, &b, Some("Mitgliedsbeitrag")),
            ("A's purpose, then one without: removed", filled_a, true, &without, Some("")),
            ("typed: stays", RowText { text: "Rechnung 12", filled: None }, true, &b, None),
            ("A's, edited by the user: stays", RowText { text: "Kundennr. 4712", filled: Some(A) }, true, &b, None),
            ("empty: B's", RowText::default(), true, &b, Some("Mitgliedsbeitrag")),
            ("empty and none to fill: untouched", RowText::default(), true, &without, None),
            ("can't be changed: untouched", RowText::default(), false, &b, None),
            ("can't be changed, A's: untouched", filled_a, false, &without, None),
        ] {
            let plan = fill_plan(purpose, editable, chosen);
            assert_eq!(plan.purpose.as_deref(), expected, "{name}");
        }
    }

    /// The name, BIC and purpose the app filled in go when the IBAN
    /// changes; what the user typed stays.
    #[test]
    fn another_iban_removes_exactly_what_the_app_filled_in() {
        for (row, goes) in [
            (RowText { text: "Erika Mustermann", filled: Some("Erika Mustermann") }, true),
            (RowText { text: " Erika Mustermann ", filled: Some("Erika Mustermann") }, true),
            (RowText { text: "Erika Musterfrau", filled: Some("Erika Mustermann") }, false),
            (RowText { text: "Max Mustermann", filled: None }, false),
            (RowText::default(), false),
        ] {
            assert_eq!(row.is_app_filled(), goes, "{row:?}");
            assert_eq!(row.is_typed(), !goes && !row.text.trim().is_empty(), "{row:?}");
        }
    }

    #[test]
    fn enter_picks_the_first_match_of_the_text_typed() {
        let named = |source: RecipientSource, label: &str, iban: &str| RecipientChoice {
            label: label.into(),
            iban: iban.into(),
            ..choice(source, None)
        };
        let shown = [
            named(RecipientSource::Account(1), "Giro", "DE89370400440532013000"),
            named(RecipientSource::Account(2), "Tagesgeld", IBAN),
            named(RecipientSource::Contact(3), "Lisa Schmidt", "DE53123456780000004300"),
            named(RecipientSource::Contact(4), "Lisa Weber", "DE26123456780000004301"),
        ];
        let picked = |text: &str| first_match(&shown, &RecipientSearch::new(text)).map(|choice| choice.source);

        for (text, expected) in [
            ("", Some(RecipientSource::Account(1))),
            ("lisa", Some(RecipientSource::Contact(3))),
            ("lisa w", Some(RecipientSource::Contact(4))),
            ("de26 1234 5678", Some(RecipientSource::Contact(4))),
            ("tages", Some(RecipientSource::Account(2))),
            ("nobody", None),
        ] {
            assert_eq!(picked(text), expected, "{text:?}");
        }
    }

    #[test]
    fn a_typed_known_iban_fills_only_empty_rows() {
        let known = choice(RecipientSource::Account(1), Some("Erika Mustermann"));
        let filled = |name: &str, bic: &str, known: Option<&RecipientChoice>| {
            recognized_fill(RowText { text: name, filled: None }, RowText { text: bic, filled: None }, known)
        };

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
        // What the app filled in for an earlier recipient is replaced.
        let earlier = RowText { text: "Max Mustermann", filled: Some("Max Mustermann") };
        let looked_up = RowText { text: "COBADEFFXXX", filled: Some("COBADEFFXXX") };
        assert_eq!(
            recognized_fill(earlier, looked_up, Some(&known)),
            Some(RecognizedFill { name: "Erika Mustermann".into(), bic: Some("BYLADEM1001".into()) })
        );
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

    #[test]
    fn the_list_is_as_high_as_its_choices_up_to_a_limit() {
        let cases: [(&str, &[usize], f64, i32); 8] = [
            ("nothing to choose", &[], 1.0, 110),
            ("one account: room for the empty text of a search", &[1], 1.0, 110),
            ("a few accounts", &[3], 1.0, 150),
            ("accounts and contacts", &[3, 4], 1.0, 326),
            ("too many for the popover", &[3, 20], 1.0, 420),
            ("the largest address book", &[100, 1_000], 1.0, 420),
            ("larger text", &[3], 1.5, 225),
            ("much larger text", &[3, 4], 2.0, 420),
        ];
        for (name, rows, text_scale, height) in cases {
            assert_eq!(list_height(rows, text_scale), height, "{name}");
        }
        assert_eq!(list_height(&[usize::MAX, usize::MAX], 1.0), 420);
    }

    #[test]
    fn the_popover_has_its_height_before_it_is_shown_and_keeps_it_while_searching() {
        crate::display_test::with_gtk(|| {
            let height = |widget: &gtk::Widget| widget.measure(gtk::Orientation::Vertical, 360).1;
            let choices = || {
                let accounts = (0..3).map(|id| choice(RecipientSource::Account(id), None));
                accounts.chain((0..4).map(|id| choice(RecipientSource::Contact(id), None))).collect::<Vec<_>>()
            };
            let picker = Picker::new();
            picker.fill(choices());
            let filled = height(picker.popover.child().unwrap().upcast_ref());
            let shown = height(picker.stack.upcast_ref());
            let content = height(picker.list.upcast_ref());
            // The constants fit the theme: no row is cut off, no gap below.
            assert!((shown - content).abs() <= content / 10, "{shown} for {content}");

            for text in ["tages", "nobody has this name", ""] {
                picker.apply_search(text);
                assert_eq!(height(picker.popover.child().unwrap().upcast_ref()), filled, "{text:?}");
            }
            // Opened again after it closed.
            picker.clear();
            picker.fill(choices());
            assert_eq!(height(picker.popover.child().unwrap().upcast_ref()), filled);
        });
    }
}
