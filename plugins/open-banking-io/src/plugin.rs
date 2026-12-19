/* plugin.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The plugin's calls: signing in with the user's credentials, listing the
//! accounts, and fetching (sync at the service, then read).

use std::collections::{HashMap, HashSet};

use kontofux_plugin_sdk::host::{self, Step};
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::prompt::{self, PromptError, SecretKind};
use kontofux_plugin_sdk::{log, Login};
use zeroize::Zeroizing;

use crate::api::{sync_refusal, Api, SyncItem, PAGE_SIZE};
use crate::consent::{Consent, Consents};
use crate::credentials::{Credentials, CredentialsError};
use crate::error::Error;
use crate::identity::{self, Kept, Resolver};
use crate::mapping::{self, Listed, Mapped};
use crate::models::{Account as Opened, AccountWire};
use crate::wire;

/// The most pages of one account's transactions read in one fetch
/// (50 000 transactions); beyond them the read is incomplete.
const MAX_PAGES: u64 = 100;

/// The plugin.
pub struct OpenBankingIo;

/// What upstream's decryption failing means: the private key doesn't fit
/// (the tag didn't hold), or the answer has another form.
fn decryption_failed(error: &Error) -> PluginError {
    match error {
        Error::Crypto(detail) if detail == "aes-gcm decryption failed" => PluginError::BadCredentials,
        _ => PluginError::Outdated,
    }
}

fn prompt_failed(error: PromptError) -> PluginError {
    match error {
        PromptError::Cancelled | PromptError::TimedOut => PluginError::Cancelled,
        other => PluginError::Other(format!("the credentials couldn't be asked for: {other:?}")),
    }
}

/// A session with the user's credentials, and their accounts as listed.
struct Session {
    credentials: Credentials,
    api: Api,
    wires: Vec<AccountWire>,
    accounts: Vec<Opened>,
}

/// The accounts of `wires`, decrypted.
fn open_accounts(credentials: &Credentials, wires: &[AccountWire]) -> Result<Vec<Opened>, PluginError> {
    wires
        .iter()
        .map(|wire| wire::map_account(credentials.private_key(), wire).map_err(|error| decryption_failed(&error)))
        .collect()
}

impl Session {
    /// Asks for the credentials and lists the accounts with them: tells
    /// the host whether the service and the private key took them.
    fn sign_in() -> Result<Self, PluginError> {
        host::progress(Step::LoggingIn);
        let secret = Zeroizing::new(prompt::secret(SecretKind::CredentialBundle, None).map_err(prompt_failed)?);
        let credentials = match Credentials::parse(&secret) {
            Ok(credentials) => credentials,
            // Not refused by anyone, and maybe usable with another
            // plugin: no verdict, nothing sent. The user is told the
            // credentials weren't accepted; the log says why.
            Err(error @ CredentialsError::OtherServer) => {
                log::info(&error.to_string());
                return Err(PluginError::BadCredentials);
            }
            Err(error) => {
                log::info(&error.to_string());
                prompt::secret_checked(false);
                return Err(PluginError::BadCredentials);
            }
        };
        drop(secret);
        let mut api = Api::new(&credentials);
        let wires = match api.accounts() {
            Err(PluginError::BadCredentials) => {
                prompt::secret_checked(false);
                return Err(PluginError::BadCredentials);
            }
            other => other?,
        };
        let accounts = match open_accounts(&credentials, &wires) {
            Err(PluginError::BadCredentials) => {
                log::info("the private key doesn't open the service's data");
                prompt::secret_checked(false);
                return Err(PluginError::BadCredentials);
            }
            other => other?,
        };
        prompt::secret_checked(true);
        Ok(Session { credentials, api, wires, accounts })
    }

    /// Lists the accounts again (after a sync: their balances).
    fn reload(&mut self) -> Result<(), PluginError> {
        self.wires = self.api.accounts()?;
        self.accounts = open_accounts(&self.credentials, &self.wires)?;
        Ok(())
    }

    /// The accounts' references; one several would share is the live
    /// one's (see [`identity::references`]).
    fn references(&self, consents: &Consents) -> Vec<String> {
        identity::references(&self.accounts, |account| {
            !account.needs_reconnect && consents.of_account(&account.id) != Consent::Ended
        })
    }

    /// Keeps the references of the accounts listed now, `resolved`, and
    /// the earlier ones of accounts still listed.
    fn keep(&self, consents: &Consents, resolved: &[(String, String)]) -> Result<(), PluginError> {
        let current: Vec<(String, String)> = self
            .references(consents)
            .into_iter()
            .zip(&self.accounts)
            .map(|(reference, account)| (reference, account.id.clone()))
            .collect();
        Kept::load().merged(&current, resolved).store()
    }

    /// The consents behind the accounts, as of `today`; best effort: if
    /// they can't be read, none is said to end (an account's own
    /// `needsReconnect` still counts).
    fn consents(&mut self, today: Date) -> Result<Consents, PluginError> {
        match self.api.connections() {
            Ok(connections) => Ok(Consents::of(&connections, today)),
            Err(PluginError::Cancelled) => Err(PluginError::Cancelled),
            Err(error) => {
                log::info(&format!("the consents couldn't be read ({error:?}); none is said to end"));
                Ok(Consents::default())
            }
        }
    }

    /// The session uid of the account `id`, for a sync.
    fn uid(&self, id: &str) -> Result<Option<String>, PluginError> {
        let Some(wire) = self.wires.iter().find(|wire| wire.id == id) else { return Ok(None) };
        wire::decrypt_uid(self.credentials.private_key(), wire).map_err(|error| decryption_failed(&error))
    }

    /// Asks the service to sync the accounts `ids` (each at most once)
    /// with their banks: what failed for which. An account whose session a
    /// renewal replaced (`uid_outdated`) is tried once more with its new
    /// session, after listing the accounts again; a refusal is never
    /// tried again.
    fn sync(&mut self, ids: &[String]) -> HashMap<String, PluginError> {
        let mut failed = HashMap::new();
        let outdated = self.sync_once(ids, &mut failed);
        if outdated.is_empty() {
            return failed;
        }
        if let Err(error) = self.reload() {
            for id in outdated {
                failed.insert(id, error.clone());
            }
            return failed;
        }
        let again = self.sync_once(&outdated, &mut failed);
        for id in again {
            failed.insert(id, PluginError::ConsentExpired);
        }
        failed
    }

    /// One sync of `ids`: their failures into `failed`, and the ids whose
    /// session was outdated.
    fn sync_once(&mut self, ids: &[String], failed: &mut HashMap<String, PluginError>) -> Vec<String> {
        let mut items = Vec::with_capacity(ids.len());
        for id in ids {
            match self.uid(id) {
                Ok(Some(uid)) => items.push(SyncItem { account_id: id.clone(), uid }),
                // No session: only a reconnect at the service helps.
                Ok(None) => _ = failed.insert(id.clone(), PluginError::ConsentExpired),
                Err(error) => _ = failed.insert(id.clone(), error),
            }
        }
        if items.is_empty() {
            return Vec::new();
        }
        let answer = match self.api.sync(&items) {
            Ok(answer) => answer,
            Err(error) => {
                for item in &items {
                    failed.insert(item.account_id.clone(), error.clone());
                }
                return Vec::new();
            }
        };
        let mut outdated = Vec::new();
        for failure in answer.failures {
            if !items.iter().any(|item| item.account_id == failure.account_id) {
                continue;
            }
            if failure.reason == "uid_outdated" {
                outdated.push(failure.account_id);
            } else {
                failed.insert(failure.account_id, sync_refusal(&failure.reason, None));
            }
        }
        outdated
    }

    /// What Kontofux asked of the account `account` (as listed now).
    fn read(&mut self, account: &Opened, asked: &AccountRequest, today: Date) -> Result<AccountData, PluginError> {
        let mut data = AccountData {
            booked_balance: None,
            available_balance: None,
            transactions: None,
            range_read: None,
            incomplete: false,
            extras: Vec::new(),
        };
        if asked.balances {
            (data.booked_balance, data.available_balance) = mapping::balances(account);
        }
        let Some(range) = asked.transactions else { return Ok(data) };
        let end = range.end.unwrap_or(today).min(today);
        if range.start > end {
            // Days after today: nothing read, and nothing claimed read.
            data.transactions = Some(Vec::new());
            data.range_read = Some(DateRange { start: end, end: Some(end) });
            data.incomplete = true;
            return Ok(data);
        }
        let mut transactions = Vec::new();
        let currency = mapping::currency(&account.currency).map(str::to_owned);
        data.incomplete =
            self.read_transactions(&account.id, currency.as_deref(), (range.start, end), today, &mut transactions)?;
        data.transactions = Some(transactions);
        data.range_read = Some(DateRange { start: range.start, end: Some(end) });
        Ok(data)
    }

    /// The transactions of the account `id` (in `currency`, if known) of
    /// the days `(from, to)`, and its pending entries, into `found`;
    /// whether some couldn't be read.
    fn read_transactions(
        &mut self,
        id: &str,
        currency: Option<&str>,
        (from, to): (Date, Date),
        today: Date,
        found: &mut Vec<Transaction>,
    ) -> Result<bool, PluginError> {
        let key = self.credentials.private_key();
        let mut incomplete = false;
        let mut unreadable = 0usize;
        let mut seen = HashSet::new();
        let mut offset = 0u64;
        for page_number in 0..=MAX_PAGES {
            if page_number == MAX_PAGES {
                // Never pass part of the range off as all of it.
                incomplete = true;
                break;
            }
            let page = self.api.transactions(id, from, to, offset)?;
            let mut lists = vec![(Listed::Booked, &page.items)];
            if page_number == 0 {
                // The whole list of pending entries comes with every page.
                let as_of = page.upcoming_as_of.as_deref().and_then(Date::parse_iso).unwrap_or(today);
                lists.push((Listed::Upcoming { as_of }, &page.upcoming));
            }
            for (listed, entries) in lists {
                for entry in entries {
                    // A booking twice (the list moved between pages): once.
                    if listed == Listed::Booked && !entry.id.is_empty() && !seen.insert(entry.id.clone()) {
                        continue;
                    }
                    // One entry that doesn't open is left out, not the
                    // account (the key opened the account list).
                    let Ok(opened) = wire::map_transaction(key, entry) else {
                        unreadable += 1;
                        continue;
                    };
                    match mapping::transaction(&opened, listed, currency) {
                        Mapped::Entry(transaction) => found.push(*transaction),
                        Mapped::NoBooking => {}
                        Mapped::Unreadable => unreadable += 1,
                    }
                }
            }
            let count = page.items.len() as u64;
            offset += count;
            // A short page is the last; so is the total reached, where the
            // service says it (0: it didn't).
            if count < u64::from(PAGE_SIZE) || (page.total > 0 && offset >= page.total) {
                break;
            }
        }
        if unreadable > 0 {
            log::info(&format!("{unreadable} transactions couldn't be read faithfully and were left out"));
            incomplete = true;
        }
        Ok(incomplete)
    }
}

impl Plugin for OpenBankingIo {
    fn describe() -> Capabilities {
        Capabilities {
            kind: PluginKind::Aggregator,
            account_types: vec![
                AccountType::Checking,
                AccountType::Savings,
                AccountType::CreditCard,
                AccountType::Loan,
            ],
            pending: true,
            // A first sync at the service asks the bank for about two
            // years, at least 90 days.
            history_days: Some(730),
        }
    }

    fn setup(_login: &Login) -> Result<(), PluginError> {
        let session = Session::sign_in()?;
        session.keep(&Consents::default(), &[])
    }

    fn refresh_accounts(_login: &Login) -> Result<Vec<Account>, PluginError> {
        let mut session = Session::sign_in()?;
        let today = host::today();
        // No consent's end is said here: this lists every bank's
        // accounts, linked or not; a fetch says it for those it reads.
        let consents = session.consents(today)?;
        session.keep(&consents, &[])?;
        let references = session.references(&consents);
        Ok(session
            .accounts
            .iter()
            .zip(references)
            .map(|(account, reference)| mapping::account(account, reference))
            .collect())
    }

    fn fetch(_login: &Login, accounts: &[AccountRequest]) -> FetchResult {
        let mut session = Session::sign_in()?;
        let today = host::today();
        let consents = session.consents(today)?;

        // Which listed account each request names, by the service's id.
        let kept = Kept::load();
        let references = session.references(&consents);
        let resolver = Resolver::new(&session.accounts, &references, &kept);
        let mut resolved = Vec::new();
        let mut targets: Vec<Result<String, PluginError>> = Vec::with_capacity(accounts.len());
        for asked in accounts {
            let target = match resolver.find(&asked.reference) {
                Some((index, through_state)) => {
                    let account = &session.accounts[index];
                    if through_state {
                        resolved.push((asked.reference.clone(), account.id.clone()));
                    }
                    if account.needs_reconnect || consents.of_account(&account.id) == Consent::Ended {
                        Err(PluginError::ConsentExpired)
                    } else {
                        Ok(account.id.clone())
                    }
                }
                None => Err(PluginError::NotFound),
            };
            targets.push(target);
        }

        let mut ids: Vec<String> = Vec::new();
        for id in targets.iter().flatten() {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        if let Some(until) = consents.ending_soon(ids.iter().map(String::as_str), today) {
            host::consent_expires(until);
        }
        let failed = session.sync(&ids);
        if ids.iter().any(|id| !failed.contains_key(id)) {
            // Its balances as the sync left them.
            session.reload()?;
        }

        let mut results = Vec::with_capacity(accounts.len());
        for (index, (asked, target)) in accounts.iter().zip(targets).enumerate() {
            host::progress(Step::Account(index as u32));
            let result = target.and_then(|id| {
                if let Some(error) = failed.get(&id) {
                    return Err(error.clone());
                }
                let account = session.accounts.iter().find(|a| a.id == id).cloned().ok_or(PluginError::NotFound)?;
                session.read(&account, asked, today)
            });
            results.push(result);
        }
        session.keep(&consents, &resolved)?;
        if !results.is_empty() && results.iter().all(Result::is_err) {
            // Only a failure of all of them fails the call.
            return Err(results.swap_remove(0).err().unwrap_or(PluginError::NotFound));
        }
        Ok(results)
    }
}
