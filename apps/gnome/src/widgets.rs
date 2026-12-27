/* widgets.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Small widget helpers shared by the forms, dialogs and lists: error marks
// on rows, plain alerts with a "Close" button, boxed lists, list item
// factories, and keeping a dialog's state alive while it is open.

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

/// The response of a [`question_dialog`] that confirms.
pub(crate) const CONFIRM: &str = "confirm";

/// Asks `question` on `parent`; `on_confirm` runs if the user confirms.
pub(crate) fn ask(
    parent: &impl IsA<gtk::Widget>,
    question: &kontofux_app::message::Question,
    on_confirm: impl Fn() + 'static,
) {
    asking(question, on_confirm).present(Some(parent));
}

/// [`ask`]'s dialog, not yet shown.
fn asking(question: &kontofux_app::message::Question, on_confirm: impl Fn() + 'static) -> adw::AlertDialog {
    let dialog = question_dialog(question);
    dialog.connect_response(Some(CONFIRM), move |_, _| on_confirm());
    dialog
}

/// The alert that asks `question`, with the responses [`CONFIRM`] and, by
/// default, "cancel".
pub(crate) fn question_dialog(question: &kontofux_app::message::Question) -> adw::AlertDialog {
    let message = &question.message;
    let dialog = adw::AlertDialog::new(message.heading.as_deref(), Some(&message.body));
    dialog.set_heading_use_markup(false);
    dialog.set_body_use_markup(false);
    dialog.add_response("cancel", &question.cancel);
    dialog.add_response(CONFIRM, &question.confirm);
    let appearance =
        if question.destructive { adw::ResponseAppearance::Destructive } else { adw::ResponseAppearance::Suggested };
    dialog.set_response_appearance(CONFIRM, appearance);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog
}

/// Shows a plain alert with a "Close" button on `parent`.
pub(crate) fn alert(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str) {
    close_alert(heading, body).present(Some(parent));
}

/// Moves the keyboard focus to `to` if one of `fields` (or a part of one)
/// has it; whether it did. Call it before the fields are made insensitive:
/// GTK takes the focus from an insensitive widget without its focus
/// handlers running, so a text field's cursor goes on blinking without
/// the focus ("GtkText - did not receive a focus-out event"), and keyboard
/// and screen reader users are left nowhere. `to` should say what happens
/// meanwhile (the busy button) and stay sensitive.
pub(crate) fn move_focus_from(fields: &[&gtk::Widget], to: &impl IsA<gtk::Widget>) -> bool {
    let Some(focus) = to.as_ref().root().and_then(|root| root.focus()) else { return false };
    let inside = fields.iter().any(|field| &focus == *field || focus.is_ancestor(*field));
    inside && to.as_ref().grab_focus()
}

/// Gives the keyboard focus to `field` if `holder` (or nothing) has it: the
/// way back from [`move_focus_from`] once the field takes input again, as
/// long as the user didn't put the focus elsewhere meanwhile.
pub(crate) fn return_focus(holder: &impl IsA<gtk::Widget>, field: &impl IsA<gtk::Widget>) {
    let Some(root) = field.as_ref().root() else { return };
    if root.focus().is_none_or(|focus| &focus == holder.as_ref()) {
        field.as_ref().grab_focus();
    }
}

/// Shows the page `name` of `stack`, which is in `window`, and gives `field`,
/// its first field, the keyboard focus. A dialog open in the window keeps
/// the focus; `field` gets it once the dialogs are closed, if the page still
/// shows then.
pub(crate) fn show_page_with_focus(
    window: &impl IsA<adw::ApplicationWindow>,
    stack: &gtk::Stack,
    name: &'static str,
    field: &impl IsA<gtk::Widget>,
) {
    stack.set_visible_child_name(name);
    focus_below_dialogs(window.upcast_ref(), stack, name, field.upcast_ref());
}

/// The second half of [`show_page_with_focus`].
fn focus_below_dialogs(window: &adw::ApplicationWindow, stack: &gtk::Stack, name: &'static str, field: &gtk::Widget) {
    let Some(dialog) = window.visible_dialog() else {
        field.grab_focus();
        return;
    };
    let (window, stack, field) = (window.downgrade(), stack.downgrade(), field.downgrade());
    dialog.connect_closed(move |_| {
        // After libadwaita gave the focus back to what had it before the
        // dialog, which may be on a page that is hidden now.
        let (window, stack, field) = (window.clone(), stack.clone(), field.clone());
        glib::idle_add_local_once(move || {
            let (Some(window), Some(stack), Some(field)) = (window.upgrade(), stack.upgrade(), field.upgrade()) else {
                return;
            };
            if stack.visible_child_name().as_deref() == Some(name) {
                focus_below_dialogs(&window, &stack, name, &field);
            }
        });
    });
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

/// Gives `widget`, which is in no window yet, the tooltip `text`; for
/// widgets made many at a time (a list's rows). For a visible widget GTK
/// looks up at once what is under the pointer, which asks the X server
/// each time and takes longer than making the widget.
pub(crate) fn set_tooltip_of_new(widget: &impl IsA<gtk::Widget>, text: &str) {
    let widget = widget.as_ref();
    let visible = widget.get_visible();
    widget.set_visible(false);
    widget.set_tooltip_text(Some(text));
    widget.set_visible(visible);
}

/// Lets the text of `button` (one with a label) wrap between its words
/// where there is no room for it in one line (`wraps`), or keeps it in one.
pub(crate) fn set_button_wraps(button: &gtk::Button, wraps: bool) {
    if let Some(label) = button.child().and_downcast::<gtk::Label>() {
        label.set_wrap(wraps);
        label.set_justify(gtk::Justification::Center);
    }
}

/// A `GtkListBox` styled as a boxed list, without selection.
pub(crate) fn boxed_list() -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list
}

/// Removes every child of `container` (a `gtk::Box`; a `GtkListBox` has
/// `remove_all`).
pub(crate) fn remove_children(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

/// Keeps `state` (a dialog's view, holding its widgets and handlers)
/// alive until `dialog` closes, then drops it. The dialog holds it only
/// through this handler, so nothing keeps the two alive in a cycle.
pub(crate) fn keep_until_closed<T: 'static>(dialog: &impl IsA<adw::Dialog>, state: T) {
    let keep = RefCell::new(Some(state));
    dialog.as_ref().connect_closed(move |_| {
        keep.take();
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A password field and its button in a window that is never shown.
    fn form() -> (gtk::PasswordEntry, gtk::Button, gtk::Window) {
        let (field, button) = (gtk::PasswordEntry::new(), gtk::Button::with_label("Unlock"));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&field);
        content.append(&button);
        let window = gtk::Window::builder().child(&content).build();
        (field, button, window)
    }

    fn focus(window: &gtk::Window) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(window)
    }

    /// Nothing asked about happens on Escape, Enter or Cancel, e.g. no
    /// statement is deleted.
    #[test]
    fn what_is_asked_happens_only_if_the_user_confirms() {
        crate::display_test::with_gtk(|| {
            let confirmed = Rc::new(std::cell::Cell::new(0));
            let counted = Rc::clone(&confirmed);
            let question = kontofux_app::statements_view::delete_question("Statement 5/2026");
            let dialog = asking(&question, move || counted.set(counted.get() + 1));
            let unconfirmed = [dialog.default_response().unwrap(), dialog.close_response()];
            assert_eq!(unconfirmed, ["cancel", "cancel"]);
            let answer = |response: &'static str| {
                let detail = glib::Quark::from_str(response);
                dialog.emit_by_name_with_details::<()>("response", detail, &[&response]);
            };
            answer("cancel");
            assert_eq!(confirmed.get(), 0);
            answer(CONFIRM);
            assert_eq!(confirmed.get(), 1);
            assert_eq!(dialog.response_appearance(CONFIRM), adw::ResponseAppearance::Destructive);
        });
    }

    /// Made insensitive with the focus, a field would lose it without its
    /// focus handlers running; moved first, the button keeps it, and the
    /// field gets it back.
    #[test]
    fn a_waiting_field_hands_its_focus_to_the_button_and_gets_it_back() {
        crate::display_test::with_gtk(|| {
            let (field, button, window) = form();
            assert!(field.grab_focus());

            assert!(move_focus_from(&[field.upcast_ref()], &button));
            field.set_sensitive(false);
            assert_eq!(focus(&window), Some(button.clone().upcast()));

            field.set_sensitive(true);
            return_focus(&button, &field);
            assert!(focus(&window).is_some_and(|focus| focus.is_ancestor(&field)), "its text has it");
            window.destroy();
        });
    }

    /// The focus elsewhere stays where the user put it.
    #[test]
    fn focus_outside_the_fields_stays_where_it_is() {
        crate::display_test::with_gtk(|| {
            let (field, button, window) = form();
            let other = gtk::Button::with_label("Other");
            window.child().and_downcast::<gtk::Box>().unwrap().append(&other);
            assert!(other.grab_focus());

            assert!(!move_focus_from(&[field.upcast_ref()], &button));
            return_focus(&button, &field);

            assert_eq!(focus(&window), Some(other.upcast()));
            window.destroy();
        });
    }

    /// A window with an empty first page and a page with a password field, as
    /// the main window has; a menu button above them is its first widget.
    fn paged_window() -> (adw::ApplicationWindow, gtk::Stack, gtk::PasswordEntry, gtk::Button) {
        let (stack, field, button) = (gtk::Stack::new(), gtk::PasswordEntry::new(), gtk::Button::with_label("Menu"));
        stack.add_named(&gtk::Box::new(gtk::Orientation::Vertical, 0), Some("starting"));
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&gtk::Button::with_label("Before"));
        page.append(&field);
        stack.add_named(&page, Some("login"));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&button);
        content.append(&stack);
        let window = adw::ApplicationWindow::builder().content(&content).build();
        (window, stack, field, button)
    }

    fn has_focus(window: &adw::ApplicationWindow, field: &gtk::PasswordEntry) -> bool {
        gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| focus.is_ancestor(field))
    }

    /// Runs what is waiting in the main loop.
    fn run_pending() {
        let context = glib::MainContext::default();
        while context.iteration(false) {}
    }

    #[test]
    fn a_page_is_shown_with_the_focus_in_its_field() {
        crate::display_test::with_gtk(|| {
            let (window, stack, field, button) = paged_window();
            // What GTK does when the window opens before the page is decided.
            assert!(button.grab_focus());

            show_page_with_focus(&window, &stack, "login", &field);

            assert_eq!(stack.visible_child_name().as_deref(), Some("login"));
            assert!(has_focus(&window, &field));
            window.destroy();
        });
    }

    /// The page of a failed restore is shown behind the message about it,
    /// and "Start Over" is answered in a dialog opened from a button that
    /// is hidden afterwards.
    #[test]
    fn a_page_shown_behind_a_dialog_gets_the_focus_when_it_closes() {
        crate::display_test::with_gtk(|| {
            let (window, stack, field, button) = paged_window();
            assert!(button.grab_focus());
            let (first, second) = (close_alert("First", ""), close_alert("Second", ""));
            first.present(Some(&window));

            show_page_with_focus(&window, &stack, "login", &field);
            assert!(!has_focus(&window, &field), "the dialog keeps it");

            // Another dialog opened meanwhile keeps it as well.
            second.present(Some(&window));
            first.force_close();
            run_pending();
            assert!(!has_focus(&window, &field), "the second dialog keeps it");
            second.force_close();
            run_pending();
            assert!(has_focus(&window, &field));
            window.destroy();
        });
    }

    #[test]
    fn a_page_left_meanwhile_does_not_take_the_focus() {
        crate::display_test::with_gtk(|| {
            let (window, stack, field, button) = paged_window();
            assert!(button.grab_focus());
            let dialog = close_alert("Message", "");
            dialog.present(Some(&window));
            show_page_with_focus(&window, &stack, "login", &field);

            stack.set_visible_child_name("starting");
            dialog.force_close();
            run_pending();

            assert!(!has_focus(&window, &field));
            window.destroy();
        });
    }
}
