/* context_menu.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Context menus that don't depend on a right-click: every row with a menu
// shows a visible menu button, and the same menu opens on a secondary
// click, a long press (touch), the Menu key and Shift+F10.

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::widgets::set_tooltip_of_new;

/// Makes `menu` reachable on `widget` (see the module documentation).
/// Returns the visible menu button, for the caller to place on the widget
/// (e.g. as a row suffix); `label` names it for screen readers and its
/// tooltip. The menu's actions resolve from the button's place in the
/// widget tree, so an action group inserted on `widget` works.
///
/// The popover is created the first time the menu opens: long lists (the
/// categories, the transactions) don't build a popover per row.
pub(crate) fn attach(widget: &impl IsA<gtk::Widget>, menu: &gio::MenuModel, label: &str) -> gtk::MenuButton {
    let button = gtk::MenuButton::builder().icon_name("view-more-symbolic").valign(gtk::Align::Center).build();
    set_tooltip_of_new(&button, label);
    let menu = menu.clone();
    button.set_create_popup_func(move |button| {
        if button.menu_model().is_none() {
            button.set_menu_model(Some(&menu));
        }
    });
    button.add_css_class("flat");
    button.update_property(&[gtk::accessible::Property::Label(label)]);

    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_SECONDARY);
    let weak = button.downgrade();
    click.connect_pressed(move |gesture, _, _, _| {
        if let Some(button) = weak.upgrade() {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            button.popup();
        }
    });
    widget.add_controller(click);

    let long_press = gtk::GestureLongPress::new();
    long_press.set_touch_only(true);
    let weak = button.downgrade();
    long_press.connect_pressed(move |gesture, _, _| {
        if let Some(button) = weak.upgrade() {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            button.popup();
        }
    });
    widget.add_controller(long_press);

    let shortcuts = gtk::ShortcutController::new();
    let weak = button.downgrade();
    let open = gtk::CallbackAction::new(move |_, _| match weak.upgrade() {
        Some(button) => {
            button.popup();
            glib::Propagation::Stop
        }
        None => glib::Propagation::Proceed,
    });
    let trigger = gtk::ShortcutTrigger::parse_string("Menu|<Shift>F10");
    shortcuts.add_shortcut(gtk::Shortcut::new(trigger, Some(open)));
    widget.add_controller(shortcuts);

    button
}
