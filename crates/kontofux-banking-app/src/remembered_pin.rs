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
//! **A plugin login's secret** (its password or credential bundle) follows
//! other rules, because a plugin's service, not a bank, judges it and a
//! wrong one costs nothing but a failed sync, while asking again is how
//! many services refresh a session ([`PinKeeper::for_plugin`]):
//!
//! - It answers only the prompt of the kind the approved plugin declared
//!   ([`PluginCredentials`]): a password prompt or the credential prompt
//!   ([`Prompt::Credential`], with its own, larger limit). A website
//!   plugin's stored password answers nothing: only Kontofux's sign-in
//!   window gets it.
//! - It is sent at most once per operation, like a PIN; a second ask goes
//!   to the user and leaves it stored, also if it doesn't fit the prompt.
//! - It is deleted only when the plugin reports it rejected
//!   ([`Event::PinChecked`] with `accepted: false`, the plugin's
//!   `secret-checked(rejected)`), never for a failed operation.
//!
//! **A website plugin's password** is never a prompt's answer: only
//! Kontofux's sign-in window fills it in ([`PinKeeper::sign_in_password`]).
//! The stored one is filled in at most once per operation; with
//! remembering on and nothing stored, the user types it in Kontofux's own
//! dialog first, and it is stored once the sign-in reached the website's
//! "signed in" page ([`PinKeeper::on_signed_in`]). Only the plugin's
//! verdict (`secret-checked(rejected)`) deletes it, as above.
//!
//! FinTS's rules above stay as they are.
//!
//! The keeper is free of I/O: it records the [`PinChange`]s to apply to the
//! connection (taken with [`PinKeeper::take_changes`]) and keeps its own
//! copy of the storage up to date, which is all the setup assistant needs
//! for a login that has no connection yet.

use kontofux_core::plugin::{PluginCredentials, PluginKind};
use kontofux_core::{BackendId, ConnectionKind, Database, LoginSecret, PinChange, PinStorage, PluginPermissions};

use kontofux_banking::error::{BankError, BankErrorKind};
use kontofux_banking::prompt::{credential_fits, text_fits, Answer, Event, Prompt, SecretPrompt};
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

/// Whose rules a [`PinKeeper`] follows (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rules {
    /// A bank's PIN.
    FinTs,
    /// A plugin login's secret, which answers only prompts of this kind;
    /// `None`: none at all.
    Plugin(Option<SecretKind>),
    /// A website plugin's password: only for the sign-in window.
    Website,
}

/// What the sign-in window fills in as the password, see
/// [`PinKeeper::sign_in_password`].
#[derive(Debug, PartialEq, Eq)]
pub enum SignInPassword {
    /// The stored password.
    Stored(Secret),
    /// Ask the user in Kontofux's own dialog first, offering "Remember
    /// Password" (checked); `stored_rejected`: the stored one was just
    /// rejected (deleted), say so.
    Ask { stored_rejected: bool },
    /// Nothing: the user types it on the website, Kontofux never learns it.
    Nothing,
}

/// The kind of prompt a plugin login's stored secret may answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecretKind {
    Password,
    CredentialBundle,
}

impl Rules {
    /// The rules of a login of `kind`: a bank's, or a plugin's with what the
    /// approval in `database` of its plugin and signer declared.
    fn of(database: &Database, kind: &ConnectionKind) -> Self {
        match kind.plugin() {
            None => Rules::FinTs,
            Some(plugin) => {
                let approval =
                    database.plugins().approval(&plugin.plugin).filter(|approval| approval.signer == plugin.signer);
                Rules::of_plugin(approval.map(|approval| &approval.permissions))
            }
        }
    }

    /// The rules of a login through the plugin approved with
    /// `permissions` (`None`: no approval, so its stored secret answers
    /// nothing).
    fn of_plugin(permissions: Option<&PluginPermissions>) -> Self {
        if permissions.is_some_and(|permissions| {
            permissions.kind == PluginKind::Website && permissions.credentials == PluginCredentials::Password
        }) {
            return Rules::Website;
        }
        let kind = permissions.and_then(|permissions| match (permissions.kind, permissions.credentials) {
            // Only the sign-in window fills in a website's password.
            (PluginKind::Website, _) | (_, PluginCredentials::None) => None,
            (PluginKind::Aggregator, PluginCredentials::Password) => Some(SecretKind::Password),
            (PluginKind::Aggregator, PluginCredentials::CredentialBundle) => Some(SecretKind::CredentialBundle),
        });
        Rules::Plugin(kind)
    }
}

