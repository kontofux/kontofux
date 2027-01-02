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
//!
//! The bank's own list of pending transactions is read beside the booked ones
//! and must never cost an account's data: where it ended the dialog
//! ([`LoginOperation::list_failed`]), the next account is read in a new one,
//! and no list is asked for any more, as the same answer might end that too. A
//! PIN the bank refused then is not sent again. The app gets to know of it, so
//! that the next syncs don't ask for one either.

use kontofux_banking::types::{AccountRef, ConnectionRef};
use kontofux_banking::{BankError, BankErrorKind, Event, LeftOut, Operation};
use kontofux_fints_banking::blocking::Bank;
use kontofux_fints_banking::{Account, DialogFate, Error, PendingFailure, Remedy};
use kontofux_model::{FinTsPinTan, PendingListFailure};

use crate::access::{self, Connector};
use crate::challenge::{Asking, CheckedPayment, Failure, PayeeNote, Session};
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
    /// Whether the user may skip the TANs of the calls from now on.
    asking: Asking,
    /// What is asked for now comes along with something else
    /// ([`Self::let_user_skip`]).
    optional: bool,
    /// Whether the bank's own lists of pending transactions are asked for.
    asks_for_lists: bool,
    /// Such a list ended the dialog: the next call needs a new one.
    dialog_lost: bool,
    /// The bank refused the login after a list had ended the dialog.
    login_refused: bool,
    /// Why no further account can be served, once a failure ended the
    /// dialog.
    ended: Option<BankError>,
}

/// What became of an account's turn in [`LoginOperation::each_account`].
#[derive(Debug)]
pub enum Turn<T> {
    Taken(Result<T, BankError>),
    /// The operation ended before, with this error.
    NeverCame(BankError),
}

