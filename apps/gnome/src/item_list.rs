/* item_list.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Building blocks of the boxed lists that may be long (a securities
// account's positions and movements, the statements): a virtualized
// `GtkListView` whose items are Rust values (`glib::BoxedAnyObject`), changed
// only where they differ.

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::widgets;

/// A boxed list of `store`'s items. Activating an activatable item (a
/// click, as on the rows of a `GtkListBox`, Enter or Space) emits the list
/// view's `activate`.
pub(crate) fn list_view(store: &gio::ListStore, factory: &gtk::SignalListItemFactory) -> gtk::ListView {
    let list = gtk::ListView::builder()
        .model(&gtk::NoSelection::new(Some(store.clone())))
        .factory(factory)
        .single_click_activate(true)
        .margin_start(16)
        .margin_end(16)
        .margin_bottom(16)
        .css_classes(["boxed-list"])
        .build();
    activate_by_space(&list);
    list
}

/// Puts `items` into `store`: replaces everything if `rebind`, else only
/// the part that differs from what the store holds, in one change, so
/// unchanged rows keep their widgets, the focus and the scroll position (a
/// depot may have up to 100,000 movements).
pub(crate) fn fill<T: PartialEq + 'static>(store: &gio::ListStore, items: Vec<T>, rebind: bool) {
    let old_len = store.n_items() as usize;
    let range = if rebind {
        (old_len > 0 || !items.is_empty()).then_some(Splice { position: 0, removed: old_len, added: items.len() })
    } else {
        let same = |old: usize, new: usize| {
            store
                .item(u32::try_from(old).unwrap_or(u32::MAX))
                .and_downcast::<glib::BoxedAnyObject>()
                .is_some_and(|boxed| boxed.try_borrow::<T>().is_ok_and(|item| *item == items[new]))
        };
        changed_range(old_len, items.len(), same)
    };
    let Some(Splice { position, removed, added }) = range else { return };
    let boxed: Vec<glib::BoxedAnyObject> =
        items.into_iter().skip(position).take(added).map(glib::BoxedAnyObject::new).collect();
    let to_u32 = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    store.splice(to_u32(position), to_u32(removed), &boxed);
}

/// A change of a list: at `position`, `removed` items replaced by `added`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Splice {
    position: usize,
    removed: usize,
    added: usize,
}

/// The one change that turns a list of `old_len` items into one of
/// `new_len`, from the first item that differs to the last (`same(old,
/// new)` tells whether the items at those indices are equal); `None` if
/// the lists are equal.
fn changed_range(old_len: usize, new_len: usize, same: impl Fn(usize, usize) -> bool) -> Option<Splice> {
    let shorter = old_len.min(new_len);
    let prefix = (0..shorter).take_while(|&index| same(index, index)).count();
    if prefix == old_len && prefix == new_len {
        return None;
    }
    let suffix = (1..=shorter - prefix).take_while(|&back| same(old_len - back, new_len - back)).count();
    Some(Splice { position: prefix, removed: old_len - prefix - suffix, added: new_len - prefix - suffix })
}

/// A [`widgets::list_item_factory`] whose list items aren't selectable.
/// `bind` decides whether the item is activatable and which widget gets the
/// keyboard focus: the list item itself, then labelled for screen readers,
/// or what it shows (the closed positions' heading is a button). An item
/// must have either: the arrow keys and Tab don't get past one that can't
/// take the focus.
pub(crate) fn factory<W: 'static>(
    build: impl Fn(&gtk::ListItem) -> (W, gtk::Widget) + 'static,
    bind: impl Fn(&W, &gtk::ListItem) + 'static,
) -> gtk::SignalListItemFactory {
    let build = move |item: &gtk::ListItem| {
        item.set_selectable(false);
        item.set_activatable(false);
        build(item)
    };
    widgets::list_item_factory(build, bind)
}

/// Lets Space on a list item of `list` activate it, as Enter and a click
/// do: GTK has it select the item, which these lists don't offer.
fn activate_by_space(list: &gtk::ListView) {
    let action = gtk::CallbackAction::new(|widget, _| {
        let focus = widget.root().and_then(|root| root.focus());
        // Not a button in an item: that handles the key itself.
        match focus.filter(|focus| focus.parent().as_ref() == Some(widget)) {
            Some(item) => {
                item.activate();
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        }
    });
    let controller = gtk::ShortcutController::new();
    // Before the list item's own key bindings.
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    for key in [gdk::Key::space, gdk::Key::KP_Space] {
        let trigger = gtk::KeyvalTrigger::new(key, gdk::ModifierType::empty());
        controller.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(action.clone())));
    }
    list.add_controller(controller);
}

/// Makes `row`, shown by a list item, leave clicks and the keyboard focus
/// to that item: a `GtkListBoxRow` outside a `GtkListBox` takes neither (it
/// claims the focus without getting it, which stops Tab and the arrow keys).
pub(crate) fn leave_to_list_item(row: &adw::ActionRow) {
    row.set_activatable(false);
    row.set_can_focus(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(old: &[u32], new: &[u32]) -> Option<(usize, usize, usize)> {
        changed_range(old.len(), new.len(), |o, n| old[o] == new[n]).map(|s| (s.position, s.removed, s.added))
    }

    /// Old items, new items, and the change between them: (position,
    /// removed, added).
    type RangeCase = (&'static [u32], &'static [u32], Option<(usize, usize, usize)>);

    #[test]
    fn only_the_part_of_a_list_that_differs_changes() {
        let cases: &[RangeCase] = &[
            (&[1, 2, 3], &[1, 2, 3], None),
            (&[], &[], None),
            (&[1, 2, 3], &[1, 9, 3], Some((1, 1, 1))),
            (&[2, 3], &[1, 2, 3], Some((0, 0, 1))),
            (&[1, 2, 3], &[1, 2], Some((2, 1, 0))),
            (&[1, 2, 3], &[], Some((0, 3, 0))),
            (&[], &[1, 2], Some((0, 0, 2))),
            (&[1, 2, 2, 3], &[1, 2, 3], Some((2, 1, 0))),
            (&[1, 2, 3], &[4, 5, 6], Some((0, 3, 3))),
        ];
        for (old, new, expected) in cases {
            assert_eq!(range(old, new), *expected, "{old:?} → {new:?}");
        }
    }

    fn items_of(store: &gio::ListStore) -> Vec<glib::BoxedAnyObject> {
        (0..store.n_items()).filter_map(|i| store.item(i).and_downcast::<glib::BoxedAnyObject>()).collect()
    }

    #[test]
    fn filling_a_list_keeps_the_items_that_are_unchanged() {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        fill(&store, vec![1, 2, 3, 4], false);
        let before = items_of(&store);
        let changes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = std::rc::Rc::clone(&changes);
        store.connect_items_changed(move |_, position, removed, added| {
            seen.borrow_mut().push((position, removed, added));
        });

        fill(&store, vec![1, 2, 9, 4], false);
        fill(&store, vec![1, 2, 9, 4], false);

        let after = items_of(&store);
        assert_eq!(*changes.borrow(), [(2, 1, 1)], "one change, none for the same items");
        assert_eq!(after.iter().map(|item| *item.borrow::<i32>()).collect::<Vec<_>>(), [1, 2, 9, 4]);
        for index in [0, 1, 3] {
            assert_eq!(after[index], before[index], "item {index} kept");
        }

        fill(&store, vec![1, 2, 9, 4], true);
        assert_eq!(changes.borrow().last(), Some(&(0, 4, 4)), "rebinding replaces everything");
    }
}
