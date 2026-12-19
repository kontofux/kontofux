/* wire.rs
 *
 * Copyright (c) 2026 open-banking.io
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT
 */

//! The service's answers with their envelopes opened: open-banking-io
//! 3.0.0's wire-to-model mapping (`client.rs`: `decrypt_uid`,
//! `map_account`, `map_transaction`; MIT, see `src/upstream/LICENSE`),
//! ported from its client's methods to functions of the private key. The
//! decryption itself is upstream's [`envelope`], unchanged.
//!
//! Where the port differs, and why:
//!
//! - A transaction's envelope is decrypted once and its payload read twice:
//!   as upstream's [`TransactionEnc`], and for its `rawJson` (the bank's own
//!   record, which upstream's model drops): the bank's entry reference is
//!   only there.
//! - A missing amount stays missing: upstream makes it `"0"`, which would
//!   store a booking of nothing; a balance without one is left out.
//! - Plaintext payloads are wiped after reading.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use p256::SecretKey;
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::envelope;
use crate::error::{Error, Result};
use crate::models::{
    Account, AccountEnc, AccountWire, Balance, BalanceEnc, DisplayNameEnc, Transaction, TransactionEnc,
    TransactionWire, UidEnc,
};

/// The longest bank record read (they are a few hundred bytes).
const MAX_RAW_JSON_LEN: usize = 64 << 10;

/// A transaction's payload beyond upstream's model: the bank's record, as
/// JSON text (as the service sends it) or as JSON itself.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawJsonEnc {
    raw_json: Option<serde_json::Value>,
}

impl RawJsonEnc {
    /// The record, if it is a JSON object (anything else says nothing).
    fn record(self) -> Option<serde_json::Map<String, serde_json::Value>> {
        let value = match self.raw_json? {
            serde_json::Value::String(text) if text.len() <= MAX_RAW_JSON_LEN => serde_json::from_str(&text).ok()?,
            value @ serde_json::Value::Object(_) => value,
            _ => return None,
        };
        match value {
            serde_json::Value::Object(record) => Some(record),
            _ => None,
        }
    }
}

/// A transaction as the service sent it, its envelope opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedTransaction {
    /// Upstream's model; its `amount` is empty when the payload has none.
    pub transaction: Transaction,
    /// The bank's own record of it, as the service passes it on, if it is
    /// a JSON object.
    pub record: Option<serde_json::Map<String, serde_json::Value>>,
}

/// The plaintext of the base64 envelope `envelope`; `None` for none.
fn plaintext(private_key: &SecretKey, envelope: Option<&str>) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let Some(b64) = envelope else {
        return Ok(None);
    };
    let bytes = BASE64.decode(b64).map_err(|e| Error::Crypto(format!("invalid base64 envelope: {e}")))?;
    envelope::decrypt(private_key, &bytes).map(|plain| Some(Zeroizing::new(plain)))
}

/// The account's session uid, which a sync posts; `None` without a
/// session.
pub fn decrypt_uid(private_key: &SecretKey, account: &AccountWire) -> Result<Option<String>> {
    let dec: Option<UidEnc> = envelope::decrypt_to(private_key, account.uid_enc.as_deref())?;
    Ok(dec.and_then(|d| d.uid))
}

/// The account `a` with its sensitive fields decrypted.
pub fn map_account(private_key: &SecretKey, a: &AccountWire) -> Result<Account> {
    let acc: AccountEnc = envelope::decrypt_to(private_key, a.enc.as_deref())?.unwrap_or_default();
    let name: DisplayNameEnc = envelope::decrypt_to(private_key, a.display_name_enc.as_deref())?.unwrap_or_default();

    let mut balances = Vec::with_capacity(a.balances.len());
    for b in &a.balances {
        let dec: BalanceEnc = envelope::decrypt_to(private_key, b.enc.as_deref())?.unwrap_or_default();
        let Some(amount) = dec.amount else { continue };
        balances.push(Balance {
            type_: b.r#type.clone(),
            name: dec.name,
            amount,
            currency: b.currency.clone(),
            reference_date: b.reference_date.clone(),
        });
    }

    Ok(Account {
        id: a.id.clone(),
        aspsp_name: a.aspsp_name.clone(),
        aspsp_country: a.aspsp_country.clone(),
        currency: a.currency.clone(),
        account_type: a.account_type.clone(),
        bic: a.bic.clone(),
        needs_reconnect: a.needs_reconnect,
        iban: acc.iban,
        bban: acc.bban,
        owner_name: acc.owner_name,
        account_name: acc.account_name,
        product: acc.product,
        display_name: name.display_name,
        balances,
    })
}

/// The transaction `t` with its sensitive fields decrypted.
pub fn map_transaction(private_key: &SecretKey, t: &TransactionWire) -> Result<OpenedTransaction> {
    let (d, raw) = match plaintext(private_key, t.enc.as_deref())? {
        Some(plain) => {
            let d: TransactionEnc = serde_json::from_slice(&plain)?;
            // The record is extra: one of another form is no reason to fail.
            let raw: RawJsonEnc = serde_json::from_slice(&plain).unwrap_or_default();
            (d, raw)
        }
        None => (TransactionEnc::default(), RawJsonEnc::default()),
    };
    let transaction = Transaction {
        id: t.id.clone(),
        currency: t.currency.clone(),
        credit_debit_indicator: t.credit_debit_indicator.clone(),
        status: t.status.clone(),
        booking_date: t.booking_date.clone(),
        value_date: t.value_date.clone(),
        transaction_date: t.transaction_date.clone(),
        bank_transaction_code: t.bank_transaction_code.clone(),
        amount: d.amount.unwrap_or_default(),
        creditor_name: d.creditor_name,
        creditor_iban: d.creditor_iban,
        creditor_bban: d.creditor_bban,
        creditor_agent_bic: d.creditor_agent_bic,
        debtor_name: d.debtor_name,
        debtor_iban: d.debtor_iban,
        debtor_bban: d.debtor_bban,
        debtor_agent_bic: d.debtor_agent_bic,
        remittance_information: d.remittance_information,
        note: d.note,
        reference_number: d.reference_number,
        exchange_rate: d.exchange_rate,
        merchant_category_code: d.merchant_category_code,
        balance_after_transaction: d.balance_after,
        balance_after_currency: d.balance_after_currency,
    };
    Ok(OpenedTransaction { transaction, record: raw.record() })
}
