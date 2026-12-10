/* widgets.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Small widget helpers shared by the forms, dialogs and lists: error marks
// on rows, plain alerts with a "Close" button and list item factories.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;

/// Marks a row as invalid (or not), visibly and for assistive technology.
pub(crate) fn mark_invalid(row: &impl IsA<gtk::Widget>, invalid: bool) {
    if invalid {
        row.add_css_class("error");
    } else {
        row.remove_css_class("error");
    }
    let state = if invalid { gtk::AccessibleInvalidState::True } else { gtk::AccessibleInvalidState::False };
    row.upcast_ref::<gtk::Widget>().update_state(&[gtk::accessible::State::Invalid(state)]);
}

/// Whether `row` is marked as invalid (see [`mark_invalid`]).
pub(crate) fn is_marked_invalid(row: &impl IsA<gtk::Widget>) -> bool {
    row.has_css_class("error")
}

/// An alert with plain-text `heading` and `body` and a default "Close"
/// button, not yet shown.
pub(crate) fn close_alert(heading: &str, body: &str) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.set_heading_use_markup(false);
    dialog.set_body_use_markup(false);
    dialog.add_response("close", &gettext("_Close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog
}

/// Shows a plain alert with a "Close" button on `parent`.
pub(crate) fn alert(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str) {
    close_alert(heading, body).present(Some(parent));
}

/// Takes the keyboard focus away from `widget` or the descendant holding
/// it, before `widget` is removed from its window.
///
/// Removing the focused widget makes GTK move the focus later, on its own,
/// starting from the removed widget; if the widget is freed before that
/// (the caller dropped its last reference), GTK works on a freed widget
/// (`gtk_widget_is_ancestor: assertion 'GTK_IS_WIDGET (widget)' failed`)
/// and the window ends up without focus. Unsetting the focus first avoids
/// both; the caller then focuses what replaces `widget`.
pub(crate) fn release_focus_within(widget: &impl IsA<gtk::Widget>) {
    let widget = widget.as_ref();
    let Some(root) = widget.root() else { return };
    if root.focus().is_some_and(|focus| &focus == widget || focus.is_ancestor(widget)) {
        root.set_focus(None::<&gtk::Widget>);
    }
}

/// The text of a `GtkStringList` item, for searching a combo row.
pub(crate) fn string_expression() -> gtk::PropertyExpression {
    gtk::PropertyExpression::new(gtk::StringObject::static_type(), None::<&gtk::Expression>, "string")
}

/// A list item factory that builds `W` (the item's widgets) once per list
/// item, with `build`, and binds it to each item the list shows, with
/// `bind`: scrolling recycles the widgets instead of building new ones.
pub(crate) fn list_item_factory<W: 'static>(
    build: impl Fn(&gtk::ListItem) -> (W, gtk::Widget) + 'static,
    bind: impl Fn(&W, &gtk::ListItem) + 'static,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let widgets: Rc<RefCell<HashMap<gtk::ListItem, Rc<W>>>> = Rc::default();
    let map = Rc::clone(&widgets);
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let (built, child) = build(item);
        item.set_child(Some(&child));
        map.borrow_mut().insert(item.clone(), Rc::new(built));
    });
    let map = Rc::clone(&widgets);
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let built = map.borrow().get(item).cloned();
        if let Some(built) = built {
            bind(&built, item);
        }
    });
    factory.connect_teardown(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            widgets.borrow_mut().remove(item);
        }
    });
    factory
}

/// Calls `f` with the item a list item shows, if it is a
/// `glib::BoxedAnyObject` of `T`.
pub(crate) fn with_item<T: 'static>(item: &gtk::ListItem, f: impl FnOnce(&T)) {
    if let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() {
        if let Ok(bound) = boxed.try_borrow::<T>() {
            f(&bound);
        }
    }
}
