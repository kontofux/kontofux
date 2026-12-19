/* imports.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the host does for the plugin (`kontofux:plugin` imports): its
//! log, progress and state, HTTP under its grant, and prompts in fixed
//! kinds, bounded per operation.
//!
//! The rules (the app checks the same on its side):
//!
//! - prompts only while the request may ask the user, one at a time (the
//!   service's operation holds them), at most a [`PromptBudget`]'s worth;
//! - a secret only of the kind the grant declares, and only to an
//!   aggregator plugin (a website's password goes only to the sign-in
//!   window); a secret handed out is added to the log's redaction, and its
//!   verdict (`secret-checked`) goes to the app as the login's PIN verdict;
//! - the state only of the request's own login, at most
//!   [`MAX_STATE_LEN`](kontofux_banking::validate::MAX_STATE_LEN);
//! - a declared page is opened only as its kind (the app takes the
//!   address from the approval);
//! - the sign-in window only for a website plugin and one of its declared
//!   logins, at most once per operation: the app runs it with what the
//!   approved manifest and the connection say, and the plugin gets only the
//!   cookies of its declared hosts (checked here again), which are added
//!   to the log's redaction. A website plugin's `secret-checked` verdict
//!   after a sign-in is on the password the window filled in.
//!
//! [`PromptBudget`]: kontofux_banking::plugin::PromptBudget

use kontofux_banking::plugin::PromptClass;
use kontofux_banking::prompt::{
    CredentialPrompt, DecoupledPrompt, SecretPrompt, SignInAnswer, SignInPrompt, TanChallenge, TanPrompt,
};
use kontofux_banking::validate::{MAX_PLUGIN_MESSAGE_LEN, MAX_SECRET_LEN, MAX_STATE_LEN};
use kontofux_banking::{Event, Interrupted, Progress, WaitEnd};
use kontofux_model::{PluginCredentials, PluginKind};
use log::Level;

use crate::bindings::plugin::kontofux::plugin::host::{self, LogLevel, State, Step};
use crate::bindings::plugin::kontofux::plugin::http::{self, HttpError, Request, Response};
use crate::bindings::plugin::kontofux::plugin::prompts::{
    self, CodeChannel, Cookie, Link, LoginError, PromptError, SecretKind,
};
use crate::bindings::plugin::kontofux::plugin::types::{self, Date};
use crate::egress::{self, HttpRequest};
use crate::state::{HostState, Stop, DROPPED_LINE, MAX_LOG_INPUT};

/// The longest one-time code.
const MAX_CODE_LEN: u32 = 64;

impl types::Host for HostState {}

impl host::Host for HostState {
    fn log(&mut self, level: LogLevel, message: String) -> wasmtime::Result<()> {
        let level = match level {
            LogLevel::Error => Level::Error,
            LogLevel::Warn => Level::Warn,
            LogLevel::Info => Level::Info,
            LogLevel::Debug => Level::Debug,
            LogLevel::Trace => Level::Trace,
        };
        // Never cut before the redaction: a cut could split a secret.
        let message = if message.len() > MAX_LOG_INPUT { DROPPED_LINE } else { &message };
        self.log.write(level, message, &self.redactor);
        Ok(())
    }

    fn progress(&mut self, step: Step) -> wasmtime::Result<()> {
        let progress = match step {
            Step::LoggingIn => Progress::LoggingIn,
            Step::Account(account) if account < self.rules.accounts => Progress::AccountData { account },
            // A step of no account of the request: nothing to show.
            Step::Account(_) => return Ok(()),
        };
        self.op.emit(Event::Progress(progress));
        Ok(())
    }

    fn load_state(&mut self) -> wasmtime::Result<Option<State>> {
        let Some(login) = &self.rules.login else { return Ok(None) };
        let state = self.op.backend_state().filter(|state| state.login == *login);
        Ok(state.map(|state| State { format: state.format, data: state.data }))
    }

    fn store_state(&mut self, state: State) -> wasmtime::Result<Result<(), String>> {
        let Some(login) = self.rules.login.clone() else {
            return Ok(Err("this request has no login to keep a state for".into()));
        };
        if state.data.len() > MAX_STATE_LEN {
            return Ok(Err(format!("a state is at most {MAX_STATE_LEN} bytes")));
        }
        self.op.store_state(&login, state.format, state.data);
        Ok(Ok(()))
    }

    fn consent_expires(&mut self, until: Date) -> wasmtime::Result<()> {
        // Only an account service has a consent; said once per call (the
        // app keeps the last of an operation).
        if self.grant.kind != PluginKind::Aggregator || std::mem::replace(&mut self.consent_said, true) {
            return Ok(());
        }
        let Some(until) = kontofux_model::Date::new(until.year, u32::from(until.month), u32::from(until.day)) else {
            log::info!("the plugin said its consent ends on a day that doesn't exist");
            return Ok(());
        };
        log::info!("the plugin says its consent at the provider ends on {until}");
        self.op.emit(Event::ConsentExpires { until });
        Ok(())
    }

    fn today(&mut self) -> wasmtime::Result<Date> {
        Ok(Date {
            year: self.today.year(),
            month: u8::try_from(self.today.month()).unwrap_or(1),
            day: u8::try_from(self.today.day()).unwrap_or(1),
        })
    }

    fn cancelled(&mut self) -> wasmtime::Result<bool> {
        Ok(self.op.is_cancelled())
    }

    fn locale(&mut self) -> wasmtime::Result<String> {
        Ok(self.locale.clone())
    }
}

impl http::Host for HostState {
    fn send(&mut self, request: Request) -> wasmtime::Result<Result<Response, HttpError>> {
        let method = match request.method {
            http::Method::Get => egress::Method::Get,
            http::Method::Head => egress::Method::Head,
            http::Method::Post => egress::Method::Post,
            http::Method::Put => egress::Method::Put,
            http::Method::Patch => egress::Method::Patch,
            http::Method::Delete => egress::Method::Delete,
        };
        let request = HttpRequest {
            method,
            url: request.url,
            headers: request.headers.into_iter().map(|header| (header.name, header.value)).collect(),
            body: request.body,
        };
        let cancelled = self.op.is_cancelled();
        let left = self.clock.operation_left();
        let result = self.in_host(|state| state.egress.send(request, cancelled, left));
        Ok(match result {
            Ok(response) => Ok(Response {
                status: response.status,
                headers: response.headers.into_iter().map(|(name, value)| http::Header { name, value }).collect(),
                body: response.body,
            }),
            Err(error) => Err(match error {
                egress::HttpError::Refused(why) => HttpError::Refused(why),
                egress::HttpError::Network(why) => HttpError::Network(why),
                egress::HttpError::Tls(why) => HttpError::Tls(why),
                egress::HttpError::TimedOut => HttpError::TimedOut,
                egress::HttpError::TooLarge => HttpError::TooLarge,
                egress::HttpError::LimitReached => HttpError::LimitReached,
                egress::HttpError::Cancelled => HttpError::Cancelled,
            }),
        })
    }
}

/// `text` cut to at most `max` bytes, at a character boundary.
fn cut(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl HostState {
    /// Whether a prompt of `class` may be asked now: the request may ask,
    /// and the operation's budget isn't used up (counts it).
    fn admit_prompt(&mut self, class: PromptClass) -> Result<(), PromptError> {
        if !self.rules.may_prompt {
            return Err(PromptError::NotAllowed);
        }
        if !self.budget.admit(class) {
            return Err(PromptError::LimitReached);
        }
        Ok(())
    }

    /// The plugin's message for a prompt: one plain line of at most
    /// [`MAX_PLUGIN_MESSAGE_LEN`] bytes.
    fn prompt_message(message: Option<String>) -> String {
        let message = message.unwrap_or_default();
        kontofux_banking::display::line(cut(&message, MAX_LOG_INPUT), MAX_PLUGIN_MESSAGE_LEN)
    }

    /// What became of a prompt the operation couldn't answer: the user's
    /// refusal is the plugin's to handle; an operation that is over ends
    /// the call.
    fn interrupted(&mut self, reason: Interrupted) -> wasmtime::Result<PromptError> {
        match reason {
            Interrupted::Cancelled | Interrupted::Skipped => Ok(PromptError::Cancelled),
            Interrupted::TimedOut => Ok(PromptError::TimedOut),
            Interrupted::NotAllowed => Ok(PromptError::NotAllowed),
            Interrupted::Disconnected => Err(self.stop(Stop::Violation, "the app went away during a prompt")),
        }
    }
}

impl prompts::Host for HostState {
    fn secret(&mut self, kind: SecretKind, message: Option<String>) -> wasmtime::Result<Result<String, PromptError>> {
        let declared = match kind {
            SecretKind::Password => PluginCredentials::Password,
            SecretKind::CredentialBundle => PluginCredentials::CredentialBundle,
        };
        // Only an aggregator gets its secret, and only of its declared kind.
        if self.grant.kind != PluginKind::Aggregator || self.grant.credentials != declared {
            log::warn!("plugin asked for a secret it may not have ({kind:?})");
            return Ok(Err(PromptError::NotAllowed));
        }
        let Some(login) = self.rules.login.clone() else { return Ok(Err(PromptError::NotAllowed)) };
        if let Err(error) = self.admit_prompt(PromptClass::Secret) {
            return Ok(Err(error));
        }
        let message = Self::prompt_message(message);
        let answer = self.in_prompt(|state| match kind {
            SecretKind::Password => state.op.ask_secret(SecretPrompt {
                text: message,
                min_len: 1,
                max_len: MAX_SECRET_LEN as u32,
                numeric: false,
                login: Some(login),
            }),
            SecretKind::CredentialBundle => state.op.ask_credential(CredentialPrompt { message, login }),
        });
        match answer {
            Ok(secret) => {
                let text = secret.expose().to_owned();
                match kind {
                    SecretKind::Password => self.redactor.add(text.as_bytes()),
                    SecretKind::CredentialBundle => self.redactor.add_bundle(text.as_bytes()),
                }
                self.secret_handed_out = true;
                Ok(Ok(text))
            }
            Err(reason) => Ok(Err(self.interrupted(reason)?)),
        }
    }

    fn secret_checked(&mut self, accepted: bool) -> wasmtime::Result<()> {
        // Only a verdict on a secret this operation handed out.
        if let (true, Some(login)) = (self.secret_handed_out, self.rules.login.clone()) {
            self.op.emit(Event::PinChecked { login, accepted });
        }
        Ok(())
    }

    fn code(&mut self, channel: CodeChannel, message: Option<String>) -> wasmtime::Result<Result<String, PromptError>> {
        if let Err(error) = self.admit_prompt(PromptClass::Code) {
            return Ok(Err(error));
        }
        let _ = channel;
        let prompt = TanPrompt {
            text: Self::prompt_message(message),
            challenge: TanChallenge::Text,
            medium: None,
            payee_check: None,
            min_len: 1,
            max_len: MAX_CODE_LEN,
            numeric: false,
            skippable: false,
        };
        match self.in_prompt(|state| state.op.ask_tan(prompt)) {
            Ok(code) => {
                let code = code.expose().to_owned();
                self.redactor.add(code.as_bytes());
                Ok(Ok(code))
            }
            Err(reason) => Ok(Err(self.interrupted(reason)?)),
        }
    }

    fn approval(&mut self, message: Option<String>) -> wasmtime::Result<Result<(), PromptError>> {
        if let Err(error) = self.admit_prompt(PromptClass::Approval) {
            return Ok(Err(error));
        }
        let prompt = DecoupledPrompt {
            text: Self::prompt_message(message),
            polls_left: None,
            automatic: false,
            retry: false,
            payee_check: None,
            skippable: false,
        };
        let waited = self.in_prompt(|state| {
            let mut approval = state.op.await_approval(prompt)?;
            loop {
                match approval.wait(std::time::Duration::from_secs(1))? {
                    WaitEnd::CheckNow => return Ok(()),
                    WaitEnd::Elapsed => {}
                }
            }
        });
        match waited {
            Ok(()) => Ok(Ok(())),
            Err(reason) => Ok(Err(self.interrupted(reason)?)),
        }
    }

    fn open_link(&mut self, link: Link) -> wasmtime::Result<Result<(), PromptError>> {
        let declared = match link {
            Link::Renew => kontofux_banking::plugin::PluginLink::Renew,
            Link::Revoke => kontofux_banking::plugin::PluginLink::Revoke,
            Link::Help => kontofux_banking::plugin::PluginLink::Help,
        };
        if !self.grant.links.contains(&declared) {
            return Ok(Err(PromptError::NotAllowed));
        }
        if let Err(error) = self.admit_prompt(PromptClass::Link) {
            return Ok(Err(error));
        }
        // Only the kind goes out: the app opens the approval's address.
        match self.in_prompt(|state| state.op.open_link(kontofux_banking::LinkPrompt { link: declared })) {
            Ok(()) => Ok(Ok(())),
            Err(reason) => Ok(Err(self.interrupted(reason)?)),
        }
    }

    fn interactive_login(&mut self, login_id: String) -> wasmtime::Result<Result<Vec<Cookie>, LoginError>> {
        if self.grant.kind != PluginKind::Website || !self.grant.logins.contains(&login_id) {
            log::warn!("plugin asked for a sign-in it doesn't declare");
            return Ok(Err(LoginError::Refused));
        }
        match self.admit_prompt(PromptClass::SignIn) {
            Ok(()) => {}
            Err(PromptError::LimitReached) => {
                log::warn!("plugin asked for a second sign-in in one operation");
                return Ok(Err(LoginError::Refused));
            }
            Err(_) => return Ok(Err(LoginError::Refused)),
        }
        let answer = self.in_prompt(|state| state.op.sign_in(SignInPrompt { login: login_id }));
        let cookies = match answer {
            Ok(SignInAnswer::SignedIn(cookies)) => cookies,
            Ok(SignInAnswer::TimedOut) => return Ok(Err(LoginError::TimedOut)),
            Ok(SignInAnswer::PageChanged) => return Ok(Err(LoginError::PageChanged)),
            Ok(SignInAnswer::Refused) => return Ok(Err(LoginError::Refused)),
            Ok(SignInAnswer::Unavailable) => return Ok(Err(LoginError::Unavailable)),
            Err(reason) => {
                return Ok(Err(match self.interrupted(reason)? {
                    PromptError::Cancelled => LoginError::Cancelled,
                    PromptError::TimedOut => LoginError::TimedOut,
                    _ => LoginError::Refused,
                }))
            }
        };
        // The app hands over only the declared hosts' cookies; should it not,
        // none at all.
        if !cookies.all_for(&self.grant.hosts) {
            log::warn!("the sign-in brought cookies of undeclared hosts: none handed to the plugin");
            return Ok(Err(LoginError::Refused));
        }
        for cookie in cookies.as_slice() {
            self.redactor.add(cookie.value.as_bytes());
        }
        // The plugin's verdict (`secret-checked`) is on the password the
        // window filled in, which the app keeps.
        self.secret_handed_out = true;
        Ok(Ok(cookies
            .into_vec()
            .into_iter()
            .map(|cookie| Cookie {
                name: cookie.name.clone(),
                value: cookie.value.clone(),
                domain: cookie.domain.clone(),
                path: cookie.path.clone(),
                secure: cookie.secure,
                http_only: cookie.http_only,
                expires: cookie.expires,
            })
            .collect()))
    }
}
