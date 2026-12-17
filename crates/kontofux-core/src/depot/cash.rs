/* cash.rs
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

// Linking cash payments to securities account entries (design:
// docs/architecture.md, "Securities accounts", "Cash payments").
//
// A purchase is paid from a cash account and a sale's proceeds arrive on
// one: `SecurityEntry::payment` links the transaction, and reports count a
// linked transaction as money moved to or from the depot
// (`reports::transfers`), never as spending or income.
//
// Automatic matching (`Database::match_depot_payments`) is deterministic
// and links only what is unique and shows a sign of the trade: an amount
// and a date alone could be any payment, and linking one would hide real
// spending. It runs after every change that could
// change its result (a sync or import, a change of entries, links, marks,
// transactions or a depot's reference account) and recomputes every link
// it made from scratch, so its result depends only on the data, never on
// the order of changes. A depot's candidates are the booked transactions
// on its reference account or, without one, on the other accounts of its
// bank connection; never one the user marked "Not a Transfer", linked to
// another entry or rejected for the depot.
//
// 1. Strong: the purpose names the depot number or the ISIN or WKN of the
//    entry's security, and the amount is the entry's settlement (paid for
//    a purchase, received for a sale) at most `PAYMENT_WINDOW_DAYS` from
//    its settlement date. Linked if it is the only such transaction for
//    the entry and the entry the only such one for it.
// 2. Amount and date on the reference account, with a sign of a securities
//    trade: the counterparty is the depot's bank (its BIC, or its bank code
//    in the counterparty's IBAN), or the purpose speaks of a securities
//    trade (`says_securities_trade`). Linked if the transaction is the only
//    such one for the entry and the entry the only open one it fits, as
//    pair matching does for transfers.
// 3. Weaker signs are suggestions the user confirms or rejects
//    (`payment_suggestions`): a fitting transaction without such a sign or
//    that isn't unique, or a recent one whose text speaks of a securities
//    trade.
//
// Dividends stay income; a positive payment whose purpose names the ISIN
// or WKN of a security of one depot plus a dividend word is attributed to
// that security for the depot's "dividends received" (unique only, too).
//
// The user's choices always win: a link they made or removed
// (`PaymentLink::Chosen`, `PaymentLink::Removed`) is never touched, their
// "Not a Transfer" mark keeps a transaction out, and a payment they
// rejected for a depot is never linked to it or suggested again.

use std::collections::{BTreeSet, HashMap, HashSet};

use aho_corasick::AhoCorasick;

use super::model::{DividendLink, EntryKind, EntryState, PaymentLink};
use super::{DepotError, DepotSettings, MAX_DIVIDEND_LINKS};
use crate::reports::{normalize_capped, TransferMark, MAX_TRANSACTION_TEXT_LEN};
use crate::{Account, AccountType, ConnectionKind, Currency, Database, Date, Money, Transaction};

/// The most days a payment may be booked before or after its entry's
/// settlement date for automatic matching (as for transfers between own
/// accounts: a weekend with two bank holidays).
pub const PAYMENT_WINDOW_DAYS: i64 = 5;
/// The most days a transaction the payment picker offers is apart from
/// its entry's date.
pub const PICKER_WINDOW_DAYS: i64 = 10;
/// Most transactions the payment picker offers.
pub const MAX_PAYMENT_CANDIDATES: usize = 50;
/// Most suggestions `payment_suggestions` lists.
pub const MAX_PAYMENT_SUGGESTIONS: usize = 100;
/// Most payments all depots of a database may have rejected.
pub const MAX_REJECTED_PAYMENTS: usize = 10_000;
/// How old a transaction suggested only by its text may be: older ones
/// were recorded long ago or never will be (a savings plan's years of
/// history at the first setup).
const TEXT_SUGGESTION_DAYS: i64 = 90;
/// Fewest characters a depot number needs (besides leading zeros) to be
/// looked for in a purpose.
const MIN_DEPOT_NUMBER_CHARS: usize = 5;

/// Which way the money of an entry's payment goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentDirection {
    /// Paid for it: a purchase.
    Out,
    /// Received for it: a sale.
    In,
    /// Either (a transfer in or out, which seldom has a payment).
    Either,
}

impl PaymentDirection {
    /// The direction of a payment for an entry of `kind`; `None` for a
    /// split, which has none.
    pub fn of(kind: &EntryKind) -> Option<PaymentDirection> {
        match kind {
            EntryKind::Buy(_) => Some(PaymentDirection::Out),
            EntryKind::Sell(_) => Some(PaymentDirection::In),
            EntryKind::TransferIn { .. } | EntryKind::TransferOut { .. } => Some(PaymentDirection::Either),
            EntryKind::Split { .. } => None,
        }
    }

    /// Whether an amount of `minor` units goes this way.
    pub fn fits(self, minor: i64) -> bool {
        match self {
            PaymentDirection::Out => minor < 0,
            PaymentDirection::In => minor > 0,
            PaymentDirection::Either => minor != 0,
        }
    }
}

/// A transaction that may be the payment for a depot's entry: the user
/// confirms or rejects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepotPaymentSuggestion {
    pub transaction: u64,
    /// The depot account.
    pub depot: u64,
    /// The entry its amount and date fit (but not uniquely), if any; else
    /// only its text speaks of a securities trade.
    pub entry: Option<u64>,
    pub date: Date,
    pub amount: Money,
}

/// What matching needs to know of one depot.
#[derive(Debug)]
struct DepotScope {
    id: u64,
    reference: Option<u64>,
    /// The accounts whose transactions may be its payments.
    accounts: Vec<u64>,
    /// Its account number as a purpose word (see [`word_key`]).
    number: Option<String>,
    bank: DepotBank,
    rejected: HashSet<u64>,
}

/// How the bank of a depot shows as the counterparty of its payments.
#[derive(Debug, Default)]
struct DepotBank {
    /// The first eight characters of its BICs (bank, country, location).
    bics: Vec<String>,
    /// Its German bank codes, as an IBAN of the bank holds them.
    bank_codes: Vec<String>,
}

impl DepotBank {
    /// The bank of the depot `depot`: from the account and from its bank
    /// connections.
    fn of(database: &Database, depot: &Account) -> Self {
        let connections = database
            .account_links
            .iter()
            .filter(|link| link.account_id == depot.id)
            .filter_map(|link| database.bank_connection(link.connection_id))
            .map(|connection| match &connection.kind {
                ConnectionKind::FinTsPinTan(settings) => (settings.bic.clone(), Some(settings.bank_code.clone())),
            });
        let own =
            (depot.bic.clone(), depot.bank_code.clone().or_else(|| depot.iban.as_deref().and_then(iban_bank_code)));
        let mut bank = DepotBank::default();
        for (bic, bank_code) in [own].into_iter().chain(connections) {
            bank.bics.extend(bic.as_deref().and_then(bic_bank));
            bank.bank_codes.extend(bank_code.map(|code| code.trim().to_string()).filter(|code| code.len() == 8));
        }
        bank
    }

    /// Whether `tx`'s counterparty is this bank.
    fn is_counterparty(&self, tx: &Transaction) -> bool {
        let bic = tx.counterparty_bic.as_deref().and_then(bic_bank);
        let bank_code = tx.counterparty_iban.as_deref().and_then(iban_bank_code);
        bic.is_some_and(|bic| self.bics.contains(&bic))
            || bank_code.is_some_and(|bank_code| self.bank_codes.contains(&bank_code))
    }
}

/// The bank, country and location of a BIC (its first eight characters),
/// upper case; `None` if it is no BIC.
fn bic_bank(bic: &str) -> Option<String> {
    let bic: String = bic.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect();
    (matches!(bic.len(), 8 | 11) && bic.chars().all(|c| c.is_ascii_alphanumeric())).then(|| bic[..8].to_string())
}

/// The bank code a German IBAN holds; `None` for another IBAN.
fn iban_bank_code(iban: &str) -> Option<String> {
    let iban: String = iban.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect();
    (iban.len() == 22 && iban.starts_with("DE") && iban.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| iban[4..12].to_string())
}

/// An entry automatic matching may link a payment to.
#[derive(Debug)]
struct OpenEntry {
    id: u64,
    /// Index into `Matcher::depots`.
    depot: usize,
    security_id: u64,
    /// The settlement date, else the trade date.
    day: Date,
    /// The payment's amount in minor units of `currency`: negative for a
    /// purchase.
    amount: i64,
    currency: Currency,
}

/// The links automatic matching would make now.
#[derive(Debug, Default)]
struct PaymentPlan {
    /// Transaction ids by entry id.
    links: HashMap<u64, u64>,
    /// Open entries left without a link that transactions fit: index into
    /// `Matcher::open` and the fitting candidates (indices into
    /// `Matcher::candidates`).
    unresolved: Vec<(usize, Vec<usize>)>,
}

/// Matching over one database state (see the module documentation).
struct Matcher<'a> {
    database: &'a Database,
    depots: Vec<DepotScope>,
    /// The transactions automatic matching may link, in database order.
    candidates: Vec<&'a Transaction>,
    /// Indices into `candidates` by currency and amount, sorted by day.
    by_amount: HashMap<(Currency, i64), Vec<usize>>,
    open: Vec<OpenEntry>,
    /// Transactions the user linked to an entry.
    chosen: HashSet<u64>,
    /// The ISIN and WKN of each security, as purpose words.
    security_keys: HashMap<u64, Vec<String>>,
    /// The words of a candidate's purpose, once looked at.
    words: HashMap<usize, Vec<String>>,
}

impl<'a> Matcher<'a> {
    fn new(database: &'a Database) -> Self {
        let depots: Vec<DepotScope> = database
            .accounts()
            .filter(|account| account.account_type == AccountType::Depot)
            .map(|depot| DepotScope {
                id: depot.id,
                reference: database.reference_account(depot.id).map(|account| account.id),
                accounts: payment_accounts(database, depot.id),
                number: depot
                    .account_number
                    .as_deref()
                    .map(word_key)
                    .filter(|number| number.chars().count() >= MIN_DEPOT_NUMBER_CHARS),
                bank: DepotBank::of(database, depot),
                rejected: database
                    .depot_settings(depot.id)
                    .map(|settings| settings.rejected_payments.iter().copied().collect())
                    .unwrap_or_default(),
            })
            .collect();
        let depot_index: HashMap<u64, usize> = depots.iter().enumerate().map(|(index, d)| (d.id, index)).collect();
        let chosen: HashSet<u64> = database
            .security_entries
            .iter()
            .filter_map(|entry| match entry.payment {
                PaymentLink::Chosen(id) => Some(id),
                _ => None,
            })
            .collect();
        let accounts: HashSet<u64> = depots.iter().flat_map(|depot| depot.accounts.iter().copied()).collect();
        let candidates: Vec<&Transaction> = database
            .transactions
            .iter()
            .filter(|tx| {
                accounts.contains(&tx.account_id)
                    && tx.status.is_booked()
                    && tx.amount.minor() != 0
                    && tx.transfer != Some(TransferMark::NotTransfer)
                    && !chosen.contains(&tx.id)
            })
            .collect();
        let mut by_amount: HashMap<(Currency, i64), Vec<usize>> = HashMap::new();
        for (index, tx) in candidates.iter().enumerate() {
            by_amount.entry((tx.amount.currency(), tx.amount.minor())).or_default().push(index);
        }
        for bucket in by_amount.values_mut() {
            bucket.sort_unstable_by_key(|&index| (candidates[index].booking_date, candidates[index].id));
        }
        let open = database
            .security_entries
            .iter()
            .filter(|entry| entry.state == EntryState::Counted && entry.payment.is_automatic())
            .filter_map(|entry| {
                let depot = *depot_index.get(&entry.account_id)?;
                let (trade, sign) = match &entry.kind {
                    EntryKind::Buy(trade) => (trade, -1),
                    EntryKind::Sell(trade) => (trade, 1),
                    _ => return None,
                };
                let settlement = trade.settlement.filter(|amount| amount.minor() != 0)?;
                Some(OpenEntry {
                    id: entry.id,
                    depot,
                    security_id: entry.security_id,
                    day: entry.settlement_date.unwrap_or(entry.date),
                    amount: settlement.minor().checked_mul(sign)?,
                    currency: settlement.currency(),
                })
            })
            .collect();
        let security_keys = database
            .securities()
            .iter()
            .map(|security| {
                let keys =
                    [security.isin.as_ref().map(|isin| isin.as_str()), security.wkn.as_ref().map(|wkn| wkn.as_str())]
                        .into_iter()
                        .flatten()
                        .map(word_key)
                        .collect();
                (security.id, keys)
            })
            .collect();
        Matcher { database, depots, candidates, by_amount, open, chosen, security_keys, words: HashMap::new() }
    }

    /// The candidates whose amount and date fit `entry`, on its depot's
    /// accounts and not rejected for it, by date.
    fn fits(&self, entry: &OpenEntry) -> Vec<usize> {
        let Some(bucket) = self.by_amount.get(&(entry.currency, entry.amount)) else { return Vec::new() };
        let depot = &self.depots[entry.depot];
        let from = entry.day.add_days(-PAYMENT_WINDOW_DAYS);
        let to = entry.day.add_days(PAYMENT_WINDOW_DAYS);
        let start = bucket.partition_point(|&index| self.candidates[index].booking_date < from);
        bucket[start..]
            .iter()
            .copied()
            .take_while(|&index| self.candidates[index].booking_date <= to)
            .filter(|&index| {
                let tx = self.candidates[index];
                depot.accounts.contains(&tx.account_id) && !depot.rejected.contains(&tx.id)
            })
            .collect()
    }

    /// The words of candidate `index`'s purpose (see [`word_key`]).
    fn words_of(&mut self, index: usize) -> &[String] {
        let candidates = &self.candidates;
        self.words.entry(index).or_insert_with(|| words(&candidates[index].purpose))
    }

    /// Whether candidate `index`'s purpose names `entry`'s depot number or
    /// its security's ISIN or WKN.
    fn names(&mut self, index: usize, entry: usize) -> bool {
        let (depot, security) = (self.open[entry].depot, self.open[entry].security_id);
        let mut keys: Vec<String> = self.security_keys.get(&security).cloned().unwrap_or_default();
        keys.extend(self.depots[depot].number.clone());
        if keys.is_empty() {
            return false;
        }
        self.words_of(index).iter().any(|word| keys.contains(word))
    }

    /// Whether candidate `index` shows a sign of being a securities trade
    /// of `entry`'s depot: the depot's bank is its counterparty, or its
    /// purpose speaks of a securities trade.
    fn looks_like_trade(&mut self, index: usize, entry: usize) -> bool {
        let tx = self.candidates[index];
        self.depots[self.open[entry].depot].bank.is_counterparty(tx) || says_securities_trade(self.words_of(index))
    }

    /// The links to make: strong ones, then unique ones on reference
    /// accounts that look like a trade (see the module documentation).
    fn plan_payments(&mut self) -> PaymentPlan {
        let fits: Vec<Vec<usize>> = self.open.iter().map(|entry| self.fits(entry)).collect();
        let mut linked: Vec<Option<usize>> = vec![None; self.open.len()];
        let mut taken: HashSet<usize> = HashSet::new();

        let strong: Vec<Vec<usize>> = (0..self.open.len())
            .map(|entry| fits[entry].iter().copied().filter(|&index| self.names(index, entry)).collect())
            .collect();
        let mut strong_count: HashMap<usize, usize> = HashMap::new();
        for &index in strong.iter().flatten() {
            *strong_count.entry(index).or_insert(0) += 1;
        }
        for (entry, found) in strong.iter().enumerate() {
            if let [index] = found[..] {
                if strong_count.get(&index) == Some(&1) {
                    linked[entry] = Some(index);
                    taken.insert(index);
                }
            }
        }

        let mut fit_count: HashMap<usize, usize> = HashMap::new();
        for (entry, found) in fits.iter().enumerate() {
            if linked[entry].is_none() {
                for &index in found.iter().filter(|index| !taken.contains(index)) {
                    *fit_count.entry(index).or_insert(0) += 1;
                }
            }
        }
        for entry in 0..self.open.len() {
            if linked[entry].is_some() {
                continue;
            }
            let Some(reference) = self.depots[self.open[entry].depot].reference else { continue };
            let mut on_reference: Vec<usize> = fits[entry]
                .iter()
                .copied()
                .filter(|index| !taken.contains(index) && self.candidates[*index].account_id == reference)
                .collect();
            on_reference.retain(|&index| self.looks_like_trade(index, entry));
            if let [index] = on_reference[..] {
                if fit_count.get(&index) == Some(&1) {
                    linked[entry] = Some(index);
                    taken.insert(index);
                }
            }
        }

        let mut plan = PaymentPlan::default();
        for (entry, found) in fits.into_iter().enumerate() {
            match linked[entry] {
                Some(index) => {
                    plan.links.insert(self.open[entry].id, self.candidates[index].id);
                }
                None => {
                    let left: Vec<usize> = found.into_iter().filter(|index| !taken.contains(index)).collect();
                    if !left.is_empty() {
                        plan.unresolved.push((entry, left));
                    }
                }
            }
        }
        plan
    }

    /// The dividend links to make: each positive booked transaction on a
    /// depot's accounts (not a payment in `payments` or one the user linked;
    /// a "Not a Transfer" mark doesn't matter, dividends are no transfers)
    /// whose purpose has a dividend word and names the ISIN or WKN of a
    /// security of exactly one depot whose accounts it is on; by depot id.
    fn dividends(&self, payments: &HashSet<u64>) -> HashMap<u64, Vec<DividendLink>> {
        let mut keys: HashMap<&str, Vec<(usize, u64)>> = HashMap::new();
        for (depot_index, depot) in self.depots.iter().enumerate() {
            let securities: BTreeSet<u64> = self
                .database
                .security_entries(depot.id)
                .map(|entry| entry.security_id)
                .chain(
                    self.database
                        .depot_snapshots
                        .iter()
                        .filter(|snapshot| snapshot.account_id == depot.id)
                        .flat_map(|snapshot| snapshot.positions.iter().map(|position| position.security_id)),
                )
                .collect();
            for security in securities {
                for key in self.security_keys.get(&security).into_iter().flatten() {
                    keys.entry(key.as_str()).or_default().push((depot_index, security));
                }
            }
        }
        let mut found: HashMap<u64, Vec<DividendLink>> = HashMap::new();
        if keys.is_empty() {
            return found;
        }
        let accounts: HashSet<u64> = self.depots.iter().flat_map(|depot| depot.accounts.iter().copied()).collect();
        let mut count = 0;
        for tx in &self.database.transactions {
            if tx.amount.minor() <= 0
                || !tx.status.is_booked()
                || !accounts.contains(&tx.account_id)
                || payments.contains(&tx.id)
                || self.chosen.contains(&tx.id)
            {
                continue;
            }
            let words = words(&tx.purpose);
            if !words.iter().any(|word| is_dividend_word(word)) {
                continue;
            }
            let mut named: Vec<(usize, u64)> = words
                .iter()
                .filter_map(|word| keys.get(word.as_str()))
                .flatten()
                .copied()
                .filter(|&(depot, _)| self.depots[depot].accounts.contains(&tx.account_id))
                .collect();
            named.sort_unstable();
            named.dedup();
            if let [(depot, security_id)] = named[..] {
                if count >= MAX_DIVIDEND_LINKS {
                    break;
                }
                count += 1;
                found
                    .entry(self.depots[depot].id)
                    .or_default()
                    .push(DividendLink { transaction_id: tx.id, security_id });
            }
        }
        found
    }
}

/// The accounts whose transactions may be payments of the depot `depot_id`:
/// its reference account, else the others of its bank connections.
fn payment_accounts(database: &Database, depot_id: u64) -> Vec<u64> {
    match database.reference_account(depot_id) {
        Some(reference) => vec![reference.id],
        None => connection_accounts(database, depot_id),
    }
}

/// The accounts of the bank connections of the depot `depot_id` that
/// aren't securities accounts.
fn connection_accounts(database: &Database, depot_id: u64) -> Vec<u64> {
    let connections: Vec<u64> = database
        .account_links
        .iter()
        .filter(|link| link.account_id == depot_id)
        .map(|link| link.connection_id)
        .collect();
    let mut accounts: Vec<u64> = database
        .account_links
        .iter()
        .filter(|link| link.account_id != depot_id && connections.contains(&link.connection_id))
        .map(|link| link.account_id)
        .filter(|&id| database.account(id).is_some_and(|account| account.account_type != AccountType::Depot))
        .collect();
    accounts.sort_unstable();
    accounts.dedup();
    accounts
}

/// `text` as a word of a normalised purpose: lower case, letters and
/// digits only, a number without leading zeros (a depot number is written
/// with or without them).
fn word_key(text: &str) -> String {
    let key: String = text.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
    if key.bytes().all(|b| b.is_ascii_digit()) {
        key.trim_start_matches('0').to_string()
    } else {
        key
    }
}

/// The words of `text`, normalised (see `reports::text`) and as
/// [`word_key`] writes them.
fn words(text: &str) -> Vec<String> {
    normalize_capped(text, MAX_TRANSACTION_TEXT_LEN)
        .split(' ')
        .filter(|word| !word.is_empty())
        .map(word_key)
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether a normalised word speaks of a dividend or a fund's
/// distribution ("Dividende", "Ertragsausschüttung", "Kupon").
fn is_dividend_word(word: &str) -> bool {
    word.contains("dividend")
        || word.contains("ausschuettung")
        || word.starts_with("ertrag")
        || word.starts_with("ertraeg")
        || word.starts_with("kupon")
        || word.starts_with("coupon")
        || word.starts_with("distribution")
}

/// Whether normalised `words` speak of a securities trade ("Wertpapierkauf",
/// "WP-Kauf", "Sparplan").
fn says_securities_trade(words: &[String]) -> bool {
    words.iter().enumerate().any(|(index, word)| {
        word.starts_with("wertpapier")
            || word.starts_with("sparplan")
            || word.starts_with("effekten")
            || word == "wpkauf"
            || word == "wpverkauf"
            || (word == "wp"
                && words.get(index + 1).is_some_and(|next| matches!(next.as_str(), "kauf" | "verkauf" | "abrechnung")))
    })
}

/// Finds transactions that speak of a securities trade without being
/// linked to an entry, for reports (see `reports::analysis`).
#[derive(Debug)]
pub(crate) struct SecuritiesTrades {
    depots: Vec<TradeDepot>,
    /// Finds [`TRADE_WORD_PARTS`], ignoring ASCII case: most texts hold none
    /// and needn't be normalised. `None` looks at every text in full.
    parts: Option<AhoCorasick>,
}

/// A securities account a trade may be in.
#[derive(Debug)]
struct TradeDepot {
    id: u64,
    /// The accounts it is paid from, as far as known.
    accounts: Vec<u64>,
    /// Transactions the user said pay for nothing in it.
    rejected: HashSet<u64>,
}

/// A part of every word [`says_securities_trade`] knows.
const TRADE_WORD_PARTS: &[&str] = &["wertpapier", "sparplan", "effekten", "wp"];

impl SecuritiesTrades {
    /// `None` without a securities account.
    pub(crate) fn new(database: &Database) -> Option<Self> {
        let depots: Vec<TradeDepot> = database
            .accounts()
            .filter(|account| account.account_type == AccountType::Depot)
            .map(|depot| TradeDepot {
                id: depot.id,
                accounts: payment_accounts(database, depot.id),
                rejected: database
                    .depot_settings(depot.id)
                    .map(|settings| settings.rejected_payments.iter().copied().collect())
                    .unwrap_or_default(),
            })
            .collect();
        let parts = AhoCorasick::builder().ascii_case_insensitive(true).build(TRADE_WORD_PARTS).ok();
        (!depots.is_empty()).then_some(SecuritiesTrades { depots, parts })
    }

    /// The securities accounts `tx` may have paid for or brought proceeds
    /// from, if it is on a cash account and says it is a trade (not a
    /// dividend): those paid from its account, else those of which no such
    /// account is known. None of them if it can only be another one's, e.g.
    /// a securities account that isn't in Kontofux.
    pub(crate) fn depots_of(&self, tx: &Transaction) -> Option<Vec<u64>> {
        if self.depots.iter().any(|depot| depot.id == tx.account_id) || !self.says_trade(tx) {
            return None;
        }
        let paid_here = |depot: &&TradeDepot| depot.accounts.contains(&tx.account_id);
        let known = self.depots.iter().any(|depot| paid_here(&depot));
        Some(
            self.depots
                .iter()
                .filter(|depot| if known { paid_here(depot) } else { depot.accounts.is_empty() })
                .filter(|depot| !depot.rejected.contains(&tx.id))
                .map(|depot| depot.id)
                .collect(),
        )
    }

    fn says_trade(&self, tx: &Transaction) -> bool {
        let texts = [Some(tx.purpose.as_str()), tx.booking_text.as_deref()];
        let texts = || texts.into_iter().flatten();
        if self.parts.as_ref().is_some_and(|parts| !texts().any(|text| parts.is_match(text))) {
            return false;
        }
        let words: Vec<Vec<String>> = texts().map(words).collect();
        let income = |word: &String| is_dividend_word(word) || word.starts_with("wertpapierertr");
        words.iter().any(|words| says_securities_trade(words)) && !words.iter().flatten().any(income)
    }
}

impl Database {
    /// Links payments to the entries of every securities account and
    /// attributes dividends, by automatic matching (see `depot::cash`):
    /// replaces every link it made before, leaves those the user made or
    /// removed. Runs after every change that could change its result; a
    /// no-op without securities accounts.
    pub fn match_depot_payments(&mut self) {
        if !self.accounts().any(|account| account.account_type == AccountType::Depot) {
            return;
        }
        let (links, dividends, depots) = {
            let mut matcher = Matcher::new(self);
            let plan = matcher.plan_payments();
            let payments: HashSet<u64> = plan.links.values().copied().collect();
            let dividends = matcher.dividends(&payments);
            let depots: HashSet<u64> = matcher.depots.iter().map(|depot| depot.id).collect();
            (plan.links, dividends, depots)
        };
        for entry in &mut self.security_entries {
            if depots.contains(&entry.account_id) && entry.payment.is_automatic() {
                entry.payment = links.get(&entry.id).map_or(PaymentLink::Open, |&tx| PaymentLink::Matched(tx));
            }
        }
        for &depot in &depots {
            let found = dividends.get(&depot).cloned().unwrap_or_default();
            match self.depot_settings.iter_mut().find(|settings| settings.account_id == depot) {
                Some(settings) => settings.dividends = found,
                None if !found.is_empty() => self.depot_settings.push(DepotSettings {
                    account_id: depot,
                    dividends: found,
                    rejected_payments: Vec::new(),
                }),
                None => {}
            }
        }
        self.depot_settings.retain(|settings| !settings.dividends.is_empty() || !settings.rejected_payments.is_empty());
    }

    /// Links the payment of the entry `entry_id` as the user chose:
    /// [`PaymentLink::Chosen`] a transaction (taken from any entry
    /// automatic matching linked it to), [`PaymentLink::Removed`] none, or
    /// [`PaymentLink::Open`] back to automatic matching. Changes nothing
    /// on error.
    pub fn set_entry_payment(&mut self, entry_id: u64, payment: PaymentLink) -> Result<(), DepotError> {
        let entry = self.security_entry(entry_id).ok_or(DepotError::UnknownEntry)?;
        if matches!(payment, PaymentLink::Matched(_)) {
            return Err(DepotError::UnknownTransaction);
        }
        if let PaymentLink::Chosen(transaction) = payment {
            self.transaction(transaction).ok_or(DepotError::UnknownTransaction)?;
            if self
                .security_entries
                .iter()
                .any(|other| other.id != entry.id && other.payment == PaymentLink::Chosen(transaction))
            {
                return Err(DepotError::PaymentTaken);
            }
        }
        self.check_payment_direction(&entry.kind, payment)?;
        self.release_payment(payment, entry_id);
        if let Some(entry) = self.security_entries.iter_mut().find(|entry| entry.id == entry_id) {
            entry.payment = payment;
        }
        self.match_depot_payments();
        Ok(())
    }

    /// Refuses a link to a transaction whose money goes the other way than
    /// an entry of `kind` needs (a purchase is paid, a sale's proceeds come
    /// in; a split has no payment). A transaction that no longer exists is
    /// left to the caller's own check.
    pub(super) fn check_payment_direction(&self, kind: &EntryKind, payment: PaymentLink) -> Result<(), DepotError> {
        let Some(transaction) = payment.transaction().and_then(|id| self.transaction(id)) else {
            return Ok(());
        };
        match PaymentDirection::of(kind) {
            Some(direction) if direction.fits(transaction.amount.minor()) => Ok(()),
            _ => Err(DepotError::PaymentDirectionMismatch),
        }
    }

    /// Records that the transaction `transaction_id` pays for nothing in
    /// the depot `account_id` (a suggestion answered "No"): it is never
    /// linked to it or suggested for it again. Changes nothing on error.
    pub fn reject_depot_payment(&mut self, account_id: u64, transaction_id: u64) -> Result<(), DepotError> {
        self.depot_account(account_id)?;
        self.transaction(transaction_id).ok_or(DepotError::UnknownTransaction)?;
        if self.depot_settings(account_id).is_some_and(|settings| settings.rejected_payments.contains(&transaction_id))
        {
            return Ok(());
        }
        if self.depot_settings.iter().map(|settings| settings.rejected_payments.len()).sum::<usize>()
            >= MAX_REJECTED_PAYMENTS
        {
            return Err(DepotError::TooManyRejectedPayments);
        }
        match self.depot_settings.iter_mut().find(|settings| settings.account_id == account_id) {
            Some(settings) => settings.rejected_payments.push(transaction_id),
            None => self.depot_settings.push(DepotSettings {
                account_id,
                dividends: Vec::new(),
                rejected_payments: vec![transaction_id],
            }),
        }
        self.match_depot_payments();
        Ok(())
    }

    /// The transactions the payment picker offers for an entry of the
    /// depot `account_id` dated `day` whose money goes `direction`: on any
    /// account but a securities account, at most [`PICKER_WINDOW_DAYS`]
    /// from `day`, not linked to an entry other than `entry_id` (the one
    /// edited, if any). Those on the depot's reference account first, then
    /// the nearest by date; at most [`MAX_PAYMENT_CANDIDATES`].
    pub fn payment_candidates(
        &self,
        account_id: u64,
        entry_id: Option<u64>,
        day: Date,
        direction: PaymentDirection,
    ) -> Vec<u64> {
        if self.depot_account(account_id).is_err() {
            return Vec::new();
        }
        let reference = self.reference_account(account_id).map(|account| account.id);
        let depots: HashSet<u64> =
            self.accounts().filter(|account| account.account_type == AccountType::Depot).map(|a| a.id).collect();
        let linked: HashSet<u64> = self
            .security_entries
            .iter()
            .filter(|entry| Some(entry.id) != entry_id)
            .filter_map(|entry| entry.payment.transaction())
            .collect();
        let mut found: Vec<(bool, i64, u64)> = self
            .transactions
            .iter()
            .filter(|tx| {
                !depots.contains(&tx.account_id)
                    && direction.fits(tx.amount.minor())
                    && day.days_until(tx.booking_date).abs() <= PICKER_WINDOW_DAYS
                    && !linked.contains(&tx.id)
            })
            .map(|tx| (Some(tx.account_id) != reference, day.days_until(tx.booking_date).abs(), tx.id))
            .collect();
        found.sort_unstable();
        found.truncate(MAX_PAYMENT_CANDIDATES);
        found.into_iter().map(|(_, _, id)| id).collect()
    }

    /// The transactions that may be payments for a depot's entries, for
    /// the user to confirm or reject (see the module documentation), the
    /// most recent first, at most [`MAX_PAYMENT_SUGGESTIONS`]: those whose
    /// amount and date fit an entry without a link (to the nearest such
    /// entry), and those of the last days whose text speaks of a
    /// securities trade.
    pub fn depot_payment_suggestions(&self, today: Date) -> Vec<DepotPaymentSuggestion> {
        if !self.accounts().any(|account| account.account_type == AccountType::Depot) {
            return Vec::new();
        }
        let mut matcher = Matcher::new(self);
        let plan = matcher.plan_payments();
        let linked: HashSet<u64> = plan
            .links
            .values()
            .copied()
            .chain(self.depot_settings.iter().flat_map(|s| s.dividends.iter().map(|d| d.transaction_id)))
            .collect();
        // Per candidate: the nearest entry it fits (days apart, entry id).
        let mut nearest: HashMap<usize, (i64, u64, usize)> = HashMap::new();
        for (entry, fits) in &plan.unresolved {
            let open = &matcher.open[*entry];
            for &index in fits {
                let distance = open.day.days_until(matcher.candidates[index].booking_date).abs();
                let best = nearest.entry(index).or_insert((distance, open.id, open.depot));
                if (distance, open.id) < (best.0, best.1) {
                    *best = (distance, open.id, open.depot);
                }
            }
        }
        let mut suggestions: Vec<DepotPaymentSuggestion> = nearest
            .iter()
            .map(|(&index, &(_, entry, depot))| {
                let tx = matcher.candidates[index];
                DepotPaymentSuggestion {
                    transaction: tx.id,
                    depot: matcher.depots[depot].id,
                    entry: Some(entry),
                    date: tx.booking_date,
                    amount: tx.amount,
                }
            })
            .collect();
        let since = today.add_days(-TEXT_SUGGESTION_DAYS);
        for index in 0..matcher.candidates.len() {
            let tx = matcher.candidates[index];
            if nearest.contains_key(&index)
                || linked.contains(&tx.id)
                || tx.transfer.is_some()
                || tx.booking_date < since
                || tx.booking_date > today
            {
                continue;
            }
            let Some(depot) = matcher
                .depots
                .iter()
                .find(|depot| depot.accounts.contains(&tx.account_id) && !depot.rejected.contains(&tx.id))
                .map(|depot| depot.id)
            else {
                continue;
            };
            if says_securities_trade(matcher.words_of(index)) {
                suggestions.push(DepotPaymentSuggestion {
                    transaction: tx.id,
                    depot,
                    entry: None,
                    date: tx.booking_date,
                    amount: tx.amount,
                });
            }
        }
        suggestions.sort_unstable_by_key(|s| std::cmp::Reverse((s.date, s.transaction)));
        suggestions.truncate(MAX_PAYMENT_SUGGESTIONS);
        suggestions
    }

    /// Per transaction id, the securities account whose purchase, sale or
    /// transfer it is linked to (reports count it as money moved to or from
    /// that account).
    pub(crate) fn depot_payments(&self) -> HashMap<u64, u64> {
        let depots: HashSet<u64> =
            self.accounts().filter(|account| account.account_type == AccountType::Depot).map(|a| a.id).collect();
        if depots.is_empty() {
            return HashMap::new();
        }
        self.security_entries
            .iter()
            .filter(|entry| depots.contains(&entry.account_id) && !matches!(entry.kind, EntryKind::Split { .. }))
            .filter_map(|entry| Some((entry.payment.transaction()?, entry.account_id)))
            .collect()
    }
}

#[cfg(test)]
mod tests;
