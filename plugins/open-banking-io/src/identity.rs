/* identity.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The plugin's own references to the user's accounts, stable across
//! consents: the service's account ids may change when the user connects a
//! bank again, the account stays the same.
//!
//! - `iban:<IBAN>` where the bank says the IBAN;
//! - else `h:<hash>` of the bank, its country, the account's other number
//!   (BBAN or masked card number) and currency, where it says that number;
//! - else `id:<the service's id>`.
//!
//! A reference two accounts of the login would share falls back to `id:`
//! for both. The state keeps each reference with the service's id it last
//! named, so an account whose number the bank stopped sending is still
//! found by its earlier reference.

use std::collections::{HashMap, HashSet};

use kontofux_plugin_sdk::prelude::PluginError;
use kontofux_plugin_sdk::state::{self, State};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::models::Account;

/// The format of the state this version keeps.
pub const STATE_FORMAT: u32 = 1;
/// Most references the state keeps.
const MAX_KEPT: usize = 1000;

/// The reference the account `account` would have alone.
fn own_reference(account: &Account) -> String {
    let compact = |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    if let Some(iban) = account.iban.as_deref().and_then(iban) {
        return format!("iban:{iban}");
    }
    if let Some(number) = account.bban.as_deref().map(compact).filter(|number| !number.is_empty()) {
        let mut hash = Sha256::new();
        for part in [&account.aspsp_country, &account.aspsp_name, &number, &account.currency] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
        let digest = hash.finalize();
        let hex: String = digest[..16].iter().map(|byte| format!("{byte:02x}")).collect();
        return format!("h:{hex}");
    }
    id_reference(&account.id)
}

/// `text` as an IBAN: at most 34 letters and digits once spaces are
/// taken out, upper-case; `None` if it is something else.
pub fn iban(text: &str) -> Option<String> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let plain = (1..=34).contains(&compact.len()) && compact.bytes().all(|b| b.is_ascii_alphanumeric());
    plain.then(|| compact.to_ascii_uppercase())
}

fn id_reference(id: &str) -> String {
    format!("id:{id}")
}

/// The references of `accounts`, in their order: unique within the login.
/// A reference several accounts would share (the same IBAN under an
/// ended and a renewed connection) is the one `live` account's; the others
/// get `id:`, and all of them do when none or several are live.
pub fn references(accounts: &[Account], live: impl Fn(&Account) -> bool) -> Vec<String> {
    let own: Vec<String> = accounts.iter().map(own_reference).collect();
    let mut sharing: HashMap<&String, Vec<usize>> = HashMap::new();
    for (index, reference) in own.iter().enumerate() {
        sharing.entry(reference).or_default().push(index);
    }
    own.iter()
        .enumerate()
        .map(|(index, reference)| {
            let holders = &sharing[reference];
            let live_holders: Vec<usize> = holders.iter().copied().filter(|i| live(&accounts[*i])).collect();
            if holders.len() == 1 || live_holders == [index] {
                reference.clone()
            } else {
                id_reference(&accounts[index].id)
            }
        })
        .collect()
}

/// What the plugin keeps between operations: each reference it gave with
/// the service's id it named then.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub accounts: Vec<(String, String)>,
}

impl Kept {
    /// The state as stored; nothing for another format (an older plugin's
    /// is read, a newer one's is not: it is rebuilt from the service).
    pub fn load() -> Self {
        state::load()
            .filter(|state| state.format == STATE_FORMAT)
            .and_then(|state| state.read_json().ok())
            .unwrap_or_default()
    }

    /// What to keep: the references `current` gives the accounts listed
    /// now, then the earlier ones of `resolved` (found through the state),
    /// then those this state kept of accounts still listed; each reference
    /// once, the newest first, at most [`MAX_KEPT`].
    pub fn merged(&self, current: &[(String, String)], resolved: &[(String, String)]) -> Kept {
        let listed: HashSet<&str> = current.iter().map(|(_, id)| id.as_str()).collect();
        let earlier = self.accounts.iter().filter(|(_, id)| listed.contains(id.as_str()));
        let mut accounts: Vec<(String, String)> = Vec::new();
        for pair in current.iter().chain(resolved).chain(earlier) {
            if accounts.len() < MAX_KEPT && !accounts.iter().any(|(reference, _)| *reference == pair.0) {
                accounts.push(pair.clone());
            }
        }
        Kept { accounts }
    }

    pub fn store(&self) -> Result<(), PluginError> {
        state::store(&State::json(STATE_FORMAT, self)?)
    }

    /// The service's id the reference `reference` last named.
    fn id_of(&self, reference: &str) -> Option<&str> {
        self.accounts.iter().find(|(kept, _)| kept == reference).map(|(_, id)| id.as_str())
    }
}

/// Finds the accounts Kontofux asks for by reference among those listed
/// now.
pub struct Resolver<'a> {
    by_reference: HashMap<&'a str, usize>,
    by_id: HashMap<&'a str, usize>,
    kept: &'a Kept,
}

impl<'a> Resolver<'a> {
    /// For `accounts` listed now with their `references`.
    pub fn new(accounts: &'a [Account], references: &'a [String], kept: &'a Kept) -> Self {
        let by_reference = references.iter().enumerate().map(|(index, r)| (r.as_str(), index)).collect();
        let by_id = accounts.iter().enumerate().map(|(index, a)| (a.id.as_str(), index)).collect();
        Resolver { by_reference, by_id, kept }
    }

    /// The index of the account `reference` names: by its reference now,
    /// else by the service's id it names (`id:`) or last named (the
    /// state); and whether it was found through the state.
    pub fn find(&self, reference: &str) -> Option<(usize, bool)> {
        if let Some(index) = self.by_reference.get(reference) {
            return Some((*index, false));
        }
        let id = reference.strip_prefix("id:").or_else(|| self.kept.id_of(reference))?;
        self.by_id.get(id).map(|index| (*index, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, iban: Option<&str>, bban: Option<&str>) -> Account {
        Account {
            id: id.into(),
            aspsp_name: "Example Bank".into(),
            aspsp_country: "DE".into(),
            currency: "EUR".into(),
            account_type: None,
            bic: None,
            needs_reconnect: false,
            iban: iban.map(Into::into),
            bban: bban.map(Into::into),
            owner_name: None,
            account_name: None,
            product: None,
            display_name: None,
            balances: vec![],
        }
    }

    fn references_all(accounts: &[Account]) -> Vec<String> {
        references(accounts, |_| true)
    }

    #[test]
    fn an_iban_collision_names_the_live_account_only() {
        let ended = account("old", Some("DE09000000000000000001"), None);
        let renewed = account("new", Some("DE09000000000000000001"), None);
        let live = |a: &Account| a.id == "new";
        assert_eq!(references(&[ended.clone(), renewed.clone()], live), ["id:old", "iban:DE09000000000000000001"]);
        assert_eq!(references(&[ended.clone(), renewed.clone()], |_| true), ["id:old", "id:new"], "both live");
        assert_eq!(references(&[ended, renewed], |_| false), ["id:old", "id:new"], "none live");
    }

    #[test]
    fn only_a_plain_iban_is_one() {
        assert_eq!(iban(" de09 0000 0000 0000 0000 01 ").as_deref(), Some("DE09000000000000000001"));
        assert_eq!(iban(&"D".repeat(35)), None);
        assert_eq!(iban("DE09\u{0}000"), None);
        assert_eq!(iban("DE09-0000"), None);
        assert_eq!(iban(""), None);
        let odd = account("1", Some("DE09-0000"), Some("4000 XXXX XXXX 0002"));
        assert!(references_all(&[odd])[0].starts_with("h:"), "the next rule");
    }

    #[test]
    fn earlier_references_of_accounts_still_listed_are_kept() {
        let kept = Kept {
            accounts: vec![("h:old".into(), "1".into()), ("h:gone".into(), "9".into()), ("id:1".into(), "1".into())],
        };
        let merged = kept.merged(&[("id:1".into(), "1".into())], &[("h:x".into(), "1".into())]);
        assert_eq!(
            merged.accounts,
            [("id:1".to_owned(), "1".to_owned()), ("h:x".into(), "1".into()), ("h:old".into(), "1".into())]
        );
    }

    #[test]
    fn an_iban_names_the_account_whatever_the_service_s_id() {
        let before = references_all(&[account("1", Some("de09 0000 0000 0000 0000 01"), None)]);
        let after = references_all(&[account("2", Some("DE09000000000000000001"), None)]);
        assert_eq!(before, ["iban:DE09000000000000000001"]);
        assert_eq!(before, after);
    }

    #[test]
    fn a_card_is_named_by_its_bank_and_number() {
        let card = |id: &str, number: &str| references_all(&[account(id, None, Some(number))]);
        assert_eq!(card("1", "4000 XXXX XXXX 0002"), card("2", "4000XXXXXXXX0002"));
        assert_ne!(card("1", "4000 XXXX XXXX 0002"), card("1", "4000 XXXX XXXX 0003"));
        assert!(card("1", "4000 XXXX XXXX 0002")[0].starts_with("h:"));
        assert!(!card("1", "4000 XXXX XXXX 0002")[0].contains("0002"), "the number isn't in it");
        let mut other_bank = account("1", None, Some("4000 XXXX XXXX 0002"));
        other_bank.aspsp_name = "Other Bank".into();
        assert_ne!(references_all(&[other_bank]), card("1", "4000 XXXX XXXX 0002"));
    }

    #[test]
    fn a_shared_reference_falls_back_to_the_ids() {
        let listed = [
            account("1", None, Some("4000 XXXX XXXX 0002")),
            account("2", None, Some("4000 XXXX XXXX 0002")),
            account("3", None, None),
            account("4", Some("DE09000000000000000001"), None),
        ];
        assert_eq!(references_all(&listed)[..3], ["id:1", "id:2", "id:3"]);
        assert_eq!(references_all(&listed)[3], "iban:DE09000000000000000001");
    }

    #[test]
    fn an_earlier_reference_finds_its_account_through_the_state() {
        let listed = [account("new", None, None), account("other", Some("DE09000000000000000001"), None)];
        let references = references_all(&listed);
        let kept = Kept { accounts: vec![("h:0123".into(), "new".into())] };
        let resolver = Resolver::new(&listed, &references, &kept);
        assert_eq!(resolver.find("iban:DE09000000000000000001"), Some((1, false)));
        assert_eq!(resolver.find("h:0123"), Some((0, true)));
        assert_eq!(resolver.find("id:other"), Some((1, true)));
        assert_eq!(resolver.find("h:4567"), None);
        assert_eq!(resolver.find("id:gone"), None);
    }
}
