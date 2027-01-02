/* sign_in.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A website plugin's sign-in during its operation: the driver's side of
//! [`crate::sign_in_window`].
//!
//! The plugin's prompt names a login; the approved manifest, the
//! connection and the PIN keeper's verdict on the password make the
//! window's request (with "Remember Password" on and nothing stored, the
//! user types the password in Kontofux's own dialog first). The shell says
//! how the window's process is started (its sandbox); the request goes to
//! it, its one answer
//! comes back (at most [`MAX_REPLY_LEN`] bytes), and only the declared
//! hosts' cookies go on to the plugin. The window is killed when the
//! prompt closes or the operation ends. A password typed and remembered is
//! stored once the window reached the "signed in" page.

use std::rc::{Rc, Weak};

use kontofux_banking::framing::{self, HEADER_LEN};
use kontofux_banking::protocol::PromptId;
use kontofux_banking::sign_in::{WindowReply, WindowRequest, MAX_REPLY_LEN, MAX_TEST_CA_LEN};
use kontofux_banking::validate::MAX_SECRET_LEN;
use kontofux_banking::{Answer, Prompt, Secret, SecretPrompt, SignInAnswer};
use kontofux_banking_app::remembered_pin::SignInPassword;
use kontofux_core::plugin::PluginSettings;
use kontofux_platform::helper::Output;

use super::{forward_log, read_exact, with_timeout, Active, EXIT_TIMEOUT};
use crate::bank_progress::UserTurn;
use crate::bank_prompts::RememberOffer;
use crate::bank_service::shell::Question;
use crate::sign_in_window::{self, network, test_server, window_request, NoWindow, ScreenReading, SignInSource};
use crate::worker;

/// What a sign-in needs of the operation's connection.
#[derive(Debug, Clone)]
pub(super) struct SignInContext {
    /// The connection's settings (its user name among them).
    pub settings: PluginSettings,
    /// The connection's name, if it has one yet.
    pub name: Option<String>,
}

/// The sign-in window that is open, and the prompt it answers.
pub(super) struct OpenWindow {
    pub prompt: PromptId,
    pub process: Box<dyn super::HelperProcess>,
}

impl Active {
    /// The plugin asked for its sign-in `login`: runs it (see the module
    /// documentation) and answers the prompt `id`.
    pub(super) fn sign_in(self: &Rc<Self>, id: PromptId, login: String) {
        if let Some(display) = &self.display {
            display.begin_turn(UserTurn::Prompt(id));
        }
        let weak = Rc::downgrade(self);
        self.app.host().spawn(Box::pin(async move {
            let answer = run(&weak, id, &login).await;
            if let (Some(active), Some(answer)) = (weak.upgrade(), answer) {
                active.end_turn(id);
                active.answer(id, answer);
            }
        }));
    }

    /// Kills the sign-in window of the prompt `id` (any, if `None`).
    pub(super) fn close_sign_in(&self, id: Option<PromptId>) {
        let open = self.sign_in_window.borrow_mut().take_if(|open| id.is_none_or(|id| open.prompt == id));
        if let Some(open) = open {
            log::info!("Closing the sign-in window");
            if let Err(e) = open.process.kill() {
                log::warn!("Could not stop the sign-in window: {e}");
            }
        }
    }
}

/// The answer to the sign-in prompt `id`; `None` if nothing is to be
/// answered any more (the operation or the prompt is over).
async fn run(weak: &Weak<Active>, id: PromptId, login: &str) -> Option<Answer> {
    let active = weak.upgrade()?;
    let open = active.session.borrow().is_prompt_open(id);
    if !open || active.finished.get() {
        active.end_turn(id);
        return None;
    }
    let Some(launch) = &active.plugin_launch else { return Some(unavailable("no plugin runs")) };
    let Some(context) = active.sign_in_context.clone() else { return Some(unavailable("no plugin connection")) };
    let (plugin, dev_mode) = (launch.approval.plugin.clone(), launch.dev_mode);
    let decision =
        active.pin.borrow_mut().as_mut().map_or(SignInPassword::Nothing, |pin| pin.keeper.sign_in_password());
    active.apply_pin_changes();
    drop(active);

    let password = match decision {
        SignInPassword::Stored(password) => Some(password),
        SignInPassword::Nothing => None,
        SignInPassword::Ask { stored_rejected } => match ask_password(weak, id, stored_rejected).await? {
            Some(password) => Some(password),
            None => return Some(Answer::Cancel),
        },
    };

    // Dev mode reaches no real website: the demo page, or the test server.
    let server = if dev_mode {
        worker::run("sign-in-test-server", || test_server(|name| std::env::var(name).ok(), read_test_ca)).await.ok()?
    } else {
        None
    };
    let (network, trust) = match network(&plugin, dev_mode, server) {
        Ok(network) => network,
        Err(no_window) => return Some(refusal(no_window)),
    };

    // How screen readers reach it, as things are now
    // (`sign_in_window::accessibility_channel`); then the shell gets the
    // window's command ready (natively with the accessibility proxy).
    let reading = weak.upgrade()?.shell.screen_reading();
    let reading = reading.await;
    let accessibility = sign_in_window::accessibility_channel(&reading);
    if matches!(reading, ScreenReading::Desktop { screen_reader_on: true, .. }) && accessibility.is_none() {
        log::warn!("The screen reader is on, but the sign-in window can't be given the accessibility bus");
    }
    let command = weak.upgrade()?.shell.sign_in_window(trust, accessibility);
    let command = command.await;

    let active = weak.upgrade()?;
    // The operation or prompt may have ended, or the user cancelled,
    // meanwhile: no window then (the command, and with it anything the
    // shell started for it, is dropped).
    if !active.session.borrow().is_prompt_open(id) || active.finished.get() || active.cancel_requested.get() {
        active.end_turn(id);
        return None;
    }
    let launch = active.plugin_launch.as_ref()?;
    let source = SignInSource {
        permissions: &launch.approval.permissions,
        manifest: &launch.bundle.manifest,
        settings: &context.settings,
    };
    let texts = sign_in_window::texts(context.name.as_deref(), &launch.bundle.manifest.name);
    let request = match window_request(&source, login, password, network, texts) {
        Ok(request) => request,
        Err(no_window) => return Some(refusal(no_window)),
    };
    let hosts = launch.approval.permissions.hosts.clone();
    let channels = match command.and_then(|command| active.window_launcher.start(command)) {
        Ok(channels) => channels,
        Err(why) => return Some(unavailable(&why)),
    };
    forward_log(active.app.host_rc(), channels.log, "kontofux::sign_in_window");
    send(&channels.input, &request);
    drop(request);
    active.sign_in_window.replace(Some(OpenWindow { prompt: id, process: channels.process }));
    drop(active);

    let reply = read_reply(&channels.output).await;
    channels.input.close();
    let active = weak.upgrade()?;
    let window = active.sign_in_window.borrow_mut().take_if(|open| open.prompt == id);
    if let Some(window) = window {
        // It ends once it answered; one that doesn't is stopped.
        if with_timeout(active.app.host(), EXIT_TIMEOUT, window.process.wait()).await.is_err() {
            let _ = window.process.kill();
        }
    }
    if !active.session.borrow().is_prompt_open(id) {
        return None;
    }
    let outcome = sign_in_window::outcome(reply, &hosts);
    if let Some(pin) = active.pin.borrow_mut().as_mut() {
        pin.keeper.on_signed_in(outcome.password_worked);
    }
    active.apply_pin_changes();
    if outcome.page_changed {
        log::warn!("The sign-in page lacked a field the plugin declares: the plugin is out of date");
        active.page_changed.set(true);
    }
    if outcome.answer == Answer::Cancel {
        active.user_cancelled.set(true);
    }
    Some(outcome.answer)
}

/// Asks for the password in Kontofux's own dialog, "Remember Password"
/// checked: `Some(None)` if the user declined, `None` if the operation or
/// prompt is over.
async fn ask_password(weak: &Weak<Active>, id: PromptId, stored_rejected: bool) -> Option<Option<Secret>> {
    let active = weak.upgrade()?;
    let login = active.pin.borrow().as_ref().map(|pin| pin.keeper.login().to_owned());
    let prompt = Prompt::Secret(SecretPrompt {
        text: String::new(),
        min_len: 1,
        max_len: MAX_SECRET_LEN as u32,
        numeric: false,
        login,
    });
    let question = Question {
        prompt,
        order: None,
        before_order: false,
        pin: active.pin_context.clone(),
        remember: Some(RememberOffer { remember: true, stored_rejected }),
        step: active.step.borrow().clone(),
        link: None,
    };
    let shell = Rc::clone(&active.shell);
    active.asking.borrow_mut().insert(id);
    drop(active);
    let reply = shell.ask(id, question).await;
    let active = weak.upgrade()?;
    let asked = active.asking.borrow_mut().remove(&id);
    if !asked || active.finished.get() || !active.session.borrow().is_prompt_open(id) {
        return None;
    }
    match reply.answer {
        Answer::Secret(password) if !password.is_empty() => {
            if let Some(pin) = active.pin.borrow_mut().as_mut() {
                pin.keeper.on_sign_in_typed(&password, reply.remember);
            }
            active.apply_pin_changes();
            Some(Some(password))
        }
        _ => {
            active.user_cancelled.set(true);
            Some(None)
        }
    }
}

fn unavailable(why: &str) -> Answer {
    log::warn!("No sign-in window: {why}");
    Answer::SignIn(SignInAnswer::Unavailable)
}

fn refusal(no_window: NoWindow) -> Answer {
    log::warn!("No sign-in window: {no_window:?}");
    Answer::SignIn(match no_window {
        NoWindow::NotDeclared | NoWindow::DemoOutsideDevMode => SignInAnswer::Refused,
        NoWindow::DevModeHasNoWebsite | NoWindow::BadTestServer => SignInAnswer::Unavailable,
    })
}

fn send(input: &kontofux_platform::helper::Input, request: &WindowRequest) {
    match framing::encode_message(request) {
        Ok(frame) => input.send(frame),
        Err(e) => log::error!("Can't send the sign-in window its request: {e}"),
    }
}

/// The window's one answer, if it sends one that fits [`MAX_REPLY_LEN`].
async fn read_reply(output: &Output) -> Option<WindowReply> {
    let mut header = [0u8; HEADER_LEN];
    if !read_exact(output, &mut header).await.ok()? {
        return None;
    }
    let len = framing::payload_len(header).ok()?;
    if len > MAX_REPLY_LEN {
        log::warn!("The sign-in window's answer is too large");
        return None;
    }
    let mut payload = zeroize::Zeroizing::new(vec![0u8; len]);
    if !read_exact(output, &mut payload[..]).await.ok()? {
        return None;
    }
    match framing::decode_message(&payload) {
        Ok(reply) => Some(reply),
        Err(e) => {
            log::warn!("The sign-in window's answer is invalid: {e}");
            None
        }
    }
}

/// The test server's certificate authority, from its file (dev mode).
fn read_test_ca(path: &str) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut ca = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(MAX_TEST_CA_LEN as u64 + 1).read_to_end(&mut ca).ok()?;
    (!ca.is_empty() && ca.len() <= MAX_TEST_CA_LEN).then_some(ca)
}
