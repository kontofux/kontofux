/* widgets.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Small widget helpers shared by the forms and dialogs: error marks on rows
// and plain alerts with a "Close" button.

use adw::prelude::*;
use gettextrs::gettext;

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
