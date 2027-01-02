/* bank_service.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The app's side of online banking. `BankService` (in `driver`) runs bank
// operations in the bank helper on the UI thread; the shell asks the
// user's questions and shows the progress for it (`BankShell`, in
// `shell`). This module itself holds what that decides and says without
// running anything: why an operation failed and how to tell the user
// (`BankFailure`), the bank's messages, whether a helper may run after its
// sandbox report (`sandbox_verdict`), and how a helper is started for a
// request: its environment (an allow list), its mode (the offline demo
// backend and the demo bank only in dev mode) and its arguments.

mod driver;
mod launcher;
mod progress;
mod shell;

pub use self::driver::{
    BankService, DocumentStore, Fetched, OutcomeRecorder, ProgressCancel, ProgressScope, SyncGuard,
};
// The tests' way of running helpers in-process (`BankService::with_launcher`);
// the app always starts the installed one (`PlatformLauncher`).
#[cfg(any(test, feature = "test-support"))]
pub use self::launcher::{HelperChannels, HelperLauncher, HelperProcess, WindowLauncher};
pub use self::progress::ProgressHold;
pub use self::shell::{
    Answering, BankNotice, BankShell, InlineStatus, ProgressView, Question, Reply, ScreenReadingFuture,
    SignInWindowFuture,
};

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use kontofux_banking::protocol::PROTOCOL_VERSION;
use kontofux_banking::sandbox::Protection;
use kontofux_banking::{BankError, BankErrorKind, ConnectionRef, OrderField, Request, RequestProblem, SetupRequest};
use kontofux_core::{offline_demo, BackendId, BankConnection, ConnectionKind, Database};

use crate::i18n::{gettext, ngettext};

/// Where dev mode finds the demo bank's certificate authority (the demo
/// bank's `var/tls/ca.der`).
pub const DEMO_BANK_CA_ENV_VAR: &str = "KONTOFUX_DEMOBANK_CA";

/// Why a bank operation didn't produce a response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BankFailure {
    /// Another bank operation is running.
    Busy,
    /// The operation needs the unlocked database.
    Locked,
    /// Online banking can't run here (the helper is missing, broken or from
    /// another build). The detail is for the log.
    Unavailable(String),
    /// Dev mode reaches only the local demo bank: its certificate isn't
    /// configured, or the request names another server.
    DemoBankOnly,
    /// The connection belongs to dev mode's offline demo bank, which runs
    /// only in dev mode: nothing was started.
    DemoOnly,
    /// The helper could apply none of its sandbox (neither Landlock nor
    /// seccomp), so it got no request: a compromised helper would have the
    /// user's files.
    NoSandbox,
    /// The user cancelled before the request was sent: nothing was.
    CancelledBeforeStart,
    /// An order was to be sent without the recorder of its outcome (only
    /// `BankService::run_recording` sends one): nothing was started.
    UnrecordedOrder,
    /// The request breaks the bank service protocol's rules (e.g. a fetch
    /// of no account), so no helper would take it: nothing was started.
    /// The detail is for the log.
    InvalidRequest(String),
    /// The request's connection was set up with another banking backend
    /// than the helper runs: only that one can read its login, so it was
    /// not sent (docs/architecture.md §10). Set the connection up again.
    OtherBackend,
    /// The login state the app holds doesn't fit the request; it was not
    /// sent. The detail is for the log.
    StateMismatch(String),
    /// The connection is a plugin's, and this build runs no plugins:
    /// nothing was started. Its accounts and transactions stay.
    NoPluginHost,
    /// Plugins only read accounts: the request (an order, statements,
    /// securities) was refused before anything started.
    NotForPlugins,
    /// "Allow Plugins" is off: nothing was started.
    PluginsOff,
    /// The connection's plugin is switched off: nothing was started.
    PluginOff,
    /// The connection's plugin is not installed: nothing was started.
    PluginMissing,
    /// The connection's plugin isn't approved, changed since it was, or its
    /// signer is no longer trusted: nothing was started.
    PluginNeedsApproval,
    /// The connection was set up with a plugin of another signer than the
    /// approved one: nothing was started; it must be set up again.
    PluginSignerChanged,
    /// The helper stopped or broke the protocol during the operation; its
    /// outcome is unknown.
    Interrupted(String),
    /// A quick local query took far too long and was stopped (only such
    /// queries are stopped by time, never anything sent to the bank).
    NotResponding,
    /// The operation failed.
    Bank(BankError),
}

impl fmt::Display for BankFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BankFailure::Busy => f.write_str("another bank operation is running"),
            BankFailure::Locked => f.write_str("the database is locked"),
            BankFailure::Unavailable(detail) => write!(f, "online banking unavailable: {detail}"),
            BankFailure::DemoBankOnly => write!(
                f,
                "dev mode only reaches the local demo bank: set {DEMO_BANK_CA_ENV_VAR} and use its server on this machine"
            ),
            BankFailure::DemoOnly => f.write_str("the offline demo bank's connection works only in dev mode"),
            BankFailure::NoSandbox => {
                f.write_str("online banking unavailable: the bank helper can't be sandboxed here")
            }
            BankFailure::CancelledBeforeStart => f.write_str("cancelled before the request was sent"),
            BankFailure::UnrecordedOrder => f.write_str("an order is sent only with its outcome recorder; not sent"),
            BankFailure::InvalidRequest(detail) => write!(f, "the request breaks the protocol, not sent: {detail}"),
            BankFailure::OtherBackend => f.write_str("the connection belongs to another banking backend"),
            BankFailure::StateMismatch(detail) => write!(f, "the login state doesn't fit the request: {detail}"),
            BankFailure::NoPluginHost => f.write_str("the connection uses a plugin, and this build runs no plugins"),
            BankFailure::NotForPlugins => f.write_str("plugins only read accounts; the request was refused"),
            BankFailure::PluginsOff => f.write_str("plugins are not allowed"),
            BankFailure::PluginOff => f.write_str("the connection's plugin is switched off"),
            BankFailure::PluginMissing => f.write_str("the connection's plugin is not installed"),
            BankFailure::PluginNeedsApproval => f.write_str("the connection's plugin is not the approved one"),
            BankFailure::PluginSignerChanged => {
                f.write_str("the connection was set up with a plugin of another signer than the approved one")
            }
            BankFailure::Interrupted(detail) => write!(f, "bank operation interrupted: {detail}"),
            BankFailure::NotResponding => f.write_str("the bank helper stopped responding"),
            BankFailure::Bank(error) => write!(f, "{error}"),
        }
    }
}

/// Who refused a connection's login, for the wording of its failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counterpart {
    /// The user's bank (FinTS, the demo banks).
    Bank,
    /// The website or account-information service a plugin reads.
    Provider,
}

impl Counterpart {
    /// Who a connection of `kind` talks to.
    pub fn of(kind: &ConnectionKind) -> Self {
        if kind.plugin().is_some() {
            Counterpart::Provider
        } else {
            Counterpart::Bank
        }
    }
}

impl BankFailure {
    /// A message for the user (translated, without technical details),
    /// worded for a bank's connection: for a failure that may come from a
    /// plugin's connection, see [`Self::user_message_for`].
    pub fn user_message(&self) -> String {
        self.user_message_for(Counterpart::Bank)
    }

    /// A message for the user about a connection to `counterpart`: a
    /// refused login or a blocked access names the bank or the provider.
    pub fn user_message_for(&self, counterpart: Counterpart) -> String {
        match self {
            BankFailure::Busy => gettext("Another bank operation is still running."),
            BankFailure::Locked => gettext("Unlock your database first."),
            BankFailure::Unavailable(_) => {
                gettext("Online banking is not available: the bank helper could not be started.")
            }
            BankFailure::DemoBankOnly => gettext(
                "In demo mode, online banking only works with the demo bank on this computer. Start it, set KONTOFUX_DEMOBANK_CA to its certificate (var/tls/ca.der) and use its server address.",
            ),
            BankFailure::DemoOnly => gettext(
                "This bank connection belongs to the demo mode. It only works when Kontofux is started with --dev.",
            ),
            BankFailure::NoSandbox => gettext(
                "Online banking is not available: this system cannot isolate the bank helper from your files. See About Kontofux → Troubleshooting.",
            ),
            BankFailure::CancelledBeforeStart => gettext("The operation was cancelled."),
            BankFailure::UnrecordedOrder => gettext("The order could not be stored, so it was not sent."),
            BankFailure::InvalidRequest(_) => gettext("Kontofux could not make this request, so nothing was sent."),
            BankFailure::OtherBackend => gettext(
                "This bank connection was set up with another online banking component than Kontofux uses now. Remove the connection and set it up again; your accounts and transactions stay.",
            ),
            BankFailure::StateMismatch(_) => {
                gettext("The online banking data in your database could not be used.")
            }
            BankFailure::NoPluginHost => gettext(
                "This bank connection uses a plugin, and this version of Kontofux can't run plugins. Its accounts and transactions stay.",
            ),
            BankFailure::NotForPlugins => {
                gettext("Plugin connections only read accounts and transactions. This can't be done with them.")
            }
            BankFailure::PluginsOff => gettext(
                "Plugins are turned off. Turn on “Allow Plugins” in Preferences → Plugins to use this connection. Its accounts and transactions stay.",
            ),
            BankFailure::PluginOff => gettext(
                "The plugin of this connection is turned off. Turn it on in Preferences → Plugins to use the connection. Its accounts and transactions stay.",
            ),
            BankFailure::PluginMissing => gettext(
                "The plugin of this connection is not installed. Install it again to use the connection. Its accounts and transactions stay.",
            ),
            BankFailure::PluginNeedsApproval => gettext(
                "The plugin of this connection has changed or is not approved. Check it in Preferences → Plugins.",
            ),
            BankFailure::PluginSignerChanged => gettext(
                "This connection was set up with a plugin from another author than the approved one. Set up the connection again; its accounts and transactions stay.",
            ),
            BankFailure::Interrupted(_) => gettext("The connection to the bank helper was lost unexpectedly."),
            BankFailure::NotResponding => {
                gettext("The bank helper stopped responding, so the operation was stopped. Please try again.")
            }
            BankFailure::Bank(error) => match error.kind {
                BankErrorKind::Cancelled => gettext("The operation was cancelled."),
                BankErrorKind::TimedOut => {
                    gettext("The operation was stopped because a question was not answered in time.")
                }
                BankErrorKind::Busy => gettext("Another bank operation is still running."),
                BankErrorKind::Unsupported => gettext("This operation is not supported yet."),
                BankErrorKind::Network => gettext(
                    "Could not connect to the bank. Check your internet connection and the bank's server address.",
                ),
                BankErrorKind::Security => {
                    gettext("The bank's server could not be verified, so no connection was made.")
                }
                BankErrorKind::BadCredentials => match counterpart {
                    Counterpart::Bank => gettext("The bank did not accept the login name or PIN."),
                    Counterpart::Provider => gettext("The provider did not accept the login or the credentials."),
                },
                BankErrorKind::AccessBlocked => match counterpart {
                    Counterpart::Bank => {
                        gettext("The bank has blocked access for this login. Only your bank can unblock it.")
                    }
                    Counterpart::Provider => {
                        gettext("The provider has blocked access for this login. Only the provider can unblock it.")
                    }
                },
                BankErrorKind::ProductNotRegistered => gettext(
                    "This build of Kontofux has no FinTS registration, so it does not connect to banks: they only admit finance software registered with the German banking industry. The builds the Kontofux project publishes are registered.",
                ),
                BankErrorKind::TanMethodRequired => gettext(
                    "Your bank wants a TAN method chosen for this login first. Choose one in Bank Connections → TAN Method, then try again.",
                ),
                BankErrorKind::LoginDataChanged => gettext(
                    "Your bank has changed the login data for this connection. Set up the connection again with the new login name or customer ID.",
                ),
                BankErrorKind::Rejected => gettext("The bank rejected the request."),
                BankErrorKind::TanRefused => gettext("The TAN was not accepted, or the approval was refused."),
                BankErrorKind::OrdersUnsettled => gettext(
                    "Kontofux can't send further orders until you have checked the payment orders whose outcome is unknown. Open Payment Orders and record what your account shows.",
                ),
                BankErrorKind::Stale => gettext(
                    "Your bank's parameters changed after you reviewed the order. Nothing was sent: review it again.",
                ),
                BankErrorKind::NotFound => gettext("The bank login or account was not found."),
                BankErrorKind::InvalidRequest => match error.problem {
                    Some(problem) => request_problem_text(problem),
                    None => gettext("Your bank's rules for this account don't allow this request."),
                },
                BankErrorKind::Protocol => gettext("The bank helper did not respond correctly."),
                BankErrorKind::InvalidState => gettext("The online banking data in your database could not be used."),
                BankErrorKind::Unavailable => gettext("Online banking is not available on this system."),
                BankErrorKind::NotSaved => gettext(
                    "Kontofux could not save your data, so nothing was sent to the bank. Make sure there is free disk space, then try again.",
                ),
                BankErrorKind::Backend => gettext("The banking backend reported an error."),
                BankErrorKind::PluginOutdated => gettext(
                    "The website has changed and the plugin can't read it any more. Update the plugin, or import a file from the website meanwhile.",
                ),
                BankErrorKind::HumanCheckRequired => gettext(
                    "The website asked for a check that Kontofux can't answer automatically. Try again later, or import a file from the website.",
                ),
                BankErrorKind::ConsentExpired => gettext(
                    "Your access at the provider has expired. Renew it on the provider's website, then sync again.",
                ),
                BankErrorKind::RateLimited => {
                    gettext("The provider is receiving too many requests right now. Try again later.")
                }
                BankErrorKind::ServiceUnavailable => {
                    gettext("The provider's service is not available right now. Try again later.")
                }
            },
        }
    }
}

/// What to change about a request the bank's rules refused, as a whole
/// sentence (with the bank's limit where it announced one).
pub fn request_problem_text(problem: RequestProblem) -> String {
    match problem {
        RequestProblem::NotAccepted => {
            gettext("The name, IBAN or BIC contains characters or a format your bank doesn't accept for SEPA payments.")
        }
        RequestProblem::NotAnInternalRecipient => {
            gettext("Your bank didn't confirm that it takes internal transfers to this account. You can send a normal transfer instead.")
        }
        RequestProblem::CharacterNotAccepted { field, character, position } => {
            let what = match field {
                OrderField::OrderingName => gettext("Your account's holder name"),
                OrderField::PayeeName => gettext("The payee's name"),
                OrderField::Purpose => gettext("The purpose"),
                OrderField::EntryName => gettext("The name of the entry"),
            };
            // Translators: {field} is e.g. "The purpose", {character} the
            // character, {position} its position counted from 1.
            gettext("{field} contains “{character}” (character {position}), which can't be sent to your bank.")
                .replace("{field}", &what)
                .replace("{character}", &character.to_string())
                .replace("{position}", &position.saturating_add(1).to_string())
        }
        RequestProblem::PurposeTooLong { max_len: Some(max) } => ngettext(
            "The purpose is too long for your bank: it accepts at most {max} character, as sent (umlauts and ß are spelled out).",
            "The purpose is too long for your bank: it accepts at most {max} characters, as sent (umlauts and ß are spelled out).",
            max,
        )
        .replace("{max}", &max.to_string()),
        RequestProblem::PurposeTooLong { max_len: None } => gettext("The purpose is too long for your bank."),
        RequestProblem::NameTooLong { max_len: Some(max) } => ngettext(
            "The payee's name is too long for your bank: it accepts at most {max} character.",
            "The payee's name is too long for your bank: it accepts at most {max} characters.",
            max,
        )
        .replace("{max}", &max.to_string()),
        RequestProblem::NameTooLong { max_len: None } => gettext("The payee's name is too long for your bank."),
        RequestProblem::ScheduleNotOffered => {
            gettext("Your bank doesn't offer this schedule (interval or execution day) for standing orders.")
        }
        RequestProblem::ExecutionDateNotAllowed { earliest, latest } => {
            let mut text = gettext("Your bank doesn't accept this execution date.");
            if let Some(earliest) = earliest {
                text.push(' ');
                text.push_str(&gettext("The earliest is {date}.").replace("{date}", &crate::dates::format_date(earliest)));
            }
            if let Some(latest) = latest {
                text.push(' ');
                text.push_str(&gettext("The latest is {date}.").replace("{date}", &crate::dates::format_date(latest)));
            }
            text
        }
        RequestProblem::NotChangeable(part) => {
            // Translators: {part} is e.g. "the amount".
            gettext("Your bank doesn't let you change {part} of this standing order.")
                .replace("{part}", &standing_order_part_text(part))
        }
        RequestProblem::ListedEntryChanged => {
            gettext("Your bank's list no longer has the entry exactly as you saw it. Fetch the list again and look at it first.")
        }
        RequestProblem::UnknownFormat => {
            gettext("The file's format isn't recognised. Kontofux reads camt, MT940, MT942, OFX and QIF statements.")
        }
        RequestProblem::AmbiguousDateOrder => {
            gettext("The file's dates can be read with the day or with the month first. Choose which one is right.")
        }
    }
}

/// A part of a standing order, as part of a sentence.
fn standing_order_part_text(part: kontofux_core::StandingOrderPart) -> String {
    use kontofux_core::StandingOrderPart as Part;
    match part {
        Part::PayeeName => gettext("the recipient's name"),
        Part::PayeeAccount => gettext("the recipient's IBAN or BIC"),
        Part::Amount => gettext("the amount"),
        Part::Purpose => gettext("the purpose"),
        Part::FirstExecution => gettext("the first execution"),
        Part::Period => gettext("the frequency"),
        Part::Cycle => gettext("the interval"),
        Part::ExecutionDay => gettext("the day of execution"),
        Part::LastExecution => gettext("the last execution"),
    }
}

impl BankFailure {
    /// Whether the failure came before the request reached a helper, so
    /// nothing was sent to the bank.
    pub fn sent_nothing(&self) -> bool {
        match self {
            BankFailure::Busy
            | BankFailure::Locked
            | BankFailure::Unavailable(_)
            | BankFailure::DemoBankOnly
            | BankFailure::DemoOnly
            | BankFailure::NoSandbox
            | BankFailure::CancelledBeforeStart
            | BankFailure::UnrecordedOrder
            | BankFailure::InvalidRequest(_)
            | BankFailure::OtherBackend
            | BankFailure::StateMismatch(_)
            | BankFailure::NoPluginHost
            | BankFailure::NotForPlugins
            | BankFailure::PluginsOff
            | BankFailure::PluginOff
            | BankFailure::PluginMissing
            | BankFailure::PluginNeedsApproval
            | BankFailure::PluginSignerChanged => true,
            BankFailure::Interrupted(_) | BankFailure::NotResponding | BankFailure::Bank(_) => false,
        }
    }

    /// Whether the user cancelled the operation (before or after it was
    /// sent).
    pub fn is_cancelled(&self) -> bool {
        match self {
            BankFailure::CancelledBeforeStart => true,
            BankFailure::Bank(error) => error.kind == BankErrorKind::Cancelled,
            _ => false,
        }
    }

    /// What the bank itself said about the failure, if anything: untrusted
    /// plain text, never markup.
    pub fn bank_message(&self) -> Option<&str> {
        match self {
            BankFailure::Bank(error) => error.bank_message.as_deref(),
            _ => None,
        }
    }
}

/// The name Kontofux has for the stored connection `connection` refers to.
pub fn connection_name(database: &Database, connection: &ConnectionRef) -> Option<String> {
    stored_connections(database, connection).next().map(|stored| stored.name.clone())
}

/// The stored bank connections `connection` names: its login (backend
/// reference, bank code and user id; for a plugin's, the plugin, its signer
/// and the login's settings).
pub(crate) fn stored_connections<'a>(
    database: &'a Database,
    connection: &'a ConnectionRef,
) -> impl Iterator<Item = &'a BankConnection> + Clone {
    let same_login = |stored: &ConnectionKind| match (stored, &connection.kind) {
        (ConnectionKind::FinTsPinTan(login), ConnectionKind::FinTsPinTan(wanted)) => {
            login.bank_code == wanted.bank_code && login.user_id == wanted.user_id
        }
        (ConnectionKind::Plugin(login), ConnectionKind::Plugin(wanted)) => login == wanted,
        (ConnectionKind::FinTsPinTan(_), ConnectionKind::Plugin(_))
        | (ConnectionKind::Plugin(_), ConnectionKind::FinTsPinTan(_)) => false,
    };
    database.bank_connections.iter().filter(move |stored| {
        stored.backend_ref.is_some() && stored.backend_ref == connection.backend_ref && same_login(&stored.kind)
    })
}

/// The backend the stored connection `connection` names belongs to: the
/// offline demo backend if any such connection is the demo's (fail
/// closed), else the first one's; `None` if none is stored.
pub fn stored_backend<'a>(database: &'a Database, connection: &'a ConnectionRef) -> Option<&'a BackendId> {
    let mut backends = stored_connections(database, connection).map(|stored| &stored.backend);
    backends.clone().find(|backend| is_offline_demo(backend)).or_else(|| backends.next())
}

/// Whether `backend` is dev mode's offline demo backend.
fn is_offline_demo(backend: &BackendId) -> bool {
    backend.as_str() == offline_demo::BACKEND_ID
}

/// Most bank messages kept from one operation: a dialog has room for a few.
const MAX_BANK_MESSAGES: usize = 8;

/// A message of the bank to the user (untrusted plain text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankMessage {
    pub subject: String,
    pub text: String,
}

/// Adds `message` to an operation's `messages`, unless it is there already
/// (a bank repeats its notice in every dialog) or there are enough.
pub fn keep_bank_message(messages: &mut Vec<BankMessage>, message: BankMessage) {
    if !messages.contains(&message) && messages.len() < MAX_BANK_MESSAGES {
        messages.push(message);
    }
}

/// The heading and body of the dialog showing the bank's `messages`.
pub fn bank_messages_texts(messages: &[BankMessage]) -> (String, String) {
    let heading = ngettext("Message from Your Bank", "Messages from Your Bank", messages.len() as u32);
    let body = messages
        .iter()
        .map(|message| match (message.subject.trim(), message.text.trim()) {
            ("", text) => text.to_owned(),
            (subject, "") => subject.to_owned(),
            (subject, text) => format!("{subject}\n{text}"),
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    (heading, body)
}

/// What to do with a helper after its sandbox report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxVerdict {
    Run,
    /// Run, and tell the user that protection is reduced.
    RunAndTell,
    Refuse,
}

/// The verdict for `protection`, given whether reduced protection was
/// already told in this run.
pub fn sandbox_verdict(protection: Protection, already_told: bool) -> SandboxVerdict {
    match protection {
        Protection::Full => SandboxVerdict::Run,
        Protection::Reduced | Protection::TurnedOff if already_told => SandboxVerdict::Run,
        Protection::Reduced | Protection::TurnedOff => SandboxVerdict::RunAndTell,
        Protection::None => SandboxVerdict::Refuse,
    }
}

/// Environment variables the helper gets from the app's environment: what
/// it reads itself (its log filter and sandbox switch), locale and time
/// zone. Nothing else reaches the process that parses the bank's data: no
/// tokens, bus, agent or p11-kit server addresses, no paths, no trust-store
/// overrides (`SSL_CERT_FILE`, `SSL_CERT_DIR`, which the helper refuses),
/// no variables that change the libraries' behaviour (`SSLKEYLOGFILE`,
/// `LD_*`, `TMPDIR`). The helper's sandbox policy (`kontofux-sandbox`,
/// Linux only) names the same variables; a test of the GNOME app keeps the
/// two equal.
const HELPER_ENVIRONMENT: &[&str] = &["KONTOFUX_LOG", "KONTOFUX_BANK_HELPER_SANDBOX", "LANG", "LANGUAGE", "TZ"];

/// The helper's environment (name and value) from the app's.
pub fn helper_environment(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    vars.into_iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| HELPER_ENVIRONMENT.contains(&name) || name.starts_with("LC_"))
        })
        .collect()
}

/// The demo bank's certificate authority, from the value of
/// [`DEMO_BANK_CA_ENV_VAR`]: an absolute path, else none.
pub fn demo_bank_ca(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// Dev mode's demo bank for the helper of `request`: the certificate
/// authority `ca` it trusts, alone. Outside dev mode none. A request that
/// names a bank server needs the certificate and may name only servers on
/// this machine (fail closed); so does a bank lookup, which only the demo
/// bank's directory answers in dev mode. Others get it if it is set.
pub fn demo_bank_for(request: &Request, dev_mode: bool, ca: Option<PathBuf>) -> Result<Option<PathBuf>, BankFailure> {
    if !dev_mode {
        return Ok(None);
    }
    let servers = request.server_urls();
    if servers.is_empty() {
        let lookup = matches!(request, Request::Setup(SetupRequest::LookupBank { .. }));
        return if lookup && ca.is_none() { Err(BankFailure::DemoBankOnly) } else { Ok(ca) };
    }
    if ca.is_none() || !servers.iter().all(|url| kontofux_core::fints::is_loopback_server(url)) {
        return Err(BankFailure::DemoBankOnly);
    }
    Ok(ca)
}

/// How the helper of a request runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperMode {
    /// The kontofux-fints backend with the system's trusted certificates.
    Banks,
    /// Dev mode: the kontofux-fints backend trusting only the demo bank's
    /// certificate authority at this path, and only loopback servers.
    DemoBank(PathBuf),
    /// Dev mode: the offline demo backend, for the demo connection; no
    /// network at all.
    OfflineDemo,
    /// The plugin host, running the plugin whose connections have
    /// `backend` (`plugin-<id>`); `demo` in dev mode (demo plugins, and the
    /// plugin reaches only the loopback test server or nothing).
    Plugin { backend: BackendId, demo: bool },
}

/// The helper mode of `request`, whose connection belongs to `backend` as
/// the database has it (`None`: no connection, or none stored). A
/// connection of the offline demo backend runs in it, only in dev mode
/// (outside it the request fails before any helper starts); every other
/// request as [`demo_bank_for`] says, with the certificate `ca` in dev mode.
/// A plugin's login is never the bank helper's: its requests fail before
/// any helper starts ([`BankFailure::NoPluginHost`]), so nothing of them
/// reaches it.
pub fn helper_mode(
    request: &Request,
    backend: Option<&BackendId>,
    dev_mode: bool,
    ca: Option<PathBuf>,
) -> Result<HelperMode, BankFailure> {
    if request.connection_kind().is_some_and(|kind| kind.plugin().is_some()) {
        return Err(BankFailure::NoPluginHost);
    }
    match backend {
        Some(backend) if is_offline_demo(backend) => {
            if dev_mode {
                Ok(HelperMode::OfflineDemo)
            } else {
                Err(BankFailure::DemoOnly)
            }
        }
        _ => Ok(demo_bank_for(request, dev_mode, ca)?.map_or(HelperMode::Banks, HelperMode::DemoBank)),
    }
}

/// Whether a helper started in `mode` runs the backend that mode is for:
/// the offline demo backend exactly when it was asked for.
pub fn runs_expected_backend(mode: &HelperMode, backend: &BackendId) -> bool {
    match mode {
        HelperMode::Plugin { backend: expected, .. } => backend == expected,
        _ => is_offline_demo(backend) == (*mode == HelperMode::OfflineDemo),
    }
}

/// The helper's arguments besides the program: protocol, what its sandbox
/// lets it reach (nothing for a request that never talks to the bank, else
/// the request's bank server ports) and, in dev mode, the demo bank's
/// certificate; for the offline demo backend only that (no network at
/// all). The plugin host gets the protocol, `--offline` for a request
/// that never reaches the service and `--demo` in dev mode.
pub fn helper_arguments(request: &Request, mode: &HelperMode) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--protocol".into(), PROTOCOL_VERSION.to_string().into()];
    let demo_bank = match mode {
        HelperMode::Banks => None,
        HelperMode::DemoBank(ca) => Some(ca.as_path()),
        HelperMode::OfflineDemo => {
            args.push("--demo-offline".into());
            return args;
        }
        HelperMode::Plugin { demo, .. } => {
            if !request.contacts_bank() {
                args.push("--offline".into());
            }
            if *demo {
                args.push("--demo".into());
            }
            return args;
        }
    };
    if request.contacts_bank() {
        // 443 is always allowed, except to the demo bank, which gets only
        // the ports named.
        let named = |port: &u16| demo_bank.is_some() || *port != kontofux_core::fints::HTTPS_PORT;
        for port in request.server_ports().into_iter().filter(named) {
            args.extend(["--connect-port".into(), port.to_string().into()]);
        }
    } else {
        args.push("--offline".into());
    }
    if let Some(ca) = demo_bank {
        args.extend(["--demo-bank".into(), ca.as_os_str().to_owned()]);
    }
    args
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn message(subject: &str, text: &str) -> BankMessage {
        BankMessage { subject: subject.into(), text: text.into() }
    }

    #[test]
    fn the_banks_messages_are_shown_once_each_and_bounded() {
        let mut messages = Vec::new();
        keep_bank_message(&mut messages, message("Hinweis", "Neue AGB"));
        keep_bank_message(&mut messages, message("Hinweis", "Neue AGB"));
        keep_bank_message(&mut messages, message("", "Wartung am Sonntag"));
        assert_eq!(messages.len(), 2, "a repeated message is kept once");
        let (heading, body) = bank_messages_texts(&messages);
        assert_eq!(heading, "Messages from Your Bank");
        assert_eq!(body, "Hinweis\nNeue AGB\n\nWartung am Sonntag");
        assert_eq!(bank_messages_texts(&messages[..1]).0, "Message from Your Bank");
        for n in 0..2 * MAX_BANK_MESSAGES {
            keep_bank_message(&mut messages, message("Nr.", &n.to_string()));
        }
        assert_eq!(messages.len(), MAX_BANK_MESSAGES);
    }

    #[test]
    fn every_failure_has_a_message() {
        let kinds = [
            BankErrorKind::Cancelled,
            BankErrorKind::TimedOut,
            BankErrorKind::Busy,
            BankErrorKind::Unsupported,
            BankErrorKind::Network,
            BankErrorKind::Security,
            BankErrorKind::BadCredentials,
            BankErrorKind::AccessBlocked,
            BankErrorKind::ProductNotRegistered,
            BankErrorKind::Rejected,
            BankErrorKind::TanRefused,
            BankErrorKind::OrdersUnsettled,
            BankErrorKind::Stale,
            BankErrorKind::NotFound,
            BankErrorKind::InvalidRequest,
            BankErrorKind::InvalidState,
            BankErrorKind::Unavailable,
            BankErrorKind::Protocol,
            BankErrorKind::NotSaved,
            BankErrorKind::Backend,
            BankErrorKind::PluginOutdated,
            BankErrorKind::HumanCheckRequired,
            BankErrorKind::ConsentExpired,
            BankErrorKind::RateLimited,
            BankErrorKind::ServiceUnavailable,
        ];
        for kind in kinds {
            let failure = BankFailure::Bank(BankError::new(kind, "secret detail"));
            let message = failure.user_message();
            assert!(!message.is_empty() && !message.contains("secret"), "{kind:?}");
        }
        for failure in [
            BankFailure::Busy,
            BankFailure::Locked,
            BankFailure::Unavailable("detail".into()),
            BankFailure::DemoBankOnly,
            BankFailure::DemoOnly,
            BankFailure::NoSandbox,
            BankFailure::CancelledBeforeStart,
            BankFailure::UnrecordedOrder,
            BankFailure::InvalidRequest("detail".into()),
            BankFailure::OtherBackend,
            BankFailure::StateMismatch("detail".into()),
            BankFailure::NoPluginHost,
            BankFailure::NotForPlugins,
            BankFailure::PluginsOff,
            BankFailure::PluginOff,
            BankFailure::PluginMissing,
            BankFailure::PluginNeedsApproval,
            BankFailure::PluginSignerChanged,
            BankFailure::Interrupted("detail".into()),
            BankFailure::NotResponding,
        ] {
            assert!(!failure.user_message().contains("detail"));
        }
    }

    /// A refused login or a blocked access names who refused it: the bank
    /// of a FinTS connection (its words unchanged), the provider of a
    /// plugin's; every other failure reads the same for both.
    #[test]
    fn a_refused_login_names_the_bank_or_the_provider_by_the_connection_s_kind() {
        let fints = ConnectionKind::FinTsPinTan(login("https://bank.example/fints"));
        let plugin = ConnectionKind::Plugin(kontofux_core::plugin::PluginLogin {
            plugin: kontofux_core::plugin::PluginId::new("card").unwrap(),
            signer: kontofux_core::plugin::SignerId::from_bytes([1; 32]),
            settings: kontofux_core::plugin::PluginSettings::default(),
        });
        assert_eq!(Counterpart::of(&fints), Counterpart::Bank);
        assert_eq!(Counterpart::of(&plugin), Counterpart::Provider);
        let text = |kind, counterpart| BankFailure::Bank(BankError::new(kind, "x")).user_message_for(counterpart);
        assert_eq!(
            text(BankErrorKind::BadCredentials, Counterpart::Bank),
            "The bank did not accept the login name or PIN."
        );
        assert_eq!(
            text(BankErrorKind::AccessBlocked, Counterpart::Bank),
            "The bank has blocked access for this login. Only your bank can unblock it."
        );
        assert_eq!(
            text(BankErrorKind::BadCredentials, Counterpart::Provider),
            "The provider did not accept the login or the credentials."
        );
        assert_eq!(
            text(BankErrorKind::AccessBlocked, Counterpart::Provider),
            "The provider has blocked access for this login. Only the provider can unblock it."
        );
        let failure = BankFailure::Bank(BankError::new(BankErrorKind::BadCredentials, "x"));
        assert_eq!(failure.user_message(), failure.user_message_for(Counterpart::Bank), "a bank's by default");
        for kind in [BankErrorKind::Network, BankErrorKind::ConsentExpired, BankErrorKind::NotFound] {
            assert_eq!(text(kind, Counterpart::Bank), text(kind, Counterpart::Provider), "{kind:?}");
        }
    }

    /// The registration is built into the bank helper: a build without one
    /// says so instead of sending the user to Preferences.
    #[test]
    fn a_build_without_a_registration_says_so() {
        let message = BankFailure::Bank(BankError::new(BankErrorKind::ProductNotRegistered, "x")).user_message();
        assert!(message.starts_with("This build of Kontofux has no FinTS registration"), "{message}");
        assert!(!message.contains("Preferences"));
    }

    #[test]
    fn a_helper_without_sandbox_gets_no_request_and_reduced_protection_is_told_once() {
        assert_eq!(sandbox_verdict(Protection::Full, false), SandboxVerdict::Run);
        assert_eq!(sandbox_verdict(Protection::Reduced, false), SandboxVerdict::RunAndTell);
        assert_eq!(sandbox_verdict(Protection::Reduced, true), SandboxVerdict::Run);
        assert_eq!(sandbox_verdict(Protection::TurnedOff, false), SandboxVerdict::RunAndTell);
        assert_eq!(sandbox_verdict(Protection::None, false), SandboxVerdict::Refuse);
        assert_eq!(sandbox_verdict(Protection::None, true), SandboxVerdict::Refuse);
    }

    #[test]
    fn the_helper_gets_only_allow_listed_variables() {
        let vars = [
            ("LANG", "de_DE.UTF-8"),
            ("LC_MONETARY", "de_DE.UTF-8"),
            ("TZ", "Europe/Berlin"),
            ("KONTOFUX_LOG", "debug"),
            ("KONTOFUX_BANK_HELPER_SANDBOX", "off"),
            ("HOME", "/home/u"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("P11_KIT_SERVER_ADDRESS", "unix:path=/run/flatpak/p11-kit/pkcs11"),
            ("SSL_CERT_FILE", "/tmp/ca.pem"),
            ("SSL_CERT_DIR", "/tmp/certs"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("SSH_AUTH_SOCK", "/run/user/1000/ssh"),
            ("GITHUB_TOKEN", "secret"),
            ("SSLKEYLOGFILE", "/tmp/keys"),
            ("LD_PRELOAD", "/tmp/x.so"),
            ("TMPDIR", "/tmp"),
            ("PATH", "/usr/bin"),
        ];
        let env = helper_environment(vars.iter().map(|(name, value)| (OsString::from(name), OsString::from(value))));
        assert_eq!(
            env,
            [
                ("LANG", "de_DE.UTF-8"),
                ("LC_MONETARY", "de_DE.UTF-8"),
                ("TZ", "Europe/Berlin"),
                ("KONTOFUX_LOG", "debug"),
                ("KONTOFUX_BANK_HELPER_SANDBOX", "off"),
            ]
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        );
    }

    #[test]
    fn the_helper_is_told_which_ports_to_allow() {
        let version = PROTOCOL_VERSION.to_string();
        let args = helper_arguments(&sync("https://fints.example:8443/"), &HelperMode::Banks);
        assert_eq!(args, ["--protocol", &version, "--connect-port", "8443"].map(OsString::from));
        let args = helper_arguments(&sync("https://fints.example/"), &HelperMode::Banks);
        assert_eq!(args, ["--protocol", &version].map(OsString::from), "443 is always allowed");
    }

    #[test]
    fn the_plugin_host_is_told_only_what_reaches_and_dev_mode() {
        let version = PROTOCOL_VERSION.to_string();
        let backend = BackendId::new("plugin-card").unwrap();
        let mode = |demo| HelperMode::Plugin { backend: backend.clone(), demo };
        let login = kontofux_core::plugin::PluginLogin {
            plugin: kontofux_core::plugin::PluginId::new("card").unwrap(),
            signer: kontofux_core::plugin::SignerId::from_bytes([1; 32]),
            settings: kontofux_core::plugin::PluginSettings::default(),
        };
        let refresh = kontofux_banking::Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts {
            connection: ConnectionRef {
                kind: kontofux_core::ConnectionKind::Plugin(login),
                backend_ref: Some("p1.AAECAwQFBgcICQoLDA0ODw".into()),
            },
        });
        assert_eq!(helper_arguments(&refresh, &mode(false)), ["--protocol", &version].map(OsString::from));
        assert_eq!(helper_arguments(&refresh, &mode(true)), ["--protocol", &version, "--demo"].map(OsString::from));
        assert_eq!(
            helper_arguments(&Request::Capabilities, &mode(true)),
            ["--protocol", &version, "--offline", "--demo"].map(OsString::from)
        );
    }

    #[test]
    fn a_request_that_never_talks_to_the_bank_gets_no_network() {
        let version = PROTOCOL_VERSION.to_string();
        let create = kontofux_banking::Request::Setup(kontofux_banking::SetupRequest::CreateLogin {
            name: "Bank".into(),
            kind: kontofux_core::ConnectionKind::FinTsPinTan(login("https://fints.example:8443/")),
            login: None,
        });
        assert_eq!(
            helper_arguments(&create, &HelperMode::Banks),
            ["--protocol", &version, "--offline"].map(OsString::from)
        );
        let ca = Path::new("/home/dev/kontofux-demobank/var/tls/ca.der");
        assert_eq!(
            helper_arguments(&Request::Capabilities, &HelperMode::DemoBank(ca.into())),
            ["--protocol", &version, "--offline", "--demo-bank", ca.to_str().unwrap()].map(OsString::from)
        );
    }

    #[test]
    fn the_demo_bank_helper_gets_its_certificate_and_only_the_ports_named() {
        let ca = Path::new("/home/dev/kontofux-demobank/var/tls/ca.der");
        let version = PROTOCOL_VERSION.to_string();
        let args = helper_arguments(&sync("https://127.0.0.1:443/fints/demo"), &HelperMode::DemoBank(ca.into()));
        assert_eq!(
            args,
            ["--protocol", &version, "--connect-port", "443", "--demo-bank", ca.to_str().unwrap()].map(OsString::from)
        );
    }

    fn login(url: &str) -> kontofux_core::FinTsPinTan {
        kontofux_core::FinTsPinTan {
            bank_code: "99912345".into(),
            bic: None,
            server_url: url.into(),
            user_id: "alice".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        }
    }

    fn sync(url: &str) -> Request {
        let connection = ConnectionRef {
            kind: kontofux_core::ConnectionKind::FinTsPinTan(login(url)),
            backend_ref: Some("1".into()),
        };
        Request::Setup(SetupRequest::RefreshAccounts { connection })
    }

    #[test]
    fn dev_mode_reaches_only_the_demo_bank() {
        let ca = || Some(PathBuf::from("/srv/demobank/ca.der"));
        let demo = sync("https://127.0.0.1:3443/fints/demo");
        assert_eq!(demo_bank_for(&demo, true, ca()), Ok(ca()));
        assert_eq!(demo_bank_for(&demo, true, None), Err(BankFailure::DemoBankOnly), "no certificate, no banking");
        let real = sync("https://fints.example.com/");
        assert_eq!(demo_bank_for(&real, true, ca()), Err(BankFailure::DemoBankOnly), "never a real bank");
        // Nothing to reach: offline requests run with or without it.
        assert_eq!(demo_bank_for(&Request::Capabilities, true, None), Ok(None));
        assert_eq!(demo_bank_for(&Request::Capabilities, true, ca()), Ok(ca()));
        // Outside dev mode there is no demo bank.
        assert_eq!(demo_bank_for(&real, false, ca()), Ok(None));
    }

    /// Regression: without the certificate, a lookup ran in a helper
    /// without the demo bank's directory and found nothing, without saying
    /// why.
    #[test]
    fn a_dev_mode_lookup_needs_the_demo_bank() {
        let ca = || Some(PathBuf::from("/srv/demobank/ca.der"));
        let lookup = Request::Setup(SetupRequest::LookupBank { country: "DE".into(), bank_code: "99912345".into() });
        assert_eq!(demo_bank_for(&lookup, true, None), Err(BankFailure::DemoBankOnly));
        assert_eq!(demo_bank_for(&lookup, true, ca()), Ok(ca()));
        assert_eq!(demo_bank_for(&lookup, false, None), Ok(None));
    }

    fn demo_sync() -> Request {
        let connection = ConnectionRef { kind: offline_demo::connection_kind(), backend_ref: Some("demo".into()) };
        Request::Setup(SetupRequest::RefreshAccounts { connection })
    }

    fn plugin_login() -> ConnectionKind {
        plugin_login_of(1, "erika")
    }

    fn plugin_login_of(signer: u8, user: &str) -> ConnectionKind {
        use kontofux_core::plugin::{PluginId, PluginLogin, PluginSetting, PluginSettings, SignerId};
        ConnectionKind::Plugin(PluginLogin {
            plugin: PluginId::new("demo").unwrap(),
            signer: SignerId::from_bytes([signer; 32]),
            settings: PluginSettings::new([PluginSetting { key: "user".into(), value: user.into() }]).unwrap(),
        })
    }

    /// A plugin connection is found only by exactly its login: the same
    /// reference with another signer or other settings, or a FinTS login,
    /// names none.
    #[test]
    fn a_plugin_connection_is_found_by_exactly_its_login() {
        let plugin = BackendId::new("plugin-demo").unwrap();
        let mut database = Database::default();
        database.add_bank_connection("Card".into(), plugin_login(), plugin.clone(), Some("p1.a".into()));
        let named = |kind: ConnectionKind| ConnectionRef { kind, backend_ref: Some("p1.a".into()) };
        assert_eq!(stored_backend(&database, &named(plugin_login())), Some(&plugin));
        assert_eq!(connection_name(&database, &named(plugin_login())).as_deref(), Some("Card"));
        let fints = ConnectionKind::FinTsPinTan(login("https://fints.example/"));
        for other in [plugin_login_of(2, "erika"), plugin_login_of(1, "max"), fints] {
            assert_eq!(stored_backend(&database, &named(other.clone())), None, "{other:?}");
        }
    }

    /// Whatever the database says the connection's backend is, in either
    /// mode: no bank helper starts for a plugin's login.
    #[test]
    fn a_plugin_login_never_starts_the_bank_helper() {
        let plugin = BackendId::new("plugin-demo").unwrap();
        let fints = BackendId::new("kontofux-fints").unwrap();
        let demo = BackendId::new(offline_demo::BACKEND_ID).unwrap();
        let connection = ConnectionRef { kind: plugin_login(), backend_ref: Some("p1.x".into()) };
        let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection });
        let create = Request::Setup(SetupRequest::CreateLogin {
            name: "Card".into(),
            kind: plugin_login(),
            login: Some("p1.AAECAwQFBgcICQoLDA0ODw".into()),
        });
        for request in [refresh, create] {
            for backend in [None, Some(&plugin), Some(&fints), Some(&demo)] {
                for dev_mode in [false, true] {
                    let ca = dev_mode.then(|| PathBuf::from("/srv/demobank/ca.der"));
                    let mode = helper_mode(&request, backend, dev_mode, ca);
                    assert_eq!(mode, Err(BankFailure::NoPluginHost), "{backend:?} {dev_mode}");
                }
            }
        }
    }

    /// The demo connection runs in the offline demo backend, only in dev
    /// mode; everything else as before, in both modes.
    #[test]
    fn the_helper_mode_follows_the_connection_s_backend_and_dev_mode() {
        let ca = || Some(PathBuf::from("/srv/demobank/ca.der"));
        let demo = BackendId::new(offline_demo::BACKEND_ID).unwrap();
        let fints = BackendId::new("kontofux-fints").unwrap();
        let loopback = sync("https://127.0.0.1:3443/fints/demo");
        let real = sync("https://fints.example.com/");
        for (request, backend, dev_mode, ca, expected) in [
            (demo_sync(), Some(&demo), true, None, Ok(HelperMode::OfflineDemo)),
            (demo_sync(), Some(&demo), true, ca(), Ok(HelperMode::OfflineDemo)),
            (demo_sync(), Some(&demo), false, None, Err(BankFailure::DemoOnly)),
            (demo_sync(), Some(&demo), false, ca(), Err(BankFailure::DemoOnly)),
            // A demo connection's server never reaches a bank otherwise.
            (demo_sync(), Some(&fints), true, ca(), Err(BankFailure::DemoBankOnly)),
            (demo_sync(), None, true, ca(), Err(BankFailure::DemoBankOnly)),
            (real.clone(), Some(&fints), false, None, Ok(HelperMode::Banks)),
            (real.clone(), None, false, ca(), Ok(HelperMode::Banks)),
            (real, Some(&fints), true, ca(), Err(BankFailure::DemoBankOnly)),
            (loopback.clone(), Some(&fints), true, ca(), Ok(HelperMode::DemoBank(ca().unwrap()))),
            (loopback, Some(&fints), true, None, Err(BankFailure::DemoBankOnly)),
            (Request::Capabilities, None, true, None, Ok(HelperMode::Banks)),
            (Request::Capabilities, None, false, None, Ok(HelperMode::Banks)),
        ] {
            assert_eq!(helper_mode(&request, backend, dev_mode, ca), expected, "{request:?} {backend:?} {dev_mode}");
        }
    }

    #[test]
    fn the_offline_demo_helper_gets_no_network_and_nothing_else() {
        let version = PROTOCOL_VERSION.to_string();
        let expected = ["--protocol", &version, "--demo-offline"].map(OsString::from);
        assert_eq!(helper_arguments(&demo_sync(), &HelperMode::OfflineDemo), expected, "talks to the \"bank\"");
        assert_eq!(helper_arguments(&Request::Capabilities, &HelperMode::OfflineDemo), expected);
    }

    #[test]
    fn a_helper_must_run_the_backend_it_was_started_for() {
        let demo = BackendId::new(offline_demo::BACKEND_ID).unwrap();
        let fints = BackendId::new("kontofux-fints").unwrap();
        assert!(runs_expected_backend(&HelperMode::OfflineDemo, &demo));
        assert!(runs_expected_backend(&HelperMode::Banks, &fints));
        assert!(runs_expected_backend(&HelperMode::DemoBank("/ca.der".into()), &fints));
        assert!(!runs_expected_backend(&HelperMode::OfflineDemo, &fints));
        assert!(!runs_expected_backend(&HelperMode::Banks, &demo));
        assert!(!runs_expected_backend(&HelperMode::DemoBank("/ca.der".into()), &demo));
        let plugin = BackendId::new("plugin-card").unwrap();
        let mode = HelperMode::Plugin { backend: plugin.clone(), demo: false };
        assert!(runs_expected_backend(&mode, &plugin));
        assert!(!runs_expected_backend(&mode, &BackendId::new("plugin-other").unwrap()));
        assert!(!runs_expected_backend(&mode, &fints) && !runs_expected_backend(&mode, &demo));
    }

    /// The backend of a request's connection comes from the database; a
    /// login the demo connection shares with another one counts as the
    /// demo's.
    #[test]
    fn the_connection_s_backend_is_looked_up_fail_closed() {
        let demo = BackendId::new(offline_demo::BACKEND_ID).unwrap();
        let fints = BackendId::new("kontofux-fints").unwrap();
        let mut database = Database::default();
        let real = ConnectionRef {
            kind: ConnectionKind::FinTsPinTan(login("https://fints.example/")),
            backend_ref: Some("1".into()),
        };
        database.add_bank_connection("Bank".into(), real.kind.clone(), fints.clone(), Some("1".into()));
        assert_eq!(stored_backend(&database, &real), Some(&fints));
        let Request::Setup(SetupRequest::RefreshAccounts { connection: demo_connection }) = demo_sync() else {
            unreachable!()
        };
        assert_eq!(stored_backend(&database, &demo_connection), None, "not stored");

        database.add_bank_connection("Copy".into(), demo_connection.kind.clone(), fints.clone(), Some("demo".into()));
        database.add_bank_connection("Demo".into(), demo_connection.kind.clone(), demo.clone(), Some("demo".into()));
        assert_eq!(stored_backend(&database, &demo_connection), Some(&demo));
        assert_eq!(connection_name(&database, &demo_connection).as_deref(), Some("Copy"), "the first one's name");
    }

    #[test]
    fn the_demo_bank_certificate_is_named_by_an_absolute_path() {
        // Absolute on every system: `/srv/ca.der` has no drive on Windows.
        let absolute = std::env::temp_dir().join("ca.der");
        assert!(absolute.is_absolute());
        assert_eq!(demo_bank_ca(Some(absolute.clone().into())), Some(absolute));
        assert_eq!(demo_bank_ca(Some("ca.der".into())), None);
        assert_eq!(demo_bank_ca(Some("".into())), None);
        assert_eq!(demo_bank_ca(None), None);
    }
}
