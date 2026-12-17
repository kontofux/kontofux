/* shortcuts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The keyboard shortcuts: their accelerators, and the "Keyboard Shortcuts"
// dialog. libadwaita 1.8 brings `AdwShortcutsDialog` (from
// `shortcuts-dialog.ui`) and its `app.shortcuts` action; Kontofux supports
// libadwaita 1.7 too (Debian 13), where the same list is shown in a plain
// dialog. A test keeps `shortcuts-dialog.ui` and `shortcut_list` the same.

use adw::prelude::*;
use gettextrs::{gettext, pgettext};

use crate::config::RESOURCE_BASE_PATH;
use crate::plain_text;

/// The accelerators of the app's and windows' actions.
pub(crate) const ACCELERATORS: &[(&str, &[&str])] = &[
    ("app.shortcuts", &["<Control>question"]),
    ("app.preferences", &["<Control>comma"]),
    ("app.quit", &["<Control>q"]),
    ("window.close", &["<Control>w"]),
    ("win.synchronize", &["<Control>r", "F5"]),
    ("win.import-statements", &["<Control>i"]),
    ("win.new-transfer", &["<Control>t"]),
    ("win.find", &["<Control>f"]),
    ("win.lock", &["<Control>l"]),
    ("win.previous-period", &["<Alt>Left"]),
    ("win.next-period", &["<Alt>Right"]),
];

/// How a shortcut is triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// The accelerators of an action (see [`ACCELERATORS`]).
    Action(&'static str),
    /// Fixed keys, not an action's.
    Keys(&'static str),
}

/// Every shortcut, in the order `shortcuts-dialog.ui` lists them.
fn shortcut_list() -> Vec<(String, Trigger)> {
    vec![
        (pgettext("shortcut window", "Show Shortcuts"), Trigger::Action("app.shortcuts")),
        (pgettext("shortcut window", "Preferences"), Trigger::Action("app.preferences")),
        (pgettext("shortcut window", "Synchronize All Accounts"), Trigger::Action("win.synchronize")),
        (pgettext("shortcut window", "Import Transactions from File"), Trigger::Action("win.import-statements")),
        (pgettext("shortcut window", "New Transfer"), Trigger::Action("win.new-transfer")),
        (pgettext("shortcut window", "Find Transactions"), Trigger::Action("win.find")),
        (pgettext("shortcut window", "Select Transaction"), Trigger::Keys("<Control>space")),
        (pgettext("shortcut window", "Extend Selection"), Trigger::Keys("<Shift>Up <Shift>Down")),
        (pgettext("shortcut window", "Select All Transactions"), Trigger::Keys("<Control>a")),
        (pgettext("shortcut window", "Mark Reviewed or Unreviewed"), Trigger::Keys("<Control>m")),
        (pgettext("shortcut window", "Delete Transactions"), Trigger::Keys("Delete")),
        (pgettext("shortcut window", "Leave Selection Mode"), Trigger::Keys("Escape")),
        (pgettext("shortcut window", "Move Account or Group"), Trigger::Keys("<Alt>Up <Alt>Down")),
        (pgettext("shortcut window", "Lock"), Trigger::Action("win.lock")),
        (pgettext("shortcut window", "Previous Report Period"), Trigger::Action("win.previous-period")),
        (pgettext("shortcut window", "Next Report Period"), Trigger::Action("win.next-period")),
        (pgettext("shortcut window", "Open Context Menu"), Trigger::Keys("Menu <Shift>F10")),
        (pgettext("shortcut window", "Close Window"), Trigger::Action("window.close")),
        (pgettext("shortcut window", "Quit"), Trigger::Action("app.quit")),
    ]
}

/// Whether the running libadwaita has `AdwShortcutsDialog` (1.8).
fn has_shortcuts_dialog() -> bool {
    (adw::major_version(), adw::minor_version()) >= (1, 8)
}

/// Shows the keyboard shortcuts on `parent` (or as a window of its own).
pub(crate) fn present(app: &impl IsA<gtk::Application>, parent: Option<&gtk::Window>) {
    if has_shortcuts_dialog() {
        let builder = gtk::Builder::from_resource(&format!("{RESOURCE_BASE_PATH}/shortcuts-dialog.ui"));
        if let Some(dialog) = builder.object::<adw::Dialog>("shortcuts_dialog") {
            dialog.present(parent);
            return;
        }
        log::error!("The keyboard shortcuts dialog is missing from the resources");
    }
    fallback_dialog(app.upcast_ref()).present(parent);
}

/// The shortcuts as a list of rows, for libadwaita 1.7.
fn fallback_dialog(app: &gtk::Application) -> adw::Dialog {
    let group = adw::PreferencesGroup::new();
    for (title, trigger) in shortcut_list() {
        let keys = match trigger {
            Trigger::Action(action) => app.accels_for_action(action).join(" "),
            Trigger::Keys(keys) => keys.to_owned(),
        };
        let row = plain_text::action_row(&title, "");
        let label = gtk::ShortcutLabel::new(&keys);
        label.set_valign(gtk::Align::Center);
        row.add_suffix(&label);
        group.add(&row);
    }
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::new();
    dialog.set_title(&gettext("Keyboard Shortcuts"));
    dialog.set_content_width(480);
    dialog.set_content_height(560);
    dialog.set_child(Some(&toolbar));
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALOG_UI: &str = include_str!("../resources/shortcuts-dialog.ui");

    #[test]
    fn the_dialog_and_the_fallback_list_the_same_shortcuts() {
        let list = shortcut_list();
        assert_eq!(DIALOG_UI.matches("<object class=\"AdwShortcutsItem\">").count(), list.len());
        let mut position = 0;
        for (title, trigger) in &list {
            // Same order, same title and trigger.
            let title_at = DIALOG_UI[position..]
                .find(&format!(">{title}</property>"))
                .unwrap_or_else(|| panic!("{title} is missing or out of order"));
            position += title_at;
            let next_item = DIALOG_UI[position..].find("</object>").unwrap() + position;
            let item = &DIALOG_UI[position..next_item];
            let expected = match trigger {
                Trigger::Action(action) => format!("<property name=\"action-name\">{action}</property>"),
                Trigger::Keys(keys) => {
                    format!(
                        "<property name=\"accelerator\">{}</property>",
                        keys.replace('<', "&lt;").replace('>', "&gt;")
                    )
                }
            };
            assert!(item.contains(&expected), "{title}: {item}");
        }
    }

    #[test]
    fn every_listed_action_has_an_accelerator_and_every_accelerator_is_listed() {
        let list = shortcut_list();
        for (title, trigger) in &list {
            if let Trigger::Action(action) = trigger {
                assert!(ACCELERATORS.iter().any(|(name, _)| name == action), "{title}");
            }
        }
        for (action, keys) in ACCELERATORS {
            assert!(!keys.is_empty());
            assert!(list.iter().any(|(_, trigger)| *trigger == Trigger::Action(action)), "{action}");
        }
    }

    #[test]
    fn no_accelerator_is_used_twice() {
        let mut seen = Vec::new();
        for (_, keys) in ACCELERATORS {
            for key in *keys {
                assert!(!seen.contains(key), "{key} twice");
                seen.push(*key);
            }
        }
    }
}
