/* login.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! One operation on an existing login: the bank access over the login's
//! record, its PIN, the dialog with the bank and what the operation
//! reports about the login at its end.
//!
//! A challenge left in the record by an earlier operation is discarded
//! before anything else (docs/architecture.md §9): challenges never
//! outlive the helper run that got them, and the order of a discarded
//! approval becomes an order in doubt. Then the tracked orders the app has
//! settled leave the record; the operation reports the remaining
//! ones at its end. Where the bank wants the login synchronised again (a
//! new system id, fresh parameters), [`LoginOperation::log_in`] does that
//! once and logs in again.

use kontofux_banking::types::{AccountRef, ConnectionRef};
use kontofux_banking::{BankError, Event, LeftOut, Operation};
use kontofux_fints_banking::blocking::Bank;
use kontofux_fints_banking::{Account, Error, Remedy};
use kontofux_model::{ConnectionKind, FinTsPinTan};

use crate::access::{self, Connector};
use crate::challenge::{Failure, PayeeNote, Session};
use crate::credentials::Pins;
use crate::errors::bank_error;
use crate::services;
use crate::store::{Checkpoints, OperationStore};
use crate::tracked;
use crate::{identity, registration};

/// The bank access of one operation on an existing login.
pub struct LoginOperation<'op, C: Connector> {
    pub bank: Bank<C::Transport, OperationStore>,
    pub pins: Pins<'op>,
    op: &'op Operation,
    /// The login's reference.
    login: String,
    settings: FinTsPinTan,
    /// The login's accounts, once listed ([`LoginOperation::accounts`]).
    accounts: Option<Vec<Account>>,
    /// What the bank said about a payee, and the user's decision.
    payee: PayeeNote,
}

impl<'op, C: Connector> LoginOperation<'op, C> {
    /// Opens the login of `connection` for `op` over the record in the
    /// operation's state, discards a challenge an earlier operation left in
    /// it and settles the tracked orders the app names. Nothing is sent.
    /// `checkpoints`: whether the request may make record writes durable
    /// at once (it may send an order).
    ///
    /// # Errors
    ///
    /// Those of [`identity::resolve_login`], [`access::setup`] and
    /// [`access::open`]; [`kontofux_banking::BankErrorKind::NotSaved`] if
    /// the discarded challenge or a settlement can't be recorded.
    pub fn open(
        connector: &C,
        op: &'op Operation,
        connection: &ConnectionRef,
        checkpoints: Checkpoints,
    ) -> Result<Self, BankError> {
        let access = identity::resolve_login(connection)?;
        let ConnectionKind::FinTsPinTan(settings) = &connection.kind;
        let login = identity::login_ref(&access);
        let setup = access::setup(settings, op.client(), connector.registration())?;
        let store = OperationStore::new(op, access, &login, checkpoints)?;
        let mut bank = access::open(connector, op, setup, &settings.server_url, store)?;
        if bank.pending_challenge().is_some() {
            log::info!("discarding a challenge an earlier operation left unanswered");
            bank.discard_challenge().map_err(|error| bank_error(&error))?;
        }
        tracked::settle(&mut bank, &op.settled_orders())?;
        let pins = Pins::new(op, &login);
        Ok(Self { bank, pins, op, login, settings: settings.clone(), accounts: None, payee: PayeeNote::default() })
    }

    /// The login's reference.
    pub fn login(&self) -> &str {
        &self.login
    }

    /// The login's settings, as the connection has them.
    pub fn settings(&self) -> &FinTsPinTan {
        &self.settings
    }

    /// The operation.
    pub fn op(&self) -> &'op Operation {
        self.op
    }

    /// The access with what answering challenges needs.
    pub fn session(&mut self) -> Session<'_, 'op, C::Transport, OperationStore> {
        Session::new(&mut self.bank, &mut self.pins, self.op, &mut self.payee)
    }

    /// Opens the dialog. Where the bank wants the login synchronised first
    /// (a new system id, fresh parameter data, or a record never
    /// synchronised), synchronises once and logs in again.
    ///
    /// # Errors
    ///
    /// See [`Failure`].
    pub fn log_in(&mut self) -> Result<(), Failure> {
        match self.session().run(|bank, credentials| bank.login(credentials)) {
            Err(Failure::Bank(error)) if error.remedy() == Remedy::Resynchronize => {
                log::info!("the bank asks to synchronise the login again");
                self.session().run(|bank, credentials| bank.synchronize(credentials))?;
                self.session().run(|bank, credentials| bank.login(credentials)).map(drop)
            }
            other => other.map(drop),
        }
    }

    /// The login's accounts, with IBAN and BIC where the bank lists its
    /// SEPA accounts (in the open dialog), merged with those of the user
    /// parameter data ([`identity::accounts_of`]). Listed once per
    /// operation.
    ///
    /// # Errors
    ///
    /// See [`Failure`].
    pub fn accounts(&mut self) -> Result<Vec<Account>, Failure> {
        if let Some(accounts) = &self.accounts {
            return Ok(accounts.clone());
        }
        let sepa = match self.session().run(|bank, credentials| bank.accounts(credentials)) {
            Ok(reply) => reply.into_value(),
            Err(Failure::Bank(Error::NotOffered(_))) => Vec::new(),
            Err(Failure::Bank(Error::Incomplete(incomplete))) => match incomplete.into_partial::<Vec<Account>>() {
                Ok(partial) => {
                    self.op.emit(Event::LeftOut(LeftOut::Accounts));
                    partial.into_value()
                }
                Err(incomplete) => return Err(Failure::Bank(Error::Incomplete(incomplete))),
            },
            Err(failure) => return Err(failure),
        };
        let accounts = identity::accounts_of(sepa, self.bank.known_accounts());
        self.accounts = Some(accounts.clone());
        Ok(accounts)
    }

    /// Logs in and runs `each` for every item of `wanted` (with its index
    /// and the account `account_of` it names), in order, in one dialog:
    /// one result per item. The bank's refusal of one account doesn't stop
    /// the others; a failure that ends the dialog (a refused PIN, a lost
    /// connection, a cancelled challenge) is every later account's result
    /// too.
    ///
    /// # Errors
    ///
    /// Why the login failed or its accounts can't be listed.
    pub fn per_account<W, T>(
        &mut self,
        wanted: &[W],
        account_of: impl Fn(&W) -> &AccountRef,
        mut each: impl FnMut(&mut Self, u32, &W, &Account) -> Result<T, Failure>,
    ) -> Result<Vec<Result<T, BankError>>, BankError> {
        self.log_in()?;
        let accounts = self.accounts()?;
        let mut ended: Option<BankError> = None;
        let mut results = Vec::new();
        for (index, wanted) in (0_u32..).zip(wanted) {
            let outcome = match &ended {
                Some(error) => Err(error.clone()),
                None => identity::resolve_account(&accounts, account_of(wanted)).and_then(|account| {
                    each(self, index, wanted, account).map_err(|failure| {
                        let ends = ends_dialog(&failure);
                        let error = BankError::from(failure);
                        if ends {
                            ended = Some(error.clone());
                        }
                        error
                    })
                }),
            };
            results.push(outcome);
        }
        Ok(results)
    }

    /// What the bank said about a payee during the operation, and what the
    /// user decided.
    pub fn payee(&self) -> &PayeeNote {
        &self.payee
    }

    /// Ends the operation, whatever its outcome: ends the dialog (best
    /// effort) and reports what the bank offers the login's accounts and
    /// the orders the record keeps.
    pub fn finish(mut self) {
        if self.bank.is_logged_in() {
            if let Some(credentials) = self.pins.current() {
                if let Err(error) = self.bank.logout(credentials) {
                    log::debug!("ending the dialog failed: {}", registration::scrub(&error.to_string()));
                }
            }
        }
        let accounts = self.accounts.take().unwrap_or_else(|| self.bank.known_accounts().to_vec());
        let mut report = services::report(&self.bank.capabilities(), &accounts);
        report.tracked_orders = tracked::report(&self.bank);
        self.op.report_login(report);
    }
}

/// Whether `failure` ends the dialog, so that no other account can be
/// served in it. The bank's refusal of one account, or of what it offers,
/// doesn't.
fn ends_dialog(failure: &Failure) -> bool {
    !matches!(
        failure,
        Failure::Bank(
            Error::Rejected(_) | Error::NotOffered(_) | Error::Statement(_) | Error::Limit(_) | Error::WrongTan(_)
        )
    )
}
