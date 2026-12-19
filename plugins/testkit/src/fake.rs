/* fake.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The fake plugin host: runs a plugin's calls natively, with the plugin
//! host's rules and limits, and answers from a script.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use kontofux_plugin_sdk::bindings::kontofux::plugin::host::{LogLevel, State, Step};
use kontofux_plugin_sdk::http::{Header, HttpError, Request, Response};
use kontofux_plugin_sdk::native::{self, Host};
use kontofux_plugin_sdk::prompt::{CodeChannel, Cookie, Link, LoginError, PromptError, SecretKind};
use kontofux_plugin_sdk::types::{Account, AccountRequest, Capabilities, Date, PluginError, PluginKind, Setting};
use kontofux_plugin_sdk::{FetchResult, Plugin};

use crate::checks;
use crate::fixture::{Exchange, RecordedRequest, Replay};
use crate::scrub::{literal_secrets, Scrubber};

/// The secret a plugin's manifest declares (`credentials`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credentials {
    None,
    Password,
    CredentialBundle,
}

/// What the plugin's manifest declares and an approval grants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub kind: PluginKind,
    pub hosts: Vec<String>,
    pub credentials: Credentials,
    /// The ids of its sign-in logins (website plugins).
    pub logins: Vec<String>,
    pub links: Vec<Link>,
}

impl Grant {
    /// An aggregator reaching `hosts`, with a credential bundle.
    pub fn aggregator(hosts: &[&str]) -> Self {
        Grant {
            kind: PluginKind::Aggregator,
            hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
            credentials: Credentials::CredentialBundle,
            logins: Vec::new(),
            links: Vec::new(),
        }
    }

    /// A website plugin reaching `hosts`, signing in through `logins`.
    pub fn website(hosts: &[&str], logins: &[&str]) -> Self {
        Grant {
            kind: PluginKind::Website,
            hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
            credentials: Credentials::Password,
            logins: logins.iter().map(|login| (*login).to_owned()).collect(),
            links: Vec::new(),
        }
    }

    #[must_use]
    pub fn credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = credentials;
        self
    }

    #[must_use]
    pub fn link(mut self, link: Link) -> Self {
        self.links.push(link);
        self
    }
}

/// The scripted answer to the plugin's next prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// A secret (password, credential bundle) or a one-time code.
    Text(String),
    /// The user approved in the provider's app.
    Approved,
    /// The user opened the link.
    Opened,
    /// The sign-in window's cookies.
    Cookies(Vec<Cookie>),
    /// The sign-in window found the start page changed.
    PageChanged,
    Cancel,
    TimedOut,
}

/// A prompt the plugin asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Secret(SecretKind, Option<String>),
    Code(CodeChannel, Option<String>),
    Approval(Option<String>),
    OpenLink(Link),
    SignIn(String),
}

/// The plugin host's prompt limits per operation: secrets, codes,
/// approvals, links, sign-in windows, and all together.
const PROMPT_LIMITS: [u32; 5] = [3, 5, 3, 3, 1];
const PROMPT_TOTAL: u32 = 12;
/// The plugin host's HTTP limits per operation.
const MAX_REQUESTS: u32 = 500;
const MAX_BYTES: u64 = 128 << 20;
const MAX_RESPONSE: usize = 16 << 20;
const MAX_REQUEST_BODY: usize = 16 << 20;
const MAX_URL_LEN: usize = 8 << 10;
const MAX_HEADERS: usize = 100;
const MAX_HEADER_NAME_LEN: usize = 256;
const MAX_HEADER_VALUE_LEN: usize = 8 << 10;
const FORBIDDEN_HEADERS: &[&str] =
    &["host", "content-length", "connection", "transfer-encoding", "te", "upgrade", "keep-alive", "trailer", "expect"];
/// The longest message a plugin adds to a prompt.
const MAX_MESSAGE_LEN: usize = 512;
const MAX_STATE_LEN: usize = 32 << 20;

/// What one operation has used.
#[derive(Debug, Default)]
struct Operation {
    prompts: [u32; 5],
    total: u32,
    requests: u32,
    bytes: u64,
    /// Secrets handed out (and the sign-in window's cookie values): the
    /// log must not show them, and replayed requests are matched without
    /// them.
    secrets: Vec<String>,
}

#[derive(Debug)]
struct Inner {
    grant: Grant,
    settings: Vec<Setting>,
    today: Date,
    locale: String,
    cancelled: bool,
    state: Option<State>,
    answers: VecDeque<Answer>,
    replay: Replay,
    operation: Operation,
    requests: Vec<Request>,
    prompts: Vec<Asked>,
    logs: Vec<(LogLevel, String)>,
    progress: Vec<Step>,
    consent: Option<Date>,
    secret_checks: Vec<bool>,
    violations: Vec<String>,
}

/// A fake plugin host for a plugin's native tests (see the crate docs).
#[derive(Debug, Clone)]
pub struct FakeHost {
    inner: Rc<RefCell<Inner>>,
}

/// What the plugin's calls reach while one runs.
struct Installed(Rc<RefCell<Inner>>);

impl FakeHost {
    /// A host granting `grant`, for a login without settings, on
    /// 2026-12-19, in `en-US`, with no state and nothing recorded.
    pub fn new(grant: Grant) -> Self {
        let inner = Inner {
            grant,
            settings: Vec::new(),
            today: Date { year: 2026, month: 12, day: 19 },
            locale: "en-US".into(),
            cancelled: false,
            state: None,
            answers: VecDeque::new(),
            replay: Replay::default(),
            operation: Operation::default(),
            requests: Vec::new(),
            prompts: Vec::new(),
            logs: Vec::new(),
            progress: Vec::new(),
            consent: None,
            secret_checks: Vec::new(),
            violations: Vec::new(),
        };
        Self { inner: Rc::new(RefCell::new(inner)) }
    }

    /// Adds the login's setting `key`.
    #[must_use]
    pub fn setting(self, key: &str, value: &str) -> Self {
        self.inner.borrow_mut().settings.push(Setting { key: key.into(), value: value.into() });
        self
    }

    #[must_use]
    pub fn today(self, today: Date) -> Self {
        self.inner.borrow_mut().today = today;
        self
    }

    #[must_use]
    pub fn locale(self, locale: &str) -> Self {
        self.inner.borrow_mut().locale = locale.into();
        self
    }

    /// The login's state before the first call.
    #[must_use]
    pub fn state(self, format: u32, data: &[u8]) -> Self {
        self.inner.borrow_mut().state = Some(State { format, data: data.to_vec() });
        self
    }

    /// Answers the next prompt (in the order they are added).
    #[must_use]
    pub fn answer(self, answer: Answer) -> Self {
        self.inner.borrow_mut().answers.push_back(answer);
        self
    }

    /// Answers requests from these recorded exchanges
    /// ([`Replay::from_dir`]); without, every request is refused.
    #[must_use]
    pub fn replay(self, replay: Replay) -> Self {
        self.inner.borrow_mut().replay = replay;
        self
    }

    /// Answers requests from `exchanges`.
    #[must_use]
    pub fn exchanges(self, exchanges: Vec<Exchange>) -> Self {
        self.replay(Replay::new(exchanges))
    }

    /// The user asked to stop (from now on).
    pub fn cancel(&self) {
        self.inner.borrow_mut().cancelled = true;
    }

    /// Runs `call` as one operation of the plugin host: with a fresh
    /// operation's limits, this host answering.
    pub fn run<R>(&self, call: impl FnOnce() -> R) -> R {
        self.inner.borrow_mut().operation = Operation::default();
        let (result, _) = native::run_with(Box::new(Installed(Rc::clone(&self.inner))), call);
        result
    }

    fn settings(&self) -> Vec<Setting> {
        self.inner.borrow().settings.clone()
    }

    /// `P`'s capabilities; notes a kind other than the grant's.
    pub fn describe<P: Plugin>(&self) -> Capabilities {
        let capabilities = kontofux_plugin_sdk::__private::describe::<P>();
        if capabilities.kind != self.inner.borrow().grant.kind {
            self.violate("describe names another kind than the manifest");
        }
        capabilities
    }

    /// Runs `P::setup` with the login's settings.
    pub fn setup<P: Plugin>(&self) -> Result<(), PluginError> {
        let settings = self.settings();
        self.run(|| kontofux_plugin_sdk::__private::setup::<P>(settings))
    }

    /// Runs `P::refresh_accounts`; notes what the plugin host would refuse
    /// in the answer.
    pub fn refresh_accounts<P: Plugin>(&self) -> Result<Vec<Account>, PluginError> {
        let settings = self.settings();
        let result = self.run(|| kontofux_plugin_sdk::__private::refresh_accounts::<P>(settings));
        if let Ok(accounts) = &result {
            for problem in checks::accounts(accounts) {
                self.violate(&problem);
            }
        }
        result
    }

    /// Runs `P::fetch` for `accounts`; notes what the plugin host would
    /// refuse in the answer.
    pub fn fetch<P: Plugin>(&self, accounts: &[AccountRequest]) -> FetchResult {
        let settings = self.settings();
        let asked = accounts.to_vec();
        let result = self.run(|| kontofux_plugin_sdk::__private::fetch::<P>(settings, asked));
        if let Ok(results) = &result {
            for problem in checks::fetched(accounts, results) {
                self.violate(&problem);
            }
        }
        result
    }

    /// The login's state as the plugin last stored it.
    pub fn stored_state(&self) -> Option<State> {
        self.inner.borrow().state.clone()
    }

    /// The requests the plugin sent, as it sent them.
    pub fn requests(&self) -> Vec<Request> {
        self.inner.borrow().requests.clone()
    }

    pub fn prompts(&self) -> Vec<Asked> {
        self.inner.borrow().prompts.clone()
    }

    pub fn logs(&self) -> Vec<(LogLevel, String)> {
        self.inner.borrow().logs.clone()
    }

    pub fn progress(&self) -> Vec<Step> {
        self.inner.borrow().progress.clone()
    }

    /// When the plugin said the consent ends.
    pub fn consent_expires(&self) -> Option<Date> {
        self.inner.borrow().consent
    }

    /// What the plugin said about the secrets it got (`secret-checked`).
    pub fn secret_checks(&self) -> Vec<bool> {
        self.inner.borrow().secret_checks.clone()
    }

    /// The recorded exchanges no request used.
    pub fn unused_exchanges(&self) -> Vec<String> {
        self.inner.borrow().replay.unused()
    }

    /// The scripted answers no prompt took.
    pub fn unused_answers(&self) -> usize {
        self.inner.borrow().answers.len()
    }

    /// What the plugin did that the plugin host refuses, cuts or that
    /// breaks the plugin interface: a test asserts there is nothing.
    pub fn violations(&self) -> Vec<String> {
        self.inner.borrow().violations.clone()
    }

    fn violate(&self, what: &str) {
        self.inner.borrow_mut().violations.push(what.to_owned());
    }
}

impl Inner {
    fn violate(&mut self, what: impl Into<String>) {
        self.violations.push(what.into());
    }

    /// Admits a prompt of `class` (index into [`PROMPT_LIMITS`]).
    fn admit(&mut self, class: usize) -> Result<(), PromptError> {
        let op = &mut self.operation;
        if op.prompts[class] >= PROMPT_LIMITS[class] || op.total >= PROMPT_TOTAL {
            self.violate("more prompts than an operation may ask");
            return Err(PromptError::LimitReached);
        }
        op.prompts[class] += 1;
        op.total += 1;
        Ok(())
    }

    fn check_message(&mut self, message: Option<&str>) {
        let Some(message) = message else { return };
        if message.len() > MAX_MESSAGE_LEN {
            self.violate("a prompt's message is longer than 512 bytes (Kontofux cuts it)");
        }
        if message.chars().any(char::is_control) {
            self.violate("a prompt's message is more than one plain line (Kontofux changes it)");
        }
    }

    fn next_answer(&mut self, asked: &str) -> Option<Answer> {
        let answer = self.answers.pop_front();
        if answer.is_none() {
            self.violate(format!("the plugin asked {asked}, and the test has no answer for it"));
        }
        answer
    }

    fn unexpected(&mut self, asked: &str, answer: &Answer) -> PromptError {
        self.violate(format!("the test answered {asked} with {answer:?}"));
        PromptError::Cancelled
    }

    fn text_answer(&mut self, asked: &str) -> Result<String, PromptError> {
        match self.next_answer(asked) {
            Some(Answer::Text(text)) => {
                self.operation.secrets.push(text.clone());
                Ok(text)
            }
            Some(Answer::Cancel) | None => Err(PromptError::Cancelled),
            Some(Answer::TimedOut) => Err(PromptError::TimedOut),
            Some(other) => Err(self.unexpected(asked, &other)),
        }
    }

    fn check_request(&mut self, request: &Request) -> Result<(), HttpError> {
        let refuse = |inner: &mut Inner, why: String| {
            inner.violate(format!("the plugin host refuses the request to {}: {why}", request.url));
            Err(HttpError::Refused(why))
        };
        if let Err(why) = checks::url(&request.url, &self.grant.hosts) {
            return refuse(self, why);
        }
        if request.url.len() > MAX_URL_LEN {
            return refuse(self, "the URL is too long".into());
        }
        if let Err(why) = check_headers(&request.headers) {
            return refuse(self, why);
        }
        if request.body.as_ref().is_some_and(|body| body.len() > MAX_REQUEST_BODY) {
            return refuse(self, "the request body is too large".into());
        }
        Ok(())
    }
}

fn check_headers(headers: &[Header]) -> Result<(), String> {
    if headers.len() > MAX_HEADERS {
        return Err("too many headers".into());
    }
    for header in headers {
        let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        if header.name.is_empty() || header.name.len() > MAX_HEADER_NAME_LEN || !header.name.bytes().all(token) {
            return Err("a header name is not a token".into());
        }
        let lower = header.name.to_ascii_lowercase();
        if FORBIDDEN_HEADERS.contains(&lower.as_str()) || lower.starts_with("proxy-") {
            return Err(format!("the header {} is the host's to set", header.name));
        }
        let visible = |b: u8| b == b'\t' || (b' '..=b'~').contains(&b);
        if header.value.len() > MAX_HEADER_VALUE_LEN || !header.value.bytes().all(visible) {
            return Err(format!("the value of {} is not one line of visible ASCII", header.name));
        }
    }
    Ok(())
}

impl Host for Installed {
    fn log(&mut self, level: LogLevel, message: &str) {
        let mut inner = self.0.borrow_mut();
        let leaked =
            inner.operation.secrets.iter().any(|secret| secret.len() >= 4 && message.contains(secret.as_str()));
        if leaked {
            inner.violate("the plugin logged a secret it was given");
        }
        inner.logs.push((level, message.to_owned()));
    }

    fn progress(&mut self, step: Step) {
        self.0.borrow_mut().progress.push(step);
    }

    fn load_state(&mut self) -> Option<State> {
        self.0.borrow().state.clone()
    }

    fn store_state(&mut self, state: State) -> Result<(), String> {
        let mut inner = self.0.borrow_mut();
        if state.data.len() > MAX_STATE_LEN {
            inner.violate("a state larger than 32 MiB");
            return Err(format!("a state is at most {MAX_STATE_LEN} bytes"));
        }
        inner.state = Some(state);
        Ok(())
    }

    fn consent_expires(&mut self, until: Date) {
        self.0.borrow_mut().consent = Some(until);
    }

    fn today(&mut self) -> Date {
        self.0.borrow().today
    }

    fn cancelled(&mut self) -> bool {
        self.0.borrow().cancelled
    }

    fn locale(&mut self) -> String {
        self.0.borrow().locale.clone()
    }

    fn send(&mut self, request: Request) -> Result<Response, HttpError> {
        let mut inner = self.0.borrow_mut();
        inner.requests.push(request.clone());
        if inner.cancelled {
            return Err(HttpError::Cancelled);
        }
        if inner.operation.requests >= MAX_REQUESTS {
            inner.violate("more requests than an operation may make");
            return Err(HttpError::LimitReached);
        }
        inner.operation.requests += 1;
        inner.check_request(&request)?;
        let body_len = request.body.as_ref().map_or(0, Vec::len) as u64;
        if inner.operation.bytes + body_len > MAX_BYTES {
            inner.violate("more bytes than an operation may send and receive");
            return Err(HttpError::LimitReached);
        }
        inner.operation.bytes += body_len;
        let recorded = RecordedRequest {
            method: request.method,
            url: request.url.clone(),
            headers: request.headers.iter().map(|h| (h.name.clone(), h.value.clone())).collect(),
            body: request.body.clone(),
        };
        let values: Vec<String> = inner.settings.iter().map(|setting| setting.value.clone()).collect();
        let extra = inner.replay.secret_fields().to_vec();
        let normalised =
            Scrubber::for_replay(literal_secrets(&inner.operation.secrets), &values, &extra).request(&recorded);
        let Some(response) = inner.replay.answer(&normalised) else {
            let method = crate::fixture::method_name(normalised.method);
            inner.violate(format!("no recorded exchange for {method} {}", normalised.url));
            return Err(HttpError::Refused(format!("no recorded exchange for {method} {}", normalised.url)));
        };
        if response.body.len() > MAX_RESPONSE {
            return Err(HttpError::TooLarge);
        }
        inner.operation.bytes += response.body.len() as u64;
        if inner.operation.bytes > MAX_BYTES {
            return Err(HttpError::TooLarge);
        }
        Ok(Response {
            status: response.status,
            headers: response.headers.into_iter().map(|(name, value)| Header { name, value }).collect(),
            body: response.body,
        })
    }

    fn secret(&mut self, kind: SecretKind, message: Option<&str>) -> Result<String, PromptError> {
        let mut inner = self.0.borrow_mut();
        inner.prompts.push(Asked::Secret(kind, message.map(str::to_owned)));
        let declared = match kind {
            SecretKind::Password => Credentials::Password,
            SecretKind::CredentialBundle => Credentials::CredentialBundle,
        };
        if inner.grant.kind != PluginKind::Aggregator || inner.grant.credentials != declared {
            inner.violate("the plugin asked for a secret it may not have (only an aggregator, of its declared kind)");
            return Err(PromptError::NotAllowed);
        }
        inner.check_message(message);
        inner.admit(0)?;
        inner.text_answer("for its secret")
    }

    fn secret_checked(&mut self, accepted: bool) {
        self.0.borrow_mut().secret_checks.push(accepted);
    }

    fn code(&mut self, channel: CodeChannel, message: Option<&str>) -> Result<String, PromptError> {
        let mut inner = self.0.borrow_mut();
        inner.prompts.push(Asked::Code(channel, message.map(str::to_owned)));
        inner.check_message(message);
        inner.admit(1)?;
        inner.text_answer("for a code")
    }

    fn approval(&mut self, message: Option<&str>) -> Result<(), PromptError> {
        let mut inner = self.0.borrow_mut();
        inner.prompts.push(Asked::Approval(message.map(str::to_owned)));
        inner.check_message(message);
        inner.admit(2)?;
        match inner.next_answer("for an approval") {
            Some(Answer::Approved) => Ok(()),
            Some(Answer::Cancel) | None => Err(PromptError::Cancelled),
            Some(Answer::TimedOut) => Err(PromptError::TimedOut),
            Some(other) => Err(inner.unexpected("an approval", &other)),
        }
    }

    fn open_link(&mut self, link: Link) -> Result<(), PromptError> {
        let mut inner = self.0.borrow_mut();
        inner.prompts.push(Asked::OpenLink(link));
        if !inner.grant.links.contains(&link) {
            inner.violate("the plugin asked to open a link its manifest doesn't declare");
            return Err(PromptError::NotAllowed);
        }
        inner.admit(3)?;
        match inner.next_answer("to open a link") {
            Some(Answer::Opened) => Ok(()),
            Some(Answer::Cancel) | None => Err(PromptError::Cancelled),
            Some(Answer::TimedOut) => Err(PromptError::TimedOut),
            Some(other) => Err(inner.unexpected("a link", &other)),
        }
    }

    fn interactive_login(&mut self, login_id: &str) -> Result<Vec<Cookie>, LoginError> {
        let mut inner = self.0.borrow_mut();
        inner.prompts.push(Asked::SignIn(login_id.to_owned()));
        if inner.grant.kind != PluginKind::Website || !inner.grant.logins.iter().any(|login| login == login_id) {
            inner.violate("the plugin asked for a sign-in its manifest doesn't declare");
            return Err(LoginError::Refused);
        }
        if inner.admit(4).is_err() {
            return Err(LoginError::Refused);
        }
        match inner.next_answer("to sign in") {
            Some(Answer::Cookies(cookies)) => {
                // Only the declared hosts' cookies come back.
                let hosts = inner.grant.hosts.clone();
                let ours = |cookie: &Cookie| {
                    let domain = cookie.domain.trim_start_matches('.');
                    hosts.iter().any(|host| host == domain || host.ends_with(&format!(".{domain}")))
                };
                let cookies: Vec<Cookie> = cookies.into_iter().filter(ours).collect();
                let values: Vec<String> = cookies.iter().map(|cookie| cookie.value.clone()).collect();
                inner.operation.secrets.extend(values);
                Ok(cookies)
            }
            Some(Answer::PageChanged) => Err(LoginError::PageChanged),
            Some(Answer::Cancel) | None => Err(LoginError::Cancelled),
            Some(Answer::TimedOut) => Err(LoginError::TimedOut),
            Some(other) => {
                inner.unexpected("a sign-in", &other);
                Err(LoginError::Cancelled)
            }
        }
    }
}
