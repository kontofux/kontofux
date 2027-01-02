/* transfer_shortcut.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Transfer To": a submenu that opens New Transfer from an account to one
// of the user's own accounts, filled in. It is in a linked account's
// context menu and, while the transactions of one such account are shown,
// in the menu of the transactions' "+" button, which then becomes a split
// button (its main part stays "Add Transaction").
//
// Which accounts it offers is `kontofux_core::recipients::transfer_targets`
// (a savings account with a reference account: only that one). The
// submenu is filled anew each time its menu opens, so it always shows the
// accounts, links and reference accounts as they are then. Its items
// activate the window action `win.transfer-to` with the sender and the
// recipient as target ([`target`]).

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_app::add_button::AddOptions;
use kontofux_core::recipients::{RecipientChoice, RecipientSource};

/// The window action that opens New Transfer from an account to a
/// recipient the transfer form offers (the shortcut offers only the
/// user's own accounts); its target is [`target`].
pub(crate) const TRANSFER_TO_ACTION: &str = "transfer-to";
/// The window action that opens New Transfer from an account, given by
/// its id (`u64`).
pub(crate) const NEW_TRANSFER_FROM_ACTION: &str = "new-transfer-from";

/// The recipients offered from an account, by its id (see
/// `kontofux_core::recipients::transfer_targets`).
pub(crate) type TargetsSource = Rc<dyn Fn(u64) -> Vec<RecipientChoice>>;

/// The type of [`target`]: sender id, recipient kind, recipient id.
pub(crate) fn target_type() -> glib::VariantType {
    <(u64, String, u64)>::static_variant_type().into_owned()
}

/// The target of `win.transfer-to` for a transfer from the account `from`
/// to `to`.
pub(crate) fn target(from: u64, to: RecipientSource) -> glib::Variant {
    let (kind, id) = match to {
        RecipientSource::Account(id) => ("account", id),
        RecipientSource::OtherAccount(id) => ("other", id),
        RecipientSource::Contact(id) => ("contact", id),
    };
    (from, kind, id).to_variant()
}

/// The sender and recipient of a [`target`]; `None` for anything else.
pub(crate) fn parse_target(target: &glib::Variant) -> Option<(u64, RecipientSource)> {
    let (from, kind, id) = target.get::<(u64, String, u64)>()?;
    let to = match kind.as_str() {
        "account" => RecipientSource::Account(id),
        "other" => RecipientSource::OtherAccount(id),
        "contact" => RecipientSource::Contact(id),
        _ => return None,
    };
    Some((from, to))
}

/// The menu labels of `choices`: their names, with an IBAN's last four
/// characters where two have the same name; underscores are no mnemonics.
pub(crate) fn menu_labels(choices: &[RecipientChoice]) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for choice in choices {
        *counts.entry(choice.label.as_str()).or_default() += 1;
    }
    choices
        .iter()
        .map(|choice| {
            let label = if counts[choice.label.as_str()] > 1 {
                let iban = &choice.iban;
                let last = iban.get(iban.len().saturating_sub(4)..).unwrap_or(iban);
                format!("{} · …{last}", choice.label)
            } else {
                choice.label.clone()
            };
            label.replace('_', "__")
        })
        .collect()
}

/// The "Transfer To" submenu for a transfer from `from` to `choices`;
/// `None` without any.
fn submenu(from: u64, choices: &[RecipientChoice]) -> Option<gio::Menu> {
    if choices.is_empty() {
        return None;
    }
    let menu = gio::Menu::new();
    for (label, choice) in menu_labels(choices).iter().zip(choices) {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(
            Some(&format!("win.{TRANSFER_TO_ACTION}")),
            Some(&target(from, choice.source)),
        );
        menu.append_item(&item);
    }
    Some(menu)
}

/// The place of the "Transfer To" submenu in a menu: where the next item
/// appended at [`TransferToSlot::new`] would go. Nothing else may insert
/// or remove items before it later.
pub(crate) struct TransferToSlot {
    menu: gio::Menu,
    position: i32,
    shown: Cell<bool>,
}

impl TransferToSlot {
    pub(crate) fn new(menu: &gio::Menu) -> Self {
        TransferToSlot { menu: menu.clone(), position: menu.n_items(), shown: Cell::new(false) }
    }

    /// Shows the submenu for a transfer from `from` to `choices` in place
    /// of the one shown, or none without any.
    pub(crate) fn fill(&self, from: u64, choices: &[RecipientChoice]) {
        if self.shown.replace(false) {
            self.menu.remove(self.position);
        }
        if let Some(submenu) = submenu(from, choices) {
            self.menu.insert_submenu(self.position, Some(&gettext("T_ransfer To")), &submenu);
            self.shown.set(true);
        }
    }
}

/// The transactions' "+" button: adds a transaction or starts a transfer,
/// with the other one in the menu of a split button, as [`AddOptions`] says
/// for the accounts shown. Its name says which, since its icon is the same.
pub(crate) struct AddButton {
    root: gtk::Box,
    plain: gtk::Button,
    split: adw::SplitButton,
    menu: gio::Menu,
    targets: TargetsSource,
    on_add: Box<dyn Fn()>,
    options: Cell<AddOptions>,
}

/// The action of the button's menu that adds a transaction.
const ADD_TRANSACTION_ACTION: &str = "transaction";

impl AddButton {
    pub(crate) fn new(on_add: impl Fn() + 'static, targets: TargetsSource) -> Rc<Self> {
        let plain = gtk::Button::builder().icon_name("list-add-symbolic").build();
        plain.add_css_class("flat");
        let menu = gio::Menu::new();
        let split = adw::SplitButton::builder()
            .icon_name("list-add-symbolic")
            .dropdown_tooltip(gettext("More Ways to Add"))
            .menu_model(&menu)
            .build();
        split.add_css_class("flat");
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.append(&plain);
        root.append(&split);

        let options = Cell::new(AddOptions::default());
        let button = Rc::new(AddButton { root, plain, split, menu, targets, on_add: Box::new(on_add), options });
        let weak: Weak<Self> = Rc::downgrade(&button);
        button.plain.connect_clicked(move |_| {
            if let Some(button) = weak.upgrade() {
                button.press();
            }
        });
        let weak: Weak<Self> = Rc::downgrade(&button);
        button.split.connect_clicked(move |_| {
            if let Some(button) = weak.upgrade() {
                button.press();
            }
        });
        let add = gio::SimpleAction::new(ADD_TRANSACTION_ACTION, None);
        let weak: Weak<Self> = Rc::downgrade(&button);
        add.connect_activate(move |_, _| {
            if let Some(button) = weak.upgrade() {
                (button.on_add)();
            }
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&add);
        button.root.insert_action_group("add", Some(&actions));
        let weak: Weak<Self> = Rc::downgrade(&button);
        if let Some(popover) = button.split.popover() {
            popover.connect_show(move |_| {
                if let Some(button) = weak.upgrade() {
                    button.fill_menu();
                }
            });
        }
        button.show_options();
        button
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Offers `options` from now on.
    pub(crate) fn set_options(&self, options: AddOptions) {
        if self.options.replace(options) != options {
            self.show_options();
        }
    }

    /// Does what the button is named after.
    fn press(&self) {
        match self.options.get() {
            AddOptions::Transaction | AddOptions::TransactionFirst { .. } => (self.on_add)(),
            AddOptions::TransferFirst { from, .. } => {
                let action = format!("win.{NEW_TRANSFER_FROM_ACTION}");
                if let Err(e) = self.root.activate_action(&action, Some(&from.to_variant())) {
                    log::error!("Could not open a new transfer: {e}");
                }
            }
        }
    }

    fn show_options(&self) {
        let options = self.options.get();
        let has_menu = options != AddOptions::Transaction;
        self.plain.set_visible(!has_menu);
        self.split.set_visible(has_menu);
        let label = options.label();
        for button in [self.plain.upcast_ref::<gtk::Widget>(), self.split.upcast_ref()] {
            button.set_tooltip_text(Some(&label));
            button.update_property(&[gtk::accessible::Property::Label(&label)]);
        }
        self.fill_menu();
    }

    /// What the button itself doesn't do.
    fn fill_menu(&self) {
        self.menu.remove_all();
        match self.options.get() {
            AddOptions::Transaction => {}
            AddOptions::TransactionFirst { from } => {
                let item = gio::MenuItem::new(Some(&gettext("New _Transfer…")), None);
                item.set_action_and_target_value(
                    Some(&format!("win.{NEW_TRANSFER_FROM_ACTION}")),
                    Some(&from.to_variant()),
                );
                self.menu.append_item(&item);
            }
            AddOptions::TransferFirst { from, transfer_to } => {
                if transfer_to {
                    TransferToSlot::new(&self.menu).fill(from, &(self.targets)(from));
                }
                self.menu.append(Some(&gettext("_Add Transaction…")), Some(&format!("add.{ADD_TRANSACTION_ACTION}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn choice(source: RecipientSource, label: &str, iban: &str) -> RecipientChoice {
        RecipientChoice {
            source,
            label: label.into(),
            holder: None,
            iban: iban.into(),
            bic: None,
            purpose: None,
            note: None,
        }
    }

    /// The (label, action, target) of each item of `menu`.
    fn items(menu: &gio::MenuModel) -> Vec<(String, Option<String>, Option<glib::Variant>)> {
        (0..menu.n_items())
            .map(|index| {
                let label = menu.item_attribute_value(index, "label", None).and_then(|v| v.get::<String>());
                let action = menu.item_attribute_value(index, "action", None).and_then(|v| v.get::<String>());
                (label.unwrap_or_default(), action, menu.item_attribute_value(index, "target", None))
            })
            .collect()
    }

    #[test]
    fn a_target_names_sender_and_recipient() {
        for to in [RecipientSource::Account(7), RecipientSource::OtherAccount(7), RecipientSource::Contact(7)] {
            let variant = target(3, to);
            assert!(variant.is_type(&target_type()));
            assert_eq!(parse_target(&variant), Some((3, to)));
        }
        assert_eq!(parse_target(&(3u64, "person", 7u64).to_variant()), None, "an unknown kind");
        assert_eq!(parse_target(&3u64.to_variant()), None, "another type");
    }

    #[test]
    fn labels_tell_equal_names_apart_by_the_ibans_end() {
        let choices = [
            choice(RecipientSource::Account(1), "Tagesgeld", "DE02120300000000202051"),
            choice(RecipientSource::Account(2), "Giro_Konto", "DE89370400440532013000"),
            choice(RecipientSource::OtherAccount(1), "Tagesgeld", "DE02500105170137075030"),
        ];

        assert_eq!(menu_labels(&choices), ["Tagesgeld · …2051", "Giro__Konto", "Tagesgeld · …5030"]);
    }

    #[test]
    fn the_slot_shows_the_submenu_in_place_and_only_with_recipients() {
        let menu = gio::Menu::new();
        menu.append(Some("New Transfer…"), Some("row.transfer"));
        let slot = TransferToSlot::new(&menu);
        menu.append(Some("Edit…"), Some("row.edit"));
        let giro = choice(RecipientSource::Account(1), "Giro", "DE89370400440532013000");
        let other = choice(RecipientSource::OtherAccount(4), "Bausparen", "DE02500105170137075030");

        slot.fill(9, &[giro.clone(), other]);
        let labels: Vec<String> = items(menu.upcast_ref()).into_iter().map(|(label, ..)| label).collect();
        assert_eq!(labels, ["New Transfer…", "T_ransfer To", "Edit…"]);
        let submenu = menu.item_link(1, "submenu").expect("a submenu");
        let expected = [
            ("Giro".to_owned(), Some("win.transfer-to".to_owned()), Some(target(9, RecipientSource::Account(1)))),
            (
                "Bausparen".to_owned(),
                Some("win.transfer-to".to_owned()),
                Some(target(9, RecipientSource::OtherAccount(4))),
            ),
        ];
        assert_eq!(items(&submenu), expected);

        slot.fill(9, &[giro]);
        assert_eq!(menu.n_items(), 3, "replaced, not added");
        assert_eq!(menu.item_link(1, "submenu").map(|submenu| submenu.n_items()), Some(1));

        slot.fill(9, &[]);
        let labels: Vec<String> = items(menu.upcast_ref()).into_iter().map(|(label, ..)| label).collect();
        assert_eq!(labels, ["New Transfer…", "Edit…"]);
        slot.fill(9, &[]);
        assert_eq!(menu.n_items(), 2);
    }

    /// The button's look and what it does, for each of its options.
    #[test]
    fn the_add_button_does_what_its_name_says_and_has_the_rest_in_its_menu() {
        crate::display_test::with_gtk(|| {
            let done: Rc<RefCell<Vec<String>>> = Rc::default();
            let log = Rc::clone(&done);
            let giro = choice(RecipientSource::Account(1), "Giro", "DE89370400440532013000");
            let button =
                AddButton::new(move || log.borrow_mut().push("add".into()), Rc::new(move |_| vec![giro.clone()]));
            let transfer = gio::SimpleAction::new(NEW_TRANSFER_FROM_ACTION, Some(&u64::static_variant_type()));
            let log = Rc::clone(&done);
            transfer.connect_activate(move |_, from| {
                log.borrow_mut().push(format!("transfer from {}", from.and_then(u64::from_variant).unwrap()));
            });
            let window = gio::SimpleActionGroup::new();
            window.add_action(&transfer);
            let parent = gtk::Box::new(gtk::Orientation::Vertical, 0);
            parent.insert_action_group("win", Some(&window));
            parent.append(button.widget());

            let from = 7;
            let cases = [
                (AddOptions::Transaction, "Add Transaction", "add", vec![]),
                (AddOptions::TransactionFirst { from }, "Add Transaction", "add", vec!["New _Transfer…"]),
                (
                    AddOptions::TransferFirst { from, transfer_to: true },
                    "New Transfer",
                    "transfer from 7",
                    vec!["T_ransfer To", "_Add Transaction…"],
                ),
                (
                    AddOptions::TransferFirst { from, transfer_to: false },
                    "New Transfer",
                    "transfer from 7",
                    vec!["_Add Transaction…"],
                ),
            ];
            for (options, name, pressed, menu) in cases {
                button.set_options(options);
                assert_eq!(button.plain.is_visible(), menu.is_empty(), "{options:?}");
                assert_eq!(button.split.is_visible(), !menu.is_empty(), "{options:?}");
                assert_eq!(button.plain.tooltip_text().as_deref(), Some(name));
                assert_eq!(button.split.tooltip_text().as_deref(), Some(name));
                let labels: Vec<String> =
                    items(button.menu.upcast_ref()).into_iter().map(|(label, ..)| label).collect();
                assert_eq!(labels, menu, "{options:?}");
                if menu.is_empty() {
                    button.plain.emit_clicked();
                } else {
                    button.split.emit_by_name::<()>("clicked", &[]);
                }
                assert_eq!(done.take(), [pressed], "{options:?}");
            }

            button.widget().activate_action("add.transaction", None).expect("the menu's action");
            assert_eq!(done.take(), ["add"]);
        });
    }
}