/// A prompt for this login's secret, as a [`PinKeeper`] sees it.
enum Asked<'a> {
    Pin(&'a SecretPrompt),
    Credential,
}

/// Follows the PIN of one login through one bank operation.
#[derive(Debug)]
pub struct PinKeeper {
    /// The backend's reference to the login.
    login: String,
    rules: Rules,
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
    /// A keeper for the FinTS login `login` (its backend reference) whose
    /// PIN storage is `storage`.
    pub fn new(login: String, storage: PinStorage) -> Self {
        Self::with_rules(login, storage, Rules::FinTs)
    }

    /// A keeper for the plugin login `login` whose secret's storage is
    /// `storage`, through the plugin approved with `permissions` (`None`
    /// if it isn't approved: then the stored secret answers nothing).
    pub fn for_plugin(login: String, storage: PinStorage, permissions: Option<&PluginPermissions>) -> Self {
        Self::with_rules(login, storage, Rules::of_plugin(permissions))
    }

    fn with_rules(login: String, storage: PinStorage, rules: Rules) -> Self {
        Self {
            login,
            rules,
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
    /// connection has (yet). A plugin connection's follows the plugin
    /// rules, with what its approved plugin declared.
    pub fn for_request(database: &Database, backend: &BackendId, request: &Request) -> Option<(u64, Self)> {
        let connection = request.connection()?;
        let login = connection.backend_ref.as_deref().filter(|login| !login.is_empty())?;
        let stored = database.bank_connections.iter().find(|stored| {
            stored.backend == *backend
                && stored.backend_ref.as_deref() == Some(login)
                && same_login(&stored.kind, &connection.kind)
        })?;
        let rules = Rules::of(database, &stored.kind);
        Some((stored.id, Self::with_rules(login.to_owned(), stored.pin.clone(), rules)))
    }

    /// The keeper for a setup step `request` of a login that has no bank
    /// connection yet, whose secret's storage is `storage` (the setup
    /// assistant's "Remember PIN"): the rules of the request's own kind of
    /// login, for a plugin with what its approval in `database` declared.
    /// `None` for a request that names no login.
    pub fn for_setup(database: &Database, request: &Request, storage: PinStorage) -> Option<Self> {
        let login = request.login_ref().filter(|login| !login.is_empty())?;
        let rules = Rules::of(database, request.connection_kind()?);
        Some(Self::with_rules(login.to_owned(), storage, rules))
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

    /// What of `prompt` is this login's secret, if anything: its PIN
    /// prompt, or (for a plugin that declared a credential bundle) its
    /// credential prompt. A plugin login's prompt of a kind its plugin
    /// didn't declare is not its secret's.
    fn asked<'a>(&self, prompt: &'a Prompt) -> Option<Asked<'a>> {
        match (prompt, self.rules) {
            (Prompt::Secret(secret), Rules::FinTs | Rules::Plugin(Some(SecretKind::Password)))
                if secret.login.as_deref() == Some(self.login.as_str()) =>
            {
                Some(Asked::Pin(secret))
            }
            (Prompt::Credential(credential), Rules::Plugin(Some(SecretKind::CredentialBundle)))
                if credential.login == self.login =>
            {
                Some(Asked::Credential)
            }
            _ => None,
        }
    }

    /// The stored secret as the answer to `asked`, if it fits.
    fn stored_answer(&self, asked: &Asked<'_>) -> Option<Answer> {
        let stored = self.storage.stored()?.expose();
        match asked {
            Asked::Pin(prompt) => text_fits(stored, prompt.min_len, prompt.max_len, prompt.numeric)
                .then(|| Answer::Secret(Secret::new(stored.to_owned()))),
            Asked::Credential => credential_fits(stored).then(|| Answer::Credential(Secret::new(stored.to_owned()))),
        }
    }

    /// Decides how to handle `prompt`.
    pub fn on_prompt(&mut self, prompt: &Prompt) -> PinPrompt {
        let Some(asked) = self.asked(prompt) else {
            return PinPrompt::NotThisLogin;
        };
        // Asked again: the PIN given last wasn't taken (or isn't known to
        // be). A typed one is not stored; a bank's stored PIN is deleted
        // and never sent a second time. A plugin's stored secret stays: a
        // service asks again for other reasons than a wrong one, and only
        // its explicit verdict deletes it.
        if self.typed.take().is_none() && self.rules == Rules::FinTs {
            self.reject_stored();
        }
        if !self.sent_stored && self.storage.stored().is_some() {
            if let Some(answer) = self.stored_answer(&asked) {
                self.sent_stored = true;
                return PinPrompt::Answer(answer);
            }
            // The bank's rules changed since it was stored: sending it
            // would end the operation, again and again. Ask instead. (A
            // plugin's is only not sent.)
            if self.rules == Rules::FinTs {
                self.drop_stored();
            }
        }
        let stored_rejected = self.stored_rejected && !self.rejection_shown;
        self.rejection_shown |= stored_rejected;
        PinPrompt::Ask { remember: self.storage.is_on(), stored_rejected }
    }

    /// What the sign-in window of a website plugin's login fills in as the
    /// password: the stored one (once per operation, and only if it fits
    /// the limit of a password), else the user's, typed in Kontofux's own
    /// dialog first if remembering is on, else nothing. Nothing for any
    /// other login.
    pub fn sign_in_password(&mut self) -> SignInPassword {
        if self.rules != Rules::Website {
            return SignInPassword::Nothing;
        }
        if !self.sent_stored {
            if let Some(stored) = self.storage.stored() {
                let stored = stored.expose();
                if text_fits(stored, 1, kontofux_banking::validate::MAX_SECRET_LEN as u32, false) {
                    self.sent_stored = true;
                    return SignInPassword::Stored(Secret::new(stored.to_owned()));
                }
            }
        }
        if !self.storage.is_on() {
            return SignInPassword::Nothing;
        }
        let stored_rejected = self.stored_rejected && !self.rejection_shown;
        self.rejection_shown |= stored_rejected;
        SignInPassword::Ask { stored_rejected }
    }

    /// The password the user typed for the sign-in window
    /// ([`SignInPassword::Ask`]), and their "Remember Password" choice:
    /// kept until the sign-in worked.
    pub fn on_sign_in_typed(&mut self, password: &Secret, remember: bool) {
        if self.rules != Rules::Website {
            return;
        }
        if remember {
            self.change(PinChange::Remember);
            self.typed = LoginSecret::new(password.expose().to_owned()).ok();
        } else {
            self.change(PinChange::Forget);
            self.typed = None;
        }
    }

    /// The sign-in window ended: `password_worked` if it reached the
    /// website's "signed in" page with the password it filled in (the form
    /// page didn't load again after the fill). Only then is a password the
    /// user typed and wants remembered stored; else it is dropped (a typo
    /// fixed on the page would otherwise be stored, and sent first every
    /// time after).
    pub fn on_signed_in(&mut self, password_worked: bool) {
        if self.rules != Rules::Website {
            return;
        }
        match self.typed.take() {
            Some(typed) if password_worked => {
                self.typed_accepted = true;
                self.change(PinChange::Accepted(typed));
            }
            _ => {}
        }
    }

    /// Records the user's answer to a prompt that was
    /// [`PinPrompt::Ask`]ed, with their "Remember PIN" choice.
    pub fn on_answer(&mut self, prompt: &Prompt, answer: &Answer, remember: bool) {
        let secret = match (self.asked(prompt), answer) {
            (Some(Asked::Pin(_)), Answer::Secret(secret)) | (Some(Asked::Credential), Answer::Credential(secret)) => {
                secret
            }
            _ => return,
        };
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
        // A website's typed password is stored only by the sign-in's own
        // verdict (`on_signed_in`), never for an operation that succeeded
        // some other way.
        let typed = typed.filter(|_| self.rules != Rules::Website);
        // A plugin's stored secret goes only by its explicit verdict.
        let outcome = match (self.rules, outcome) {
            (Rules::Plugin(_) | Rules::Website, Err(_)) => Err(BankErrorKind::Backend),
            (_, outcome) => outcome,
        };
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
