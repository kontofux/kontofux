/* operation.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! One running bank operation, as seen by the backend: how it asks the
//! user (also while it waits for an approval, [`Operation::await_approval`]),
//! reports progress, notices cancellation, hands back its updated persistent
//! state and makes it durable before it matters ([`Operation::checkpoint`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use kontofux_model::{BackendId, BackendState, Timestamp};

use crate::error::{BankError, BankErrorKind};
use crate::prompt::{
    Answer, CredentialPrompt, DecoupledPrompt, Event, LinkPrompt, PayeeVerificationPrompt, Prompt, SecretPrompt,
    SignInAnswer, SignInPrompt, TanPrompt,
};
use crate::secret::Secret;
use crate::types::{ClientInfo, LoginReport, Statement};
use crate::validate::Validate;

/// Why a prompt got no answer. Each of these stops the operation, except
/// [`Interrupted::Skipped`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupted {
    /// The user skipped the prompt, which [offered that](Prompt::is_skippable):
    /// the operation goes on without what the prompt was for.
    Skipped,
    /// The user cancelled (the prompt or the whole operation).
    Cancelled,
    /// Nobody answered in time.
    TimedOut,
    /// The client is gone or broke the protocol.
    Disconnected,
    /// The backend asked the user something during a request that never
    /// asks ([`crate::Request::may_prompt`]), or for a checkpoint during one
    /// that never checkpoints ([`crate::Request::may_checkpoint`]): a backend
    /// bug.
    NotAllowed,
}

impl From<Interrupted> for BankError {
    fn from(reason: Interrupted) -> Self {
        match reason {
            Interrupted::Cancelled => BankError::cancelled(),
            // A backend that offers to skip goes on without it: this is a
            // backend bug.
            Interrupted::Skipped => {
                BankError::new(BankErrorKind::Backend, "a skipped prompt was taken for the end of the operation")
            }
            Interrupted::TimedOut => BankError::new(BankErrorKind::TimedOut, "a prompt was not answered in time"),
            Interrupted::Disconnected => BankError::new(BankErrorKind::Protocol, "the client disconnected"),
            Interrupted::NotAllowed => {
                BankError::new(BankErrorKind::Backend, "the backend asked for something this request never allows")
            }
        }
    }
}

/// The user-facing side of an operation: implemented by the bank service
/// (over the protocol) and by test doubles.
///
/// At most one prompt is open at a time ([`Operation`] makes sure of it).
pub trait Interaction {
    /// Shows `prompt` without waiting for its answer: it stays open until
    /// it is answered ([`Interaction::wait_answer`]) or closed
    /// ([`Interaction::close_prompt`]).
    fn open_prompt(&mut self, prompt: &Prompt) -> Result<(), Interrupted>;
    /// Waits up to `timeout` for the answer to the open prompt: `None` if
    /// none came in that time (the prompt stays open). An answer closes the
    /// prompt; it has already been checked with [`Prompt::accepts`]. A
    /// prompt nobody answers for long fails with [`Interrupted::TimedOut`].
    fn wait_answer(&mut self, timeout: Duration) -> Result<Option<Answer>, Interrupted>;
    /// Closes the open prompt, if it still is: it no longer takes an answer.
    fn close_prompt(&mut self);
    /// Shows `prompt` and waits for the answer.
    fn prompt(&mut self, prompt: &Prompt) -> Result<Answer, Interrupted> {
        self.open_prompt(prompt)?;
        loop {
            if let Some(answer) = self.wait_answer(Duration::MAX)? {
                return Ok(answer);
            }
        }
    }
    /// Waits for `duration` (e.g. the time a bank asks to wait before it is
    /// asked again); `Err` as soon as the operation is cancelled.
    fn pause(&mut self, duration: Duration) -> Result<(), Interrupted>;
    /// Reports progress; never blocks for long.
    fn event(&mut self, event: Event);
    /// Whether the user asked to cancel the operation.
    fn is_cancelled(&self) -> bool;
    /// Calls `notify` once the operation is cancelled, from whichever
    /// thread notices it, or right away if it already is. For backends
    /// whose blocking calls can be interrupted (a library's cancel token).
    fn on_cancel(&mut self, notify: Box<dyn Fn() + Send>);
    /// Hands `statements` (documents of the request's accounts, by index)
    /// and `state` (the latest state, if it wasn't handed over yet) to the
    /// client and waits until the client has stored them and everything
    /// the operation returned so far durably: `Ok(true)` once it has,
    /// `Ok(false)` if it couldn't (or didn't answer in time).
    fn checkpoint(
        &mut self,
        state: Option<&BackendState>,
        statements: Vec<(u32, Statement)>,
    ) -> Result<bool, Interrupted>;
}

struct Inner {
    backend: BackendId,
    client: ClientInfo,
    interaction: RefCell<Box<dyn Interaction>>,
    /// A prompt is open ([`Approval`]); no other prompt until it is
    /// closed.
    prompt_open: Cell<bool>,
    /// The state the operation started with.
    initial_state: Option<BackendState>,
    /// The state the backend stored, if it changed.
    updated_state: RefCell<Option<BackendState>>,
    /// The updated state changed since it was last handed to the client.
    state_unsent: Cell<bool>,
    /// What the backend reports about the login ([`Operation::report_login`]).
    login_report: RefCell<Option<LoginReport>>,
    /// The tracked orders the app has settled ([`Operation::settled_orders`]).
    settled_orders: RefCell<Vec<String>>,
    /// The first reason a prompt failed, so the service can report a
    /// timeout as such even if the backend only says "aborted".
    interruption: Cell<Option<Interrupted>>,
    finished: Cell<bool>,
}

/// A running bank operation. Cheap to clone (shared handle), so a backend
/// can hand it to library callbacks; all clones refer to the same
/// operation. Not `Send`: an operation lives on the service's thread.
#[derive(Clone)]
pub struct Operation {
    inner: Rc<Inner>,
}

impl Operation {
    /// An operation of `backend` that talks to the user through
    /// `interaction` and starts from `state` (which must belong to
    /// `backend`).
    pub fn new(backend: BackendId, interaction: Box<dyn Interaction>, state: Option<BackendState>) -> Self {
        Self::for_client(backend, interaction, state, ClientInfo::default())
    }

    /// Like [`Operation::new`], for a request sent with `client`.
    pub fn for_client(
        backend: BackendId,
        interaction: Box<dyn Interaction>,
        state: Option<BackendState>,
        client: ClientInfo,
    ) -> Self {
        Self {
            inner: Rc::new(Inner {
                backend,
                client,
                interaction: RefCell::new(interaction),
                prompt_open: Cell::new(false),
                initial_state: state,
                updated_state: RefCell::new(None),
                state_unsent: Cell::new(false),
                login_report: RefCell::new(None),
                settled_orders: RefCell::new(Vec::new()),
                interruption: Cell::new(None),
                finished: Cell::new(false),
            }),
        }
    }

    /// The same operation, with the entries of the login's tracked orders
    /// the app has settled ([`Operation::settled_orders`]).
    #[must_use]
    pub fn with_settled_orders(self, settled: Vec<String>) -> Self {
        self.inner.settled_orders.replace(settled);
        self
    }

    /// The entries of the backend's tracked orders of the request's login
    /// that the app has taken note of: the backend removes them from its
    /// record before anything else, and reports the remaining ones
    /// ([`LoginReport::tracked_orders`]).
    pub fn settled_orders(&self) -> Vec<String> {
        self.inner.settled_orders.borrow().clone()
    }

    /// Who is connecting (see [`ClientInfo`]).
    pub fn client(&self) -> &ClientInfo {
        &self.inner.client
    }

    // -- Backend state ------------------------------------------------------

    /// The backend's persistent state: the latest one stored with
    /// [`Operation::store_state`], else the one the operation started with.
    pub fn backend_state(&self) -> Option<BackendState> {
        self.inner.updated_state.borrow().clone().or_else(|| self.inner.initial_state.clone())
    }

    /// Replaces the backend's persistent state for `login` (the request's
    /// login, or for a request creating one the new login). The service
    /// returns it to the client, which stores it in the database, whether
    /// the operation succeeds or fails; [`Operation::checkpoint`] makes it
    /// durable before the operation goes on. Storing bytes identical to the
    /// current state is a no-op.
    pub fn store_state(&self, login: &str, format: u32, data: Vec<u8>) {
        if let Some(current) = self.backend_state() {
            if current.login == login && current.format == format && current.data == data {
                return;
            }
        }
        let state = BackendState {
            backend: self.inner.backend.clone(),
            login: login.to_owned(),
            format,
            data,
            captured_at: Timestamp::now(),
        };
        self.inner.updated_state.replace(Some(state));
        self.inner.state_unsent.set(true);
    }

    /// Reports what the backend knows about the request's login, sent to
    /// the app with the response (only for requests that carry an existing
    /// login's state; see [`crate::protocol::ServiceMessage::LoginReport`]).
    /// A later report replaces an earlier one.
    pub fn report_login(&self, report: LoginReport) {
        self.inner.login_report.replace(Some(report));
    }

    /// The latest login report, if the backend made one (for tests of
    /// backends; the service sends it).
    pub fn login_report(&self) -> Option<LoginReport> {
        self.inner.login_report.borrow().clone()
    }

    /// The login report, if the backend made one.
    pub(crate) fn take_login_report(&self) -> Option<LoginReport> {
        self.inner.login_report.take()
    }

    /// The updated state, if it changed since it was last handed to the
    /// client; it counts as handed over from now on.
    pub(crate) fn take_unsent_state(&self) -> Option<BackendState> {
        if !self.inner.state_unsent.replace(false) {
            return None;
        }
        self.inner.updated_state.borrow().clone()
    }

    /// Waits until the client has stored everything the operation returned
    /// so far, the latest [stored state](Operation::store_state) included,
    /// durably in its database. Call it before anything the bank must not
    /// see unless the app can remember it: an order leaving after its
    /// write-ahead record, an acknowledgement of documents the app must have
    /// kept. Only requests that [may checkpoint](crate::Request::may_checkpoint)
    /// can; for any other the call fails.
    ///
    /// # Errors
    ///
    /// [`BankErrorKind::NotSaved`] if the client couldn't store it (or didn't
    /// say so in time); the interruption if the operation was cancelled or
    /// the client is gone. Either way the backend must not go on with what
    /// needed the checkpoint.
    pub fn checkpoint(&self) -> Result<(), BankError> {
        self.checkpoint_with(Vec::new())
    }

    /// Hands `statements` of the request's account number `account` (its
    /// index in [`crate::StatementsRequest::accounts`] or
    /// [`crate::FetchRequest::statements`]) to the client and
    /// waits until the client has stored them durably, like
    /// [`Operation::checkpoint`]: only then may the backend acknowledge
    /// them to the bank. Only for a request with
    /// [`crate::Request::statement_accounts`].
    ///
    /// # Errors
    ///
    /// As [`Operation::checkpoint`]: the backend must not acknowledge the
    /// documents then (the bank offers them again).
    pub fn store_statements(&self, account: u32, statements: Vec<Statement>) -> Result<(), BankError> {
        self.checkpoint_with(statements.into_iter().map(|statement| (account, statement)).collect())
    }

    fn checkpoint_with(&self, statements: Vec<(u32, Statement)>) -> Result<(), BankError> {
        self.check_cancelled()?;
        if self.inner.prompt_open.get() {
            // The client refuses it too: what a checkpoint stores never
            // waits for the user (an approval's status requests need none).
            log::error!("checkpoint while an approval of the same operation is open");
            return Err(self.interrupt(Interrupted::NotAllowed).into());
        }
        let state = self.take_unsent_state();
        let result = match self.inner.interaction.try_borrow_mut() {
            Ok(mut interaction) => interaction.checkpoint(state.as_ref(), statements),
            Err(_) => {
                log::error!("checkpoint while a prompt of the same operation is open");
                Err(Interrupted::NotAllowed)
            }
        };
        match result {
            Ok(true) => Ok(()),
            Ok(false) => {
                Err(BankError::new(BankErrorKind::NotSaved, "the app could not store the backend's data durably"))
            }
            Err(reason) => {
                if state.is_some() {
                    // Not handed over after all: send it with the response.
                    self.inner.state_unsent.set(true);
                }
                Err(self.interrupt(reason).into())
            }
        }
    }

    // -- Cancellation -------------------------------------------------------

    /// Whether the operation should stop: the user cancelled, a prompt
    /// failed, or the operation is over. Backends check this in progress
    /// callbacks and between steps.
    pub fn is_cancelled(&self) -> bool {
        self.inner.finished.get()
            || self.inner.interruption.get().is_some()
            || self.inner.interaction.try_borrow().is_ok_and(|interaction| interaction.is_cancelled())
    }

    /// `Err` if the operation should stop, see [`Operation::is_cancelled`].
    pub fn check_cancelled(&self) -> Result<(), Interrupted> {
        if self.is_cancelled() {
            Err(self.inner.interruption.get().unwrap_or(Interrupted::Cancelled))
        } else {
            Ok(())
        }
    }

    /// Why a prompt went unanswered, if one did.
    pub(crate) fn interruption(&self) -> Option<Interrupted> {
        self.inner.interruption.get()
    }

    // -- Events ---------------------------------------------------------------

    /// Reports progress. Its text is made fit for display
    /// ([`Event::make_displayable`]); invalid events are dropped with a
    /// warning rather than failing the operation.
    pub fn emit(&self, mut event: Event) {
        if self.inner.finished.get() {
            return;
        }
        event.make_displayable();
        if let Err(e) = event.validate() {
            log::warn!("dropping an invalid progress event: {e}");
            return;
        }
        if let Ok(mut interaction) = self.inner.interaction.try_borrow_mut() {
            interaction.event(event);
        }
    }

    // -- Prompts --------------------------------------------------------------

    /// Asks the user. The answer is guaranteed to fit the prompt.
    /// [`Answer::Cancel`] becomes `Err(Interrupted::Cancelled)`.
    fn ask(&self, prompt: Prompt) -> Result<Answer, Interrupted> {
        let prompt = self.displayable(prompt)?;
        let answer = {
            let Ok(mut interaction) = self.inner.interaction.try_borrow_mut() else {
                log::error!("prompt while another prompt of the same operation is open");
                return Err(self.interrupt(Interrupted::Cancelled));
            };
            interaction.prompt(&prompt)
        };
        self.checked(&prompt, answer)
    }

    /// `prompt` made fit for display, if it may be asked now: the operation
    /// goes on, no other prompt is open, and it is valid.
    fn displayable(&self, mut prompt: Prompt) -> Result<Prompt, Interrupted> {
        self.check_cancelled()?;
        if self.inner.prompt_open.get() {
            // A backend bug: the user answers one question at a time.
            log::error!("prompt while another prompt of the same operation is open");
            return Err(self.interrupt(Interrupted::Cancelled));
        }
        // Only text changes, never what an answer must fit.
        prompt.make_displayable();
        if let Err(e) = prompt.validate() {
            // A backend bug; the user can't answer a malformed prompt.
            log::error!("backend produced an invalid prompt: {e}");
            return Err(self.interrupt(Interrupted::Cancelled));
        }
        Ok(prompt)
    }

    /// The interaction's `answer` to `prompt`, checked: a declined prompt,
    /// an answer that doesn't fit and a failure stop the operation; a
    /// skipped one is [`Interrupted::Skipped`], and the operation goes on.
    fn checked(&self, prompt: &Prompt, answer: Result<Answer, Interrupted>) -> Result<Answer, Interrupted> {
        match answer {
            Ok(Answer::Cancel) => Err(self.interrupt(Interrupted::Cancelled)),
            Ok(Answer::Skip) if prompt.is_skippable() => Err(Interrupted::Skipped),
            Ok(answer) if prompt.accepts(&answer) => Ok(answer),
            Ok(_) => {
                log::error!("the interaction returned an answer that doesn't fit the prompt");
                Err(self.interrupt(Interrupted::Disconnected))
            }
            Err(Interrupted::Skipped) => {
                // Only an answer skips, and only a prompt that offers it.
                log::error!("the interaction skipped a prompt by itself");
                Err(self.interrupt(Interrupted::Disconnected))
            }
            Err(reason) => Err(self.interrupt(reason)),
        }
    }

    fn interrupt(&self, reason: Interrupted) -> Interrupted {
        if self.inner.interruption.get().is_none() {
            self.inner.interruption.set(Some(reason));
        }
        reason
    }

    /// Asks for a login's PIN. Secrets are never kept: a backend asks
    /// once per operation and holds the answer only as long as it needs it.
    pub fn ask_secret(&self, prompt: SecretPrompt) -> Result<Secret, Interrupted> {
        match self.ask(Prompt::Secret(prompt))? {
            Answer::Secret(secret) => Ok(secret),
            _ => unreachable!("accepts() only lets secrets through for secret prompts"),
        }
    }

    /// Asks for a plugin login's credential bundle; like a PIN, it is never
    /// kept beyond what the backend needs it for.
    pub fn ask_credential(&self, prompt: CredentialPrompt) -> Result<Secret, Interrupted> {
        match self.ask(Prompt::Credential(prompt))? {
            Answer::Credential(bundle) => Ok(bundle),
            _ => unreachable!("accepts() only lets bundles through for credential prompts"),
        }
    }

    /// Asks the user to open one of the plugin's declared pages; `Ok` once
    /// it was opened.
    pub fn open_link(&self, prompt: LinkPrompt) -> Result<(), Interrupted> {
        match self.ask(Prompt::OpenLink(prompt))? {
            Answer::Approved => Ok(()),
            _ => unreachable!("accepts() only lets Approved through for link prompts"),
        }
    }

    /// Asks for a website plugin's sign-in in the sign-in window: how it
    /// ended, or the cookies of the plugin's declared hosts. The cookies
    /// are wiped when dropped.
    pub fn sign_in(&self, prompt: SignInPrompt) -> Result<SignInAnswer, Interrupted> {
        match self.ask(Prompt::SignIn(prompt))? {
            Answer::SignIn(answer) => Ok(answer),
            _ => unreachable!("accepts() only lets sign-in answers through for sign-in prompts"),
        }
    }

    /// Asks for a TAN. TANs are single-use and never kept.
    pub fn ask_tan(&self, prompt: TanPrompt) -> Result<Secret, Interrupted> {
        match self.ask(Prompt::Tan(prompt))? {
            Answer::Secret(secret) => Ok(secret),
            _ => unreachable!("accepts() only lets secrets through for TAN prompts"),
        }
    }

    /// Shows the user the request to approve the operation on another
    /// device (decoupled SCA) and keeps it open while the backend asks the
    /// bank whether they did: see [`Approval`]. Dropping the approval
    /// closes the prompt.
    pub fn await_approval(&self, prompt: DecoupledPrompt) -> Result<Approval<'_>, Interrupted> {
        let prompt = self.displayable(Prompt::Decoupled(prompt))?;
        let opened = match self.inner.interaction.try_borrow_mut() {
            Ok(mut interaction) => interaction.open_prompt(&prompt),
            Err(_) => {
                log::error!("approval while another prompt of the same operation is open");
                Err(Interrupted::Cancelled)
            }
        };
        opened.map_err(|reason| self.interrupt(reason))?;
        self.inner.prompt_open.set(true);
        Ok(Approval { op: self, prompt, open: true })
    }

    /// Waits for `duration`, e.g. the time the bank asks to wait before
    /// it is asked again.
    ///
    /// # Errors
    ///
    /// The interruption, as soon as the operation is cancelled.
    pub fn pause(&self, duration: Duration) -> Result<(), Interrupted> {
        self.check_cancelled()?;
        let paused = match self.inner.interaction.try_borrow_mut() {
            Ok(mut interaction) => interaction.pause(duration),
            Err(_) => {
                log::error!("pause while a prompt of the same operation is waiting for its answer");
                Err(Interrupted::NotAllowed)
            }
        };
        paused.map_err(|reason| self.interrupt(reason))
    }

    /// Calls `notify` once the operation is cancelled (from whichever thread
    /// notices it), or right away if it already is: wires a library's
    /// cancel token to the operation, so a blocking call stops early.
    pub fn on_cancel(&self, notify: impl Fn() + Send + 'static) {
        if self.is_cancelled() {
            notify();
            return;
        }
        match self.inner.interaction.try_borrow_mut() {
            Ok(mut interaction) => interaction.on_cancel(Box::new(notify)),
            Err(_) => log::error!("cancellation hook added while a prompt is open; it is not added"),
        }
    }

    /// Tells the user what the bank's payee check found and asks whether to
    /// send anyway. `Ok` only if the user explicitly chose to.
    pub fn confirm_payee(&self, prompt: PayeeVerificationPrompt) -> Result<(), Interrupted> {
        self.ask(Prompt::PayeeVerification(prompt)).map(|_| ())
    }

    /// Ends the operation: makes every further prompt fail, even through
    /// clones a backend may still hold.
    pub(crate) fn finish(&self) {
        self.inner.finished.set(true);
    }
}

/// How a wait for an approval ended ([`Approval::wait`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEnd {
    /// The time is up: ask the bank, if the backend asks by itself.
    Elapsed,
    /// The user says they approved: ask the bank now (as soon as it allows).
    /// The prompt is closed; ask again with a new one if the bank doesn't
    /// have the approval yet.
    CheckNow,
}

/// An open decoupled-approval prompt ([`Operation::await_approval`]). The
/// backend waits on it between its requests to the bank; dropping it closes
/// the prompt.
pub struct Approval<'a> {
    op: &'a Operation,
    prompt: Prompt,
    /// Not answered or closed yet.
    open: bool,
}

impl Approval<'_> {
    /// Waits up to `timeout` for the user.
    ///
    /// # Errors
    ///
    /// [`Interrupted::Cancelled`] if the user gave up or the operation was
    /// cancelled, the other interruptions as for every prompt; also once the
    /// prompt was answered ([`Interrupted::NotAllowed`], a backend bug).
    pub fn wait(&mut self, timeout: Duration) -> Result<WaitEnd, Interrupted> {
        if !self.open {
            log::error!("waiting on an approval prompt that was answered");
            return Err(self.op.interrupt(Interrupted::NotAllowed));
        }
        if let Err(reason) = self.op.check_cancelled() {
            self.close();
            return Err(reason);
        }
        let answer = match self.op.inner.interaction.try_borrow_mut() {
            Ok(mut interaction) => interaction.wait_answer(timeout),
            Err(_) => Err(Interrupted::NotAllowed),
        };
        let answer = match answer {
            Ok(None) => return Ok(WaitEnd::Elapsed),
            Ok(Some(answer)) => Ok(answer),
            Err(reason) => Err(reason),
        };
        // Answered, expired or gone: the prompt is closed either way.
        self.open = false;
        self.op.inner.prompt_open.set(false);
        self.op.checked(&self.prompt, answer).map(|_| WaitEnd::CheckNow)
    }

    fn close(&mut self) {
        if std::mem::take(&mut self.open) {
            self.op.inner.prompt_open.set(false);
            if let Ok(mut interaction) = self.op.inner.interaction.try_borrow_mut() {
                interaction.close_prompt();
            }
        }
    }
}

impl Drop for Approval<'_> {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Severity;
    use crate::testing::ScriptedInteraction;

    fn backend() -> BackendId {
        BackendId::new("fake").unwrap()
    }

    fn pin_prompt() -> SecretPrompt {
        SecretPrompt { text: "PIN for login".into(), min_len: 1, max_len: 20, numeric: false, login: None }
    }

    fn operation(script: &ScriptedInteraction) -> Operation {
        Operation::new(backend(), Box::new(script.clone()), None)
    }

    #[test]
    fn secrets_are_never_kept() {
        let script = ScriptedInteraction::new();
        script.answer(Answer::Secret(Secret::new("a".into())));
        script.answer(Answer::Secret(Secret::new("b".into())));
        let op = operation(&script);
        assert_eq!(op.ask_secret(pin_prompt()).unwrap().expose(), "a");
        assert_eq!(op.ask_secret(pin_prompt()).unwrap().expose(), "b");
        assert_eq!(script.prompts().len(), 2);
    }

    #[test]
    fn finishing_stops_further_prompts() {
        let script = ScriptedInteraction::new();
        let op = operation(&script);
        let clone = op.clone();

        op.finish();

        assert!(clone.is_cancelled());
        assert!(clone.ask_secret(pin_prompt()).is_err());
        assert!(script.prompts().is_empty());
    }

    fn approval_prompt() -> DecoupledPrompt {
        DecoupledPrompt {
            text: "In your app".into(),
            polls_left: None,
            automatic: true,
            retry: false,
            payee_check: None,
            skippable: false,
        }
    }

    fn tan_prompt(skippable: bool) -> TanPrompt {
        TanPrompt {
            text: "TAN".into(),
            challenge: crate::TanChallenge::Text,
            medium: None,
            payee_check: None,
            min_len: 1,
            max_len: 10,
            numeric: false,
            skippable,
        }
    }

    /// Skipping goes on without what the prompt was for: the operation
    /// isn't cancelled and asks the next question.
    #[test]
    fn a_skipped_prompt_leaves_the_operation_running() {
        let script = ScriptedInteraction::new();
        script.answer(Answer::Skip);
        script.answer(Answer::Skip);
        script.answer(Answer::Secret(Secret::new("123456".into())));
        let op = operation(&script);

        assert_eq!(op.ask_tan(tan_prompt(true)).map(drop), Err(Interrupted::Skipped));
        let mut approval = op.await_approval(DecoupledPrompt { skippable: true, ..approval_prompt() }).unwrap();
        assert_eq!(approval.wait(Duration::from_secs(1)), Err(Interrupted::Skipped));
        drop(approval);

        assert!(!op.is_cancelled() && op.interruption().is_none());
        assert_eq!(op.ask_tan(tan_prompt(true)).unwrap().expose(), "123456");
    }

    /// Only a prompt that offers it may be skipped; any other skip is the
    /// client's fault and ends the operation.
    #[test]
    fn a_prompt_that_offers_no_skipping_cannot_be_skipped() {
        let script = ScriptedInteraction::new();
        script.answer(Answer::Skip);
        let op = operation(&script);

        assert_eq!(op.ask_tan(tan_prompt(false)).map(drop), Err(Interrupted::Disconnected));
        assert!(op.is_cancelled());
    }

    #[test]
    fn an_approval_stays_open_while_the_time_passes_until_the_user_checks() {
        let script = ScriptedInteraction::new();
        script.elapse();
        script.elapse();
        script.answer(Answer::CheckNow);
        let op = operation(&script);

        let mut approval = op.await_approval(approval_prompt()).unwrap();
        assert_eq!(approval.wait(Duration::from_secs(2)), Ok(WaitEnd::Elapsed));
        assert_eq!(approval.wait(Duration::from_secs(2)), Ok(WaitEnd::Elapsed));
        assert_eq!(approval.wait(Duration::from_secs(2)), Ok(WaitEnd::CheckNow));
        assert_eq!(approval.wait(Duration::from_secs(2)), Err(Interrupted::NotAllowed), "answered once");
        drop(approval);

        assert_eq!(script.prompts().len(), 1);
        assert_eq!(script.closed_prompts(), 0, "an answered prompt is closed already");
    }

    #[test]
    fn dropping_an_approval_closes_its_prompt() {
        let script = ScriptedInteraction::new();
        script.elapse();
        let op = operation(&script);
        let mut approval = op.await_approval(approval_prompt()).unwrap();
        approval.wait(Duration::from_secs(1)).unwrap();

        drop(approval);

        assert_eq!(script.closed_prompts(), 1);
        assert!(!op.is_cancelled());
        script.answer(Answer::Secret(Secret::new("next".into())));
        assert_eq!(op.ask_secret(pin_prompt()).unwrap().expose(), "next", "the next prompt may come");
    }

    #[test]
    fn giving_up_an_approval_cancels_the_operation() {
        let script = ScriptedInteraction::new();
        script.answer(Answer::Cancel);
        let op = operation(&script);
        let mut approval = op.await_approval(approval_prompt()).unwrap();

        assert_eq!(approval.wait(Duration::from_secs(1)), Err(Interrupted::Cancelled));
        assert_eq!(op.interruption(), Some(Interrupted::Cancelled));
    }

    #[test]
    fn nothing_else_is_asked_while_an_approval_is_open() {
        let script = ScriptedInteraction::new();
        let op = operation(&script);
        let _approval = op.await_approval(approval_prompt()).unwrap();

        assert_eq!(op.ask_secret(pin_prompt()).map(drop), Err(Interrupted::Cancelled), "a backend bug");
        assert_eq!(script.prompts().len(), 1);
    }

    #[test]
    fn nothing_is_checkpointed_while_an_approval_is_open() {
        let script = ScriptedInteraction::new();
        let op = operation(&script);
        let approval = op.await_approval(approval_prompt()).unwrap();

        assert_eq!(op.checkpoint().unwrap_err().kind, BankErrorKind::Backend);
        drop(approval);
        assert!(script.checkpoints().is_empty());
        assert_eq!(op.interruption(), Some(Interrupted::NotAllowed), "the operation stops");
    }

    #[test]
    fn a_cancelled_operation_ends_a_pause_and_tells_its_hooks() {
        let script = ScriptedInteraction::new();
        let op = operation(&script);
        let told = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook = std::sync::Arc::clone(&told);
        op.on_cancel(move || hook.store(true, std::sync::atomic::Ordering::SeqCst));
        assert_eq!(op.pause(Duration::from_secs(2)), Ok(()));

        script.cancel();

        assert!(told.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(op.pause(Duration::from_secs(2)), Err(Interrupted::Cancelled));
        assert_eq!(script.pauses(), [Duration::from_secs(2)]);
        // A hook added after the cancellation is called at once.
        let late = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook = std::sync::Arc::clone(&late);
        op.on_cancel(move || hook.store(true, std::sync::atomic::Ordering::SeqCst));
        assert!(late.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn declining_cancels_and_is_remembered() {
        let script = ScriptedInteraction::new();
        script.answer(Answer::Cancel);
        let op = operation(&script);
        assert_eq!(op.ask_secret(pin_prompt()).map(drop), Err(Interrupted::Cancelled));
        assert!(op.is_cancelled());
        assert_eq!(op.interruption(), Some(Interrupted::Cancelled));
    }

    #[test]
    fn interruptions_are_passed_on() {
        let script = ScriptedInteraction::new();
        script.fail(Interrupted::TimedOut);
        let op = operation(&script);
        assert_eq!(op.ask_secret(pin_prompt()).map(drop), Err(Interrupted::TimedOut));
        assert_eq!(op.check_cancelled(), Err(Interrupted::TimedOut));
    }

    #[test]
    fn answers_that_dont_fit_are_refused() {
        let script = ScriptedInteraction::new();
        script.answer(Answer::Secret(Secret::new("x".repeat(21))));
        let op = operation(&script);
        assert_eq!(op.ask_secret(pin_prompt()).map(drop), Err(Interrupted::Disconnected));
    }

    #[test]
    fn invalid_prompts_are_never_shown() {
        let script = ScriptedInteraction::new();
        let op = operation(&script);
        let prompt = SecretPrompt { max_len: 0, ..pin_prompt() };
        assert_eq!(op.ask_secret(prompt).map(drop), Err(Interrupted::Cancelled));
        assert!(script.prompts().is_empty());
    }

    #[test]
    fn cancellation_is_seen_before_asking() {
        let script = ScriptedInteraction::new();
        script.cancel();
        let op = operation(&script);
        assert!(op.is_cancelled());
        assert_eq!(op.ask_secret(pin_prompt()).map(drop), Err(Interrupted::Cancelled));
        assert!(script.prompts().is_empty());
    }

    fn state(login: &str, data: &[u8]) -> BackendState {
        BackendState {
            backend: backend(),
            login: login.into(),
            format: 1,
            data: data.to_vec(),
            captured_at: Timestamp(0),
        }
    }

    #[test]
    fn state_changes_are_recorded_once_and_only_when_different() {
        let initial = state("a", &[1, 2]);
        let op = Operation::new(backend(), Box::new(ScriptedInteraction::new()), Some(initial.clone()));
        assert_eq!(op.backend_state(), Some(initial));

        op.store_state("a", 1, vec![1, 2]);
        assert_eq!(op.take_unsent_state(), None, "identical bytes are no change");

        op.store_state("a", 1, vec![3]);
        assert_eq!(op.backend_state().unwrap().data, vec![3]);
        let updated = op.take_unsent_state().unwrap();
        assert_eq!((updated.backend, updated.login, updated.format, updated.data), (backend(), "a".into(), 1, vec![3]));
        assert_eq!(op.take_unsent_state(), None, "handed over once");
    }

    #[test]
    fn a_checkpoint_hands_over_the_latest_state_once() {
        let script = ScriptedInteraction::new();
        let op = operation(&script);
        op.store_state("a", 1, vec![1]);
        op.store_state("a", 1, vec![2]);

        op.checkpoint().unwrap();
        op.checkpoint().unwrap();

        let checkpoints = script.checkpoints();
        assert_eq!(checkpoints.len(), 2);
        assert_eq!(checkpoints[0].as_ref().map(|s| s.data.clone()), Some(vec![2]));
        assert_eq!(checkpoints[1], None, "nothing new since the first");
        assert_eq!(op.take_unsent_state(), None, "the response carries no state again");
    }

    #[test]
    fn a_refused_checkpoint_fails_the_operation_step() {
        let script = ScriptedInteraction::new();
        script.refuse_checkpoint();
        let op = operation(&script);
        op.store_state("a", 1, vec![1]);

        assert_eq!(op.checkpoint().unwrap_err().kind, BankErrorKind::NotSaved);
        assert_eq!(op.take_unsent_state(), None, "the state was handed over even though it isn't stored");
    }

    #[test]
    fn an_interrupted_checkpoint_keeps_the_state_for_the_response() {
        let script = ScriptedInteraction::new();
        script.fail_checkpoint(Interrupted::Disconnected);
        let op = operation(&script);
        op.store_state("a", 1, vec![1]);

        assert_eq!(op.checkpoint().unwrap_err().kind, BankErrorKind::Protocol);
        assert!(op.is_cancelled());
        assert_eq!(op.take_unsent_state().map(|s| s.data), Some(vec![1]));
    }

    #[test]
    fn a_cancelled_operation_never_checkpoints() {
        let script = ScriptedInteraction::new();
        script.cancel();
        let op = operation(&script);
        assert_eq!(op.checkpoint().unwrap_err().kind, BankErrorKind::Cancelled);
        assert!(script.checkpoints().is_empty());
    }

    #[test]
    fn events_are_made_displayable_and_validated() {
        let script = ScriptedInteraction::new();
        let op = operation(&script);
        op.emit(Event::Log { severity: Severity::Info, text: "ok".into() });
        op.emit(Event::Log { severity: Severity::Info, text: "x".repeat(crate::display::MAX_MESSAGE + 1) });
        op.emit(Event::PinChecked { login: "a\0".into(), accepted: true });
        let events = script.events();
        assert_eq!(events.len(), 2, "the overlong text is cut, the invalid login dropped");
        assert!(matches!(&events[1], Event::Log { text, .. } if text.len() <= crate::display::MAX_MESSAGE));
    }
}
