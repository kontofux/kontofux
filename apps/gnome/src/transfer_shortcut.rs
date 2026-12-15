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
use kontofux_app::accounts::AccountFilter;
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

/// The account whose transactions the "+" button's menu sends from: the
/// one selected, if it sends transfers (`sends_transfers`). A group or all
/// accounts have none.
pub(crate) fn sender_of(filter: AccountFilter, sends_transfers: impl Fn(u64) -> bool) -> Option<u64> {
    match filter {
        AccountFilter::Account(id) if sends_transfers(id) => Some(id),
        AccountFilter::Account(_) | AccountFilter::All | AccountFilter::Group(_) => None,
    }
}

/// The transactions' "+" button: "Add Transaction", and while an account
/// that sends transfers is shown a split button whose menu adds "New
/// Transfer…" from it and "Transfer To".
pub(crate) struct AddButton {
    root: gtk::Box,
    plain: gtk::Button,
    split: adw::SplitButton,
    menu: gio::Menu,
    targets: TargetsSource,
    sender: Cell<Option<u64>>,
}

impl AddButton {
    pub(crate) fn new(on_add: impl Fn() + 'static, targets: TargetsSource) -> Rc<Self> {
        let add = gettext("Add Transaction");
        let plain = gtk::Button::builder().icon_name("list-add-symbolic").tooltip_text(&add).build();
        plain.add_css_class("flat");
        plain.update_property(&[gtk::accessible::Property::Label(&add)]);
        let menu = gio::Menu::new();
        let split = adw::SplitButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(&add)
            .dropdown_tooltip(gettext("More Ways to Add"))
            .menu_model(&menu)
            .visible(false)
            .build();
        split.add_css_class("flat");
        split.update_property(&[gtk::accessible::Property::Label(&add)]);
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.append(&plain);
        root.append(&split);

        let button = Rc::new(AddButton { root, plain, split, menu, targets, sender: Cell::new(None) });
        let on_add = Rc::new(on_add);
        let add = Rc::clone(&on_add);
        button.plain.connect_clicked(move |_| add());
        button.split.connect_clicked(move |_| on_add());
        let weak: Weak<Self> = Rc::downgrade(&button);
        if let Some(popover) = button.split.popover() {
            popover.connect_show(move |_| {
                if let Some(button) = weak.upgrade() {
                    button.fill_menu();
                }
            });
        }
        button
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Offers transfers from `sender` (see [`sender_of`]), or only "Add
    /// Transaction" with `None`.
    pub(crate) fn set_sender(&self, sender: Option<u64>) {
        if self.sender.replace(sender) == sender {
            return;
        }
        self.plain.set_visible(sender.is_none());
        self.split.set_visible(sender.is_some());
        self.fill_menu();
    }

    /// "New Transfer…" and "Transfer To" for the sender shown.
    fn fill_menu(&self) {
        self.menu.remove_all();
        let Some(from) = self.sender.get() else { return };
        let item = gio::MenuItem::new(Some(&gettext("New _Transfer…")), None);
        item.set_action_and_target_value(Some(&format!("win.{NEW_TRANSFER_FROM_ACTION}")), Some(&from.to_variant()));
        self.menu.append_item(&item);
        TransferToSlot::new(&self.menu).fill(from, &(self.targets)(from));
    }
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn only_a_single_account_that_sends_transfers_gets_the_split_button() {
        let sends = |id: u64| id == 1;
        assert_eq!(sender_of(AccountFilter::Account(1), sends), Some(1));
        assert_eq!(sender_of(AccountFilter::Account(2), sends), None);
        assert_eq!(sender_of(AccountFilter::Group(1), sends), None);
        assert_eq!(sender_of(AccountFilter::All, sends), None);
    }
}
