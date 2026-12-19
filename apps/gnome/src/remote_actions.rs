/* remote_actions.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Actions activated from outside do nothing.
//
// GApplication exports the application's and its windows' actions on the
// session bus (`org.gtk.Actions`), where any process of the session could
// activate them, e.g. start a synchronization or remove a budget. In the
// Flatpak the sign-in window shares the app's session bus (WebKit needs the
// portal), so a compromised web engine could too. Kontofux needs no remote
// activation (its desktop file has no actions, and it sends no
// notifications with actions): while GApplication emits a remote
// activation (between `before_emit` and `after_emit`, which GLib and GTK
// call only for those), every action is disabled, and a disabled
// `GSimpleAction` ignores its activation. Activating the application
// itself (presenting its window) still works.

use gtk::gio;
use gtk::prelude::*;

/// The actions disabled for one remote activation, enabled again by
/// [`Disabled::restore`].
#[must_use]
pub(crate) struct Disabled(Vec<gio::SimpleAction>);

/// Disables every enabled action of `groups` (the application, its
/// windows).
pub(crate) fn disable_all<'a>(groups: impl IntoIterator<Item = &'a gio::ActionMap>) -> Disabled {
    let mut disabled = Vec::new();
    for group in groups {
        let Some(names) = group.dynamic_cast_ref::<gio::ActionGroup>().map(|group| group.list_actions()) else {
            continue;
        };
        for name in names {
            let action = group.lookup_action(&name).and_then(|action| action.downcast::<gio::SimpleAction>().ok());
            if let Some(action) = action.filter(|action| action.is_enabled()) {
                action.set_enabled(false);
                disabled.push(action);
            }
        }
    }
    Disabled(disabled)
}

impl Disabled {
    pub(crate) fn restore(self) {
        for action in self.0 {
            action.set_enabled(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    /// While disabled nothing runs; afterwards the actions work again, and
    /// one that was off stays off.
    #[test]
    fn a_disabled_action_ignores_its_activation_and_comes_back() {
        let group = gio::SimpleActionGroup::new();
        let ran = Rc::new(Cell::new(0));
        let action = gio::SimpleAction::new("synchronize", None);
        let counter = Rc::clone(&ran);
        action.connect_activate(move |_, _| counter.set(counter.get() + 1));
        group.add_action(&action);
        let off = gio::SimpleAction::new("off", None);
        off.set_enabled(false);
        group.add_action(&off);
        let map: gio::ActionMap = group.clone().upcast();

        let disabled = disable_all([&map]);
        group.activate_action("synchronize", None);
        assert_eq!(ran.get(), 0, "nothing ran while disabled");
        disabled.restore();
        group.activate_action("synchronize", None);
        assert_eq!(ran.get(), 1);
        assert!(!off.is_enabled(), "an action that was off stays off");
    }
}
