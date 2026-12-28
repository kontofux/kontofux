/* challenge/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The library's challenges as the app's prompts (docs/architecture.md,
//! "Challenges").
//!
//! A call to the bank either finishes or returns a challenge as a value;
//! [`Session::run`] answers each one through the operation and resumes the call
//! until it finishes, all within the operation (a challenge never outlives
//! the helper run):
//!
//! - a TAN (`tan`): the bank's text with the chipTAN flicker code or the
//!   decoded photoTAN image, the TAN medium and a payee check that needs no
//!   confirmation;
//! - an approval on another device (`decoupled`): an open prompt while
//!   the adapter asks the bank on its schedule, with "Check Now" and
//!   "Cancel";
//! - a Verification of Payee (`payee`): a result still being computed is
//!   asked for again by itself, any other is the user's to confirm; a
//!   result the bank gives only in a status report is read in
//!   `payee_report`.
//!
//! A prompt the user declines cancels the challenge, which tells the
//! library: nothing is sent for a TAN or a payee check, and a decoupled
//! approval of an order becomes an order in doubt. A kind of challenge this
//! adapter doesn't know is cancelled the same way. The bank's messages to
//! the user come along as [`Event::BankMessage`].
//!
//! Where the user may go on without what a call brings ([`Asking::Skippable`]:
//! statements fetched along with a sync), its TAN and approval prompts offer
//! to skip it. A skipped challenge is cancelled like a declined one, but the
//! operation goes on: the call fails with [`Failure::Skipped`], and the
//! library keeps the dialog open for the next call. Where nobody is to be
//! asked at all ([`Asking::Never`]: where instant transfers stand, asked along
//! with a sync), every challenge is given up that way without a prompt. A call
//! that can't bring a challenge ([`Session::run_without_tan`]: the lists of held
//! orders read along with a sync) needs none of this.

mod decoupled;
mod payee;
mod payee_report;
mod tan;

use std::time::Duration;

use kontofux_banking::display::{self, MAX_LINE};
use kontofux_banking::{BankError, Event, Operation, PayeeCheck};
use kontofux_fints_banking::blocking::{Bank, Stepped, Store, Transport};
use kontofux_fints_banking::ops::Operation as Call;
use kontofux_fints_banking::{Challenge, Credentials, Error, Reply, Request, Resume, Step};
use kontofux_model::PayeeVerification;

pub use self::payee_report::CheckedPayment;
use crate::credentials::Pins;
use crate::registration;

/// The longest wait a bank's answer may ask for before it is asked again
/// (an approval's status, a payee check still being computed); a longer
/// one is taken as this. Banks ask for seconds: this only keeps a broken
/// or hostile answer from stalling the operation.
const MAX_WAIT: Duration = Duration::from_secs(120);

/// The shortest wait before the bank is asked again, whatever it asked
/// for (also none, or "Check Now" at once): a bank answering without a
/// wait isn't asked in a tight loop.
const MIN_WAIT: Duration = Duration::from_secs(1);

/// The wait a bank asked for, within [`MIN_WAIT`] and [`MAX_WAIT`].
fn bounded_wait(wait: Duration) -> Duration {
    wait.clamp(MIN_WAIT, MAX_WAIT)
}

/// Why a call to the bank didn't finish.
#[derive(Debug)]
pub enum Failure {
    /// The library's error (the order's fate included).
    Bank(Error),
    /// The operation stopped before the call: the PIN prompt was declined,
    /// or the PIN was refused earlier.
    Stopped(BankError),
    /// The user skipped the TAN or approval the bank asked for in a call
    /// they may skip ([`Asking::Skippable`]), or nobody was asked for it
    /// ([`Asking::Never`]). The challenge was cancelled:
    /// nothing was sent for it, and the dialog stays open.
    Skipped,
}

/// Whether the user may skip what a call to the bank asks of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asking {
    /// The call is what the user is there for: a TAN is entered or the
    /// operation cancelled.
    Required,
    /// The user may go on without the call: its TAN and approval prompts
    /// can be skipped ([`kontofux_banking::Answer::Skip`]).
    Skippable,
    /// Nobody is asked: a challenge is given up unseen.
    Never,
}

impl From<BankError> for Failure {
    fn from(error: BankError) -> Self {
        Self::Stopped(error)
    }
}

/// What the bank said about the payee of an order, and what the user
/// decided about it, during an operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PayeeNote {
    /// The latest result of the Verification of Payee.
    pub result: Option<PayeeVerification>,
    /// What the bank says about that result.
    pub text: String,
    /// The bank answered the check, but no result could be read.
    pub unreadable: bool,
    /// The user confirmed a payee warning (not a match the bank wants
    /// confirmed).
    pub confirmed: bool,
    /// What the check is about, for an order: a status report counts only
    /// for this payment.
    pub payment: Option<CheckedPayment>,
}

impl PayeeNote {
    /// Whether the bank answered a check.
    pub fn is_noted(&self) -> bool {
        self.result.is_some() || self.unreadable
    }
}

/// The bank access of one operation, with what answering challenges needs.
pub struct Session<'a, 'p, T, S> {
    pub bank: &'a mut Bank<T, S>,
    pub pins: &'a mut Pins<'p>,
    pub op: &'p Operation,
    pub payee: &'a mut PayeeNote,
    pub asking: Asking,
}

impl<'a, 'p, T: Transport, S: Store> Session<'a, 'p, T, S> {
    /// The session of `bank` in `op`, in which the user may be asked.
    pub fn new(bank: &'a mut Bank<T, S>, pins: &'a mut Pins<'p>, op: &'p Operation, payee: &'a mut PayeeNote) -> Self {
        Self { bank, pins, op, payee, asking: Asking::Required }
    }

    /// Runs `call` with the login's credentials (asked now, if they weren't
    /// yet) and answers its challenges until it finishes.
    ///
    /// # Errors
    ///
    /// See [`Failure`].
    pub fn run<O: Request + Call>(
        &mut self,
        call: impl FnOnce(&mut Bank<T, S>, &Credentials) -> Stepped<O::Value, O>,
    ) -> Result<Reply<O::Value>, Failure> {
        let credentials = self.pins.credentials()?;
        let mut step = call(self.bank, credentials);
        self.pins.note(&step);
        loop {
            match step.map_err(Failure::Bank)? {
                Step::Done(reply) => {
                    self.report_messages(&reply);
                    return Ok(reply);
                }
                Step::Challenge(challenge) => step = self.answer(challenge)?,
            }
        }
    }

    /// As [`Self::run`], for a `call` the library never lets the bank answer
    /// with a challenge.
    ///
    /// # Errors
    ///
    /// See [`Failure`]; a bank that wants a TAN for it is
    /// [`NotOffered::AuthenticationRequired`](kontofux_fints_banking::NotOffered::AuthenticationRequired).
    pub fn run_without_tan<V>(
        &mut self,
        call: impl FnOnce(&mut Bank<T, S>, &Credentials) -> Result<Reply<V>, Error>,
    ) -> Result<Reply<V>, Failure> {
        let credentials = self.pins.credentials()?;
        let result = call(self.bank, credentials);
        self.pins.note(&result);
        let reply = result.map_err(Failure::Bank)?;
        self.report_messages(&reply);
        Ok(reply)
    }

    /// Answers `challenge` and resumes the call with the answer.
    fn answer<O: Request + Call>(&mut self, challenge: Challenge<O>) -> Result<Stepped<O::Value, O>, Failure> {
        if self.asking == Asking::Never {
            return self.give_up(challenge.cancel(), false);
        }
        if challenge.not_sent().is_some() {
            // The answer never reached the bank: nothing is lost.
            self.op.emit(Event::AnswerNotDelivered);
        }
        match challenge {
            Challenge::Tan(challenge) => tan::answer(self, challenge),
            Challenge::Decoupled(challenge) => decoupled::approve(self, challenge),
            Challenge::Payee(challenge) => payee::confirm(self, challenge),
            other => {
                log::warn!("a kind of challenge this backend doesn't know; cancelled");
                self.resume(other.cancel())
            }
        }
    }

    /// Whether the user may skip the prompts of this call.
    fn skippable(&self) -> bool {
        self.asking == Asking::Skippable
    }

    /// Gives up the challenge `cancel` resumes; `user_cancelled` if the user
    /// cancelled (the prompt or the whole operation). In a call the user may
    /// skip, any other end skips it, like the user's Skip: a prompt
    /// unanswered in time, an approval the bank allows no further check of,
    /// a challenge nobody is asked about.
    /// The call then fails with [`Failure::Skipped`]; otherwise it goes on
    /// as the library says (a cancelled call, an order in doubt).
    fn give_up<O: Request + Call>(
        &mut self,
        cancel: Resume<O>,
        user_cancelled: bool,
    ) -> Result<Stepped<O::Value, O>, Failure> {
        let step = self.resume(cancel)?;
        match step {
            Err(Error::Cancelled) if self.asking != Asking::Required && !user_cancelled => {
                log::info!("a TAN or approval was skipped; the operation goes on");
                Err(Failure::Skipped)
            }
            other => Ok(other),
        }
    }

    /// Resumes the call with `resume`.
    fn resume<O: Request + Call>(&mut self, resume: Resume<O>) -> Result<Stepped<O::Value, O>, Failure> {
        let credentials = self.pins.credentials()?;
        let step = self.bank.resume(credentials, resume);
        self.pins.note(&step);
        Ok(step)
    }

    /// Takes note of the bank's result of a payee check, or that it can't be
    /// read; returns it as the app shows it.
    pub(crate) fn note_payee(&mut self, check: &kontofux_fints_banking::PayeeCheck) -> PayeeCheck {
        let (result, text) = match payee::result_of(check, self.payee.payment.as_ref()) {
            Ok((result, text)) => (Some(result), text),
            Err(unclear) => {
                let why = unclear.to_string();
                log::warn!(
                    "the bank's payee check gives no result: {}",
                    display::line(&registration::scrub(&why), MAX_LINE)
                );
                (None, String::new())
            }
        };
        self.payee.result = result.clone();
        self.payee.text = text.clone();
        self.payee.unreadable = result.is_none();
        PayeeCheck { result, detail: text }
    }

    /// Passes the bank's messages to the user on.
    fn report_messages<V>(&self, reply: &Reply<V>) {
        for message in reply.bank_messages() {
            let subject = registration::scrub(message.subject()).into_owned();
            let text = registration::scrub(message.text()).into_owned();
            self.op.emit(Event::BankMessage { subject, text });
        }
    }
}
