/* transfers.rs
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

// Transfers between the user's own accounts (design: docs/architecture.md,
// "Transfers between own accounts"): money that only moved, so it is
// neither income nor spending where both sides are in the scope shown.
//
// A transaction is such a transfer, the first that applies:
//
// 1. the user said it isn't (`Transaction::transfer`);
// 2. it is the payment of a purchase, sale or transfer in one of the
//    user's securities accounts (`SecurityEntry::payment`, see
//    `depot::cash`): money moved to or from that account;
// 3. the user said it is;
// 4. its counterparty IBAN is one of the user's accounts in Kontofux (not
//    the booking account itself) or one of their other accounts
//    (`ReportSettings::other_accounts`);
// 5. pair matching: an opposite booking of the same amount and currency on
//    another of the user's accounts in Kontofux at most
//    [`PAIR_WINDOW_DAYS`] days apart, if that is the only such booking for
//    either side (ambiguous ones stay unmatched). An IBAN pointing
//    elsewhere rules a booking out as the other side of an account whose
//    IBAN is known; one pointing to an account of the user's must pair
//    with a booking on that account. Money in from someone else's IBAN
//    pairs only with money out that is a transfer by its IBAN or the
//    user's mark: else a friend paying back what the user paid by card
//    would hide both as a transfer. Amount and date alone are never
//    enough: one side needs a counterparty IBAN, the user's mark, a text
//    saying it is a transfer ("Umbuchung" as purpose or booking type), a
//    counterparty named like an account holder, the other account's IBAN,
//    account number or name in its texts, or be a card statement paid to a
//    credit card account (an ATM withdrawal and an unrelated cash deposit
//    elsewhere don't pair). Each booking pairs at most once, except that
//    bookings whose IBAN names the other account and the bookings there
//    that fit only them pair in date order when there are several (two
//    equal transfers in one week): which pairs with which changes nothing.
//
// An account kept twice ("Keep as a Separate Account", `Account::same_as`)
// is one account at the bank: its IBAN names its original, a booking
// naming it on either of them is no transfer, and bookings of the two are
// never each other's other side.
//
// Weaker signs (the counterparty is the account holder, a text such as
// "Umbuchung") are only suggestions the user confirms or rejects
// (`Analysis::transfer_suggestions`); so are possible payments for a
// securities account (`Analysis::depot_payment_suggestions`).

use std::collections::{HashMap, HashSet};

use aho_corasick::AhoCorasick;

use super::model::{PayeeKey, TransferMark};
use super::recurring::payee_key;
use super::text::normalize_capped;
use super::MAX_TRANSACTION_TEXT_LEN;
use crate::sepa::normalize_iban;
use crate::{AccountType, Currency, Database, Date, Money, Transaction};

/// The most days two bookings of one transfer may be apart: a transfer
/// made before a weekend with two bank holidays (Easter, Christmas) is
/// booked on the other account five days later. A wider window would
/// find more unrelated bookings of the same amount (and so fewer unique
/// matches) without catching real transfers.
pub const PAIR_WINDOW_DAYS: i64 = 5;
/// Most groups `Analysis::transfer_suggestions` lists.
pub const MAX_TRANSFER_SUGGESTIONS: usize = 100;

/// Where the money of a transfer between the user's accounts went or came
/// from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferCounterpart {
    /// An account in Kontofux, by id.
    Account(u64),
    /// One of the user's accounts outside Kontofux (`OtherAccount::id`).
    OtherAccount(u64),
    /// The user marked it a transfer; the other account isn't known.
    Unknown,
}

/// How a transfer was recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferFound {
    /// Its counterparty IBAN is one of the user's accounts.
    Iban,
    /// Its other side is a booking on another of the user's accounts.
    Pair,
    /// The user marked it.
    Marked,
    /// It is linked to an entry of a securities account (its counterpart):
    /// the payment of a purchase or the proceeds of a sale.
    DepotEntry,
}

/// A transaction that moved money between the user's own accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Transfer {
    pub counterpart: TransferCounterpart,
    pub found: TransferFound,
}

/// Why Kontofux suggests a transaction may be a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SuggestionReason {
    /// The counterparty is named like the holder of one of the accounts.
    OwnName,
    /// Its purpose or booking text says so ("Umbuchung", "Übertrag").
    TransferText,
}

/// Transactions with one payee that may be transfers between the user's
/// accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSuggestion {
    pub key: PayeeKey,
    /// The counterparty as its newest transaction names it.
    pub name: String,
    /// The counterparty IBAN they share, if the key is one.
    pub iban: Option<String>,
    /// The strongest reason any of them has.
    pub reason: SuggestionReason,
    /// By date, oldest first.
    pub transactions: Vec<u64>,
    pub latest: Date,
    /// Their net amount in the currency of the newest one (others are
    /// left out).
    pub total: Money,
    /// Their amounts in that currency added up, whichever way the money
    /// went.
    pub moved: Money,
}

/// The IBANs of the user's own accounts: those in Kontofux (with their
/// bank links) and the other accounts; and the payments linked to entries
/// of securities accounts.
#[derive(Debug, Default)]
pub(super) struct OwnIbans {
    /// Accounts in Kontofux by IBAN: sub-accounts can share one.
    tracked: HashMap<String, Vec<u64>>,
    /// Other accounts' ids by IBAN.
    other: HashMap<String, u64>,
    /// The accounts in Kontofux whose IBAN is known.
    with_iban: HashSet<u64>,
    /// Per transaction id, the securities account whose entry it pays
    /// for.
    depot_payments: HashMap<u64, u64>,
    /// The original of each separate copy ([`Database::bank_account_of`]).
    originals: HashMap<u64, u64>,
}

impl OwnIbans {
    pub(super) fn new(database: &Database) -> Self {
        let accounts = database.accounts().filter_map(|account| Some((account.iban.as_deref()?, account.id)));
        let links = database.account_links.iter().filter_map(|link| Some((link.iban.as_deref()?, link.account_id)));
        let mut own = OwnIbans {
            depot_payments: database.depot_payments(),
            originals: database.originals_of_copies(),
            ..OwnIbans::default()
        };
        for (iban, account_id) in accounts.chain(links) {
            let iban = normalize_iban(iban);
            if !iban.is_empty() {
                own.with_iban.insert(account_id);
                // A copy's IBAN is its original's.
                let owner = own.bank_account_of(account_id);
                let owners = own.tracked.entry(iban).or_default();
                if !owners.contains(&owner) {
                    owners.push(owner);
                }
            }
        }
        for other in &database.report_settings.other_accounts {
            own.other.entry(normalize_iban(&other.iban)).or_insert(other.id);
        }
        own
    }

    /// The other of the user's accounts `tx`'s counterparty IBAN names, if
    /// any. The IBAN of `tx`'s own account alone (some banks name the
    /// account itself on fees or interest) is no transfer between two
    /// accounts.
    pub(super) fn counterpart(&self, tx: &Transaction) -> Option<TransferCounterpart> {
        self.counterpart_of(tx.counterparty_iban.as_deref()?, tx.account_id)
    }

    /// The other of the user's accounts `iban` is, seen from `account_id`.
    pub(super) fn counterpart_of(&self, iban: &str, account_id: u64) -> Option<TransferCounterpart> {
        let iban = normalize_iban(iban);
        if let Some(owners) = self.tracked.get(&iban) {
            let own = self.bank_account_of(account_id);
            return owners.iter().copied().find(|&account| account != own).map(TransferCounterpart::Account);
        }
        self.other.get(&iban).map(|&id| TransferCounterpart::OtherAccount(id))
    }

    /// The account `account_id` is at the bank: its original if it is a
    /// separate copy, else itself.
    fn bank_account_of(&self, account_id: u64) -> u64 {
        self.originals.get(&account_id).copied().unwrap_or(account_id)
    }

    /// Whether `iban` (normalised) is one of the user's.
    pub(super) fn is_own(&self, iban: &str) -> bool {
        self.tracked.contains_key(iban) || self.other.contains_key(iban)
    }

    /// Whether the IBAN of account `id` in Kontofux is known.
    fn has_iban(&self, id: u64) -> bool {
        self.with_iban.contains(&id)
    }
}

/// Whether `tx` is a transfer by the user's mark, a link to a securities
/// account's entry or its counterparty IBAN (not yet by pair matching).
pub(super) fn transfer_of(tx: &Transaction, ibans: &OwnIbans) -> Option<Transfer> {
    if tx.transfer == Some(TransferMark::NotTransfer) {
        return None;
    }
    if let Some(&depot) = ibans.depot_payments.get(&tx.id) {
        return Some(Transfer { counterpart: TransferCounterpart::Account(depot), found: TransferFound::DepotEntry });
    }
    match tx.transfer {
        Some(TransferMark::NotTransfer) => None,
        Some(TransferMark::Transfer) => Some(Transfer {
            counterpart: ibans.counterpart(tx).unwrap_or(TransferCounterpart::Unknown),
            found: TransferFound::Marked,
        }),
        None => ibans.counterpart(tx).map(|counterpart| Transfer { counterpart, found: TransferFound::Iban }),
    }
}

/// What pair matching knows about the user's accounts besides their
/// IBANs.
#[derive(Debug)]
pub(super) struct PairContext {
    /// The accounts in Kontofux.
    tracked: HashSet<u64>,
    /// Those of them that are credit cards.
    cards: HashSet<u64>,
    mentions: AccountMentions,
}

impl PairContext {
    pub(super) fn new(database: &Database) -> Self {
        PairContext {
            tracked: database.accounts().map(|account| account.id).collect(),
            cards: database
                .accounts()
                .filter(|account| account.account_type == AccountType::CreditCard)
                .map(|account| account.id)
                .collect(),
            mentions: AccountMentions::new(database),
        }
    }
}

/// A booking pair matching may link to its other side.
#[derive(Debug, Clone, Copy)]
pub(super) struct PairCandidate {
    pub account: u64,
    /// The account it is at the bank: [`Self::account`]'s original if
    /// that is a separate copy.
    pub bank_account: u64,
    pub day: Date,
    /// Signed minor units, never zero.
    pub amount: i64,
    pub currency: Currency,
    /// The other side must be on this account (its IBAN says so).
    pub partner_account: Option<u64>,
    /// Its counterparty IBAN isn't the user's: the other side can only be
    /// on an account whose IBAN isn't known.
    pub pays_elsewhere: bool,
    /// Its IBAN or the user's mark already says it is a transfer.
    pub known_transfer: bool,
    /// It names a counterparty IBAN.
    pub has_iban: bool,
    /// Without a counterparty IBAN: its text says it is a transfer
    /// ("Umbuchung" as purpose or booking type), or the counterparty is
    /// named like an account holder.
    pub says_transfer: bool,
    /// Without a counterparty IBAN: another account in Kontofux its texts
    /// name (by IBAN, account number or name).
    pub mentions: Option<u64>,
    /// It is categorised as no income or spending (e.g. a card statement).
    pub excluded: bool,
    /// It is on a credit card account.
    pub on_card: bool,
}

impl PairCandidate {
    /// `tx` as a candidate, with `transfer` as the mark and the IBANs
    /// found and `excluded` whether its category is one that is neither
    /// income nor spending; `None` for a booking that can't be one side of
    /// a transfer between two accounts in Kontofux: no amount, not on an
    /// account in Kontofux, marked as no transfer, or a transfer to an
    /// account outside Kontofux.
    pub(super) fn of(
        tx: &Transaction,
        transfer: Option<&Transfer>,
        excluded: bool,
        ibans: &OwnIbans,
        context: &PairContext,
        signs: &mut SuggestionSigns,
    ) -> Option<PairCandidate> {
        if tx.amount.minor() == 0
            || !context.tracked.contains(&tx.account_id)
            || tx.transfer == Some(TransferMark::NotTransfer)
        {
            return None;
        }
        let partner_account = match transfer.map(|t| t.counterpart) {
            Some(TransferCounterpart::Account(id)) => Some(id),
            Some(TransferCounterpart::OtherAccount(_)) => return None,
            Some(TransferCounterpart::Unknown) | None => None,
        };
        let iban = tx.counterparty_iban.as_deref().map(normalize_iban).unwrap_or_default();
        let has_iban = !iban.is_empty();
        // Evidence only matters when neither side names an IBAN, so
        // bookings with one skip reading their texts.
        let (says_transfer, mentions) =
            if has_iban { (false, None) } else { (signs.says_transfer(tx), context.mentions.other_account(tx)) };
        Some(PairCandidate {
            account: tx.account_id,
            bank_account: ibans.bank_account_of(tx.account_id),
            day: tx.booking_date,
            amount: tx.amount.minor(),
            currency: tx.amount.currency(),
            partner_account,
            pays_elsewhere: has_iban && !ibans.is_own(&iban),
            known_transfer: transfer.is_some(),
            has_iban,
            says_transfer,
            mentions,
            excluded,
            on_card: context.cards.contains(&tx.account_id),
        })
    }

    /// Whether `self` (money out) and `incoming` can be the two sides of
    /// one transfer, by date, accounts, IBANs and evidence.
    fn fits(&self, incoming: &PairCandidate, ibans: &OwnIbans) -> bool {
        self.bank_account != incoming.bank_account
            && self.day.days_until(incoming.day).abs() <= PAIR_WINDOW_DAYS
            && self.partner_account.is_none_or(|account| account == incoming.account)
            && incoming.partner_account.is_none_or(|account| account == self.account)
            && !(self.pays_elsewhere && ibans.has_iban(incoming.account))
            && !(incoming.pays_elsewhere && ibans.has_iban(self.account))
            // Money from someone else's IBAN needs money out known to be
            // a transfer (see the module documentation).
            && (!incoming.pays_elsewhere || self.known_transfer)
            && self.has_evidence_with(incoming)
    }

    /// Whether anything but amount and date says `self` and `other` are
    /// one transfer (see the module documentation).
    fn has_evidence_with(&self, other: &PairCandidate) -> bool {
        let one_sided = |a: &PairCandidate, b: &PairCandidate| {
            a.has_iban
                || a.known_transfer
                || a.says_transfer
                || a.mentions == Some(b.account)
                || (a.excluded && b.on_card)
        };
        one_sided(self, other) || one_sided(other, self)
    }
}

/// The pairs among `candidates` (indices, money out first): those that are
/// each other's only fitting booking, then those whose candidates are
/// interchangeable (see the module documentation). Bookings are bucketed
/// by currency and amount and searched by date, so this is about linear in
/// the number of candidates.
pub(super) fn match_pairs(candidates: &[PairCandidate], ibans: &OwnIbans) -> Vec<(usize, usize)> {
    type Bucket = (Vec<usize>, Vec<usize>);
    let mut buckets: HashMap<(Currency, u64), Bucket> = HashMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let bucket = buckets.entry((candidate.currency, candidate.amount.unsigned_abs())).or_default();
        if candidate.amount < 0 {
            bucket.0.push(index);
        } else {
            bucket.1.push(index);
        }
    }
    let mut pairs = Vec::new();
    let mut taken = vec![false; candidates.len()];
    for (mut outs, mut ins) in buckets.into_values() {
        if outs.is_empty() || ins.is_empty() {
            continue;
        }
        outs.sort_unstable_by_key(|&index| (candidates[index].day, index));
        ins.sort_unstable_by_key(|&index| (candidates[index].day, index));
        let partner_of_in: HashMap<usize, usize> = ins
            .iter()
            .filter_map(|&incoming| {
                only_fit(candidates, &outs, candidates[incoming].day, |out| {
                    candidates[out].fits(&candidates[incoming], ibans)
                })
                .map(|out| (incoming, out))
            })
            .collect();
        for &out in &outs {
            let found = only_fit(candidates, &ins, candidates[out].day, |incoming| {
                candidates[out].fits(&candidates[incoming], ibans)
            });
            if let Some(incoming) = found.filter(|incoming| partner_of_in.get(incoming) == Some(&out)) {
                pairs.push((out, incoming));
                taken[out] = true;
                taken[incoming] = true;
            }
        }
        let fits = |out: usize, incoming: usize| candidates[out].fits(&candidates[incoming], ibans);
        interchangeable_pairs(candidates, &outs, &ins, true, &fits, &mut taken, &mut pairs);
        interchangeable_pairs(candidates, &ins, &outs, false, &|a, b| fits(b, a), &mut taken, &mut pairs);
    }
    pairs.sort_unstable();
    pairs
}

/// Pairs bookings left unmatched only because their candidates are
/// interchangeable: bookings on one account whose IBAN names the other
/// account (`anchored`, money out if `anchored_out`), and bookings on that
/// other account (`others`) that fit only such ones, e.g. two equal
/// transfers to savings in one week. Which of them pairs with which
/// changes nothing (same accounts, same amount), so they pair in date
/// order, but only where every one of the others in a stretch of nearby
/// dates finds one: else one of them came from elsewhere and nothing in
/// that stretch pairs. `fits(anchored, other)`; both lists sorted by date.
fn interchangeable_pairs(
    candidates: &[PairCandidate],
    anchored: &[usize],
    others: &[usize],
    anchored_out: bool,
    fits: &dyn Fn(usize, usize) -> bool,
    taken: &mut [bool],
    pairs: &mut Vec<(usize, usize)>,
) {
    let mut groups: std::collections::BTreeMap<(u64, u64), Vec<usize>> = std::collections::BTreeMap::new();
    for &index in anchored.iter().filter(|&&index| !taken[index]) {
        if let Some(partner) = candidates[index].partner_account {
            groups.entry((candidates[index].account, partner)).or_default().push(index);
        }
    }
    for ((account, partner), group) in groups {
        let in_group =
            |index: usize| candidates[index].account == account && candidates[index].partner_account == Some(partner);
        // The others on the partner account that fit some of the group and
        // nothing outside it.
        let members: Vec<usize> = others
            .iter()
            .copied()
            .filter(|&other| !taken[other] && candidates[other].account == partner)
            .filter(|&other| {
                let day = candidates[other].day;
                let start = anchored.partition_point(|&index| candidates[index].day < day.add_days(-PAIR_WINDOW_DAYS));
                let mut fitting = anchored[start..]
                    .iter()
                    .copied()
                    .take_while(|&index| candidates[index].day <= day.add_days(PAIR_WINDOW_DAYS))
                    .filter(|&index| !taken[index] && fits(index, other))
                    .peekable();
                fitting.peek().is_some() && fitting.all(in_group)
            })
            .collect();
        if members.is_empty() {
            continue;
        }
        // Stretches of nearby dates: no booking fits across a gap longer
        // than the pair window.
        let mut events: Vec<(Date, bool, usize)> = group
            .iter()
            .map(|&index| (candidates[index].day, true, index))
            .chain(members.iter().map(|&index| (candidates[index].day, false, index)))
            .collect();
        events.sort_unstable();
        for stretch in events.chunk_by(|a, b| a.0.days_until(b.0) <= PAIR_WINDOW_DAYS) {
            let mut free: Vec<usize> = stretch.iter().filter(|e| e.1).map(|e| e.2).collect();
            let mut found = Vec::new();
            for other in stretch.iter().filter(|e| !e.1).map(|e| e.2) {
                let Some(position) = free.iter().position(|&index| fits(index, other)) else {
                    found.clear();
                    break;
                };
                found.push((free.remove(position), other));
            }
            for (one, other) in found {
                taken[one] = true;
                taken[other] = true;
                pairs.push(if anchored_out { (one, other) } else { (other, one) });
            }
        }
    }
}

/// The one booking among `sorted` (indices into `candidates`, by day)
/// within the pair window of `day` that `fits`; `None` for none or
/// several.
fn only_fit(candidates: &[PairCandidate], sorted: &[usize], day: Date, fits: impl Fn(usize) -> bool) -> Option<usize> {
    let from = day.add_days(-PAIR_WINDOW_DAYS);
    let to = day.add_days(PAIR_WINDOW_DAYS);
    let start = sorted.partition_point(|&index| candidates[index].day < from);
    let mut found = None;
    for &index in sorted[start..].iter().take_while(|&&index| candidates[index].day <= to) {
        if fits(index) {
            if found.is_some() {
                return None;
            }
            found = Some(index);
        }
    }
    found
}

/// Words in a purpose or booking text that say money moved between own
/// accounts, normalised (see `reports::text`).
const TRANSFER_WORDS: &[&str] = &["umbuchung", "kontoumbuchung", "uebertrag", "kontouebertrag", "eigenuebertrag"];

/// Titles that don't belong to a holder's name.
const TITLES: &[&str] = &["herr", "frau", "dr", "prof", "mr", "mrs", "ms"];

/// Parts of the raw (not normalised) [`TRANSFER_WORDS`], in ASCII: a text
/// without any can't hold one, so most texts are never normalised.
const TRANSFER_WORD_PARTS: &[&str] = &["umbuchung", "bertrag"];

/// Finds the weaker signs of a transfer (see the module documentation).
#[derive(Debug)]
pub(super) struct SuggestionSigns {
    /// The account holders' names as sorted words (at least two).
    holders: Vec<Vec<String>>,
    rejected: HashSet<PayeeKey>,
    /// Finds [`TRANSFER_WORD_PARTS`], ignoring ASCII case.
    word_parts: Option<AhoCorasick>,
    /// Whether a counterparty as written is a holder's name: counterparties
    /// repeat, and normalising each again would cost about a third of an
    /// analysis.
    holder_names: HashMap<String, bool>,
}

impl SuggestionSigns {
    pub(super) fn new(database: &Database) -> Self {
        let mut holders: Vec<Vec<String>> =
            database.accounts().filter_map(|account| name_words(account.owner.as_deref()?)).collect();
        holders.sort_unstable();
        holders.dedup();
        SuggestionSigns {
            holders,
            rejected: database.report_settings.rejected_transfers.iter().cloned().collect(),
            // Two fixed patterns: building can't fail; without it, texts are
            // normalised in full.
            word_parts: AhoCorasick::builder().ascii_case_insensitive(true).build(TRANSFER_WORD_PARTS).ok(),
            holder_names: HashMap::new(),
        }
    }

    /// Whether `text` holds one of the [`TRANSFER_WORDS`].
    fn has_transfer_word(&self, text: &str) -> bool {
        self.word_parts.as_ref().is_none_or(|parts| parts.is_match(text)) && has_transfer_word(text)
    }

    /// Whether `name` is an account holder's name.
    fn is_holder(&mut self, name: &str) -> bool {
        if self.holders.is_empty() {
            return false;
        }
        if let Some(&known) = self.holder_names.get(name) {
            return known;
        }
        let holder = name_words(name).is_some_and(|words| self.holders.contains(&words));
        self.holder_names.insert(name.to_owned(), holder);
        holder
    }

    /// The weaker sign of a transfer `tx` shows, if any: the counterparty
    /// is named like an account holder, or its purpose or booking type
    /// says so.
    fn sign(&mut self, tx: &Transaction) -> Option<SuggestionReason> {
        if self.is_holder(&tx.counterparty) {
            Some(SuggestionReason::OwnName)
        } else if [Some(tx.purpose.as_str()), tx.booking_text.as_deref()]
            .into_iter()
            .flatten()
            .any(|text| self.has_transfer_word(text))
        {
            Some(SuggestionReason::TransferText)
        } else {
            None
        }
    }

    /// Whether `tx` shows a weaker sign of a transfer: evidence for pair
    /// matching, which also needs a fitting booking on another account.
    pub(super) fn says_transfer(&mut self, tx: &Transaction) -> bool {
        self.sign(tx).is_some()
    }

    /// Why `tx` (no transfer, no mark) may be one, with its payee; `None`
    /// without a sign, for a direct debit (taken by a company) or a payee
    /// the user said isn't an own account.
    pub(super) fn of(&mut self, tx: &Transaction) -> Option<(SuggestionReason, PayeeKey)> {
        if tx.transfer.is_some() || tx.amount.minor() == 0 || tx.mandate_reference.is_some() || tx.creditor_id.is_some()
        {
            return None;
        }
        let reason = self.sign(tx)?;
        let key = payee_key(tx).filter(|key| !matches!(key, PayeeKey::Mandate { .. }))?;
        (!self.rejected.contains(&key)).then_some((reason, key))
    }
}

/// Finds the accounts in Kontofux a booking's texts name: by IBAN (written
/// with or without spaces), account number (six digits or more besides
/// leading zeros) or name
/// (five characters or more; not a credit card's, whose name such as
/// "Mastercard" is on every card payment).
#[derive(Debug)]
pub(super) struct AccountMentions {
    /// Finds the patterns, ignoring ASCII case; `None` without any.
    finder: Option<AhoCorasick>,
    /// Per pattern: its account and whether it is a number (which must not
    /// continue with digits) rather than a name or IBAN (which must not
    /// continue with letters or digits).
    owners: Vec<(u64, bool)>,
    /// The original of each separate copy.
    originals: HashMap<u64, u64>,
}

impl AccountMentions {
    fn new(database: &Database) -> Self {
        let mut patterns: Vec<String> = Vec::new();
        let mut owners = Vec::new();
        let originals = database.originals_of_copies();
        for account in database.accounts() {
            // A copy's name or number names its original.
            let owner = originals.get(&account.id).copied().unwrap_or(account.id);
            let mut add = |pattern: String, number: bool| {
                patterns.push(pattern);
                owners.push((owner, number));
            };
            if let Some(iban) = account.iban.as_deref().map(normalize_iban).filter(|iban| iban.len() >= 15) {
                let grouped =
                    iban.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c)).collect::<Vec<_>>().join(" ");
                add(grouped, false);
                add(iban, false);
            }
            if let Some(number) = account.account_number.as_deref().map(|n| n.trim().trim_start_matches('0')) {
                if number.len() >= 6 && number.bytes().all(|b| b.is_ascii_digit()) {
                    add(number.to_string(), true);
                }
            }
            let name = account.name.trim();
            if account.account_type != AccountType::CreditCard && name.chars().count() >= 5 {
                add(name.to_string(), false);
            }
        }
        // Built from at most a few hundred short patterns: can't fail in
        // practice; without it, no booking names an account.
        let finder = (!patterns.is_empty())
            .then(|| AhoCorasick::builder().ascii_case_insensitive(true).build(&patterns).ok())
            .flatten();
        AccountMentions { finder, owners, originals }
    }

    /// An account in Kontofux other than its own that `tx`'s counterparty
    /// or purpose names, if any.
    fn other_account(&self, tx: &Transaction) -> Option<u64> {
        let finder = self.finder.as_ref()?;
        [tx.counterparty.as_str(), tx.purpose.as_str()].into_iter().find_map(|text| {
            let bytes = text.as_bytes();
            finder.find_overlapping_iter(text).find_map(|found| {
                let (account, number) = self.owners[found.pattern().as_usize()];
                let joins = |byte: u8| if number { byte.is_ascii_digit() } else { byte.is_ascii_alphanumeric() };
                // A number may be written with leading zeros.
                let start = if number {
                    found.start() - bytes[..found.start()].iter().rev().take_while(|&&b| b == b'0').count()
                } else {
                    found.start()
                };
                let before = start.checked_sub(1).map(|i| bytes[i]);
                let after = bytes.get(found.end()).copied();
                let alone = !before.is_some_and(joins) && !after.is_some_and(joins);
                let own = self.originals.get(&tx.account_id).copied().unwrap_or(tx.account_id);
                (alone && account != own).then_some(account)
            })
        })
    }
}

/// `name`'s words, normalised and sorted, without titles; `None` with
/// fewer than two (a single word could be anyone's surname).
fn name_words(name: &str) -> Option<Vec<String>> {
    let mut words: Vec<String> = normalize_capped(name, MAX_TRANSACTION_TEXT_LEN)
        .split(' ')
        .filter(|word| !word.is_empty() && !TITLES.contains(word))
        .map(str::to_owned)
        .collect();
    words.sort_unstable();
    words.dedup();
    (words.len() >= 2).then_some(words)
}

fn has_transfer_word(text: &str) -> bool {
    normalize_capped(text, MAX_TRANSACTION_TEXT_LEN).split(' ').any(|word| TRANSFER_WORDS.contains(&word))
}

/// One transaction that may be a transfer, until grouped.
#[derive(Debug, Clone)]
pub(super) struct SuggestionMember {
    pub transaction: u64,
    pub reason: SuggestionReason,
    pub key: PayeeKey,
    pub name: String,
    pub date: Date,
    pub amount: Money,
}

/// `members` grouped by payee, the most recent groups first, at most
/// [`MAX_TRANSFER_SUGGESTIONS`].
pub(super) fn group_suggestions(mut members: Vec<SuggestionMember>) -> Vec<TransferSuggestion> {
    members.sort_by(|a, b| (&a.key, a.date, a.transaction).cmp(&(&b.key, b.date, b.transaction)));
    let mut groups: Vec<TransferSuggestion> = Vec::new();
    for chunk in members.chunk_by(|a, b| a.key == b.key) {
        let Some(latest) = chunk.last() else { continue };
        let currency = latest.amount.currency();
        let amounts = || chunk.iter().filter(|m| m.amount.currency() == currency).map(|m| i128::from(m.amount.minor()));
        let sums = (
            Money::from_minor_i128(amounts().sum(), currency),
            Money::from_minor_i128(amounts().map(i128::abs).sum(), currency),
        );
        let (Ok(total), Ok(moved)) = sums else { continue };
        groups.push(TransferSuggestion {
            key: latest.key.clone(),
            name: latest.name.clone(),
            iban: match &latest.key {
                PayeeKey::Iban(iban) => Some(iban.clone()),
                _ => None,
            },
            reason: chunk.iter().map(|m| m.reason).min().unwrap_or(latest.reason),
            transactions: chunk.iter().map(|m| m.transaction).collect(),
            latest: latest.date,
            total,
            moved,
        });
    }
    groups.sort_by(|a, b| (b.latest, &a.name).cmp(&(a.latest, &b.name)));
    groups.truncate(MAX_TRANSFER_SUGGESTIONS);
    groups
}

#[cfg(test)]
mod tests;
