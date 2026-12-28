/* adapter.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugin as a banking backend: Kontofux's requests become calls into
//! the plugin, its answers Kontofux's types, checked on the way.
//!
//! A plugin only reads. Of the requests it serves (its capabilities,
//! creating a login, its accounts, balances and transactions), the host
//! keeps to itself what identifies a login: a new login's reference and
//! kind are the request's (the app chose them), never the plugin's, so a
//! plugin can't name another connection's login, plugin or signer. Every
//! other request is refused before the plugin runs.

use kontofux_banking::types::{
    AccountData, AccountFetchResult, Balance, Capabilities, ComponentVersion, ConnectionProtocol, ConnectionRef,
    DateRange, FetchRequest, FetchedData, LoginInfo, LoginStatus, RemoteAccount, RemoteTransaction,
    SupportedOperations, SupportedTanKinds,
};
use kontofux_banking::validate::Validate;
use kontofux_banking::{
    AccountHeldOrders, AccountRef, BankBackend, BankError, BankErrorKind, InstantAnswer, InstantOutcome, Operation,
    SetupRequest, SetupResponse, SyncHeldOrders,
};
use kontofux_model::extras::{keys, ExactAmount};
use kontofux_model::{
    AccountType, BackendId, BankExtras, BookingStatus, ConnectionKind, Currency, Date, Money, PluginLogin,
};

use crate::bindings::plugin::kontofux::plugin::types::{self as wit, PluginError};
use wasmtime::Store;

use crate::extras::{self, Tally};
use crate::runtime::PluginRuntime;
use crate::state::{CallRules, HostState};

/// The longest account reference a plugin may use.
const MAX_ACCOUNT_REF_LEN: usize = 256;

/// A loaded plugin behind the [`BankBackend`] interface.
pub struct PluginBackend {
    runtime: PluginRuntime,
}

impl PluginBackend {
    pub fn new(runtime: PluginRuntime) -> Self {
        Self { runtime }
    }

    /// The request's login, if it is this plugin's: of exactly its id and
    /// signer.
    fn own_login<'a>(&self, kind: &'a ConnectionKind) -> Result<&'a PluginLogin, BankError> {
        let info = self.runtime.info();
        kind.plugin()
            .filter(|login| login.plugin == info.plugin && login.signer == info.signer)
            .ok_or_else(|| BankError::new(BankErrorKind::InvalidRequest, "the request is not this plugin's"))
    }

    fn settings(login: &PluginLogin) -> Vec<wit::Setting> {
        login
            .settings
            .iter()
            .map(|setting| wit::Setting { key: setting.key.clone(), value: setting.value.clone() })
            .collect()
    }
}

/// The app's error for the plugin's.
fn plugin_error(error: PluginError) -> BankError {
    let (kind, detail) = match error {
        PluginError::Outdated => (BankErrorKind::PluginOutdated, "the plugin can't read the site".to_owned()),
        PluginError::HumanCheckRequired => {
            (BankErrorKind::HumanCheckRequired, "the site asks for a human check".into())
        }
        PluginError::ConsentExpired => (BankErrorKind::ConsentExpired, "the consent expired".into()),
        PluginError::RateLimited(seconds) => {
            let after = seconds.map(|s| format!(" (retry after {s} s)")).unwrap_or_default();
            (BankErrorKind::RateLimited, format!("rate limited{after}"))
        }
        PluginError::ServiceUnavailable => (BankErrorKind::ServiceUnavailable, "the service is unavailable".into()),
        PluginError::BadCredentials => (BankErrorKind::BadCredentials, "the credentials were refused".into()),
        PluginError::AccessBlocked => (BankErrorKind::AccessBlocked, "the access is blocked".into()),
        PluginError::Network => (BankErrorKind::Network, "the plugin's network failed".into()),
        PluginError::Cancelled => (BankErrorKind::Cancelled, "cancelled".into()),
        PluginError::NotFound => (BankErrorKind::NotFound, "not found".into()),
        // Its own text went to its log only ([`note`]): it may hold
        // anything, a secret too.
        PluginError::Other(_) => (BankErrorKind::Backend, "the plugin failed".into()),
    };
    BankError::new(kind, detail)
}

/// Passes the plugin's own text about `error` (its `other` detail) to its
/// log: redacted, and dropped unless the user names the plugin.
fn note(store: &mut Store<HostState>, error: &PluginError) {
    if let PluginError::Other(text) = error {
        store.data_mut().log_failure(text);
    }
}

/// Notes the error of a call's `result` ([`note`]).
fn noted<T>(store: &mut Store<HostState>, result: Result<T, PluginError>) -> Result<T, PluginError> {
    if let Err(error) = &result {
        note(store, error);
    }
    result
}

fn backend(detail: impl Into<String>) -> BankError {
    BankError::new(BankErrorKind::Backend, detail)
}

fn date(date: wit::Date) -> Result<Date, BankError> {
    Date::new(date.year, u32::from(date.month), u32::from(date.day))
        .ok_or_else(|| backend("the plugin sent no valid date"))
}

fn wit_date(date: Date) -> wit::Date {
    wit::Date { year: date.year(), month: date.month() as u8, day: date.day() as u8 }
}

fn currency(code: &str) -> Result<Currency, BankError> {
    Currency::new(code).map_err(|_| backend("the plugin sent no valid currency"))
}

fn money(money: wit::Money) -> Result<Money, BankError> {
    Ok(Money::from_minor(money.minor_units, currency(&money.currency)?))
}

fn account_type(kind: wit::AccountType) -> AccountType {
    match kind {
        wit::AccountType::Checking => AccountType::Checking,
        wit::AccountType::Savings => AccountType::Savings,
        wit::AccountType::CreditCard => AccountType::CreditCard,
        wit::AccountType::Loan => AccountType::Loan,
        wit::AccountType::Investment => AccountType::Investment,
    }
}

/// A plugin's account, checked.
fn account(account: wit::Account, tally: &mut Tally) -> Result<RemoteAccount, BankError> {
    let reference = account.reference;
    if reference.is_empty() || reference.len() > MAX_ACCOUNT_REF_LEN || reference.chars().any(char::is_control) {
        return Err(backend("the plugin sent an unusable account reference"));
    }
    // None of a listed account's extras is read yet: only checked.
    tally
        .keep(extras::Of::Account, &account.extras, &mut BankExtras::builder())
        .map_err(|problem| backend(format!("the plugin sent an invalid account: {problem}")))?;
    let remote = RemoteAccount {
        reference: AccountRef {
            backend_ref: Some(reference),
            iban: account.iban,
            account_number: account.account_number,
            sub_account_id: None,
            bank_code: None,
        },
        name: account.name,
        owner: account.owner,
        bic: account.bic,
        currency: account.currency.as_deref().map(currency).transpose()?,
        account_type: account.account_type.map(account_type),
    };
    remote.validate().map_err(|e| backend(format!("the plugin sent an invalid account: {e}")))?;
    Ok(remote)
}

/// What a transaction says beyond the fields: the card holder, the amount
/// paid in another currency (as an amount, always positive), and its
/// extras ([`extras`]).
fn transaction_extras(transaction: &wit::Transaction, tally: &mut Tally) -> Result<BankExtras, BankError> {
    let mut builder = BankExtras::builder();
    tally
        .keep(extras::Of::Transaction, &transaction.extras, &mut builder)
        .map_err(|problem| backend(format!("the plugin sent an invalid transaction: {problem}")))?;
    // Cut to the key's limit by the builder.
    builder.text(keys::CARD_HOLDER, transaction.card_holder.as_deref().map(str::trim).filter(|t| !t.is_empty()));
    if let Some(original) = &transaction.original_amount {
        let original = money(original.clone())?;
        builder.put(keys::ORIGINAL_AMOUNT, ExactAmount::of(original).map(ExactAmount::abs));
    }
    Ok(builder.build())
}

fn transaction(transaction: wit::Transaction, tally: &mut Tally) -> Result<RemoteTransaction, BankError> {
    let pending = transaction.status == wit::BookingStatus::Pending;
    let extras = transaction_extras(&transaction, tally)?;
    Ok(RemoteTransaction {
        booking_date: date(transaction.booking_date)?,
        value_date: transaction.value_date.map(date).transpose()?,
        amount: money(transaction.amount)?,
        status: if pending { BookingStatus::Pending } else { BookingStatus::Booked },
        counterparty_name: transaction.counterparty_name,
        counterparty_iban: transaction.counterparty_iban,
        counterparty_bic: transaction.counterparty_bic,
        purpose: transaction.purpose,
        end_to_end_reference: transaction.end_to_end_reference,
        customer_reference: None,
        mandate_reference: transaction.mandate_reference,
        creditor_id: transaction.creditor_id,
        purpose_code: None,
        transaction_code: None,
        booking_key: None,
        booking_text: transaction.booking_text,
        text_key_extension: None,
        primanota_number: None,
        batch_reference: None,
        return_reason: None,
        // A pending entry's id changes from sync to sync: never a key.
        bank_ref: transaction.bank_reference.filter(|_| !pending),
        external_id: None,
        extras,
    })
}

fn range(range: wit::DateRange) -> Result<DateRange, BankError> {
    Ok(DateRange { from: date(range.start)?, to: range.end.map(date).transpose()? })
}

fn account_data(data: wit::AccountData, tally: &mut Tally) -> Result<AccountData, BankError> {
    let balance = |balance: Option<wit::Balance>| -> Result<Option<Balance>, BankError> {
        balance.map(|b| Ok(Balance { amount: money(b.amount)?, date: b.date.map(date).transpose()? })).transpose()
    };
    let transactions = data
        .transactions
        .map(|list| list.into_iter().map(|entry| transaction(entry, tally)).collect::<Result<Vec<_>, _>>())
        .transpose()?;
    let mut details = BankExtras::builder();
    tally
        .keep(extras::Of::AccountData, &data.extras, &mut details)
        .map_err(|problem| backend(format!("the plugin sent invalid account data: {problem}")))?;
    Ok(AccountData {
        booked_balance: balance(data.booked_balance)?,
        available_balance: balance(data.available_balance)?,
        balance_details: details.build(),
        transactions,
        read_range: data.range_read.map(range).transpose()?,
        incomplete: data.incomplete,
        ..AccountData::default()
    })
}

impl BankBackend for PluginBackend {
    fn id(&self) -> BackendId {
        self.runtime.info().plugin.backend_id()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        // Its own description isn't needed: the app knows the plugin from
        // its manifest. What it can do is what every plugin can.
        let info = self.runtime.info();
        Ok(Capabilities {
            backend: self.id(),
            backend_name: format!("Plugin {}", info.plugin),
            components: vec![ComponentVersion { name: info.plugin.to_string(), version: info.version.to_string() }],
            protocols: vec![ConnectionProtocol::Plugin],
            verification_of_payee: false,
            operations: SupportedOperations { setup: true, balances: true, transactions: true, ..Default::default() },
            tan_kinds: SupportedTanKinds { text: true, decoupled: true, ..Default::default() },
        })
    }

    fn setup(&mut self, op: &Operation, request: &SetupRequest) -> Result<SetupResponse, BankError> {
        // Both steps reach the service, so they may ask the user.
        let rules = |login: Option<&str>| CallRules { login: login.map(str::to_owned), may_prompt: true, accounts: 0 };
        match request {
            SetupRequest::CreateLogin { kind, login, .. } => {
                let plugin = self.own_login(kind)?;
                let reference = login
                    .clone()
                    .filter(|login| kontofux_model::is_plugin_login_ref(login))
                    .ok_or_else(|| BankError::new(BankErrorKind::InvalidRequest, "no login reference of the app's"))?;
                let settings = Self::settings(plugin);
                let rules = rules(Some(&reference));
                self.runtime
                    .call(op, rules, true, |plugin, store| {
                        let result = plugin.kontofux_plugin_reader().call_setup(&mut *store, &settings)?;
                        Ok(noted(store, result))
                    })?
                    .map_err(plugin_error)?;
                // The login is the request's: its reference and kind, never
                // the plugin's.
                Ok(SetupResponse::Login(LoginInfo {
                    backend_ref: reference,
                    kind: kind.clone(),
                    tan_methods: vec![],
                    status: LoginStatus::Ready,
                }))
            }
            SetupRequest::RefreshAccounts { connection } => {
                let plugin = self.own_login(&connection.kind)?;
                let settings = Self::settings(plugin);
                let rules = rules(connection.backend_ref.as_deref());
                let accounts = self
                    .runtime
                    .call(op, rules, true, |plugin, store| {
                        let result = plugin.kontofux_plugin_reader().call_refresh_accounts(&mut *store, &settings)?;
                        Ok(noted(store, result))
                    })?
                    .map_err(plugin_error)?;
                if accounts.len() > kontofux_banking::validate::MAX_CHOICES {
                    return Err(backend("the plugin sent too many accounts"));
                }
                let mut tally = Tally::new(self.runtime.extras_left_out());
                let accounts =
                    accounts.into_iter().map(|listed| account(listed, &mut tally)).collect::<Result<Vec<_>, _>>()?;
                tally.log();
                let mut references: Vec<_> = accounts.iter().map(|a| a.reference.backend_ref.clone()).collect();
                references.sort();
                if references.windows(2).any(|pair| pair[0] == pair[1]) {
                    return Err(backend("the plugin sent two accounts with one reference"));
                }
                Ok(SetupResponse::Accounts(accounts))
            }
            _ => Err(BankError::unsupported("this setup step of a plugin")),
        }
    }

    fn fetch_account_data(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<FetchedData, BankError> {
        let plugin = self.own_login(&connection.kind)?;
        if !fetch.statements.is_empty() || fetch.accounts.iter().any(|a| a.holdings || a.depot_movements.is_some()) {
            return Err(BankError::new(BankErrorKind::InvalidRequest, "plugins read only balances and transactions"));
        }
        let mut asked = Vec::with_capacity(fetch.accounts.len());
        for account in &fetch.accounts {
            let reference = account.account.backend_ref.clone().ok_or_else(|| {
                BankError::new(BankErrorKind::InvalidRequest, "an account without the plugin's reference")
            })?;
            let transactions = account
                .transactions
                .map(|range| wit::DateRange { start: wit_date(range.from), end: range.to.map(wit_date) });
            asked.push(wit::AccountRequest { reference, balances: account.balances, transactions });
        }
        let settings = Self::settings(plugin);
        let rules = CallRules {
            login: connection.backend_ref.clone(),
            may_prompt: true,
            accounts: u32::try_from(fetch.accounts.len()).unwrap_or(u32::MAX),
        };
        let results = self
            .runtime
            .call(op, rules, true, |plugin, store| {
                let result = plugin.kontofux_plugin_reader().call_fetch(&mut *store, &settings, &asked)?;
                for error in result.iter().flatten().filter_map(|account| account.as_ref().err()) {
                    note(store, error);
                }
                Ok(noted(store, result))
            })?
            .map_err(plugin_error)?;
        if results.len() != fetch.accounts.len() {
            return Err(backend("the plugin's answer doesn't match the accounts asked for"));
        }
        // Bounded before anything is converted.
        let entries: usize = results.iter().flatten().filter_map(|data| data.transactions.as_ref()).map(Vec::len).sum();
        if entries > kontofux_banking::validate::MAX_TRANSACTIONS_TOTAL {
            return Err(backend("the plugin sent too many transactions"));
        }
        let mut tally = Tally::new(self.runtime.extras_left_out());
        let mut accounts = Vec::with_capacity(results.len());
        for (result, asked) in results.into_iter().zip(&fetch.accounts) {
            let outcome = match result {
                Ok(data) => {
                    let data = account_data(data, &mut tally)?;
                    // Only what was asked for (the dispatch checks it too).
                    if data.transactions.is_some() != asked.transactions.is_some() {
                        return Err(backend("the plugin sent transactions not asked for, or none"));
                    }
                    Ok(data)
                }
                Err(error) => Err(plugin_error(error)),
            };
            accounts.push(AccountFetchResult { account: asked.account.clone(), outcome });
        }
        tally.log();
        // Plugins have no lists of held orders.
        let held_orders = fetch
            .held_orders
            .iter()
            .map(|asked| AccountHeldOrders {
                account: asked.account.clone(),
                standing_orders: asked.standing_orders.then_some(SyncHeldOrders::NotOffered),
                scheduled_transfers: asked.scheduled_transfers.then_some(SyncHeldOrders::NotOffered),
            })
            .collect();
        // Nor do they send transfers.
        let instant_orders = fetch
            .instant_orders
            .iter()
            .map(|asked| InstantAnswer { order_ref: asked.order_ref, outcome: InstantOutcome::NotAnswered })
            .collect();
        Ok(FetchedData { held_orders, instant_orders, ..FetchedData::from(accounts) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extras::LeftOut;

    #[test]
    fn every_plugin_error_becomes_its_kind() {
        let cases = [
            (PluginError::Outdated, BankErrorKind::PluginOutdated),
            (PluginError::HumanCheckRequired, BankErrorKind::HumanCheckRequired),
            (PluginError::ConsentExpired, BankErrorKind::ConsentExpired),
            (PluginError::RateLimited(Some(30)), BankErrorKind::RateLimited),
            (PluginError::ServiceUnavailable, BankErrorKind::ServiceUnavailable),
            (PluginError::BadCredentials, BankErrorKind::BadCredentials),
            (PluginError::AccessBlocked, BankErrorKind::AccessBlocked),
            (PluginError::Network, BankErrorKind::Network),
            (PluginError::Cancelled, BankErrorKind::Cancelled),
            (PluginError::NotFound, BankErrorKind::NotFound),
            (PluginError::Other("x\ny".into()), BankErrorKind::Backend),
        ];
        for (error, kind) in cases {
            let mapped = plugin_error(error);
            assert_eq!(mapped.kind, kind);
            assert!(mapped.validate().is_ok(), "one bounded line: {mapped:?}");
        }
        let own = plugin_error(PluginError::Other("my secret hunter2".into()));
        assert_eq!(own.detail, "the plugin failed", "the plugin's own text stays out of the app's error");
    }

    #[test]
    fn a_plugin_s_accounts_are_checked() {
        let base = || wit::Account {
            reference: "acc-1".into(),
            iban: Some("DE02120300000000202051".into()),
            bic: None,
            account_number: None,
            name: Some("Card".into()),
            owner: None,
            currency: Some("EUR".into()),
            account_type: Some(wit::AccountType::CreditCard),
            extras: vec![wit::Extra { key: "later".into(), value: "read by a later Kontofux".into() }],
        };
        let mapped = account(base(), &mut Tally::default()).unwrap();
        assert_eq!(mapped.reference.backend_ref.as_deref(), Some("acc-1"));
        assert_eq!(mapped.account_type, Some(AccountType::CreditCard));
        for bad in [
            wit::Account { reference: String::new(), ..base() },
            wit::Account { reference: "a".repeat(MAX_ACCOUNT_REF_LEN + 1), ..base() },
            wit::Account { reference: "a\nb".into(), ..base() },
            wit::Account { currency: Some("euro".into()), ..base() },
            wit::Account { extras: vec![wit::Extra { key: "Later".into(), value: "x".into() }], ..base() },
        ] {
            assert!(account(bad, &mut Tally::default()).is_err());
        }
    }

    #[test]
    fn pending_entries_carry_no_booking_reference() {
        let entry = |status| wit::Transaction {
            booking_date: wit::Date { year: 2026, month: 12, day: 1 },
            value_date: None,
            amount: wit::Money { minor_units: -5410, currency: "EUR".into() },
            status,
            counterparty_name: None,
            counterparty_iban: None,
            counterparty_bic: None,
            purpose: "Coffee".into(),
            end_to_end_reference: None,
            mandate_reference: None,
            creditor_id: None,
            booking_text: None,
            original_amount: None,
            card_holder: None,
            bank_reference: Some("ref-1".into()),
            extras: vec![],
        };
        let booked = transaction(entry(wit::BookingStatus::Booked), &mut Tally::default()).unwrap();
        assert_eq!(booked.bank_ref.as_deref(), Some("ref-1"));
        assert_eq!(booked.amount.minor(), -5410);
        let pending = transaction(entry(wit::BookingStatus::Pending), &mut Tally::default()).unwrap();
        assert_eq!((pending.status, pending.bank_ref), (BookingStatus::Pending, None));
        let bad_date = wit::Transaction {
            booking_date: wit::Date { year: 2026, month: 2, day: 30 },
            ..entry(wit::BookingStatus::Booked)
        };
        assert!(transaction(bad_date, &mut Tally::default()).is_err());
    }

    #[test]
    fn a_card_payment_keeps_its_holder_and_original_amount() {
        let entry = wit::Transaction {
            booking_date: wit::Date { year: 2026, month: 12, day: 1 },
            value_date: None,
            amount: wit::Money { minor_units: -1093, currency: "EUR".into() },
            status: wit::BookingStatus::Booked,
            counterparty_name: Some("Coffee Shop".into()),
            counterparty_iban: None,
            counterparty_bic: None,
            purpose: "Card payment".into(),
            end_to_end_reference: None,
            mandate_reference: Some("M-1".into()),
            creditor_id: Some("DE98ZZZ09999999999".into()),
            booking_text: Some("Card payment".into()),
            original_amount: Some(wit::Money { minor_units: -1250, currency: "USD".into() }),
            card_holder: Some(" Erika Example ".into()),
            bank_reference: None,
            extras: vec![
                // The field counts, not an extra of the same name.
                wit::Extra { key: "card-holder".into(), value: "Someone Else".into() },
                wit::Extra { key: "terminal-name".into(), value: "Coffee Shop Main St".into() },
            ],
        };
        let mapped = transaction(entry.clone(), &mut Tally::default()).unwrap();
        assert_eq!(mapped.extras.text(keys::CARD_HOLDER), Some("Erika Example"));
        assert_eq!(mapped.extras.text(keys::TERMINAL_NAME), Some("Coffee Shop Main St"));
        let refused = wit::Transaction {
            extras: vec![wit::Extra { key: "possible-duplicate".into(), value: "yes".into() }],
            ..entry.clone()
        };
        let kept = transaction(refused.clone(), &mut Tally::default()).unwrap();
        assert!(!kept.extras.has(keys::POSSIBLE_DUPLICATE), "a key only Kontofux sets is left out");
        assert!(transaction(refused, &mut Tally::new(LeftOut::Fails)).is_err(), "the developer's runner says so");
        let original = mapped.extras.get(keys::ORIGINAL_AMOUNT).unwrap();
        assert_eq!(original, ExactAmount::of(Money::from_minor(1250, Currency::new("USD").unwrap())).unwrap());
        assert_eq!(mapped.mandate_reference.as_deref(), Some("M-1"));
        assert_eq!(mapped.creditor_id.as_deref(), Some("DE98ZZZ09999999999"));
        assert_eq!(mapped.booking_text.as_deref(), Some("Card payment"));
        let bad =
            wit::Transaction { original_amount: Some(wit::Money { minor_units: 1, currency: "usd".into() }), ..entry };
        assert!(transaction(bad, &mut Tally::default()).is_err(), "an original amount in no valid currency");
    }

    /// What an answer leaves out is counted over all its transactions and
    /// its account data, for one log line per answer.
    #[test]
    fn an_answer_s_left_out_extras_are_counted_together() {
        let extra = |key: &str, value: &str| wit::Extra { key: key.into(), value: value.into() };
        let entry = wit::Transaction {
            booking_date: wit::Date { year: 2026, month: 12, day: 1 },
            value_date: None,
            amount: wit::Money { minor_units: -5410, currency: "EUR".into() },
            status: wit::BookingStatus::Booked,
            counterparty_name: None,
            counterparty_iban: None,
            counterparty_bic: None,
            purpose: "Coffee".into(),
            end_to_end_reference: None,
            mandate_reference: None,
            creditor_id: None,
            booking_text: None,
            original_amount: None,
            card_holder: None,
            bank_reference: None,
            extras: vec![extra("charges", "4711 euros"), extra("card-brand", "Visa")],
        };
        let data = wit::AccountData {
            booked_balance: None,
            available_balance: None,
            transactions: Some(vec![entry.clone(), entry]),
            range_read: None,
            incomplete: false,
            extras: vec![extra("possible-duplicate", "4712")],
        };
        let mut tally = Tally::default();
        let read = account_data(data, &mut tally).unwrap();
        assert_eq!(read.transactions.unwrap().len(), 2, "the answer stands");
        assert_eq!(
            tally.summary().as_deref(),
            Some(
                "A plugin's answer had extras left out (key: why (how often)): charges: not an amount in its \
                 currency (2); possible-duplicate: a key only Kontofux sets (1)"
            )
        );
        assert_eq!(Tally::default().summary(), None, "nothing left out, nothing logged");
    }
}
