/* bank_service.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The GNOME app's side of bank operations, which
// `kontofux_app::bank_service::BankService` runs: it asks their questions
// in dialogs (`bank_prompts`), shows their progress in a dialog
// (`bank_progress`), and tells the user what came of them (alerts and
// toasts on the active window). See `GtkBankShell`.
//
// What the user sees is decided in `kontofux_app::bank_service`: which
// question is asked when, when the progress is presented (never on top of
// a question or notice), which notices follow an operation. Everything
// shown comes from the bank or the banking backend and is untrusted: it is
// shown as plain text only.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use futures_channel::oneshot;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_app::bank_progress::CancelWarning;
use kontofux_app::bank_service::{
    bank_messages_texts, Answering, BankMessage, BankNotice, BankShell, ProgressCancel, ProgressView, Question, Reply,
    ScreenReadingFuture, SignInWindowFuture,
};
use kontofux_app::host::LocalFuture;
use kontofux_app::sign_in_window::{page_changed_texts, AccessibilityChannel, SignInTrust};
use kontofux_banking::protocol::PromptId;
use kontofux_banking::Prompt;

use crate::application::KontofuxApplication;
use crate::bank_prompts::Purpose;

/// Asks, shows progress and tells with GTK; see the module documentation.
pub(crate) struct GtkBankShell {
    app: glib::WeakRef<KontofuxApplication>,
    /// Open question dialogs, to close them when they become moot.
    questions: Rc<RefCell<HashMap<PromptId, adw::Dialog>>>,
}

impl GtkBankShell {
    pub(crate) fn new(app: &KontofuxApplication) -> Self {
        Self { app: app.downgrade(), questions: Rc::default() }
    }
}

impl BankShell for GtkBankShell {
    fn ask(&self, id: PromptId, question: Question) -> Answering {
        let parent = self.app.upgrade().and_then(|app| app.active_window());
        let questions = Rc::clone(&self.questions);
        Box::pin(async move {
            let Some(parent) = parent else {
                // Nobody to ask.
                return Reply::declined();
            };
            // The dialog this question registered: ids start at 1 again in
            // every operation, so the entry may belong to another one's by
            // the time this one ends.
            let registered: Rc<RefCell<Option<adw::Dialog>>> = Rc::default();
            let register = {
                let questions = Rc::clone(&questions);
                let registered = Rc::clone(&registered);
                move |dialog: &adw::Dialog| {
                    questions.borrow_mut().insert(id, dialog.clone());
                    registered.replace(Some(dialog.clone()));
                }
            };
            let reply = match (&question.prompt, question.remember) {
                (Prompt::Secret(secret), Some(offer)) => {
                    let (answer, remember) = crate::bank_prompts::ask_pin(
                        parent.upcast_ref(),
                        secret,
                        question.pin.as_ref(),
                        offer,
                        register,
                    )
                    .await;
                    Reply { answer, remember }
                }
                _ => {
                    let purpose = Purpose { step: question.step.as_deref(), before_order: question.before_order };
                    let answer = crate::bank_prompts::ask(
                        parent.upcast_ref(),
                        &question.prompt,
                        question.order.as_ref(),
                        purpose,
                        question.pin.as_ref(),
                        question.link.as_deref(),
                        register,
                    )
                    .await;
                    Reply { answer, remember: false }
                }
            };
            if let Some(dialog) = registered.take() {
                let mut questions = questions.borrow_mut();
                if questions.get(&id) == Some(&dialog) {
                    questions.remove(&id);
                }
            }
            reply
        })
    }

    fn withdraw(&self, id: PromptId) {
        let dialog = self.questions.borrow_mut().remove(&id);
        if let Some(dialog) = dialog {
            dialog.force_close();
        }
    }

    fn progress_view(&self, warning: CancelWarning, cancel: ProgressCancel) -> Rc<dyn ProgressView> {
        crate::bank_progress::GtkProgress::new(&self.app, warning, move || cancel.cancel())
    }

    fn tell(&self, notice: BankNotice) -> LocalFuture {
        let Some(app) = self.app.upgrade() else {
            return Box::pin(std::future::ready(()));
        };
        match notice {
            BankNotice::ReducedProtection => {
                tell_reduced_protection(&app);
                Box::pin(std::future::ready(()))
            }
            BankNotice::BankMessages(messages) => show_bank_messages(&app, &messages),
            BankNotice::StoredPinRejected => show_stored_pin_rejected(&app),
            BankNotice::SignInPageChanged { plugin } => show_sign_in_page_changed(&app, &plugin),
            BankNotice::PaymentsReconciled { executed_despite, accepted } => {
                tell_reconciled(&app, executed_despite, accepted);
                Box::pin(std::future::ready(()))
            }
        }
    }

    fn sign_in_window(&self, trust: SignInTrust, accessibility: Option<AccessibilityChannel>) -> SignInWindowFuture {
        crate::sign_in_window::command(trust, accessibility)
    }

    fn screen_reading(&self) -> ScreenReadingFuture {
        crate::sign_in_window::screen_reading()
    }

    fn operation_finished(&self) {
        if let Some(app) = self.app.upgrade() {
            app.on_bank_operation_finished();
        }
    }
}

/// Keeps the running bank operation's progress from being presented on top
/// of `dialog`, which the user deals with meanwhile, until it closes.
pub(crate) fn keep_progress_below(app: &KontofuxApplication, dialog: &impl IsA<adw::Dialog>) {
    if let Some(hold) = app.bank_service().hold_progress() {
        let hold = RefCell::new(Some(hold));
        dialog.connect_closed(move |_| {
            hold.take();
        });
    }
}

/// Tells the user, without alarm, that online banking runs with reduced
/// protection on this system (see the troubleshooting information).
fn tell_reduced_protection(app: &KontofuxApplication) {
    let window = app.active_window().and_downcast::<crate::window::KontofuxWindow>();
    if let Some(window) = window {
        window.show_toast(&gettext(
            "Online banking runs with reduced protection on this system. See About Kontofux → Troubleshooting.",
        ));
    }
}

/// Shows the bank's messages of an operation; resolves once closed.
fn show_bank_messages(app: &KontofuxApplication, messages: &[BankMessage]) -> LocalFuture {
    let (heading, body) = bank_messages_texts(messages);
    let dialog = adw::AlertDialog::new(Some(&heading), None);
    dialog.set_heading_use_markup(false);
    dialog.set_body_use_markup(false);
    dialog.set_body(&body);
    dialog.add_response("close", &gettext("_Close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    show_notice(app, &dialog)
}

/// Tells the user that the bank rejected a stored PIN, which is deleted;
/// resolves once closed.
fn show_stored_pin_rejected(app: &KontofuxApplication) -> LocalFuture {
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Stored PIN Deleted")),
        Some(&gettext(
            "Your bank did not accept the stored PIN, so it has been deleted and will not be sent again. Enter the PIN the next time you are asked; with “Remember PIN” checked, the new PIN is stored once your bank accepts it.",
        )),
    );
    dialog.add_response("close", &gettext("_Close"));
    dialog.set_default_response(Some("close"));
    show_notice(app, &dialog)
}

/// Tells the user that the sign-in page of `plugin` has changed (the plugin
/// is out of date); resolves once closed.
fn show_sign_in_page_changed(app: &KontofuxApplication, plugin: &str) -> LocalFuture {
    let (heading, body) = page_changed_texts(plugin);
    let dialog = adw::AlertDialog::new(Some(&heading), None);
    dialog.set_heading_use_markup(false);
    dialog.set_body_use_markup(false);
    dialog.set_body(&body);
    dialog.add_response("close", &gettext("_Close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    show_notice(app, &dialog)
}

/// Presents `notice` now; the future resolves once it is closed.
fn show_notice(app: &KontofuxApplication, notice: &adw::AlertDialog) -> LocalFuture {
    let (closed, on_closed) = oneshot::channel::<()>();
    let closed = RefCell::new(Some(closed));
    notice.connect_closed(move |_| {
        if let Some(closed) = closed.take() {
            let _ = closed.send(());
        }
    });
    notice.present(app.active_window().as_ref());
    Box::pin(async move {
        let _ = on_closed.await;
    })
}

/// Tells the user about payment orders the backend's record settled: one
/// recorded as not executed that the bank accepted (the user may have sent
/// it again), or one whose outcome was unknown.
fn tell_reconciled(app: &KontofuxApplication, executed_despite: u32, accepted: u32) {
    let Some(window) = app.active_window().and_downcast::<crate::window::KontofuxWindow>() else { return };
    if executed_despite > 0 {
        let count = usize::try_from(executed_despite).unwrap_or(usize::MAX);
        crate::payment_orders_view::warn_executed_despite(&window, count);
    } else if accepted > 0 {
        window.show_toast(&ngettext(
            "Your bank confirmed a payment order whose outcome was unknown.",
            "Your bank confirmed payment orders whose outcome was unknown.",
            accepted,
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn the_helper_path_is_absolute() {
        assert!(Path::new(crate::config::BANK_HELPER).is_absolute());
        for path in [crate::config::PLUGIN_HOST, crate::config::PLUGINS_DIR, crate::config::PLUGIN_EXTENSIONS_DIR]
            .into_iter()
            .flatten()
        {
            assert!(Path::new(path).is_absolute(), "{path}");
        }
    }

    /// Likewise for the plugin host (in dev mode, where the app passes its
    /// test server too; outside it the test server's variables never
    /// reach it, which the gate's tests check).
    #[test]
    fn the_plugin_host_gets_the_environment_its_policy_names() {
        use std::ffi::OsString;

        use kontofux_app::plugins::plugin_host_environment;
        use kontofux_sandbox::policy::PLUGIN_HOST;

        let environment = PLUGIN_HOST.environment;
        let known = [
            "KONTOFUX_LOG",
            "KONTOFUX_BANK_HELPER_SANDBOX",
            "KONTOFUX_PLUGIN_TEST_SERVER",
            "KONTOFUX_PLUGIN_TEST_CA",
            "LANG",
            "LANGUAGE",
            "TZ",
            "LC_ALL",
            "HOME",
            "PATH",
            "SSL_CERT_FILE",
            "HTTPS_PROXY",
            "LD_PRELOAD",
        ]
        .map(String::from);
        let this_process = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok());
        let names = environment.passed.iter().chain(environment.refused).map(|&name| name.to_owned());
        for name in names.chain(known).chain(this_process) {
            let passed = !plugin_host_environment([(OsString::from(&name), OsString::from("x"))], true).is_empty();
            assert_eq!(passed, environment.passes(&name), "{name}");
        }
    }

    /// The launcher (in the portable `kontofux-app`) passes the helper
    /// exactly the variables the helper's sandbox policy (in the Linux-only
    /// `kontofux-sandbox`) names: this crate links both.
    #[test]
    fn the_helper_gets_the_environment_its_policy_names() {
        use std::ffi::OsString;

        use kontofux_app::bank_service::helper_environment;
        use kontofux_sandbox::policy::BANK_HELPER;

        let environment = BANK_HELPER.environment;
        let known = [
            "KONTOFUX_LOG",
            "KONTOFUX_BANK_HELPER_SANDBOX",
            "LANG",
            "LANGUAGE",
            "TZ",
            "LC_ALL",
            "LC_TIME",
            "LC_",
            "HOME",
            "PATH",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "P11_KIT_SERVER_ADDRESS",
            "SSH_AUTH_SOCK",
            "SSLKEYLOGFILE",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "TMPDIR",
            "lang",
            "XLC_ALL",
            "LC",
            "LCALL",
        ]
        .map(String::from);
        let this_process = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok());
        let names = environment.passed.iter().chain(environment.refused).map(|&name| name.to_owned());
        for name in names.chain(known).chain(this_process) {
            let passed = !helper_environment([(OsString::from(&name), OsString::from("x"))]).is_empty();
            assert_eq!(passed, environment.passes(&name), "{name}");
        }
        assert!(environment.passed.iter().all(|name| environment.passes(name)));
    }
}
