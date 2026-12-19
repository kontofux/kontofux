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
// `GSimpleAction` ignores its activation; a stateful action's state, which
// a remote `SetState` would change even so, is put back afterwards (no
// exported action of Kontofux acts on a state change: its state only
// mirrors what its activation chose). `app.quit` stays enabled: it only closes the
// windows, each asking about unsaved changes as usual, and GNOME Shell's
// "Quit" uses it. Activating the application itself (presenting its
// window) still works.

use gtk::prelude::*;
use gtk::{gio, glib};

/// The actions allowed remotely, by name.
pub(crate) const ALLOWED: &[&str] = &["quit"];

/// The actions disabled for one remote activation, and the states of the
/// stateful ones, put back by [`Disabled::restore`].
#[must_use]
pub(crate) struct Disabled {
    disabled: Vec<gio::SimpleAction>,
    states: Vec<(gio::SimpleAction, glib::Variant)>,
}

/// Disables every enabled action of `groups` (the application, its
/// windows) but those named in `allowed`, and notes every state.
pub(crate) fn disable_all<'a>(groups: impl IntoIterator<Item = &'a gio::ActionMap>, allowed: &[&str]) -> Disabled {
    let (mut disabled, mut states) = (Vec::new(), Vec::new());
    for group in groups {
        let Some(names) = group.dynamic_cast_ref::<gio::ActionGroup>().map(|group| group.list_actions()) else {
            continue;
        };
        for name in names {
            let action = group.lookup_action(&name).and_then(|action| action.downcast::<gio::SimpleAction>().ok());
            let Some(action) = action else { continue };
            if let Some(state) = action.state() {
                states.push((action.clone(), state));
            }
            if action.is_enabled() && !allowed.contains(&name.as_str()) {
                action.set_enabled(false);
                disabled.push(action);
            }
        }
    }
    Disabled { disabled, states }
}

impl Disabled {
    pub(crate) fn restore(self) {
        for action in self.disabled {
            action.set_enabled(true);
        }
        for (action, state) in self.states {
            if action.state().as_ref() != Some(&state) {
                action.set_state(&state);
            }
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

        let disabled = disable_all([&map], ALLOWED);
        group.activate_action("synchronize", None);
        assert_eq!(ran.get(), 0, "nothing ran while disabled");
        disabled.restore();
        group.activate_action("synchronize", None);
        assert_eq!(ran.get(), 1);
        assert!(!off.is_enabled(), "an action that was off stays off");
    }

    /// `quit` stays allowed; a state changed meanwhile is put back.
    #[test]
    fn quit_stays_allowed_and_a_state_is_put_back() {
        let group = gio::SimpleActionGroup::new();
        let quit = gio::SimpleAction::new("quit", None);
        group.add_action(&quit);
        let period =
            gio::SimpleAction::new_stateful("report-period", Some(glib::VariantTy::STRING), &"salary".to_variant());
        group.add_action(&period);
        let map: gio::ActionMap = group.clone().upcast();

        let disabled = disable_all([&map], ALLOWED);
        assert!(quit.is_enabled());
        group.change_action_state("report-period", &"month".to_variant());
        assert_eq!(period.state(), Some("month".to_variant()), "a remote SetState changes it meanwhile");
        disabled.restore();
        assert_eq!(period.state(), Some("salary".to_variant()));
    }
}
