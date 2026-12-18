/* trade_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Securities trades recognised by their text, for reports (design:
// docs/architecture.md, "Reports engine"): a purchase or sale whose payment
// isn't linked to an entry (the bank gives only the holdings, or the trade
// is older) is money moved to or from a securities account, not spending
// or income.
//
// A false trade hides money, a missed one stays visible and the user links
// it with one click, so only evidence that one of the user's securities
// accounts is meant counts:
//
// - the account's number in the text, or
// - a securities identifier (an ISIN with a country code ISINs use, or a WKN
//   named as such) together with an explicit word for a purchase or sale
//   ("Kauf", "Verkauf", "Wertpapierabrechnung", "Sparplan", "buy", "sell",
//   "purchase", "sale").
//
// A bank code, "Kauf", "Abrechnung", "Order" or "security" alone are never
// enough; everything weaker is only suggested for linking
// (`Database::depot_payment_suggestions`). Fees, interest and taxes in the
// settlement of a trade don't matter, but a text that is about them first
// ("Kapitalertragsteuer Wertpapierverkauf", "Depotentgelt") is no trade, nor
// money in that is a dividend or a distribution unless it is a sale, nor one
// the user rejected for a depot.
//
// Which securities account a trade is with: the one whose number it names;
// else those that hold the security; else those paid from the booking's
// account; else those of which no such account is known.

use std::collections::HashSet;

use aho_corasick::AhoCorasick;

use super::cash::{is_dividend_word, payment_accounts, word_key, words};
use crate::{AccountType, Database, Isin, Transaction};

/// Finds transactions that speak of a securities trade without being
/// linked to an entry (see the module documentation).
#[derive(Debug)]
pub(crate) struct SecuritiesTrades {
    depots: Vec<TradeDepot>,
    /// Finds [`PARTS`], ignoring ASCII case: most texts hold none and
    /// needn't be normalised. `None` looks at every text in full.
    parts: Option<AhoCorasick>,
}

/// A securities account a trade may be in.
#[derive(Debug)]
struct TradeDepot {
    id: u64,
    /// The accounts it is paid from, as far as known.
    accounts: Vec<u64>,
    /// Its account number as a purpose word.
    number: Option<String>,
    /// The ISINs and WKNs of the securities it has had, as purpose words.
    holds: HashSet<String>,
    /// Transactions the user said pay for nothing in it.
    rejected: HashSet<u64>,
}

/// A trade found by its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TradeText {
    /// The securities accounts it may be with (see
    /// [`SecuritiesTrades::trade`]).
    pub depots: Vec<u64>,
    /// It is a sale: its money comes in.
    pub sale: bool,
}

/// A part of every word a trade needs: an ISIN's or a WKN's, or a depot
/// number's digits.
const PARTS: &[&str] =
    &["kauf", "verkauf", "abrechnung", "sparplan", "buy", "sell", "purchase", "sale", "sold", "bought"];

/// Explicit words for a purchase or sale (whole words: "Kaufland" and
/// "Sellerie" aren't).
const TRADE_WORDS: &[&str] = &[
    "kauf",
    "verkauf",
    "wertpapierkauf",
    "wertpapierverkauf",
    "wertpapierabrechnung",
    "wpkauf",
    "wpverkauf",
    "effektenkauf",
    "effektenverkauf",
    "sparplan",
    "sparplanausfuehrung",
    "fondssparplan",
    "wertpapiersparplan",
    "etfsparplan",
    "buy",
    "bought",
    "sell",
    "sold",
    "purchase",
    "sale",
];
/// Words for a sale (whole words).
const SALE: &[&str] = &["verkauf", "wertpapierverkauf", "wpverkauf", "effektenverkauf", "sale", "sell", "sold"];
/// Word parts of fees, interest, taxes and loans: a text about them first is
/// no trade.
const NOT_TRADES: &[&str] = &[
    "entgelt",
    "gebuehr",
    "zins",
    "steuer",
    "kredit",
    "darlehen",
    "vorabpauschale",
    "kapitalertrag",
    "solidaritaet",
    "provision",
    "fee",
    "interest",
    "tax",
    "loan",
    "custody",
];
/// The country codes ISINs begin with in German and international banking;
/// other letters in a reference number of twelve characters aren't one.
const ISIN_COUNTRIES: &[&str] = &[
    "de", "at", "ch", "lu", "ie", "fr", "nl", "be", "it", "es", "pt", "fi", "se", "dk", "no", "gb", "us", "ca", "jp",
    "au", "hk", "cn", "kr", "tw", "sg", "ky", "bm", "je", "gg", "xs", "eu", "li",
];

impl SecuritiesTrades {
    /// `None` without a securities account.
    pub(crate) fn new(database: &Database) -> Option<Self> {
        let depots: Vec<TradeDepot> = database
            .accounts()
            .filter(|account| account.account_type == AccountType::Depot)
            .map(|depot| TradeDepot {
                id: depot.id,
                accounts: payment_accounts(database, depot.id),
                number: depot.account_number.as_deref().map(word_key).filter(|number| number.len() >= 5),
                holds: held_securities(database, depot.id),
                rejected: database
                    .depot_settings(depot.id)
                    .map(|settings| settings.rejected_payments.iter().copied().collect())
                    .unwrap_or_default(),
            })
            .collect();
        let parts = AhoCorasick::builder().ascii_case_insensitive(true).build(PARTS).ok();
        (!depots.is_empty()).then_some(SecuritiesTrades { depots, parts })
    }

    /// Whether `tx`, on a cash account, is a purchase or sale of securities
    /// by its text (see the module documentation), and which securities
    /// accounts it may be with. None of them if it can only be another one's,
    /// e.g. one that isn't in Kontofux.
    pub(crate) fn trade(&self, tx: &Transaction) -> Option<TradeText> {
        if self.depots.iter().any(|depot| depot.id == tx.account_id || depot.rejected.contains(&tx.id)) {
            return None;
        }
        let texts = [Some(tx.purpose.as_str()), tx.booking_text.as_deref()];
        let texts = || texts.into_iter().flatten();
        let has_digits = texts().any(|text| text.bytes().filter(u8::is_ascii_digit).count() >= 5);
        if !has_digits && self.parts.as_ref().is_some_and(|parts| !texts().any(|text| parts.is_match(text))) {
            return None;
        }
        let words: Vec<String> = texts().flat_map(words).collect();
        let is_trade = |word: &String| TRADE_WORDS.contains(&word.as_str());
        let first_trade = words.iter().position(is_trade);
        let first_other = words.iter().position(|word| NOT_TRADES.iter().any(|part| word.contains(part)));
        if first_other.is_some_and(|other| first_trade.is_none_or(|trade| other < trade)) {
            return None;
        }
        let sale = words.iter().any(|word| SALE.contains(&word.as_str()));
        let income = |word: &String| is_dividend_word(word) || word.starts_with("wertpapierertr");
        if tx.amount.minor() > 0 && !sale && words.iter().any(income) {
            return None;
        }
        let named: Vec<u64> = (self.depots.iter())
            .filter(|depot| depot.number.as_ref().is_some_and(|number| words.contains(number)))
            .map(|depot| depot.id)
            .collect();
        if !named.is_empty() {
            return Some(TradeText { depots: named, sale });
        }
        let security = security_ids(&words);
        if first_trade.is_none() || security.is_empty() {
            return None;
        }
        let holding: Vec<u64> = (self.depots.iter())
            .filter(|depot| depot.holds.iter().any(|held| security.contains(held)))
            .map(|depot| depot.id)
            .collect();
        if !holding.is_empty() {
            return Some(TradeText { depots: holding, sale });
        }
        let paid_here = |depot: &&TradeDepot| depot.accounts.contains(&tx.account_id);
        let known = self.depots.iter().any(|depot| paid_here(&depot));
        let depots = self
            .depots
            .iter()
            .filter(|depot| if known { paid_here(depot) } else { depot.accounts.is_empty() })
            .map(|depot| depot.id)
            .collect();
        Some(TradeText { depots, sale })
    }
}

/// The securities identifiers among `words`, as they are written there: an
/// ISIN with a country code ISINs use and a valid check digit, or a WKN
/// after the word "WKN".
fn security_ids(words: &[String]) -> Vec<String> {
    let isins = words.iter().filter(|word| {
        word.len() == 12 && ISIN_COUNTRIES.contains(&&word[..2]) && Isin::new(&word.to_ascii_uppercase()).is_ok()
    });
    let wkns = words
        .windows(2)
        .filter(|pair| pair[0] == "wkn" && pair[1].len() == 6 && pair[1].bytes().any(|b| b.is_ascii_digit()));
    isins.cloned().chain(wkns.map(|pair| pair[1].clone())).collect()
}

/// The ISINs and WKNs of the securities the depot `depot_id` has entries
/// or holdings of, as purpose words.
fn held_securities(database: &Database, depot_id: u64) -> HashSet<String> {
    let mut ids: HashSet<u64> = database.security_entries(depot_id).map(|entry| entry.security_id).collect();
    for snapshot in database.depot_snapshots(depot_id) {
        ids.extend(snapshot.positions.iter().map(|position| position.security_id));
    }
    let securities = database.securities().iter().filter(|security| ids.contains(&security.id));
    securities
        .flat_map(|security| {
            let isin = security.isin.as_ref().map(|isin| isin.as_str().to_ascii_lowercase());
            let wkn = security.wkn.as_ref().map(|wkn| wkn.as_str().to_ascii_lowercase());
            isin.into_iter().chain(wkn)
        })
        .collect()
}

#[cfg(test)]
mod tests;
