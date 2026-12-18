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
// A word alone is never enough: money to a utility ("WP Abrechnung", a heat
// pump), a person ("Sparplan Führerschein") or a book must stay visible
// spending, so these texts are only suggested for linking
// (`Database::depot_payment_suggestions`). A trade needs
//
// - a word that names a securities trade ("Wertpapierkauf",
//   "Wertpapierabrechnung", "Effektenverkauf", "Sparplanausführung",
//   "savings plan execution"), or
// - a word for securities ("Wertpapier", "Effekten", "securities") with one
//   for a trade ("Kauf", "Verkauf", "Abrechnung", "Ausführung", "purchase",
//   "sale", "buy", "sell", "trade", "order"), or
// - a trade or securities word ("WP Kauf", "Sparplan", "Kauf") with what
//   identifies the security or the depot: a valid ISIN, a WKN named as such,
//   the depot's number, or the depot's bank as the counterparty.
//
// Never one about fees, interest, taxes or a loan ("Depotentgelt",
// "Sollzinsen Wertpapierkredit", "Kapitalertragsteuer Wertpapierverkauf"),
// nor money in that is a dividend or a distribution, unless it is a sale
// ("Verkauf DWS Top Dividende"), nor one the user rejected for a depot.

use std::collections::HashSet;

use aho_corasick::AhoCorasick;

use super::cash::{is_dividend_word, payment_accounts, word_key, words, DepotBank};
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
    bank: DepotBank,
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

/// A part of every word a trade needs (a trade or a securities word).
const PARTS: &[&str] = &[
    "wertpapier",
    "effekten",
    "sparplan",
    "kauf",
    "abrechnung",
    "ausf",
    "wp",
    "securities",
    "purchase",
    "sale",
    "sell",
    "buy",
    "trade",
    "order",
    "savings",
];

/// Words that name a securities trade on their own (prefixes).
const TRADE_WORDS: &[&str] = &[
    "wertpapierkauf",
    "wertpapierverkauf",
    "wertpapierabrechnung",
    "wertpapierorder",
    "wertpapiergeschaeft",
    "wertpapierausfuehrung",
    "effektenkauf",
    "effektenverkauf",
    "effektenabrechnung",
    "sparplanausfuehrung",
    "wpkauf",
    "wpverkauf",
    "wpabrechnung",
];
/// Words for securities (prefixes); "wp" and "sparplan" only whole.
const SECURITIES_WORDS: &[&str] = &["wertpapier", "effekten", "securities", "security"];
/// Words for a trade.
const TRADE: &[&str] = &[
    "kauf",
    "verkauf",
    "abrechnung",
    "ausfuehrung",
    "order",
    "purchase",
    "sale",
    "buy",
    "sell",
    "trade",
    "bought",
    "sold",
    "execution",
];
/// Words for a sale.
const SALE: &[&str] = &["verkauf", "wertpapierverkauf", "wpverkauf", "effektenverkauf", "sale", "sell", "sold"];
/// Word parts of fees, interest, taxes and loans: such money is what it is.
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
                bank: DepotBank::of(database, depot),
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
    /// accounts it may be with: those paid from its account, else those of
    /// which no such account is known. None of them if it can only be
    /// another one's, e.g. one that isn't in Kontofux.
    pub(crate) fn trade(&self, tx: &Transaction) -> Option<TradeText> {
        if self.depots.iter().any(|depot| depot.id == tx.account_id || depot.rejected.contains(&tx.id)) {
            return None;
        }
        let texts = [Some(tx.purpose.as_str()), tx.booking_text.as_deref()];
        let texts = || texts.into_iter().flatten();
        if self.parts.as_ref().is_some_and(|parts| !texts().any(|text| parts.is_match(text))) {
            return None;
        }
        let words: Vec<String> = texts().flat_map(words).collect();
        let sale = words.iter().any(|word| SALE.contains(&word.as_str()));
        let income = |word: &String| is_dividend_word(word) || word.starts_with("wertpapierertr");
        if words.iter().any(|word| NOT_TRADES.iter().any(|part| word.contains(part)))
            || (tx.amount.minor() > 0 && !sale && words.iter().any(income))
            || !self.says_trade(&words, tx)
        {
            return None;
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

    /// Whether `words` (of `tx`'s texts) show a trade.
    fn says_trade(&self, words: &[String], tx: &Transaction) -> bool {
        let is = |word: &str, list: &[&str]| list.contains(&word);
        let starts = |word: &str, list: &[&str]| list.iter().any(|start| word.starts_with(start));
        let pair = |first: &str, second: &str| words.windows(2).any(|pair| pair[0] == first && pair[1] == second);
        if words.iter().any(|word| starts(word, TRADE_WORDS))
            || (pair("savings", "plan") && words.contains(&"execution".into()))
        {
            return true;
        }
        let securities = words.iter().any(|word| starts(word, SECURITIES_WORDS));
        let trade = words.iter().any(|word| is(word, TRADE));
        if securities && trade {
            return true;
        }
        let weak =
            trade || words.iter().any(|word| is(word, &["wp", "sparplan", "savings"]) || word.starts_with("sparplan"));
        weak && self.identified(words, tx)
    }

    /// Whether `words` name a security (ISIN, WKN) or a depot's number, or
    /// `tx`'s counterparty is a depot's bank.
    fn identified(&self, words: &[String], tx: &Transaction) -> bool {
        let isin = words.iter().any(|word| word.len() == 12 && Isin::new(&word.to_ascii_uppercase()).is_ok());
        let wkn = words.windows(2).any(|pair| pair[0] == "wkn" && pair[1].len() == 6);
        isin || wkn
            || self.depots.iter().any(|depot| {
                depot.bank.is_counterparty(tx) || depot.number.as_ref().is_some_and(|number| words.contains(number))
            })
    }
}

#[cfg(test)]
mod tests;
