/* prompt.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Kontofux's own model of user interaction during a bank operation.
//!
//! A backend asks the user through [`Prompt`]s (which block the operation
//! until an [`Answer`] arrives) and reports progress through [`Event`]s
//! (which don't). Every backend maps its library's dialogs onto these types;
//! the UI only ever sees these.
//!
//! All text in prompts and events may come from the bank and is untrusted:
//! the UI shows it as plain text, never as markup. Headings, labels and
//! choices are single lines, other text messages ([`crate::display`]); an
//! [`crate::Operation`] makes them so before they leave the backend
//! ([`Prompt::make_displayable`], [`Event::make_displayable`]) and
//! validation refuses anything else.

use kontofux_model::{Date, PayeeVerification};
use serde::{Deserialize, Serialize};

use crate::display;
use crate::hhd::FlickerCode;
use crate::image::TanImage;
use crate::secret::Secret;
use crate::validate::{self, ensure, Validate};

/// How serious a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// A request for the PIN of an online banking login. The app words the
/// dialog itself and names the connection from its own data; `text` is the
/// backend's, shown below. No other secret is ever asked for (but a plugin
/// login's credential bundle, [`CredentialPrompt`]): a helper
/// taken over by bank data can't ask for the database password in a dialog
/// of Kontofux's (`docs/threat-model.md` §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretPrompt {
    pub text: String,
    /// Minimum length in characters (0 = none).
    pub min_len: u32,
    /// Maximum length in bytes.
    pub max_len: u32,
    /// Only digits are expected.
    pub numeric: bool,
    /// The login this PIN belongs to, as the backend's reference to it
    /// ([`crate::ConnectionRef::backend_ref`]), if the backend is sure of
    /// it. The app answers such a prompt from a PIN the user had it remember for
    /// exactly that connection (see `kontofux_banking_app::remembered_pin`).
    pub login: Option<String>,
}

/// A request for the credential bundle of a plugin login (e.g. an API key
/// and private key for an account-information service), at most
/// [`validate::MAX_CREDENTIAL_LEN`] bytes. Only a plugin's request may ask
/// it, and only for its own login: the app answers it from what the user
/// stored with the connection, never from anything else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialPrompt {
    /// The plugin's own message about it, one plain line of at most
    /// [`validate::MAX_PLUGIN_MESSAGE_LEN`] bytes (may be empty). Kontofux
    /// words the question itself; this is shown below it as the plugin's.
    pub message: String,
    /// The login (its reference) whose bundle it is.
    pub login: String,
}

/// A plugin's request to open one of the pages its approval declares
/// (renew or revoke the consent with its service, its help). Only the
/// link's kind travels: the app takes the address from the approval it
/// keeps, never from the plugin, and opens it only if the user agrees
/// ([`Answer::Approved`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkPrompt {
    pub link: crate::plugin::PluginLink,
}

/// A website plugin's sign-in in Kontofux's sign-in window
/// ([`crate::sign_in`]). Only the id of one of the logins its approval
/// declares travels: the app takes the addresses, the form's fields, the
/// user name and the remembered password from the approved manifest and
/// the connection, never from the plugin. At most one per operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInPrompt {
    pub login: String,
}

/// How a sign-in ([`Prompt::SignIn`]) ended, besides [`Answer::Cancel`].
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignInAnswer {
    /// Signed in: the cookies of the plugin's declared hosts.
    SignedIn(crate::sign_in::Cookies),
    /// Nobody finished the sign-in in time.
    TimedOut,
    /// The form page lacked a declared field and the sign-in wasn't
    /// finished: the website changed.
    PageChanged,
    /// A certificate error, or the page left the declared hosts.
    Refused,
    /// No sign-in window here (or in this mode).
    Unavailable,
}

/// How a TAN challenge is to be presented.
///
/// chipTAN codes are the encoded flicker payload (hex digits, see
/// [`crate::hhd`]); they are only valid if
/// [`FlickerCode::from_payload`] accepts them, so the UI can always
/// derive the start code and data for manual entry.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TanChallenge {
    /// The TAN reaches the user some other way (smsTAN, pushTAN app, …);
    /// the prompt's text is the bank's challenge.
    Text,
    /// chipTAN with manual entry: the user types the start code (and data)
    /// into the TAN generator. With `code`, the UI shows its parts;
    /// without, the prompt's text has them.
    ChipTanManual { code: Option<String> },
    /// chipTAN optical: `code` is shown as a flicker graphic, its parts as
    /// a fallback for manual entry.
    Flicker { code: String },
    /// photoTAN or chipTAN QR: the image to show, decoded by the backend
    /// (in the helper's sandbox), so the app runs no image decoder.
    Image(TanImage),
    /// A challenge Kontofux can't present (e.g. an image in an unsupported
    /// format, or a TAN method needing a card reader). The text may still
    /// help the user.
    Unsupported,
}

impl std::fmt::Debug for TanChallenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text => f.write_str("Text"),
            Self::ChipTanManual { code } => {
                f.debug_struct("ChipTanManual").field("len", &code.as_ref().map(String::len)).finish()
            }
            Self::Flicker { code } => f.debug_struct("Flicker").field("len", &code.len()).finish(),
            Self::Image(image) => f.debug_tuple("Image").field(image).finish(),
            Self::Unsupported => f.write_str("Unsupported"),
        }
    }
}

/// A request for a TAN.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TanPrompt {
    /// The bank's instructions/challenge text.
    pub text: String,
    pub challenge: TanChallenge,
    /// The TAN medium (device, phone number, …) the bank expects the TAN
    /// from, as the bank names it.
    pub medium: Option<String>,
    /// The bank's Verification of Payee of the order this TAN authorises,
    /// when it needs no confirmation of its own: shown with the challenge.
    pub payee_check: Option<PayeeCheck>,
    /// Minimum length in characters (0 = none).
    pub min_len: u32,
    /// Maximum length in bytes.
    pub max_len: u32,
    /// Only digits are expected.
    pub numeric: bool,
    /// The user may skip it ([`Answer::Skip`]): the operation goes on
    /// without what the TAN was for.
    pub skippable: bool,
}

/// "Approve this in your banking app" (decoupled SCA, e.g. pushTAN 2.0).
/// The UI brings its own instructions. The prompt stays open while the
/// backend asks the bank whether the user approved, on the bank's schedule
/// ([`crate::Operation::await_approval`]); the backend closes it when the
/// bank has the approval. The user can ask for a check at once
/// ([`Answer::CheckNow`]) or give up ([`Answer::Cancel`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecoupledPrompt {
    /// The bank's message about this approval (may be empty).
    pub text: String,
    /// How many more checks the bank allows, if it limits them.
    pub polls_left: Option<u32>,
    /// The backend checks by itself; otherwise only when the user asks.
    pub automatic: bool,
    /// The user asked for a check and the bank didn't have the approval
    /// yet; this asks again for the same approval.
    pub retry: bool,
    /// The bank's Verification of Payee of the order being approved, shown
    /// next to the request.
    pub payee_check: Option<PayeeCheck>,
    /// The user may skip it ([`Answer::Skip`]): the operation goes on
    /// without what the approval was for.
    pub skippable: bool,
}

/// A Verification of Payee result as the bank reported it: the finding
/// and the bank's own words about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayeeCheck {
    /// What the bank found; `None` if it answered the check but no result
    /// could be read: neither a match nor a problem it found.
    pub result: Option<PayeeVerification>,
    /// The bank's text about the result (e.g. why the check wasn't
    /// possible), if any. Plain text.
    pub detail: String,
}

/// The bank wants the result of its Verification of Payee confirmed before
/// the order is authorized: [`Answer::Approved`] goes on, [`Answer::Cancel`]
/// stops it.
///
/// For anything but a verified match ([`Self::is_warning`]: the name doesn't
/// match the account holder, nearly matches, couldn't be checked, wasn't
/// confirmed, or the result couldn't be read) going on means sending it
/// anyway, and the risk of paying the wrong person is the user's. The UI must
/// make "cancel" the safe, easy choice then: no default answer, the approving
/// choice styled destructive, and a plain warning that the money may reach
/// someone else and can't be recalled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayeeVerificationPrompt {
    /// The bank's notice about authorising despite the result, exactly as
    /// the bank words it (plain text; may be empty). Must be shown before
    /// the user decides.
    pub bank_message: String,
    /// The check's result for the payee. With a close match the bank may
    /// name the account holder.
    pub check: PayeeCheck,
}

impl PayeeVerificationPrompt {
    /// Whether the user is warned: always, unless the bank verified that the
    /// name matches.
    pub fn is_warning(&self) -> bool {
        self.check.result != Some(PayeeVerification::Match)
    }
}

/// Something the user must answer before the operation can continue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Prompt {
    Secret(SecretPrompt),
    Tan(TanPrompt),
    Decoupled(DecoupledPrompt),
    PayeeVerification(PayeeVerificationPrompt),
    Credential(CredentialPrompt),
    OpenLink(LinkPrompt),
    SignIn(SignInPrompt),
}

/// The user's answer to a [`Prompt`].
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    /// For [`Prompt::Secret`] and [`Prompt::Tan`].
    Secret(Secret),
    /// For [`Prompt::Credential`]: the bundle, never empty.
    Credential(Secret),
    /// For [`Prompt::PayeeVerification`]: go on (send anyway). For
    /// [`Prompt::OpenLink`]: the page was opened.
    Approved,
    /// For [`Prompt::Decoupled`]: the user says they approved; ask the bank
    /// now (as soon as the bank allows).
    CheckNow,
    /// The user declined to answer, which cancels the operation. Valid for
    /// every prompt.
    Cancel,
    /// The user skipped a prompt that [may be skipped](Prompt::is_skippable):
    /// the operation goes on without what the prompt was for.
    Skip,
    /// For [`Prompt::SignIn`].
    SignIn(SignInAnswer),
}

/// Non-blocking information about a running operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    /// The bank's own text for the user's operation log (plain text). Only
    /// the bank's words: what the backend itself has to say is a typed
    /// event the app words in the user's language.
    Log { severity: Severity, text: String },
    /// The backend left part of what the bank listed out.
    LeftOut(LeftOut),
    /// The last answer to a prompt never reached the bank; the backend asks
    /// again.
    AnswerNotDelivered,
    /// The bank accepted or rejected the PIN last given for `login` (the
    /// value of [`SecretPrompt::login`]). Lets the app store a PIN only once
    /// the bank accepted it and delete a stored one the bank rejected.
    PinChecked { login: String, accepted: bool },
    /// A message of the bank to the user, untrusted plain text; the app
    /// shows the operation's messages when it is over.
    BankMessage { subject: String, text: String },
    /// What the operation turns to now, for the app to name it. A fetch
    /// reports each account's turn.
    Progress(Progress),
    /// A plugin of an account-information service says that the user's
    /// consent at its service ends on `until` (from about two weeks
    /// before), so the app can remind them to renew it. Only from a
    /// plugin's operation; the last one of an operation counts.
    ConsentExpires { until: Date },
}

/// A step of a fetch, or of sending an order ([`Event::Progress`]). Accounts are named by their
/// index in the request, so only the app words them, from its own data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Progress {
    /// Logging in, before anything is fetched or an order is sent. Until the
    /// next step, what the bank asks for is not about the order.
    LoggingIn,
    /// The balances, transactions or securities of account `account` of
    /// [`crate::FetchRequest::accounts`].
    AccountData { account: u32 },
    /// The standing orders the bank holds for account `account` of
    /// [`crate::FetchRequest::held_orders`].
    StandingOrders { account: u32 },
    /// The transfers on a later date it holds for that account.
    ScheduledTransfers { account: u32 },
    /// The new electronic statements of account `account` of
    /// [`crate::FetchRequest::statements`] or
    /// [`crate::StatementsRequest::accounts`].
    Statements { account: u32 },
    /// The payees the login trusts, read to compare them before an order on
    /// one of them is sent
    /// ([`crate::OrderRequest::compared_list`]). Until
    /// [`Progress::Order`], what the bank asks for is not about the order.
    TrustedPayees,
    /// The order itself, after the login and what was read before it.
    Order,
    /// The exemption orders of the login, read as [`Progress::TrustedPayees`]
    /// are.
    ExemptionOrders,
}

/// What a backend left out of a list of the bank's ([`Event::LeftOut`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeftOut {
    /// Accounts of the bank's list the backend can't use.
    Accounts,
    /// Standing orders or scheduled transfers beyond the most the app
    /// shows ([`crate::validate::MAX_HELD_ORDERS`]): `count` of them.
    OrdersBeyondLimit { count: u32 },
    /// Standing orders or scheduled transfers the backend can't read:
    /// `count` of them.
    UnreadableOrders { count: u32 },
    /// The bank cut its list of standing orders or scheduled transfers
    /// short: it may hold more.
    OrdersCutShort,
}

impl Prompt {
    /// Whether `answer` is a valid answer to this prompt: of the right kind
    /// and within the prompt's limits. [`Answer::Cancel`] always is.
    pub fn accepts(&self, answer: &Answer) -> bool {
        match (self, answer) {
            (_, Answer::Cancel) => true,
            (Prompt::Secret(p), Answer::Secret(s)) => text_fits(s.expose(), p.min_len, p.max_len, p.numeric),
            (Prompt::Tan(p), Answer::Secret(s)) => text_fits(s.expose(), p.min_len, p.max_len, p.numeric),
            (Prompt::Credential(_), Answer::Credential(s)) => credential_fits(s.expose()),
            (Prompt::Decoupled(_), Answer::CheckNow)
            | (Prompt::PayeeVerification(_), Answer::Approved)
            | (Prompt::OpenLink(_), Answer::Approved)
            | (Prompt::SignIn(_), Answer::SignIn(_)) => true,
            (_, Answer::Skip) => self.is_skippable(),
            _ => false,
        }
    }

    /// Whether the user may skip it ([`Answer::Skip`]).
    pub fn is_skippable(&self) -> bool {
        match self {
            Prompt::Tan(p) => p.skippable,
            Prompt::Decoupled(p) => p.skippable,
            Prompt::Secret(_)
            | Prompt::PayeeVerification(_)
            | Prompt::Credential(_)
            | Prompt::OpenLink(_)
            | Prompt::SignIn(_) => false,
        }
    }
}

/// Makes `text` a valid line ([`crate::display::line()`]).
fn fit_line(text: &mut String) {
    *text = display::line(text, display::MAX_LINE);
}

/// Makes `text` a valid message ([`crate::display::message`]).
fn fit_message(text: &mut String) {
    *text = display::message(text, display::MAX_MESSAGE);
}

impl Prompt {
    /// Makes the prompt's text fit for display ([`crate::display`]):
    /// names single lines, other text messages, both bounded. Nothing else
    /// changes (limits, codes, logins, images).
    pub fn make_displayable(&mut self) {
        match self {
            Prompt::Secret(p) => fit_message(&mut p.text),
            Prompt::Tan(p) => {
                fit_message(&mut p.text);
                if let Some(medium) = &mut p.medium {
                    fit_line(medium);
                }
                if let Some(check) = &mut p.payee_check {
                    check.make_displayable();
                }
            }
            Prompt::Decoupled(p) => {
                fit_message(&mut p.text);
                if let Some(check) = &mut p.payee_check {
                    check.make_displayable();
                }
            }
            Prompt::PayeeVerification(p) => {
                fit_message(&mut p.bank_message);
                p.check.make_displayable();
            }
            Prompt::Credential(p) => p.message = display::line(&p.message, validate::MAX_PLUGIN_MESSAGE_LEN),
            Prompt::OpenLink(_) | Prompt::SignIn(_) => {}
        }
    }
}

impl PayeeCheck {
    /// Makes the texts fit for display: the account holder's name a line,
    /// the detail a message.
    fn make_displayable(&mut self) {
        if let Some(PayeeVerification::CloseMatch { suggested_name: Some(name) }) = &mut self.result {
            fit_line(name);
        }
        fit_message(&mut self.detail);
    }
}

impl Event {
    /// Makes the event's text fit for display, like
    /// [`Prompt::make_displayable`].
    pub fn make_displayable(&mut self) {
        match self {
            Event::Log { text, .. } => fit_message(text),
            Event::BankMessage { subject, text } => {
                fit_line(subject);
                fit_message(text);
            }
            Event::LeftOut(_)
            | Event::AnswerNotDelivered
            | Event::PinChecked { .. }
            | Event::Progress(_)
            | Event::ConsentExpires { .. } => {}
        }
    }
}

/// Whether `text` is a valid answer for a prompt with these limits: at
/// least `min_len` characters, at most `max_len` bytes, no NUL, and only
/// ASCII digits if `numeric`. The UI uses this to enable its "Continue"
/// button; [`Prompt::accepts`] applies the same rule.
pub fn text_fits(text: &str, min_len: u32, max_len: u32, numeric: bool) -> bool {
    text.len() <= max_len as usize
        && text.chars().count() >= min_len as usize
        && !text.contains('\0')
        && (!numeric || text.chars().all(|c| c.is_ascii_digit()))
}

/// Whether `bundle` is a valid answer to a [`Prompt::Credential`]: not
/// empty, at most [`validate::MAX_CREDENTIAL_LEN`] bytes, no NUL.
pub fn credential_fits(bundle: &str) -> bool {
    !bundle.is_empty() && text_fits(bundle, 0, validate::MAX_CREDENTIAL_LEN as u32, false)
}

fn length_bounds(field: &'static str, min: u32, max: u32, limit: usize) -> validate::Result {
    ensure(max >= 1 && max as usize <= limit, field, "maximum length out of range")?;
    ensure(min <= max, field, "minimum length above maximum")
}

impl Validate for SecretPrompt {
    fn validate(&self) -> validate::Result {
        validate::message("secret.text", &self.text)?;
        validate::opt_short("secret.login", &self.login)?;
        length_bounds("secret.length", self.min_len, self.max_len, validate::MAX_SECRET_LEN)
    }
}

impl Validate for CredentialPrompt {
    fn validate(&self) -> validate::Result {
        validate::line_within("credential.message", &self.message, validate::MAX_PLUGIN_MESSAGE_LEN)?;
        validate::reference("credential.login", &self.login)
    }
}

impl Validate for PayeeCheck {
    fn validate(&self) -> validate::Result {
        validate::message("payee.detail", &self.detail)?;
        match &self.result {
            Some(PayeeVerification::CloseMatch { suggested_name }) => {
                validate::opt_line("payee.suggested_name", suggested_name)
            }
            _ => Ok(()),
        }
    }
}

impl Validate for TanPrompt {
    fn validate(&self) -> validate::Result {
        validate::message("tan.text", &self.text)?;
        validate::opt_line("tan.medium", &self.medium)?;
        self.payee_check.as_ref().map_or(Ok(()), Validate::validate)?;
        length_bounds("tan.length", self.min_len, self.max_len, validate::MAX_SECRET_LEN)?;
        match &self.challenge {
            TanChallenge::Text | TanChallenge::Unsupported | TanChallenge::ChipTanManual { code: None } => Ok(()),
            TanChallenge::Flicker { code } | TanChallenge::ChipTanManual { code: Some(code) } => {
                validate::short("tan.chiptan", code)?;
                ensure(FlickerCode::from_payload(code).is_ok(), "tan.chiptan", "not a valid chipTAN code")
            }
            TanChallenge::Image(image) => image.validate(),
        }
    }
}

impl Validate for DecoupledPrompt {
    fn validate(&self) -> validate::Result {
        validate::message("decoupled.text", &self.text)?;
        self.payee_check.as_ref().map_or(Ok(()), Validate::validate)
    }
}

impl Validate for PayeeVerificationPrompt {
    fn validate(&self) -> validate::Result {
        validate::message("payee.bank_message", &self.bank_message)?;
        self.check.validate()
    }
}

impl Validate for Prompt {
    fn validate(&self) -> validate::Result {
        match self {
            Prompt::Secret(p) => p.validate(),
            Prompt::Tan(p) => p.validate(),
            Prompt::Decoupled(p) => p.validate(),
            Prompt::PayeeVerification(p) => p.validate(),
            Prompt::Credential(p) => p.validate(),
            Prompt::OpenLink(_) => Ok(()),
            Prompt::SignIn(p) => ensure(crate::plugin::is_login_id(&p.login), "sign_in.login", "not a login id"),
        }
    }
}

impl Validate for Answer {
    fn validate(&self) -> validate::Result {
        match self {
            Answer::Secret(secret) => validate::text("answer.secret", secret.expose(), validate::MAX_SECRET_LEN),
            Answer::Credential(bundle) => {
                validate::ensure(!bundle.is_empty(), "answer.credential", "empty")?;
                validate::text("answer.credential", bundle.expose(), validate::MAX_CREDENTIAL_LEN)
            }
            Answer::SignIn(SignInAnswer::SignedIn(cookies)) => cookies.validate(),
            Answer::SignIn(_) | Answer::Approved | Answer::CheckNow | Answer::Cancel | Answer::Skip => Ok(()),
        }
    }
}

impl Validate for Event {
    fn validate(&self) -> validate::Result {
        match self {
            Event::Log { text, .. } => validate::message("log.text", text),
            Event::LeftOut(_) | Event::AnswerNotDelivered | Event::Progress(_) | Event::ConsentExpires { .. } => Ok(()),
            Event::PinChecked { login, .. } => validate::short("pin.login", login),
            Event::BankMessage { subject, text } => {
                validate::line("bank_message.subject", subject)?;
                validate::message("bank_message.text", text)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential_prompt() -> Prompt {
        Prompt::Credential(CredentialPrompt {
            message: "Your key from the provider's web app".into(),
            login: "p1.x".into(),
        })
    }

    /// A link prompt is answered only by opening the page or cancelling.
    #[test]
    fn a_link_prompt_takes_only_opened_or_cancel() {
        let prompt = Prompt::OpenLink(LinkPrompt { link: crate::plugin::PluginLink::Help });
        assert!(prompt.accepts(&Answer::Approved) && prompt.accepts(&Answer::Cancel));
        for answer in [Answer::Skip, Answer::CheckNow, Answer::Secret(Secret::new("x".into()))] {
            assert!(!prompt.accepts(&answer), "{answer:?}");
        }
        assert!(prompt.validate().is_ok());
    }

    /// A sign-in is answered only with how it ended (or Cancel); it names
    /// a login id, nothing else; its cookies are bounded like the window's.
    #[test]
    fn a_sign_in_takes_only_its_own_answer() {
        let prompt = Prompt::SignIn(SignInPrompt { login: "main".into() });
        assert!(prompt.validate().is_ok());
        assert!(prompt.accepts(&Answer::Cancel) && prompt.accepts(&Answer::SignIn(SignInAnswer::TimedOut)));
        assert!(prompt.accepts(&Answer::SignIn(SignInAnswer::SignedIn(Default::default()))));
        for answer in [Answer::Skip, Answer::Approved, Answer::Secret(Secret::new("x".into()))] {
            assert!(!prompt.accepts(&answer), "{answer:?}");
        }
        assert!(!prompt.is_skippable());
        for login in ["", "Main", "https://evil.test/", "a b"] {
            assert!(Prompt::SignIn(SignInPrompt { login: login.into() }).validate().is_err(), "{login:?}");
        }
        assert!(!Prompt::OpenLink(LinkPrompt { link: crate::plugin::PluginLink::Help })
            .accepts(&Answer::SignIn(SignInAnswer::Refused)));
    }

    /// A credential bundle has its own limit, larger than a PIN's; nothing
    /// else may be that long.
    #[test]
    fn a_credential_bundle_has_its_own_limit() {
        let prompt = credential_prompt();
        let bundle = |len: usize| Secret::new("k".repeat(len));
        assert!(prompt.accepts(&Answer::Credential(bundle(validate::MAX_CREDENTIAL_LEN))));
        assert!(!prompt.accepts(&Answer::Credential(bundle(validate::MAX_CREDENTIAL_LEN + 1))));
        assert!(!prompt.accepts(&Answer::Credential(bundle(0))));
        assert!(!prompt.accepts(&Answer::Credential(Secret::new("a\0b".into()))));
        assert!(!prompt.accepts(&Answer::Secret(bundle(10))), "only the bundle answers it");
        assert!(prompt.accepts(&Answer::Cancel));
        assert!(!prompt.accepts(&Answer::Skip) && !prompt.is_skippable());
        assert!(!Prompt::Secret(secret_prompt()).accepts(&Answer::Credential(bundle(4))));

        assert!(Answer::Credential(bundle(validate::MAX_CREDENTIAL_LEN)).validate().is_ok());
        assert!(Answer::Credential(bundle(validate::MAX_CREDENTIAL_LEN + 1)).validate().is_err());
        assert!(Answer::Credential(bundle(0)).validate().is_err());
        assert!(Answer::Secret(bundle(validate::MAX_SECRET_LEN + 1)).validate().is_err(), "a PIN stays at 1 KiB");
        const { assert!(validate::MAX_CREDENTIAL_LEN > validate::MAX_SECRET_LEN) };
    }

    /// The plugin's message is one plain line of at most 512 bytes, for its
    /// own login only.
    #[test]
    fn a_credential_prompt_carries_one_short_plain_line() {
        let with = |message: &str, login: &str| CredentialPrompt { message: message.into(), login: login.into() };
        assert!(with("", "p1.x").validate().is_ok());
        assert!(with(&"m".repeat(validate::MAX_PLUGIN_MESSAGE_LEN), "p1.x").validate().is_ok());
        assert!(with(&"m".repeat(validate::MAX_PLUGIN_MESSAGE_LEN + 1), "p1.x").validate().is_err());
        for bad in ["two\nlines", "bidi \u{202E}", "zero\u{200B}width", "tab\there"] {
            assert!(with(bad, "p1.x").validate().is_err(), "{bad:?}");
        }
        assert!(with("ok", "").validate().is_err(), "names a login");

        let mut long = Prompt::Credential(with(&format!("{}\nmore", "m".repeat(600)), "p1.x"));
        long.make_displayable();
        let Prompt::Credential(fitted) = &long else { unreachable!() };
        assert!(fitted.message.len() <= validate::MAX_PLUGIN_MESSAGE_LEN && !fitted.message.contains('\n'));
        assert!(long.validate().is_ok());
    }

    fn secret_prompt() -> SecretPrompt {
        SecretPrompt { text: "Enter the PIN".into(), min_len: 4, max_len: 8, numeric: false, login: Some("7".into()) }
    }

    #[test]
    fn secret_answers_must_fit_the_length_limits() {
        let prompt = Prompt::Secret(secret_prompt());
        let answer = |s: &str| Answer::Secret(Secret::new(s.to_owned()));
        assert!(prompt.accepts(&answer("1234")));
        assert!(prompt.accepts(&answer("12345678")));
        assert!(!prompt.accepts(&answer("123")));
        assert!(!prompt.accepts(&answer("123456789")));
        // Minimum in characters, maximum in bytes.
        assert!(prompt.accepts(&answer("äöüß")));
        assert!(!prompt.accepts(&answer("äöüßä")));
        assert!(!prompt.accepts(&answer("12\u{0}3")));
    }

    #[test]
    fn numeric_prompts_only_accept_digits() {
        let prompt = Prompt::Secret(SecretPrompt { numeric: true, ..secret_prompt() });
        assert!(prompt.accepts(&Answer::Secret(Secret::new("1234".into()))));
        assert!(!prompt.accepts(&Answer::Secret(Secret::new("12a4".into()))));
    }

    #[test]
    fn answers_must_match_the_prompt_kind() {
        let prompt = Prompt::Secret(secret_prompt());
        assert!(!prompt.accepts(&Answer::CheckNow));
        assert!(!prompt.accepts(&Answer::Approved));
        assert!(prompt.accepts(&Answer::Cancel));
        let decoupled = Prompt::Decoupled(decoupled_prompt());
        assert!(decoupled.accepts(&Answer::CheckNow));
        assert!(!decoupled.accepts(&Answer::Approved), "approving is the bank's to tell");
        assert!(!decoupled.accepts(&Answer::Secret(Secret::new("1".into()))));
        let payee = Prompt::PayeeVerification(payee_prompt(None));
        assert!(payee.accepts(&Answer::Approved));
        assert!(!payee.accepts(&Answer::CheckNow));
        assert!(payee.accepts(&Answer::Cancel));
        assert!(!payee.accepts(&Answer::Secret(Secret::new("yes".into()))), "only an explicit consent");
    }

    /// Only a prompt the backend marked may be skipped: skipping goes on
    /// without what it was for, which for most prompts isn't possible.
    #[test]
    fn only_a_skippable_prompt_may_be_skipped() {
        let tan = tan_prompt(TanChallenge::Text);
        let skippable = [
            Prompt::Tan(TanPrompt { skippable: true, ..tan.clone() }),
            Prompt::Decoupled(DecoupledPrompt { skippable: true, ..decoupled_prompt() }),
        ];
        for prompt in skippable {
            assert!(prompt.is_skippable() && prompt.accepts(&Answer::Skip), "{prompt:?}");
            assert!(prompt.accepts(&Answer::Cancel), "and cancelled: {prompt:?}");
        }
        let others = [
            Prompt::Secret(secret_prompt()),
            Prompt::Tan(tan),
            Prompt::Decoupled(decoupled_prompt()),
            Prompt::PayeeVerification(payee_prompt(None)),
        ];
        for prompt in others {
            assert!(!prompt.is_skippable() && !prompt.accepts(&Answer::Skip), "{prompt:?}");
        }
    }

    fn decoupled_prompt() -> DecoupledPrompt {
        DecoupledPrompt {
            text: "x".into(),
            polls_left: Some(3),
            automatic: true,
            retry: false,
            payee_check: None,
            skippable: false,
        }
    }

    fn payee_prompt(result: Option<PayeeVerification>) -> PayeeVerificationPrompt {
        PayeeVerificationPrompt {
            bank_message: "Name weicht ab".into(),
            check: PayeeCheck { result, detail: String::new() },
        }
    }

    #[test]
    fn payee_prompts_are_validated() {
        assert!(payee_prompt(None).validate().is_ok());
        assert!(payee_prompt(Some(PayeeVerification::NoMatch)).validate().is_ok());
        let close = |name: String| Some(PayeeVerification::CloseMatch { suggested_name: Some(name) });
        assert!(payee_prompt(close("Erika Mustermann".into())).validate().is_ok());
        assert!(payee_prompt(close("x".repeat(display::MAX_LINE + 1))).validate().is_err());
        assert!(payee_prompt(close("Erika\nMustermann".into())).validate().is_err(), "a name is one line");
        let long = PayeeVerificationPrompt { bank_message: "x".repeat(display::MAX_MESSAGE + 1), ..payee_prompt(None) };
        assert!(long.validate().is_err());
        let detail = PayeeCheck { result: Some(PayeeVerification::NotPossible), detail: "a\0b".into() };
        assert!(PayeeVerificationPrompt { check: detail, ..payee_prompt(None) }.validate().is_err());
    }

    #[test]
    fn payee_checks_beside_a_challenge_are_validated_and_made_displayable() {
        let close = PayeeCheck {
            result: Some(PayeeVerification::CloseMatch { suggested_name: Some("Erika\nMustermann".into()) }),
            detail: "line\r\nbreak".into(),
        };
        let mut tan = Prompt::Tan(TanPrompt { payee_check: Some(close.clone()), ..tan_prompt(TanChallenge::Text) });
        let mut decoupled = Prompt::Decoupled(DecoupledPrompt { payee_check: Some(close), ..decoupled_prompt() });
        for prompt in [&mut tan, &mut decoupled] {
            assert!(prompt.validate().is_err(), "a name is one line");
            prompt.make_displayable();
            assert!(prompt.validate().is_ok());
        }
        let Prompt::Tan(TanPrompt { payee_check: Some(check), .. }) = &tan else { unreachable!() };
        assert_eq!(
            check.result,
            Some(PayeeVerification::CloseMatch { suggested_name: Some("Erika Mustermann".into()) })
        );
        assert_eq!(check.detail, "line\nbreak");
    }

    #[test]
    fn a_tan_medium_is_one_line() {
        let named = |medium: &str| TanPrompt { medium: Some(medium.into()), ..tan_prompt(TanChallenge::Text) };
        assert!(named("Mein Handy").validate().is_ok());
        let mut prompt = Prompt::Tan(named("Mein\nHandy"));
        assert!(prompt.validate().is_err());
        prompt.make_displayable();
        assert!(matches!(&prompt, Prompt::Tan(TanPrompt { medium: Some(m), .. }) if m == "Mein Handy"));
    }

    #[test]
    fn bank_messages_are_a_line_and_a_message() {
        let message =
            |subject: &str| Event::BankMessage { subject: subject.into(), text: "Neue AGB\nab 1. März".into() };
        assert!(message("Hinweis").validate().is_ok());
        let mut event = message("Hin\nweis");
        assert!(event.validate().is_err());
        event.make_displayable();
        assert_eq!(event, message("Hin weis"));
    }

    fn tan_prompt(challenge: TanChallenge) -> TanPrompt {
        TanPrompt {
            text: "Scan".into(),
            challenge,
            medium: None,
            payee_check: None,
            min_len: 1,
            max_len: 10,
            numeric: true,
            skippable: false,
        }
    }

    /// Regression: text was checked only for NUL, so a backend could put
    /// line breaks, bidirectional overrides and zero-width characters into
    /// the app's dialogs.
    #[test]
    fn prompts_are_made_displayable_without_changing_their_meaning() {
        let mut secret =
            Prompt::Secret(SecretPrompt { text: "line one\r\nline two\u{200B}".into(), ..secret_prompt() });
        assert!(secret.validate().is_err());
        secret.make_displayable();
        assert!(secret.validate().is_ok());
        let Prompt::Secret(prompt) = &secret else { unreachable!() };
        assert_eq!(prompt.text, "line one\nline two");
        assert_eq!((prompt.login.as_deref(), prompt.max_len), (Some("7"), 8));

        let mut long = Prompt::Secret(SecretPrompt { text: "x".repeat(display::MAX_MESSAGE + 1), ..secret_prompt() });
        long.make_displayable();
        assert!(long.validate().is_ok());
    }

    #[test]
    fn what_a_backend_left_out_is_typed_not_worded() {
        for left_out in [
            LeftOut::Accounts,
            LeftOut::OrdersBeyondLimit { count: 3 },
            LeftOut::UnreadableOrders { count: 1 },
            LeftOut::OrdersCutShort,
        ] {
            let mut event = Event::LeftOut(left_out);
            assert!(event.validate().is_ok());
            event.make_displayable();
            assert_eq!(event, Event::LeftOut(left_out));
        }
        assert!(Event::AnswerNotDelivered.validate().is_ok());
    }

    #[test]
    fn secret_prompts_need_sane_lengths() {
        assert!(secret_prompt().validate().is_ok());
        assert!(SecretPrompt { max_len: 0, ..secret_prompt() }.validate().is_err());
        assert!(SecretPrompt { min_len: 9, ..secret_prompt() }.validate().is_err());
        assert!(SecretPrompt { max_len: 100_000, ..secret_prompt() }.validate().is_err());
        assert!(SecretPrompt { login: None, ..secret_prompt() }.validate().is_ok());
        assert!(SecretPrompt { login: Some("x\0".into()), ..secret_prompt() }.validate().is_err());
        assert!(SecretPrompt { login: Some("x".repeat(validate::MAX_SHORT_TEXT + 1)), ..secret_prompt() }
            .validate()
            .is_err());
    }

    #[test]
    fn tan_images_are_pixels_of_the_size_they_claim() {
        let tan = tan_prompt;
        let image = TanImage::new(2, 2, vec![0; 16]).unwrap();
        assert!(tan(TanChallenge::Image(image)).validate().is_ok());
        // Decoded from the wire without `TanImage::new`: still checked.
        let bytes = postcard::to_stdvec(&(2u32, 2u32, vec![0u8; 15])).unwrap();
        let short: TanImage = postcard::from_bytes(&bytes).unwrap();
        assert!(tan(TanChallenge::Image(short)).validate().is_err());
    }

    #[test]
    fn chiptan_codes_must_be_valid_flicker_payloads() {
        let tan = |challenge| TanPrompt { text: "Start code 1049063".into(), ..tan_prompt(challenge) };
        let valid = "1784011049063F059876543210041234567844312C303019";
        assert!(tan(TanChallenge::Flicker { code: valid.into() }).validate().is_ok());
        assert!(tan(TanChallenge::ChipTanManual { code: Some(valid.into()) }).validate().is_ok());
        assert!(tan(TanChallenge::ChipTanManual { code: None }).validate().is_ok());
        // Wrong checksum, not hex, the bank's raw form: refused.
        for code in
            ["1784011049063F059876543210041234567844312C303018", "a b", "039870110490631098765432100812345678041,00"]
        {
            assert!(tan(TanChallenge::Flicker { code: code.into() }).validate().is_err(), "{code}");
            assert!(tan(TanChallenge::ChipTanManual { code: Some(code.into()) }).validate().is_err(), "{code}");
        }
    }

    #[test]
    fn tan_challenge_debug_hides_the_data() {
        let image = TanChallenge::Image(TanImage::new(1, 1, vec![0x5e; 4]).unwrap());
        assert_eq!(format!("{image:?}"), "Image(TanImage { width: 1, height: 1 })");
        let flicker = TanChallenge::Flicker { code: "SECRETCODE".into() };
        assert!(!format!("{flicker:?}").contains("SECRET"));
    }

    #[test]
    fn pin_verdicts_name_a_valid_login() {
        assert!(Event::PinChecked { login: "7".into(), accepted: true }.validate().is_ok());
        assert!(Event::PinChecked { login: "a\0".into(), accepted: false }.validate().is_err());
        let long = "x".repeat(validate::MAX_SHORT_TEXT + 1);
        assert!(Event::PinChecked { login: long, accepted: true }.validate().is_err());
    }
}
