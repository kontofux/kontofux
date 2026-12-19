/* api.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The open-banking.io API, through the plugin host's HTTPS: the endpoints
//! open-banking-io 3.0.0's client uses (`/api/accounts`,
//! `/api/accounts/{id}/transactions`, `/api/connections`, `/api/sync`), and
//! what their answers mean as the plugin's errors.
//!
//! Each request carries the API key (`X-Api-Key`) and goes to [`BASE`]
//! only; a redirect is an error, never followed. No request is ever
//! repeated after a refusal: a rate limit is reported to the user as it is.

use kontofux_plugin_sdk::http::{Client, Request, Response};
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::{host, log, url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::credentials::Credentials;
use crate::models::{AccountWire, TransactionPageWire};

/// The documented API (the bundles' `apiBaseUrl`, the command-line
/// client's default): the manifest's only host.
pub const BASE: &str = "https://open-banking.io";
/// Transactions per page (what the service's Beancount importer asks).
pub const PAGE_SIZE: u32 = 500;
const USER_AGENT: &str = concat!("kontofux-plugin-open-banking-io/", env!("CARGO_PKG_VERSION"));

/// A connection (a consent at one bank) as `/api/connections` lists it:
/// what open-banking-io 3.0.0's `ConnectionWire` reads, plus `isLive` and
/// `accountIds` (in the API since; the Go client of the same release reads
/// them).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConnectionWire {
    pub valid_until: Option<String>,
    pub status: String,
    pub is_live: Option<bool>,
    pub account_ids: Vec<String>,
}

/// One account to sync: its id and its decrypted session uid.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncItem {
    pub account_id: String,
    pub uid: String,
}

#[derive(Serialize)]
struct SyncAll<'a> {
    items: &'a [SyncItem],
}

/// What `/api/sync` answers: the accounts it could not refresh, and why.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SyncAnswer {
    pub failures: Vec<SyncFailure>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SyncFailure {
    pub account_id: String,
    /// The stable code (`reconnect_needed`, `rate_limited`, …).
    pub reason: String,
}

/// A refusal's body.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Problem {
    reason: String,
}

/// A sync refusal's reason as the plugin's error (the codes of the
/// service's clients: branch on these, never on the status).
pub fn sync_refusal(reason: &str, retry_after: Option<u32>) -> PluginError {
    match reason {
        "rate_limited" => PluginError::RateLimited(retry_after),
        // The consent ended, was withdrawn, or a renewal replaced the
        // session: renewing at open-banking.io helps.
        "reconnect_needed" | "consent_withdrawn" | "uid_outdated" => PluginError::ConsentExpired,
        "transient" | "bank_error" => PluginError::ServiceUnavailable,
        other => PluginError::Other(format!("the service didn't sync an account: {}", plain_code(other))),
    }
}

/// A reason code for the log: letters, digits and `_` only, short.
fn plain_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(40).collect()
}

/// `Retry-After` in seconds (a date is not used).
fn retry_after(response: &Response) -> Option<u32> {
    response.header("retry-after").and_then(|after| after.trim().parse::<u64>().ok()).map(|s| s.min(86_400) as u32)
}

/// A session at the API with the user's key.
pub struct Api {
    client: Client,
}

impl Api {
    pub fn new(credentials: &Credentials) -> Self {
        let client = Client::new()
            .max_redirects(0)
            .default_header("X-Api-Key", credentials.api_key())
            .default_header("Accept", "application/json")
            .default_header("User-Agent", USER_AGENT);
        Api { client }
    }

    /// Sends `request` (`what` names it for the log), and its answer if it
    /// succeeded, else the error its status means.
    fn send(&mut self, request: Request, what: &str) -> Result<Response, PluginError> {
        if host::cancelled() {
            return Err(PluginError::Cancelled);
        }
        let response = self.client.send(request)?;
        log::debug(&format!("{what}: HTTP {}", response.status));
        match response.status {
            200..=299 => Ok(response),
            // Only a refused key is bad credentials (its verdict deletes the
            // stored bundle); a refusal of a known key (a suspended account,
            // an empty wallet) is a block, judged nothing.
            401 => Err(PluginError::BadCredentials),
            403 => Err(PluginError::AccessBlocked),
            404 => Err(PluginError::NotFound),
            429 => Err(PluginError::RateLimited(retry_after(&response))),
            500..=599 => Err(PluginError::ServiceUnavailable),
            // A redirect isn't followed: the API doesn't send one.
            status => Err(PluginError::Other(format!("the service answered HTTP {status} for {what}"))),
        }
    }

    fn get<T: DeserializeOwned>(&mut self, path: &str, what: &str) -> Result<T, PluginError> {
        let response = self.send(Request::get(format!("{BASE}{path}")), what)?;
        read(&response, what)
    }

    pub fn accounts(&mut self) -> Result<Vec<AccountWire>, PluginError> {
        self.get("/api/accounts", "the accounts")
    }

    pub fn connections(&mut self) -> Result<Vec<ConnectionWire>, PluginError> {
        self.get("/api/connections", "the connections")
    }

    /// A page of the account `id`'s transactions from `from` to `to`
    /// (both included), newest first, skipping `offset`.
    pub fn transactions(
        &mut self,
        id: &str,
        from: Date,
        to: Date,
        offset: u64,
    ) -> Result<TransactionPageWire, PluginError> {
        let path = format!("/api/accounts/{}/transactions", url::encode_component(id));
        let query = url::with_query(
            &path,
            &[
                ("from", &from.to_string()),
                ("to", &to.to_string()),
                ("limit", &PAGE_SIZE.to_string()),
                ("offset", &offset.to_string()),
            ],
        );
        self.get(&query, "transactions")
    }

    /// Asks the service to sync `items` with their banks, once. A refusal
    /// of the whole request is every account's.
    pub fn sync(&mut self, items: &[SyncItem]) -> Result<SyncAnswer, PluginError> {
        let request = Request::post(format!("{BASE}/api/sync")).json(&SyncAll { items })?;
        if host::cancelled() {
            return Err(PluginError::Cancelled);
        }
        let response = self.client.send(request)?;
        log::debug(&format!("a sync of {} accounts: HTTP {}", items.len(), response.status));
        match response.status {
            200..=299 => read(&response, "a sync"),
            401 => Err(PluginError::BadCredentials),
            403 => Err(PluginError::AccessBlocked),
            500..=599 => Err(PluginError::ServiceUnavailable),
            _ => {
                let problem: Problem = serde_json::from_slice(&response.body).unwrap_or_default();
                match (response.status, problem.reason.as_str()) {
                    (429, _) => Err(PluginError::RateLimited(retry_after(&response))),
                    (_, "") => {
                        Err(PluginError::Other(format!("the service answered HTTP {} for a sync", response.status)))
                    }
                    (_, reason) => Err(sync_refusal(reason, retry_after(&response))),
                }
            }
        }
    }
}

/// The JSON body of `response`; one of another form means the API changed.
fn read<T: DeserializeOwned>(response: &Response, what: &str) -> Result<T, PluginError> {
    serde_json::from_slice(&response.body).map_err(|_| {
        log::debug(&format!("{what}: an answer of another form"));
        PluginError::Outdated
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_refusals_are_the_plugin_s_errors() {
        assert_eq!(sync_refusal("rate_limited", Some(60)), PluginError::RateLimited(Some(60)));
        for consent in ["reconnect_needed", "consent_withdrawn", "uid_outdated"] {
            assert_eq!(sync_refusal(consent, None), PluginError::ConsentExpired, "{consent}");
        }
        assert_eq!(sync_refusal("bank_error", None), PluginError::ServiceUnavailable);
        assert_eq!(sync_refusal("transient", None), PluginError::ServiceUnavailable);
        let PluginError::Other(text) = sync_refusal("psu_present_required\n<b>", None) else { panic!() };
        assert!(text.ends_with("psu_present_requiredb"), "{text}");
    }
}