impl<T> Turn<T> {
    /// The account's result: why the operation ended if its turn never came.
    fn into_result(self) -> Result<T, BankError> {
        match self {
            Turn::Taken(result) => result,
            Turn::NeverCame(error) => Err(error),
        }
    }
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
        let settings = identity::fints_settings(&connection.kind)?;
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
        Ok(Self {
            bank,
            pins,
            op,
            login,
            settings: settings.clone(),
            accounts: None,
            payee: PayeeNote::default(),
            asking: Asking::Required,
            optional: false,
            asks_for_lists: true,
            dialog_lost: false,
            login_refused: false,
            ended: None,
        })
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
        Session::new(&mut self.bank, &mut self.pins, self.op, &mut self.payee, &mut self.asking)
    }

    /// From now on the user may skip a TAN or approval: the call fails
    /// with [`Failure::Skipped`], and the dialog goes on. After a refused one
    /// nobody is asked any more, and nothing optional is tried.
    pub fn let_user_skip(&mut self) {
        self.optional = true;
        if self.asking == Asking::Required {
            self.asking = Asking::Skippable;
        }
    }

    /// Ends the operation if the bank refused a TAN or an approval in it: no
    /// account has its turn any more.
    pub fn end_after_refused_tan(&mut self) {
        if self.asking == Asking::Never && self.ended.is_none() {
            log::info!("the bank refused a TAN; what may want another one is left out");
            self.ended = Some(BankError::new(BankErrorKind::TanRefused, "the bank refused a TAN before"));
        }
    }

    /// Whether the operation ended, so that no account has its turn any more.
    pub fn has_ended(&self) -> bool {
        self.ended.is_some()
    }

    /// Whether the next call would log in again first
    /// ([`Self::resume_dialog`]).
    pub fn needs_new_dialog(&self) -> bool {
        self.dialog_lost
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

    /// Whether to ask for the bank's own list of pending transactions along
    /// with the booked ones: not after one ended the dialog.
    pub fn asks_for_lists(&self) -> bool {
        self.asks_for_lists
    }

    /// Takes note that the bank's own list of pending transactions failed. The
    /// booked ones are there, but the dialog may be gone, or the PIN refused:
    /// then no further account has its turn. Returns what the app should
    /// remember: nothing if the user cancelled the operation.
    pub fn list_failed(&mut self, failure: &PendingFailure, answered: bool) -> Option<PendingListFailure> {
        let cancelled = self.op.check_cancelled().is_err();
        let kind = match failure.dialog() {
            DialogFate::Alive if self.bank.is_logged_in() => PendingListFailure::Refused,
            DialogFate::Unknown => PendingListFailure::ConnectionLost,
            _ => PendingListFailure::DialogEnded,
        };
        if kind == PendingListFailure::Refused {
            return (!cancelled).then_some(kind);
        }
        self.dialog_ended_with_list(failure, answered);
        let kind = if self.ended.is_some() { PendingListFailure::LoginRefused } else { kind };
        (!cancelled).then_some(kind)
    }

    fn dialog_ended_with_list(&mut self, failure: &PendingFailure, answered: bool) {
        self.asks_for_lists = false;
        let refusal = match failure.remedy() {
            Remedy::AskForPin => Some((BankErrorKind::BadCredentials, "the bank refused the PIN")),
            // A lock is the bank's answer; anything else that needs the bank
            // is about the message.
            Remedy::ContactBank if answered => Some((BankErrorKind::AccessBlocked, "the access is locked")),
            Remedy::UpdateLoginData => Some((BankErrorKind::LoginDataChanged, "the bank changed the login data")),
            _ => None,
        };
        let Some((kind, detail)) = refusal else {
            log::info!("the bank's list of pending transactions ended the dialog; no more of them are asked for");
            self.dialog_lost = true;
            return;
        };
        log::warn!("with its list of pending transactions {detail}");
        if kind != BankErrorKind::LoginDataChanged {
            self.pins.refuse();
        }
        self.ended = Some(BankError::new(kind, detail));
    }

    /// Opens a new dialog if a list of pending transactions ended the last one.
    ///
    /// # Errors
    ///
    /// Why no further call is possible, for good.
    pub fn resume_dialog(&mut self) -> Result<(), Failure> {
        if let Some(error) = &self.ended {
            return Err(Failure::Stopped(error.clone()));
        }
        if !std::mem::take(&mut self.dialog_lost) {
            return Ok(());
        }
        self.log_in().map_err(|failure| {
            // A TAN nobody was asked for is no answer of the bank to the login.
            let asked = !matches!(failure, Failure::NotAsked);
            let error = BankError::from(failure);
            self.login_refused = asked && refuses_login(error.kind);
            self.ended = Some(error.clone());
            Failure::Stopped(error)
        })
    }

    /// Whether the bank refused the login after its list of pending
    /// transactions had cost the dialog.
    pub fn login_refused_after_list(&self) -> bool {
        self.login_refused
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

    /// Logs in and runs [`Self::each_account`]; a failure that ends the
    /// dialog is every later account's result too.
    ///
    /// # Errors
    ///
    /// Why the login failed or its accounts can't be listed.
    pub fn per_account<W, T>(
        &mut self,
        wanted: &[W],
        account_of: impl Fn(&W) -> &AccountRef,
        each: impl FnMut(&mut Self, u32, &W, &Account) -> Result<T, Failure>,
    ) -> Result<Vec<Result<T, BankError>>, BankError> {
        self.log_in()?;
        let accounts = self.accounts()?;
        Ok(self.each_account(&accounts, wanted, account_of, each).into_iter().map(Turn::into_result).collect())
    }

    /// Runs `each` for every item of `wanted` (with its index and the one of
    /// the login's `accounts` that `account_of` it names), in order, in the
    /// open dialog. The bank's refusal of one account doesn't stop the
    /// others; after a failure that ends the dialog (a refused PIN, a lost
    /// connection, a cancelled challenge, a refusal with which the bank closes
    /// it), here or in an earlier call, or once the user cancelled, no further
    /// account has its turn. Nor does any after a refused TAN or approval for
    /// something the user may skip; elsewhere the others have theirs, but nobody
    /// is asked for another TAN ([`Asking::Never`]).
    pub fn each_account<W, T>(
        &mut self,
        accounts: &[Account],
        wanted: &[W],
        account_of: impl Fn(&W) -> &AccountRef,
        mut each: impl FnMut(&mut Self, u32, &W, &Account) -> Result<T, Failure>,
    ) -> Vec<Turn<T>> {
        let mut turns = Vec::with_capacity(wanted.len());
        for (index, wanted) in (0_u32..).zip(wanted) {
            if self.ended.is_none() {
                self.ended = self.op.check_cancelled().err().map(Into::into);
            }
            // Its failure is every later account's result.
            let _ = self.resume_dialog();
            if let Some(error) = &self.ended {
                turns.push(Turn::NeverCame(error.clone()));
                continue;
            }
            let result = identity::resolve_account(accounts, account_of(wanted)).and_then(|account| {
                each(self, index, wanted, account).map_err(|failure| {
                    let closed = !self.bank.is_logged_in() && !self.dialog_lost;
                    let ends = closed || ends_dialog(&failure);
                    let error = BankError::from(failure);
                    if ends {
                        self.ended = Some(error.clone());
                    }
                    error
                })
            });
            if self.optional {
                // Also if what was read before the refused TAN was kept.
                self.end_after_refused_tan();
            }
            turns.push(Turn::Taken(result));
        }
        turns
    }

    /// What the bank said about a payee during the operation, and what the
    /// user decided.
    pub fn payee(&self) -> &PayeeNote {
        &self.payee
    }

    /// The order about to be sent pays `payment`: what the bank's payee check
    /// must be about.
    pub fn checks_payee_of(&mut self, payment: CheckedPayment) {
        self.payee.payment = Some(payment);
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

/// Whether an error of a login is the bank's answer to it, not the network's or
/// the user's.
fn refuses_login(kind: BankErrorKind) -> bool {
    matches!(
        kind,
        BankErrorKind::BadCredentials
            | BankErrorKind::AccessBlocked
            | BankErrorKind::LoginDataChanged
            | BankErrorKind::TanMethodRequired
            | BankErrorKind::Rejected
            | BankErrorKind::TanRefused
    )
}

/// Whether `failure` ends the dialog, so that no other account can be
/// served in it. The bank's refusal of one account, or of what it offers,
/// doesn't, nor does a refused TAN, or one the user skipped or wasn't asked for
/// (the library keeps the dialog).
fn ends_dialog(failure: &Failure) -> bool {
    !matches!(
        failure,
        Failure::Skipped
            | Failure::NotAsked
            | Failure::Bank(
                Error::Rejected(_) | Error::NotOffered(_) | Error::Statement(_) | Error::Limit(_) | Error::WrongTan(_)
            )
    )
}
