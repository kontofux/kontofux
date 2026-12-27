/* credentials.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The login's PIN during one operation (docs/architecture.md, "Challenges").
//!
//! The PIN is asked once per operation, right before the first call that
//! needs it, in a prompt naming the login exactly
//! ([`SecretPrompt::login`]), so the app can answer it from a remembered
//! PIN. The bank's verdict goes back to the app ([`Event::PinChecked`]):
//! accepted after the first answer to a message the PIN signed, refused on
//! a wrong PIN or a lock, also when the refusal comes inside an order in
//! doubt. A refused PIN is never sent again: the operation fails and the
//! user starts it anew. The PIN lives in the library's `Credentials`,
//! which erase it when dropped.

use kontofux_banking::{BankError, BankErrorKind, Event, Operation, SecretPrompt};
use kontofux_fints_banking::{Credentials, Error, Pin, Remedy};

/// The longest PIN FinTS allows (PINTAN "PIN", an..99).
const MAX_PIN_LEN: u32 = 99;

/// What the bank said about the PIN so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Unknown,
    Accepted,
    Refused,
}

/// The PIN of one login for one operation.
pub struct Pins<'a> {
    op: &'a Operation,
    /// The login's reference, as the app knows it.
    login: String,
    credentials: Option<Credentials>,
    verdict: Verdict,
}

impl<'a> Pins<'a> {
    /// The PIN of the login `login` (its reference) for `op`; nothing is
    /// asked yet.
    pub fn new(op: &'a Operation, login: &str) -> Self {
        Self { op, login: login.to_owned(), credentials: None, verdict: Verdict::Unknown }
    }

    /// The credentials for the next call to the bank: the PIN is asked the
    /// first time.
    ///
    /// # Errors
    ///
    /// The interruption if the user declined; [`BankErrorKind::BadCredentials`]
    /// once the bank refused the PIN (it is never sent again).
    pub fn credentials(&mut self) -> Result<&Credentials, BankError> {
        if self.verdict == Verdict::Refused {
            return Err(BankError::new(BankErrorKind::BadCredentials, "the bank refused the PIN of this operation"));
        }
        match &mut self.credentials {
            Some(credentials) => Ok(credentials),
            empty => {
                let prompt = SecretPrompt {
                    text: String::new(),
                    min_len: 1,
                    max_len: MAX_PIN_LEN,
                    numeric: false,
                    login: Some(self.login.clone()),
                };
                let secret = self.op.ask_secret(prompt)?;
                // The copy moves into the PIN, which erases it when dropped;
                // the secret erases its own.
                Ok(empty.insert(Credentials::pin(Pin::new(secret.expose().to_owned()))))
            }
        }
    }

    /// The credentials asked for in this operation, if any and not refused:
    /// for ending the dialog they opened.
    pub fn current(&self) -> Option<&Credentials> {
        self.credentials.as_ref()
    }

    /// Takes note of the bank's answer to a call the PIN signed, and tells
    /// the app the verdict on the PIN: its acceptance the first time it is
    /// known, and a refusal whenever it comes (a bank may refuse a PIN it
    /// accepted earlier in the operation, e.g. in the new dialog of an
    /// approval's status request: the app must not keep it).
    pub fn note<T>(&mut self, result: &Result<T, Error>) {
        if self.credentials.is_none() {
            return;
        }
        let verdict = match result {
            // An answer to the signed message, or a refused TAN: the bank
            // checked the PIN first.
            Ok(_) | Err(Error::WrongTan(_)) if self.verdict == Verdict::Unknown => Verdict::Accepted,
            Err(error) if refuses_pin(error) => Verdict::Refused,
            _ => return,
        };
        self.judge(verdict);
    }

    /// The bank refused the PIN in an answer that isn't an error of its call
    /// (its own list of pending transactions, asked for beside the booked
    /// ones): as a refusal [`Self::note`] sees.
    pub fn refuse(&mut self) {
        if self.credentials.is_some() {
            self.judge(Verdict::Refused);
        }
    }

    fn judge(&mut self, verdict: Verdict) {
        self.verdict = verdict;
        if verdict == Verdict::Refused {
            // Erased now, never sent again.
            self.credentials = None;
        }
        let accepted = verdict == Verdict::Accepted;
        self.op.emit(Event::PinChecked { login: self.login.clone(), accepted });
    }
}

/// Whether `error` is the bank refusing the PIN: wrong or locked, also
/// inside an order in doubt (where new login data, 3072, is no verdict on
/// the PIN).
fn refuses_pin(error: &Error) -> bool {
    match error {
        Error::WrongPin(_) | Error::AccessLocked(_) => true,
        Error::InDoubt(doubt) => doubt.credentials_refusal().is_some() && error.remedy() != Remedy::UpdateLoginData,
        _ => false,
    }
}
