/* setup.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Setting up a login (docs/architecture.md, "Login setup"): look
//! the bank up, create the login's record, synchronise it (system id,
//! parameters, the TAN methods allowed), choose a TAN method and, where it
//! needs one, a TAN medium, and list the accounts.
//!
//! Where the bank refuses the synchronisation until a TAN method (or a
//! medium for it) is chosen, the synchronisation's methods are learned and
//! the login's status asks for the choice ([`LoginStatus`]); the next
//! operation that logs in synchronises again first ([`LoginOperation::log_in`]).
//! The status is read from the record alone, so it is the same whichever
//! request reports it.

use kontofux_banking::types::{ConnectionRef, LoginInfo, LoginStatus, RemoteAccount, TanMediumInfo, TanMethodInfo};
use kontofux_banking::{BankError, BankErrorKind, Operation, SetupRequest, SetupResponse};
use kontofux_fints_banking::blocking::{Bank, Store, Transport};
use kontofux_fints_banking::{Account, Remedy, TanMediumName, TanMethodId};
use kontofux_model::{fints, AccountType, ConnectionKind, Currency, FinTsTanMethod};

use crate::access::{self, Connector};
use crate::challenge::Failure;
use crate::directory;
use crate::errors::bank_error;
use crate::identity;
use crate::login::LoginOperation;
use crate::store::{Checkpoints, OperationStore};

/// Runs the setup `request`.
///
/// # Errors
///
/// Why the request failed; see the steps.
pub fn run<C: Connector>(connector: &C, op: &Operation, request: &SetupRequest) -> Result<SetupResponse, BankError> {
    match request {
        SetupRequest::LookupBank { country, bank_code } => {
            Ok(SetupResponse::Bank(directory::look_up(country, bank_code, connector.is_demo())))
        }
        SetupRequest::CreateLogin { kind, .. } => create(connector, op, kind).map(SetupResponse::Login),
        SetupRequest::ActivateLogin { connection } => {
            on_login(connector, op, connection, synchronize).map(SetupResponse::Login)
        }
        SetupRequest::ReadLogin { connection } => {
            on_login(connector, op, connection, |login| Ok(info(login))).map(SetupResponse::Login)
        }
        SetupRequest::SelectTanMethod { connection, method, medium } => {
            on_login(connector, op, connection, |login| select(login, *method, medium.as_deref()))
                .map(SetupResponse::Login)
        }
        SetupRequest::ListTanMedia { connection } => {
            on_login(connector, op, connection, tan_media).map(SetupResponse::TanMedia)
        }
        SetupRequest::RefreshAccounts { connection } => {
            on_login(connector, op, connection, refresh_accounts).map(SetupResponse::Accounts)
        }
    }
}

/// Runs `step` on the login of `connection` and ends the operation,
/// whatever the outcome.
fn on_login<'op, C: Connector, T>(
    connector: &C,
    op: &'op Operation,
    connection: &ConnectionRef,
    step: impl FnOnce(&mut LoginOperation<'op, C>) -> Result<T, BankError>,
) -> Result<T, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Unavailable)?;
    let result = step(&mut login);
    login.finish();
    result
}

/// Creates the record of a new login. Offline; refused without a product
/// registration ([`Connector::registration`]), before any contact.
fn create<C: Connector>(connector: &C, op: &Operation, kind: &ConnectionKind) -> Result<LoginInfo, BankError> {
    let ConnectionKind::FinTsPinTan(settings) = kind;
    let access = identity::access_of(settings)?;
    let login = identity::login_ref(&access);
    let setup = access::setup(settings, op.client(), connector.registration())?;
    let store = OperationStore::new(op, access, &login, Checkpoints::Unavailable)?;
    let mut bank = access::open(connector, op, setup, &settings.server_url, store)?;
    bank.save().map_err(|error| bank_error(&error))?;
    Ok(login_info(&bank, login, kind.clone()))
}

/// Synchronises the login. A refusal until a TAN method or medium is
/// chosen is a status, not an error: the methods are learned.
fn synchronize<C: Connector>(login: &mut LoginOperation<'_, C>) -> Result<LoginInfo, BankError> {
    match login.session().run(|bank, credentials| bank.synchronize(credentials)) {
        Ok(_) => {}
        Err(Failure::Bank(error)) if error.remedy() == Remedy::ChooseTanMethod => {
            log::info!("the bank wants a TAN method chosen before it synchronises the login");
        }
        Err(failure) => return Err(failure.into()),
    }
    Ok(info(login))
}

/// Chooses the TAN method `method` and, if given, the TAN `medium`.
/// Offline: saved in the record.
fn select<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    method: u32,
    medium: Option<&str>,
) -> Result<LoginInfo, BankError> {
    let invalid = |what: &str| BankError::new(BankErrorKind::InvalidRequest, what.to_owned());
    let id = u16::try_from(method).ok().and_then(|code| TanMethodId::new(code).ok());
    let id = id.ok_or_else(|| invalid("not a TAN method"))?;
    login.bank.select_tan_method(id).map_err(|error| bank_error(&error))?;
    if let Some(medium) = medium {
        let name = TanMediumName::new(medium).map_err(|_| invalid("not a TAN medium name"))?;
        login.bank.select_tan_medium(name).map_err(|error| bank_error(&error))?;
    }
    login.bank.save().map_err(|error| bank_error(&error))?;
    let mut info = info(login);
    let ConnectionKind::FinTsPinTan(settings) = &mut info.kind;
    settings.tan_medium = medium.map(str::to_owned);
    Ok(info)
}

/// The user's TAN media, for choosing one for the selected method. Media
/// whose names Kontofux can't send back unchanged are left out (the user
/// may type a name instead).
fn tan_media<C: Connector>(login: &mut LoginOperation<'_, C>) -> Result<Vec<TanMediumInfo>, BankError> {
    let media = login.session().run(|bank, credentials| bank.tan_media(credentials))?.into_value();
    Ok(media
        .iter()
        .filter_map(|medium| {
            let name = medium.name().as_str();
            let usable = fints::normalize_tan_medium(name).is_ok_and(|normalized| normalized.as_deref() == Some(name));
            usable.then(|| TanMediumInfo { name: name.to_owned(), active: medium.is_active() })
        })
        .collect())
}

/// The login's accounts, as the bank lists them now: a depot (an account
/// the bank lists among the depots) as one.
fn refresh_accounts<C: Connector>(login: &mut LoginOperation<'_, C>) -> Result<Vec<RemoteAccount>, BankError> {
    login.log_in()?;
    let depots = login.bank.depots();
    Ok(login
        .accounts()?
        .iter()
        .map(|account| {
            let is_depot = depots.iter().any(|depot| identity::same_account(depot, account));
            remote_account(account, is_depot)
        })
        .collect())
}

fn remote_account(account: &Account, is_depot: bool) -> RemoteAccount {
    let present = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
    RemoteAccount {
        reference: identity::account_ref(account),
        name: account.product_name().and_then(present),
        owner: present(account.holder()),
        bic: account.reference().bic().map(|bic| bic.as_str().to_owned()),
        currency: account.currency().and_then(|currency| Currency::new(currency.as_str()).ok()),
        account_type: is_depot.then_some(AccountType::Depot),
    }
}

/// The login as its record has it.
fn info<C: Connector>(login: &LoginOperation<'_, C>) -> LoginInfo {
    let kind = ConnectionKind::FinTsPinTan(login.settings().clone());
    login_info(&login.bank, login.login().to_owned(), kind)
}

fn login_info<T: Transport, S: Store>(bank: &Bank<T, S>, backend_ref: String, mut kind: ConnectionKind) -> LoginInfo {
    let ConnectionKind::FinTsPinTan(settings) = &mut kind;
    settings.tan_method = bank
        .selected_tan_method()
        .map(|method| FinTsTanMethod { function: u32::from(method.id().get()), name: Some(method.name().to_owned()) });
    let tan_methods = bank
        .tan_methods()
        .iter()
        .map(|method| TanMethodInfo {
            function: u32::from(method.id().get()),
            name: Some(method.name().to_owned()),
            medium_required: method.medium_required(),
        })
        .collect();
    LoginInfo { backend_ref, kind, tan_methods, status: status(bank) }
}

/// What the login's setup needs next.
fn status<T: Transport, S: Store>(bank: &Bank<T, S>) -> LoginStatus {
    if bank.tan_method_required() {
        if bank.tan_methods().is_empty() {
            LoginStatus::Synchronize
        } else {
            LoginStatus::ChooseTanMethod
        }
    } else if bank.tan_medium_required() {
        LoginStatus::ChooseTanMedium
    } else {
        LoginStatus::Ready
    }
}
