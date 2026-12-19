/* remembered_pin.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The app's side of a remembered login PIN during one bank operation.
//!
//! A user can let Kontofux remember a connection's PIN
//! ([`kontofux_core::PinStorage`], off by default). A [`PinKeeper`] follows
//! one operation of that connection:
//!
//! - **Answering.** A PIN prompt is answered from the stored PIN only if
//!   the backend names exactly this connection's login in it
//!   ([`SecretPrompt::login`]) and the stored PIN hasn't been given in this
//!   operation yet. Every other prompt
//!   is asked as usual; the PIN prompts of this login offer "Remember PIN".
//!   So the stored PIN crosses to the backend only as the answer to that
//!   one prompt, and at most once per operation.
//! - **Storing.** A PIN the user typed and wants remembered is stored only
//!   once the bank accepted it: the backend reports it
//!   ([`Event::PinChecked`]) or the operation succeeds. A rejected one is
//!   dropped.
//! - **Rejection.** If the bank rejects the stored PIN (a negative
//!   [`Event::PinChecked`], a repeated PIN prompt, or the operation failing
//!   with [`BankErrorKind::BadCredentials`] or
//!   [`BankErrorKind::AccessBlocked`] — also a payment that wasn't sent
//!   for that reason, see [`login_outcome`]), it is deleted at once and
//!   never sent again: a wrong PIN sent automatically could get the login
//!   blocked. Remembering stays on, so the next PIN the bank accepts takes
//!   its place, and the user is told. A stored PIN that doesn't fit the
//!   prompt's limits is dropped the same way instead of being sent.
//!
//! The keeper is free of I/O: it records the [`PinChange`]s to apply to the
//! connection (taken with [`PinKeeper::take_changes`]) and keeps its own
//! copy of the storage up to date, which is all the setup assistant needs
//! for a login that has no connection yet.

use kontofux_core::{BackendId, ConnectionKind, Database, LoginSecret, PinChange, PinStorage};

use kontofux_banking::error::{BankError, BankErrorKind};
use kontofux_banking::prompt::{text_fits, Answer, Event, Prompt, SecretPrompt};
use kontofux_banking::protocol::{Request, Response};
use kontofux_banking::secret::Secret;
use kontofux_banking::PaymentOutcome;

/// What to do with a prompt, see [`PinKeeper::on_prompt`].
#[derive(Debug, PartialEq, Eq)]
pub enum PinPrompt {
    /// Not a PIN prompt of this login: ask it as usual.
    NotThisLogin,
    /// Send this answer (the stored PIN) without asking.
    Answer(Answer),
    /// Ask the user, offering "Remember PIN" (checked if `remember`).
    /// `stored_rejected`: the bank has just rejected the stored PIN, which
    /// is deleted; say so.
    Ask { remember: bool, stored_rejected: bool },
}

/// Follows the PIN of one login through one bank operation.
#[derive(Debug)]
pub struct PinKeeper {
    /// The backend's reference to the login.
    login: String,
    storage: PinStorage,
    /// The stored PIN was sent in this operation.
    sent_stored: bool,
    /// The bank said it accepted the stored PIN in this operation.
    stored_accepted: bool,
    /// A PIN the user typed in this operation was accepted and stored.
    typed_accepted: bool,
    /// A PIN the user typed in this operation and wants remembered, until
    /// the bank's verdict on it.
    typed: Option<LoginSecret>,
    /// The bank rejected the stored PIN in this operation.
    stored_rejected: bool,
    /// The user saw that the stored PIN was rejected.
    rejection_shown: bool,
    changes: Vec<PinChange>,
}

impl PinKeeper {
    /// A keeper for the login `login` (its backend reference) whose PIN
    /// storage is `storage`.
    pub fn new(login: String, storage: PinStorage) -> Self {
        Self {
            login,
            storage,
            sent_stored: false,
            stored_accepted: false,
            typed_accepted: false,
            typed: None,
            stored_rejected: false,
            rejection_shown: false,
            changes: Vec::new(),
        }
    }

    /// The keeper for `request` if it is an operation of a bank connection
    /// recorded in `database` (served by `backend`), with that connection's
    /// id; `None` for requests without a connection or for logins no
    /// connection has (yet).
    pub fn for_request(database: &Database, backend: &BackendId, request: &Request) -> Option<(u64, Self)> {
        let connection = request.connection()?;
        let login = connection.backend_ref.as_deref().filter(|login| !login.is_empty())?;
        database
            .bank_connections
            .iter()
            .find(|stored| {
                stored.backend == *backend
                    && stored.backend_ref.as_deref() == Some(login)
                    && same_login(&stored.kind, &connection.kind)
            })
            .map(|stored| (stored.id, Self::new(login.to_owned(), stored.pin.clone())))
    }

    /// The backend's reference to the login.
    pub fn login(&self) -> &str {
        &self.login
    }

    /// The login's PIN storage, with every change of this operation.
    pub fn storage(&self) -> &PinStorage {
        &self.storage
    }

    /// The changes since the last call, in order, to apply to the
    /// connection with [`Database::change_pin_storage`].
    pub fn take_changes(&mut self) -> Vec<PinChange> {
        std::mem::take(&mut self.changes)
    }

    /// Applies the changes since the last call to the connection
    /// `connection_id` in `database`; returns whether it changed.
    pub fn apply_changes(&mut self, database: &mut Database, connection_id: u64) -> bool {
        let mut changed = false;
        for change in self.take_changes() {
            changed |= database.change_pin_storage(connection_id, change).unwrap_or(false);
        }
        changed
    }

    /// Whether the bank rejected the stored PIN in this operation and the
    /// user hasn't been told by a PIN prompt ([`PinPrompt::Ask`]).
    pub fn rejection_untold(&self) -> bool {
        self.stored_rejected && !self.rejection_shown
    }

    fn change(&mut self, change: PinChange) {
        if self.storage.apply(change.clone()) {
            self.changes.push(change);
        }
    }

    /// The PIN of this operation that is stored — the one sent from
    /// storage, or one typed and stored after the bank accepted it — was
    /// rejected after all (e.g. the bank refused or blocked the login in a
    /// later message): it is deleted.
    fn reject_stored(&mut self) {
        if self.sent_stored || self.typed_accepted {
            self.drop_stored();
        }
    }

    /// Deletes the stored PIN for good (remembering stays on).
    fn drop_stored(&mut self) {
        if !self.stored_rejected {
            self.stored_rejected = true;
            self.change(PinChange::StoredRejected);
        }
    }

    fn is_this_login(&self, prompt: &SecretPrompt) -> bool {
        prompt.login.as_deref() == Some(self.login.as_str())
    }

    /// Decides how to handle `prompt`.
    pub fn on_prompt(&mut self, prompt: &Prompt) -> PinPrompt {
        let Prompt::Secret(prompt) = prompt else {
            return PinPrompt::NotThisLogin;
        };
        if !self.is_this_login(prompt) {
            return PinPrompt::NotThisLogin;
        }
        // Asked again: the PIN given last wasn't taken (or isn't known to
        // be). A typed one is not stored; the stored one is deleted and
        // never sent a second time.
        if self.typed.take().is_none() {
            self.reject_stored();
        }
        if !self.sent_stored {
            if let Some(pin) = self.storage.stored() {
                if text_fits(pin.expose(), prompt.min_len, prompt.max_len, prompt.numeric) {
                    self.sent_stored = true;
                    return PinPrompt::Answer(Answer::Secret(Secret::new(pin.expose().to_owned())));
                }
                // The bank's rules changed since it was stored: sending it
                // would end the operation, again and again. Ask instead.
                self.drop_stored();
            }
        }
        let stored_rejected = self.stored_rejected && !self.rejection_shown;
        self.rejection_shown |= stored_rejected;
        PinPrompt::Ask { remember: self.storage.is_on(), stored_rejected }
    }

    /// Records the user's answer to a prompt that was
    /// [`PinPrompt::Ask`]ed, with their "Remember PIN" choice.
    pub fn on_answer(&mut self, prompt: &Prompt, answer: &Answer, remember: bool) {
        let Prompt::Secret(prompt) = prompt else { return };
        let Answer::Secret(secret) = answer else { return };
        if !self.is_this_login(prompt) {
            return;
        }
        if remember {
            self.change(PinChange::Remember);
            self.typed = LoginSecret::new(secret.expose().to_owned()).ok();
        } else {
            self.change(PinChange::Forget);
            self.typed = None;
        }
    }

    /// Takes note of the bank's verdict on a PIN.
    pub fn on_event(&mut self, event: &Event) {
        let Event::PinChecked { login, accepted } = event else { return };
        if *login != self.login {
            return;
        }
        // The verdict is on the PIN given last: a typed one if there is one.
        match (self.typed.take(), accepted) {
            (Some(typed), true) => {
                self.typed_accepted = true;
                self.change(PinChange::Accepted(typed));
            }
            (Some(_), false) => {}
            (None, true) => self.stored_accepted |= self.sent_stored,
            (None, false) => self.reject_stored(),
        }
    }

    /// The operation ended with `outcome`: a typed PIN is stored if the
    /// operation succeeded, the stored PIN deleted if it failed for a
    /// wrong PIN (unless the bank had accepted it) or a blocked login.
    pub fn finish(&mut self, outcome: Result<(), BankErrorKind>) {
        let typed = self.typed.take();
        match outcome {
            Ok(()) => {
                if let Some(typed) = typed {
                    self.change(PinChange::Accepted(typed));
                }
            }
            Err(BankErrorKind::BadCredentials) if typed.is_none() && !self.stored_accepted && !self.typed_accepted => {
                self.reject_stored()
            }
            Err(BankErrorKind::AccessBlocked) if typed.is_none() => self.reject_stored(),
            Err(_) => {}
        }
    }
}

/// What an operation's result says about its login, for
/// [`PinKeeper::finish`]. An order answers with a result even when it
/// failed: one that wasn't sent because the bank
/// refused the login fails with that error's kind here, and one whose
/// outcome is unknown or that was cancelled doesn't count as a success
/// (with a kind that leaves the stored PIN alone).
pub fn login_outcome(result: &Result<Response, BankError>) -> Result<(), BankErrorKind> {
    let outcome = match result {
        Err(error) => return Err(error.kind),
        Ok(Response::Order(result)) => &result.outcome,
        Ok(_) => return Ok(()),
    };
    match outcome {
        PaymentOutcome::Accepted | PaymentOutcome::Rejected { .. } => Ok(()),
        PaymentOutcome::NotSent(error) => Err(error.kind),
        PaymentOutcome::Cancelled => Err(BankErrorKind::Cancelled),
        PaymentOutcome::Unknown => Err(BankErrorKind::Backend),
    }
}

/// Whether two connection settings name the same login at the same bank
/// (other settings, e.g. the TAN method, may differ): for a plugin, the
/// same plugin of the same signer with the same settings (the user name is
/// one), so a remembered secret never answers for a changed login.
fn same_login(a: &ConnectionKind, b: &ConnectionKind) -> bool {
    match (a, b) {
        (ConnectionKind::FinTsPinTan(a), ConnectionKind::FinTsPinTan(b)) => {
            a.bank_code == b.bank_code && a.user_id == b.user_id && a.customer_id == b.customer_id
        }
        (ConnectionKind::Plugin(a), ConnectionKind::Plugin(b)) => a == b,
        (ConnectionKind::FinTsPinTan(_), ConnectionKind::Plugin(_))
        | (ConnectionKind::Plugin(_), ConnectionKind::FinTsPinTan(_)) => false,
    }
}

#[cfg(test)]
mod tests;
