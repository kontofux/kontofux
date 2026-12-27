/* unfocus.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// A click on an empty area ends typing: the text field with the keyboard
// focus loses it, with its frame and blinking cursor. GTK leaves the focus
// where it is then. One handler on the window does it for every page and
// dialog in it (libadwaita's dialogs are part of the window they are shown
// in).
//
// Only where a click does nothing else: it never takes the place of what a
// button, a row, a link, a text or a scrollbar does with it. The field hears
// of it as of any other loss of the focus, so what it does then (write out an
// amount or a date) stays the same.
//
// The focus goes to the page or dialog the field is in, not to nothing: keys
// like Escape go to what has the focus and up from there, and Tab goes on in
// the same page or dialog.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;

/// Makes clicks on empty areas of `window` and of the dialogs in it take the
/// focus out of a text field.
pub(crate) fn install(window: &impl IsA<gtk::Window>) {
    // The primary button only. Not in the capture phase: whatever is clicked
    // gets the click first, and one it claims doesn't come here.
    let click = gtk::GestureClick::new();
    let pressed_empty = Rc::new(Cell::new(false));
    let pressed = Rc::clone(&pressed_empty);
    click.connect_pressed(move |click, _, x, y| {
        let Some(window) = click.widget().and_downcast::<gtk::Window>() else { return };
        // A menu or another popover has a surface of its own: what is at that
        // point in the window is behind it.
        let in_window = click.current_event().is_some_and(|event| event.surface() == window.surface());
        let clicked = window.pick(x, y, gtk::PickFlags::DEFAULT);
        pressed.set(in_window && clicked.is_none_or(|clicked| is_empty_area(&clicked)));
    });
    // Once the button is up: a press that turns into scrolling or dragging
    // never gets here.
    click.connect_released(move |click, _, _, _| {
        let window = click.widget().and_downcast::<gtk::Window>();
        if let Some(window) = window.filter(|_| pressed_empty.take()) {
            leave_text_field(&window);
        }
    });
    window.as_ref().add_controller(click);
}

/// Whether a click on `widget`, the innermost one at that point, does
/// nothing: neither it nor anything it is part of takes clicks.
fn is_empty_area(widget: &gtk::Widget) -> bool {
    std::iter::successors(Some(widget.clone()), gtk::Widget::parent)
        .take_while(|widget| !widget.is::<gtk::Window>() && !widget.is::<adw::Dialog>())
        .all(|widget| !takes_clicks(&widget))
}

/// Whether `widget` does something with a click on it or its parts. What
/// does can have the keyboard focus, too, with few exceptions.
fn takes_clicks(widget: &gtk::Widget) -> bool {
    if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
        // One that does nothing takes the focus itself (or can't).
        return row.is_activatable() || row.is::<gtk::Editable>();
    }
    // Containers that have the focus only for the keyboard: to scroll or
    // resize them, or for the rows in them, which are asked themselves.
    if widget.is::<gtk::ScrolledWindow>()
        || widget.is::<gtk::Paned>()
        || widget.is::<gtk::ListBox>()
        || widget.is::<gtk::ListBase>()
        || widget.is::<adw::NavigationPage>()
    {
        return false;
    }
    widget.is_focusable()
        || widget.is::<gtk::Editable>()
        || widget.is::<gtk::Range>()
        || widget.is::<gtk::Scrollbar>()
        || widget.is::<gtk::Button>()
        || widget.is::<gtk::MenuButton>()
        || widget.is::<gtk::DropDown>()
        || widget.is::<gtk::Popover>()
}

/// Takes the focus out of the text field in `window` that has it, if one
/// does, and gives it to the page or dialog the field is in; to the window
/// itself if there is none.
fn leave_text_field(window: &gtk::Window) {
    let Some(field) = gtk::prelude::GtkWindowExt::focus(window) else { return };
    if !field.is::<gtk::Text>() && !field.is::<gtk::TextView>() {
        return;
    }
    let holder = std::iter::successors(field.parent(), gtk::Widget::parent)
        .find(|widget| widget.is::<adw::NavigationPage>() || widget.is::<adw::Dialog>());
    gtk::prelude::RootExt::set_focus(window, holder.as_ref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::glib;

    /// `widget` and everything in it.
    fn with_parts(widget: &gtk::Widget) -> Vec<gtk::Widget> {
        let children = std::iter::successors(widget.first_child(), gtk::Widget::next_sibling);
        std::iter::once(widget.clone()).chain(children.flat_map(|child| with_parts(&child))).collect()
    }

    /// A dialog's page as the forms have it, around `content`.
    fn form(content: &impl IsA<gtk::Widget>) -> (adw::ToolbarView, adw::HeaderBar) {
        let clamp = adw::Clamp::builder().child(content).build();
        let header = adw::HeaderBar::new();
        let view = adw::ToolbarView::builder().content(&gtk::ScrolledWindow::builder().child(&clamp).build()).build();
        view.add_top_bar(&header);
        (view, header)
    }

    fn focus(window: &impl IsA<gtk::Window>) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(window)
    }

    fn run_pending() {
        let context = glib::MainContext::default();
        while context.iteration(false) {}
    }

    #[test]
    fn empty_areas_are_the_ones_where_a_click_does_nothing() {
        crate::display_test::with_gtk(|| {
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let text = gtk::Label::new(Some("What this is about"));
            content.append(&text);
            let group = adw::PreferencesGroup::builder().title("Recipient").description("Who gets it").build();
            content.append(&group);
            let info = adw::ActionRow::builder().title("Kontofux says").build();
            group.add(&info);
            let (view, header) = form(&content);
            for part in with_parts(content.upcast_ref()) {
                assert!(is_empty_area(&part), "{part:?}");
            }
            for part in [view.upcast_ref::<gtk::Widget>(), header.upcast_ref(), info.upcast_ref()] {
                assert!(is_empty_area(part), "{part:?}");
            }
        });
    }

    #[test]
    fn whatever_takes_a_click_keeps_it() {
        crate::display_test::with_gtk(|| {
            let links = gtk::Label::new(None);
            links.set_markup("See the <a href=\"https://example.org\">page</a>.");
            let button_row = adw::ActionRow::builder().title("Opens a page").activatable(true).build();
            let own_list = crate::widgets::boxed_list();
            own_list.append(&adw::ExpanderRow::builder().title("More").build());
            // With a single choice it is nothing to click on.
            let choices = adw::ComboRow::builder().model(&gtk::StringList::new(&["a", "b"])).build();
            let widgets: Vec<gtk::Widget> = vec![
                gtk::Button::with_label("Continue").upcast(),
                gtk::MenuButton::new().upcast(),
                gtk::LinkButton::new("https://example.org").upcast(),
                gtk::CheckButton::with_label("Check").upcast(),
                gtk::Switch::new().upcast(),
                gtk::DropDown::from_strings(&["a", "b"]).upcast(),
                gtk::Label::builder().label("DE89").selectable(true).build().upcast(),
                links.upcast(),
                gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.1).upcast(),
                gtk::Scrollbar::new(gtk::Orientation::Vertical, None::<&gtk::Adjustment>).upcast(),
                gtk::Calendar::new().upcast(),
                gtk::Entry::new().upcast(),
                gtk::PasswordEntry::new().upcast(),
                gtk::SearchEntry::new().upcast(),
                gtk::TextView::new().upcast(),
                adw::EntryRow::builder().title("Name").build().upcast(),
                adw::PasswordEntryRow::builder().title("PIN").build().upcast(),
                adw::SpinRow::with_range(1.0, 9.0, 1.0).upcast(),
                choices.upcast(),
                adw::SwitchRow::builder().title("Instant").build().upcast(),
                button_row.upcast(),
            ];
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            for widget in &widgets {
                content.append(widget);
            }
            let _form = form(&content);
            for widget in &widgets {
                for part in with_parts(widget) {
                    assert!(!is_empty_area(&part), "{part:?} in {widget:?}");
                }
            }
        });
    }

    /// The dialog's own page gets the focus: keys go to it from there, so
    /// that Escape and Tab work as before.
    #[test]
    fn a_field_in_a_dialog_gives_the_focus_to_its_page_and_keeps_its_text() {
        crate::display_test::with_gtk(|| {
            let behind = gtk::Button::with_label("Behind");
            let window = adw::ApplicationWindow::builder().content(&behind).build();
            let rules = kontofux_app::date_row::DateRules::new("Date");
            let date = crate::date_row::DateRow::new("Execute On", rules, "");
            let (name, group) = (adw::EntryRow::builder().title("Name").build(), adw::PreferencesGroup::new());
            group.add(&name);
            date.add_to(&group);
            let page = adw::NavigationPage::new(&form(&group).0, "Transfer");
            let pages = adw::NavigationView::new();
            pages.add(&page);
            let dialog = adw::Dialog::builder().child(&pages).build();
            dialog.present(Some(&window));
            assert!(date.row.grab_focus());
            assert!(focus(&window).is_some_and(|focus| focus.is::<gtk::Text>()));
            date.row.set_text("1.5.2026");

            leave_text_field(window.upcast_ref());
            run_pending();

            assert_eq!(focus(&window), Some(page.clone().upcast()));
            let day = kontofux_core::Date::new(2026, 5, 1).unwrap();
            assert_eq!(date.row.text(), kontofux_app::dates::format_date(day), "as whenever the focus leaves it");
            dialog.force_close();
            window.destroy();
        });
    }

    /// A question with a field, such as one for a TAN, has no pages.
    #[test]
    fn a_field_in_an_alert_gives_the_focus_to_the_alert() {
        crate::display_test::with_gtk(|| {
            let window = adw::ApplicationWindow::builder().content(&gtk::Button::with_label("Behind")).build();
            let field = gtk::PasswordEntry::new();
            let dialog = crate::widgets::close_alert("Enter TAN", "");
            dialog.set_extra_child(Some(&field));
            dialog.present(Some(&window));
            assert!(field.grab_focus());
            field.set_text("123456");

            leave_text_field(window.upcast_ref());
            run_pending();

            assert_eq!(focus(&window), Some(dialog.clone().upcast()));
            assert_eq!(field.text(), "123456");
            dialog.force_close();
            window.destroy();
        });
    }

    /// The unlock page is no dialog: nothing has the focus then, as in a
    /// window just opened.
    #[test]
    fn a_field_of_the_window_itself_leaves_nothing_focused_and_a_button_stays() {
        crate::display_test::with_gtk(|| {
            let (field, button) = (gtk::PasswordEntry::new(), gtk::Button::with_label("Unlock"));
            let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
            content.append(&field);
            content.append(&button);
            let window = adw::ApplicationWindow::builder().content(&content).build();
            assert!(field.grab_focus());

            leave_text_field(window.upcast_ref());
            assert_eq!(focus(&window), None);

            assert!(button.grab_focus());
            leave_text_field(window.upcast_ref());
            assert_eq!(focus(&window), Some(button.upcast()), "only a text field shows a cursor");
            window.destroy();
        });
    }
}
