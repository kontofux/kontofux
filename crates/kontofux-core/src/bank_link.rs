/* bank_link.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Bank connections and the links between the accounts a bank reports and
//! Kontofux's own accounts.
//!
//! When a connection is set up (or its account list refreshed), every
//! account the bank reports is either linked to an existing Kontofux
//! account, used to create a new one, or skipped. [`Database::propose_account_links`]
//! suggests which: an account already linked through the connection stays
//! linked; an account with the same IBAN that another connection keeps up
//! to date is named as such (one source per account, see below); otherwise
//! an unlinked Kontofux account with the same IBAN, or failing that the
//! same bank code and account number, is proposed; several candidates are
//! left to the user. [`Database::link_bank_accounts`] applies the user's
//! decisions, all or nothing.
//!
//! Each Kontofux account is linked at most once: one source keeps it up to
//! date. When a second source (another login, an account service) reports
//! an account that one already keeps up to date, the user keeps the first
//! (the bank account stays unlinked), switches the account to the second
//! ([`LinkDecision::Switch`], `switch`), or keeps it twice as a separate
//! account ([`LinkDecision::Separate`], recorded as `Account::same_as`).
//! Bookings are never merged by their content across sources: the two
//! share no identifier, and their texts differ.
//!
//! Removing a connection removes its links but keeps the accounts and
//! their transactions.

mod switch;

use std::collections::HashMap;
use std::fmt;

use crate::sepa::normalize_iban;
use crate::{
    Account, AccountLink, AccountServices, AccountType, BackendId, BankAccount, BankConnection, BankExtras,
    ConnectionKind, Currency, Database, FinTsPinTan, FinTsTanMethod, Money, PinStorage,
};

pub use switch::{SwitchRefusal, SwitchStart, SOURCE_OVERLAP_DAYS};

/// What [`Database::propose_account_links`] suggests for one bank account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkProposal {
    /// Already linked to this Kontofux account through the connection.
    Linked(u64),
    /// Exactly one unlinked Kontofux account matches.
    Match(u64),
    /// Several unlinked Kontofux accounts match (or one matches several
    /// bank accounts): the user decides.
    Ambiguous(Vec<u64>),
    /// Another connection keeps a Kontofux account with this IBAN up to
    /// date (also another login of a joint account): the user keeps that
    /// source, switches the account to this one, or keeps it twice.
    /// `linked` is never empty and in id order; with more than one (an
    /// account kept twice already, or two accounts with the IBAN) nothing
    /// is preselected. `unlinked` are the unlinked accounts that match as
    /// for [`Self::Match`], e.g. a separate copy whose connection is gone.
    LinkedElsewhere { linked: Vec<LinkedAt>, unlinked: Vec<u64> },
    /// A bank account without an IBAN that has the type, currency and last
    /// four digits of its number of one another connection keeps up to
    /// date: perhaps the same card, perhaps another one. A hint only:
    /// nothing is preselected. Never empty, in id order.
    MaybeLinkedElsewhere(Vec<LinkedAt>),
    /// Nothing matches.
    New,
}

/// A Kontofux account and the connection that keeps it up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LinkedAt {
    pub account: u64,
    pub connection: u64,
}

/// What to do with one bank account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkDecision {
    /// Link it to this existing Kontofux account (a no-op if it already
    /// is).
    Link(u64),
    /// Create a new Kontofux account named `name` in the group `group` and
    /// link it.
    Create { group: String, name: String },
    /// "Keep as a Separate Account": create it as for [`Self::Create`],
    /// recorded as a separate copy of the account `original` (of that
    /// one's original, if it is a copy itself): the same account at the
    /// bank, kept twice (see [`Database::original_of`]).
    Separate { group: String, name: String, original: u64 },
    /// Take the Kontofux account `account` over from the connection that
    /// keeps it up to date now (see [`Database::switch_account_source`]).
    Switch { account: u64, start: SwitchStart },
    /// Leave it unlinked. An existing link through the connection is
    /// removed.
    Skip,
}

/// Why [`Database::link_bank_accounts`] refused the decisions. Nothing was
/// changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkError {
    UnknownConnection(u64),
    UnknownAccount(u64),
    /// The Kontofux account is already linked to another bank account.
    AccountAlreadyLinked(u64),
    /// Two bank accounts were to be linked to the same Kontofux account.
    DuplicateTarget(u64),
    /// The bank account's currency differs from the Kontofux account's.
    CurrencyMismatch(u64),
    /// A new account needs a name.
    EmptyName,
    /// The account can't switch to this connection (see
    /// [`Database::switch_refusal`]).
    SwitchRefused(u64, SwitchRefusal),
    /// The day a switched account's bookings start from doesn't fit its
    /// earlier source (see [`SwitchStart`]).
    InvalidSwitchStart(u64),
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkError::UnknownConnection(id) => write!(f, "bank connection {id} does not exist"),
            LinkError::UnknownAccount(id) => write!(f, "account {id} does not exist"),
            LinkError::AccountAlreadyLinked(id) => write!(f, "account {id} is already linked to a bank account"),
            LinkError::DuplicateTarget(id) => write!(f, "account {id} was chosen for two bank accounts"),
            LinkError::CurrencyMismatch(id) => write!(f, "account {id} has a different currency"),
            LinkError::EmptyName => f.write_str("a new account needs a name"),
            LinkError::SwitchRefused(id, refusal) => write!(f, "account {id} can't switch its source: {refusal}"),
            LinkError::InvalidSwitchStart(id) => {
                write!(f, "account {id} can't take bookings from that day on")
            }
        }
    }
}

impl std::error::Error for LinkError {}

/// An account number for comparison: without spaces and leading zeros
/// (banks and statements disagree on zero padding).
pub(crate) fn normalize_account_number(number: &str) -> String {
    let compact: String = number.chars().filter(|c| !c.is_whitespace()).collect();
    let trimmed = compact.trim_start_matches('0');
    if trimmed.is_empty() && !compact.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

fn same_iban(a: &Option<String>, b: &Option<String>) -> bool {
    match (non_empty(a), non_empty(b)) {
        (Some(a), Some(b)) => normalize_iban(a) == normalize_iban(b),
        _ => false,
    }
}

fn same_account_number(a: &Option<String>, b: &Option<String>) -> bool {
    match (non_empty(a), non_empty(b)) {
        (Some(a), Some(b)) => normalize_account_number(a) == normalize_account_number(b),
        _ => false,
    }
}

fn same_text(a: &Option<String>, b: &Option<String>) -> bool {
    non_empty(a) == non_empty(b)
}

/// The last four digits of an account or card number, however it is
/// masked or spaced ("XXXX XXXX XXXX 1234", "4871********1234"); `None`
/// with fewer than four digits.
fn last_four_digits(number: &Option<String>) -> Option<[u8; 4]> {
    let digits: Vec<u8> = non_empty(number)?.bytes().filter(u8::is_ascii_digit).collect();
    digits.get(digits.len().checked_sub(4)?..)?.try_into().ok()
}

/// Whether `link` refers to the bank account `account`: by IBAN if both
/// have one, else by the backend's reference if both have one, else by
/// account number and sub-account.
///
/// The IBAN decides over the reference: a backend reference may only be
/// stable within the backend's state (it can be renumbered when that is
/// rebuilt), an IBAN names the account. Relinking stores the bank account's
/// current reference (see [`Database::link_bank_accounts`]). Sub-accounts
/// that share their main account's IBAN stay apart by their sub-account
/// ids where both sides name one.
fn link_refers_to(link: &AccountLink, account: &BankAccount) -> bool {
    if non_empty(&link.iban).is_some() && non_empty(&account.iban).is_some() {
        let other_sub_account = matches!(
            (non_empty(&link.sub_account_id), non_empty(&account.sub_account_id)),
            (Some(a), Some(b)) if a != b
        );
        return same_iban(&link.iban, &account.iban) && !other_sub_account;
    }
    if let (Some(a), Some(b)) = (non_empty(&link.backend_ref), non_empty(&account.backend_ref)) {
        return a == b;
    }
    same_account_number(&link.account_number, &account.account_number)
        && same_text(&link.sub_account_id, &account.sub_account_id)
}

/// Whether the unlinked Kontofux `candidate` looks like `account`, and how
/// strongly: IBAN matches beat account number matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Similarity {
    AccountNumber,
    Iban,
}

fn similarity(candidate: &Account, account: &BankAccount) -> Option<Similarity> {
    if same_iban(&candidate.iban, &account.iban) {
        return Some(Similarity::Iban);
    }
    // Two different IBANs are two different accounts, whatever else says.
    if non_empty(&candidate.iban).is_some() && non_empty(&account.iban).is_some() {
        return None;
    }
    let same_bank = match (non_empty(&candidate.bank_code), non_empty(&account.bank_code)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    };
    (same_bank && same_account_number(&candidate.account_number, &account.account_number))
        .then_some(Similarity::AccountNumber)
}

impl Database {
    /// The bank connection with this id.
    pub fn bank_connection(&self, id: u64) -> Option<&BankConnection> {
        self.bank_connections.iter().find(|connection| connection.id == id)
    }

    /// The bank connection with this id, for changes (e.g. its TAN method).
    pub fn bank_connection_mut(&mut self, id: u64) -> Option<&mut BankConnection> {
        self.bank_connections.iter_mut().find(|connection| connection.id == id)
    }

    /// The account links of a connection.
    pub fn account_links_of(&self, connection_id: u64) -> impl Iterator<Item = &AccountLink> {
        self.account_links.iter().filter(move |link| link.connection_id == connection_id)
    }

    /// The link of a Kontofux account, if it has one.
    pub fn account_link(&self, account_id: u64) -> Option<&AccountLink> {
        self.account_links.iter().find(|link| link.account_id == account_id)
    }

    /// Records what the bank offers `account` on the link of `connection_id`
    /// that refers to it (see [`Database::link_bank_accounts`] for how a
    /// link refers to a bank account); `false` if there is none.
    pub fn set_link_services(&mut self, connection_id: u64, account: &BankAccount, services: AccountServices) -> bool {
        let link =
            self.account_links.iter_mut().find(|l| l.connection_id == connection_id && link_refers_to(l, account));
        match link {
            Some(link) => {
                link.services = Some(services);
                true
            }
            None => false,
        }
    }

    /// Records a new bank connection (without accounts) and returns its id.
    pub fn add_bank_connection(
        &mut self,
        name: String,
        kind: ConnectionKind,
        backend: BackendId,
        backend_ref: Option<String>,
    ) -> u64 {
        let id = crate::database::allocate_id(
            &mut self.next_ids.bank_connection,
            self.bank_connections.iter().map(|c| c.id),
        );
        self.bank_connections.push(BankConnection {
            id,
            name,
            kind,
            backend,
            backend_ref,
            last_sync: None,
            pin: PinStorage::Off,
            tracked_orders: Vec::new(),
            settled_orders: Vec::new(),
            extras: BankExtras::default(),
            services: None,
        });
        id
    }

    /// Sets the TAN method and medium of a FinTS connection (a plugin's has
    /// none: it stays as it is). Returns whether the connection exists.
    pub fn set_connection_tan_method(
        &mut self,
        id: u64,
        method: Option<FinTsTanMethod>,
        medium: Option<String>,
    ) -> bool {
        match self.bank_connection_mut(id).map(|connection| connection.kind.fints_mut()) {
            Some(Some(FinTsPinTan { tan_method, tan_medium, .. })) => {
                *tan_method = method;
                *tan_medium = medium;
                true
            }
            // A plugin login has no TAN method.
            Some(None) => true,
            None => false,
        }
    }

    /// Removes the links `ends` picks, with what was only known through
    /// them ([`Self::forget_link`]). Every way a link ends for
    /// good goes through here, or through [`Self::link_bank_accounts`].
    pub(crate) fn end_links(&mut self, ends: impl Fn(&AccountLink) -> bool) {
        for link in self.account_links.extract_if(.., |link| ends(link)).collect::<Vec<_>>() {
            self.forget_link(&link);
        }
    }

    /// Forgets what is only known or asked through `link`, which ended: the
    /// lists of orders its bank holds, and where instant transfers stand.
    fn forget_link(&mut self, link: &AccountLink) {
        self.forget_held_orders(link.account_id, link.connection_id);
        self.give_up_instant_statuses_of(link.account_id);
    }

    /// Removes a bank connection, its account links, its stored PIN and the
    /// backend state of its login (unless another connection uses the same
    /// login). The linked accounts and their transactions are kept, and so
    /// are the orders given to the login, without it.
    /// Returns the removed connection.
    pub fn remove_bank_connection(&mut self, id: u64) -> Option<BankConnection> {
        let index = self.bank_connections.iter().position(|connection| connection.id == id)?;
        self.end_links(|link| link.connection_id == id);
        self.forget_connection_in_orders(id);
        let removed = self.bank_connections.remove(index);
        // The login's backend state (bank registrations, the record of
        // orders) belongs to the connection and goes with it.
        if let Some(login) = &removed.backend_ref {
            let shared = self
                .bank_connections
                .iter()
                .any(|other| other.backend == removed.backend && other.backend_ref.as_deref() == Some(login.as_str()));
            if !shared {
                self.remove_backend_state(&removed.backend, login);
            }
        }
        Some(removed)
    }

    /// The accounts with `account`'s IBAN (their link's or their own) that
    /// a connection other than `connection_id` keeps up to date, in id
    /// order: of its currency, where both are known, and both securities
    /// accounts or neither (a pocket of another currency under the same
    /// IBAN is another account).
    fn linked_elsewhere(&self, connection_id: Option<u64>, account: &BankAccount) -> Vec<LinkedAt> {
        if non_empty(&account.iban).is_none() {
            return Vec::new();
        }
        let depot = account.account_type.map(|kind| kind == AccountType::Depot);
        let mut linked: Vec<LinkedAt> = self
            .account_links
            .iter()
            .filter(|link| Some(link.connection_id) != connection_id)
            .filter(|link| {
                let Some(linked) = self.account(link.account_id) else {
                    return false;
                };
                let same_kind = account.currency.is_none_or(|currency| currency == linked.currency())
                    && depot.is_none_or(|depot| depot == (linked.account_type == AccountType::Depot));
                same_kind && (same_iban(&link.iban, &account.iban) || same_iban(&linked.iban, &account.iban))
            })
            .map(|link| LinkedAt { account: link.account_id, connection: link.connection_id })
            .collect();
        linked.sort_unstable();
        linked
    }

    /// For a bank account without an IBAN: the accounts of its type and
    /// currency whose number ends in the same four digits that a
    /// connection other than `connection_id` keeps up to date, in id
    /// order.
    fn maybe_linked_elsewhere(&self, connection_id: Option<u64>, account: &BankAccount) -> Vec<LinkedAt> {
        let (None, Some(digits), Some(account_type), Some(currency)) = (
            non_empty(&account.iban),
            last_four_digits(&account.account_number),
            account.account_type,
            account.currency,
        ) else {
            return Vec::new();
        };
        let mut linked: Vec<LinkedAt> = self
            .account_links
            .iter()
            .filter(|link| Some(link.connection_id) != connection_id)
            .filter(|link| {
                self.account(link.account_id).is_some_and(|linked| {
                    linked.account_type == account_type
                        && linked.currency() == currency
                        && (last_four_digits(&link.account_number) == Some(digits)
                            || last_four_digits(&linked.account_number) == Some(digits))
                })
            })
            .map(|link| LinkedAt { account: link.account_id, connection: link.connection_id })
            .collect();
        linked.sort_unstable();
        linked
    }

    /// Suggests, for each of `accounts` (reported by the bank through
    /// `connection_id`, or through a connection not stored yet if `None`),
    /// how to link it. See the module documentation for the rules.
    pub fn propose_account_links(&self, connection_id: Option<u64>, accounts: &[BankAccount]) -> Vec<LinkProposal> {
        let linked_ids: Vec<u64> = self.account_links.iter().map(|link| link.account_id).collect();
        let mut proposals: Vec<LinkProposal> = accounts
            .iter()
            .map(|account| {
                let existing = connection_id.and_then(|id| {
                    self.account_links_of(id).find(|link| link_refers_to(link, account)).map(|link| link.account_id)
                });
                if let Some(account_id) = existing {
                    return LinkProposal::Linked(account_id);
                }
                let scored: Vec<(Similarity, u64)> = self
                    .accounts()
                    .filter(|candidate| !linked_ids.contains(&candidate.id))
                    .filter_map(|candidate| similarity(candidate, account).map(|s| (s, candidate.id)))
                    .collect();
                let best = scored.iter().map(|(s, _)| *s).max();
                let mut ids: Vec<u64> = scored.iter().filter(|(s, _)| Some(*s) == best).map(|(_, id)| *id).collect();
                ids.sort_unstable();
                let linked = self.linked_elsewhere(connection_id, account);
                if !linked.is_empty() {
                    return LinkProposal::LinkedElsewhere { linked, unlinked: ids };
                }
                match ids.as_slice() {
                    [] => {
                        let maybe = self.maybe_linked_elsewhere(connection_id, account);
                        if maybe.is_empty() {
                            LinkProposal::New
                        } else {
                            LinkProposal::MaybeLinkedElsewhere(maybe)
                        }
                    }
                    [id] => LinkProposal::Match(*id),
                    _ => LinkProposal::Ambiguous(ids),
                }
            })
            .collect();

        // A Kontofux account proposed for several bank accounts is a
        // decision for the user too.
        let mut uses: HashMap<u64, usize> = HashMap::new();
        for proposal in &proposals {
            if let LinkProposal::Match(id) = proposal {
                *uses.entry(*id).or_default() += 1;
            }
        }
        for proposal in &mut proposals {
            if let LinkProposal::Match(id) = *proposal {
                if uses[&id] > 1 {
                    *proposal = LinkProposal::Ambiguous(vec![id]);
                }
            }
        }
        proposals
    }

    /// Applies the link decisions for the accounts of connection
    /// `connection_id`, all or nothing. Returns the linked Kontofux account
    /// per decision (`None` for skipped ones).
    pub fn link_bank_accounts(
        &mut self,
        connection_id: u64,
        decisions: &[(BankAccount, LinkDecision)],
    ) -> Result<Vec<Option<u64>>, LinkError> {
        self.check_link_decisions(connection_id, decisions)?;

        let mut result = Vec::with_capacity(decisions.len());
        for (account, decision) in decisions {
            // Any earlier link of this bank account is replaced; its sync
            // progress carries over if it stays linked to the same account.
            let mut replaced: Vec<AccountLink> = Vec::new();
            self.account_links.retain(|link| {
                let refers = link.connection_id == connection_id && link_refers_to(link, account);
                if refers {
                    replaced.push(link.clone());
                }
                !refers
            });
            // The day a switched account's bookings come from this
            // connection.
            let mut switched_on = None;
            let target = match decision {
                LinkDecision::Skip => None,
                LinkDecision::Link(id) => {
                    if let Some(existing) = self.account_mut(*id) {
                        fill_missing_details(existing, account);
                    }
                    // A securities account linked to an account without
                    // transactions makes it one (never one with any).
                    if account.account_type == Some(AccountType::Depot) {
                        self.convert_to_depot(*id);
                    }
                    Some(*id)
                }
                LinkDecision::Create { group, name } => Some(self.create_linked_account(account, group, name)),
                LinkDecision::Separate { group, name, original } => {
                    let original = self.bank_account_of(*original);
                    let id = self.create_linked_account(account, group, name);
                    // Checked: the original is no copy, the new account
                    // has none.
                    if let Some(created) = self.account_mut(id) {
                        created.same_as = Some(original);
                    }
                    Some(id)
                }
                LinkDecision::Switch { account: id, start } => {
                    switched_on = self.take_over_link(*id, *start);
                    if let Some(existing) = self.account_mut(*id) {
                        fill_missing_details(existing, account);
                    }
                    Some(*id)
                }
            };
            // A link that isn't carried over ends.
            for ended in replaced.iter().filter(|link| Some(link.account_id) != target) {
                self.forget_link(ended);
            }
            if let Some(account_id) = target {
                let previous = replaced.iter().find(|link| link.account_id == account_id);
                self.account_links.push(AccountLink {
                    account_id,
                    connection_id,
                    backend_ref: non_empty(&account.backend_ref).map(str::to_owned),
                    iban: non_empty(&account.iban).map(str::to_owned),
                    account_number: non_empty(&account.account_number).map(str::to_owned),
                    sub_account_id: non_empty(&account.sub_account_id).map(str::to_owned),
                    last_sync: previous.and_then(|link| link.last_sync),
                    synced_through: previous.and_then(|link| link.synced_through),
                    services: previous.and_then(|link| link.services),
                    depot_synced_through: previous.and_then(|link| link.depot_synced_through),
                    backfill_due: previous.is_some_and(|link| link.backfill_due),
                    statement_fetch: previous.map(|link| link.statement_fetch).unwrap_or_default(),
                    source_start: switched_on.or_else(|| previous.and_then(|link| link.source_start)),
                    extras: previous.map(|link| link.extras.clone()).unwrap_or_default(),
                });
            }
            result.push(target);
        }
        Ok(result)
    }

    /// Adds the Kontofux account for the bank account `account`, named
    /// `name` in the group `group`, with the bank's details; its id.
    fn create_linked_account(&mut self, account: &BankAccount, group: &str, name: &str) -> u64 {
        let currency = account.currency.unwrap_or(Currency::EUR);
        let account_type = account.account_type.unwrap_or(AccountType::Checking);
        let id = self.add_account(group, name.trim().to_owned(), account_type, Money::from_minor(0, currency));
        if let Some(created) = self.account_mut(id) {
            fill_missing_details(created, account);
        }
        id
    }

    fn check_link_decisions(
        &self,
        connection_id: u64,
        decisions: &[(BankAccount, LinkDecision)],
    ) -> Result<(), LinkError> {
        if self.bank_connection(connection_id).is_none() {
            return Err(LinkError::UnknownConnection(connection_id));
        }
        let mut targets = Vec::new();
        let mut take = |id: u64| match targets.contains(&id) {
            true => Err(LinkError::DuplicateTarget(id)),
            false => {
                targets.push(id);
                Ok(())
            }
        };
        let same_currency = |account: &BankAccount, target: &Account| {
            account.currency.is_none_or(|currency| currency == target.currency())
        };
        for (account, decision) in decisions {
            match decision {
                LinkDecision::Skip => {}
                LinkDecision::Create { name, .. } => {
                    if name.trim().is_empty() {
                        return Err(LinkError::EmptyName);
                    }
                }
                LinkDecision::Separate { name, original, .. } => {
                    if name.trim().is_empty() {
                        return Err(LinkError::EmptyName);
                    }
                    let original = self.bank_account_of(*original);
                    if self.account(original).is_none_or(|account| account.same_as.is_some()) {
                        return Err(LinkError::UnknownAccount(original));
                    }
                }
                LinkDecision::Link(id) => {
                    let target = self.account(*id).ok_or(LinkError::UnknownAccount(*id))?;
                    take(*id)?;
                    if let Some(link) = self.account_link(*id) {
                        // A link through this connection to one of the
                        // bank accounts decided on here gets replaced.
                        let replaced = link.connection_id == connection_id
                            && decisions.iter().any(|(decided, _)| link_refers_to(link, decided));
                        if !replaced {
                            return Err(LinkError::AccountAlreadyLinked(*id));
                        }
                    }
                    if !same_currency(account, target) {
                        return Err(LinkError::CurrencyMismatch(*id));
                    }
                }
                LinkDecision::Switch { account: id, start } => {
                    let target = self.account(*id).ok_or(LinkError::UnknownAccount(*id))?;
                    take(*id)?;
                    if let Some(refusal) = self.switch_refusal(*id, Some(connection_id), account) {
                        return Err(LinkError::SwitchRefused(*id, refusal));
                    }
                    if self.switch_day(*id, *start).is_none() {
                        return Err(LinkError::InvalidSwitchStart(*id));
                    }
                    if !same_currency(account, target) {
                        return Err(LinkError::CurrencyMismatch(*id));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Copies the bank's identifying details into a Kontofux account where it
/// has none; never overwrites what the user entered.
fn fill_missing_details(target: &mut Account, account: &BankAccount) {
    let fill = |slot: &mut Option<String>, value: &Option<String>| {
        if non_empty(slot).is_none() {
            if let Some(value) = non_empty(value) {
                *slot = Some(value.to_owned());
            }
        }
    };
    fill(&mut target.iban, &account.iban);
    fill(&mut target.bic, &account.bic);
    fill(&mut target.account_number, &account.account_number);
    fill(&mut target.bank_code, &account.bank_code);
    fill(&mut target.owner, &account.owner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Availability, Date, StatementAttempt, StatementFetch, StatementOutcome, StatementSchedule, Weekday};

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn fints() -> ConnectionKind {
        ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        })
    }

    fn database() -> (Database, u64) {
        let mut db = Database::default();
        let connection = db.add_bank_connection("Example Bank".into(), fints(), BackendId::new("fake").unwrap(), None);
        (db, connection)
    }

    fn add(db: &mut Database, name: &str, configure: impl FnOnce(&mut Account)) -> u64 {
        let id = db.add_account("Bank", name.into(), AccountType::Checking, eur(100));
        configure(db.account_mut(id).unwrap());
        id
    }

    fn remote(backend_ref: &str, iban: Option<&str>, number: Option<&str>) -> BankAccount {
        BankAccount {
            backend_ref: Some(backend_ref.into()),
            iban: iban.map(Into::into),
            account_number: number.map(Into::into),
            bank_code: Some("12030000".into()),
            currency: Some(Currency::EUR),
            name: Some("Girokonto".into()),
            ..BankAccount::default()
        }
    }

    const IBAN: &str = "DE02120300000000202051";

    #[test]
    fn iban_matches_ignore_spacing_and_case() {
        let (mut db, connection) = database();
        let giro = add(&mut db, "Giro", |a| a.iban = Some("de02 1203 0000 0000 2020 51".into()));
        add(&mut db, "Other", |a| a.iban = Some("DE12500105170648489890".into()));

        let proposals = db.propose_account_links(Some(connection), &[remote("1", Some(IBAN), None)]);

        assert_eq!(proposals, [LinkProposal::Match(giro)]);
    }

    #[test]
    fn without_iban_bank_code_and_account_number_match() {
        let (mut db, _) = database();
        let savings = add(&mut db, "Savings", |a| {
            a.bank_code = Some("12030000".into());
            a.account_number = Some("0202051".into());
        });
        add(&mut db, "Elsewhere", |a| {
            a.bank_code = Some("50010517".into());
            a.account_number = Some("202051".into());
        });

        let proposals = db.propose_account_links(None, &[remote("1", None, Some("202051"))]);

        assert_eq!(proposals, [LinkProposal::Match(savings)]);
    }

    #[test]
    fn different_ibans_never_match_by_account_number() {
        let (mut db, _) = database();
        add(&mut db, "Giro", |a| {
            a.iban = Some("DE12500105170648489890".into());
            a.bank_code = Some("12030000".into());
            a.account_number = Some("202051".into());
        });
        let proposals = db.propose_account_links(None, &[remote("1", Some(IBAN), Some("202051"))]);
        assert_eq!(proposals, [LinkProposal::New]);
    }

    #[test]
    fn several_candidates_are_left_to_the_user() {
        let (mut db, _) = database();
        let a = add(&mut db, "A", |a| a.iban = Some(IBAN.into()));
        let b = add(&mut db, "B", |a| a.iban = Some(IBAN.into()));
        let proposals = db.propose_account_links(None, &[remote("1", Some(IBAN), None)]);
        assert_eq!(proposals, [LinkProposal::Ambiguous(vec![a, b])]);
    }

    #[test]
    fn iban_matches_beat_account_number_matches() {
        let (mut db, _) = database();
        let by_iban = add(&mut db, "A", |a| a.iban = Some(IBAN.into()));
        add(&mut db, "B", |a| {
            a.bank_code = Some("12030000".into());
            a.account_number = Some("202051".into());
        });
        let proposals = db.propose_account_links(None, &[remote("1", Some(IBAN), Some("202051"))]);
        assert_eq!(proposals, [LinkProposal::Match(by_iban)]);
    }

    #[test]
    fn one_account_proposed_for_two_bank_accounts_is_ambiguous() {
        let (mut db, _) = database();
        let giro = add(&mut db, "Giro", |a| {
            a.bank_code = Some("12030000".into());
            a.account_number = Some("202051".into());
        });
        let main = BankAccount { sub_account_id: Some("00".into()), ..remote("1", None, Some("202051")) };
        let sub = BankAccount { sub_account_id: Some("01".into()), ..remote("2", None, Some("202051")) };
        let proposals = db.propose_account_links(None, &[main, sub]);
        assert_eq!(proposals, [LinkProposal::Ambiguous(vec![giro]), LinkProposal::Ambiguous(vec![giro])]);
    }

    #[test]
    fn linked_accounts_stay_linked_and_are_not_offered_again() {
        let (mut db, connection) = database();
        let giro = add(&mut db, "Giro", |a| a.iban = Some(IBAN.into()));
        let bank_account = remote("1", Some(IBAN), None);
        db.link_bank_accounts(connection, &[(bank_account.clone(), LinkDecision::Link(giro))]).unwrap();

        assert_eq!(
            db.propose_account_links(Some(connection), std::slice::from_ref(&bank_account)),
            [LinkProposal::Linked(giro)]
        );
        // Another (new) connection finds it kept up to date by this one.
        let elsewhere = LinkedAt { account: giro, connection };
        assert_eq!(
            db.propose_account_links(None, &[bank_account]),
            [LinkProposal::LinkedElsewhere { linked: vec![elsewhere], unlinked: Vec::new() }]
        );
    }

    fn services(balance: Availability) -> AccountServices {
        AccountServices {
            balance,
            transactions: Availability::Offered,
            statements: Availability::NotOffered,
            transfers: Availability::Offered,
            instant_transfers: Availability::NotOffered,
            scheduled_transfers: Availability::NotOffered,
            standing_orders: Availability::NotOffered,
            standing_order_changes: Availability::NotOffered,
            standing_order_change_rules: None,
            payee_verification: Availability::Offered,
            scheduled_transfer_lead_days: None,
            standing_order_lead_days: None,
            standing_order_dated_changes: None,
            standing_order_dated_deletions: None,
            retention_days: None,
            holdings: Availability::NotOffered,
            holdings_tan_required: false,
            depot_movements: Availability::NotOffered,
            statements_tan_required: false,
            more: Default::default(),
        }
    }

    #[test]
    fn services_are_kept_with_the_link_of_their_bank_account_and_survive_relinking() {
        let (mut db, connection) = database();
        let giro = add(&mut db, "Giro", |a| a.iban = Some(IBAN.into()));
        let bank_account = remote("1", Some(IBAN), None);
        db.link_bank_accounts(connection, &[(bank_account.clone(), LinkDecision::Link(giro))]).unwrap();

        assert!(db.set_link_services(connection, &remote("2", Some(IBAN), None), services(Availability::Offered)));
        assert!(!db.set_link_services(
            connection,
            &remote("3", Some("DE89370400440532013000"), None),
            services(Availability::Offered)
        ));
        assert!(!db.set_link_services(connection + 1, &bank_account, services(Availability::Offered)));
        db.link_bank_accounts(connection, &[(bank_account, LinkDecision::Link(giro))]).unwrap();

        let link = db.account_link(giro).unwrap();
        assert_eq!(link.services, Some(services(Availability::Offered)));
    }

    #[test]
    fn links_are_recognised_by_iban_then_reference_then_number() {
        let link = AccountLink {
            source_start: None,
            extras: Default::default(),
            account_id: 1,
            connection_id: 1,
            backend_ref: Some("7".into()),
            iban: Some(IBAN.into()),
            account_number: Some("202051".into()),
            sub_account_id: None,
            last_sync: None,
            synced_through: None,
            services: None,
            depot_synced_through: None,
            backfill_due: false,
            statement_fetch: Default::default(),
        };
        assert!(link_refers_to(&link, &remote("7", None, None)));
        assert!(link_refers_to(&link, &remote("8", Some(IBAN), None)), "the IBAN outranks a renumbered reference");
        assert!(
            !link_refers_to(&link, &remote("7", Some("DE89370400440532013000"), None)),
            "the same reference with another IBAN is another account"
        );
        assert!(!link_refers_to(&link, &remote("8", None, None)));
        let with_sub = |sub: &str| AccountLink { sub_account_id: Some(sub.into()), ..link.clone() };
        let sub_account = |sub: &str| BankAccount { sub_account_id: Some(sub.into()), ..remote("8", Some(IBAN), None) };
        assert!(link_refers_to(&with_sub("00"), &sub_account("00")));
        assert!(!link_refers_to(&with_sub("00"), &sub_account("01")), "a sub-account sharing the IBAN is another");
        let unreferenced =
            |iban: Option<&str>, number: Option<&str>| BankAccount { backend_ref: None, ..remote("x", iban, number) };
        assert!(link_refers_to(&link, &unreferenced(Some(IBAN), None)));
        assert!(link_refers_to(&link, &unreferenced(None, Some("0202051"))));
        assert!(!link_refers_to(&link, &unreferenced(None, Some("1"))));
    }

    #[test]
    fn creating_accounts_copies_the_bank_details() {
        let (mut db, connection) = database();
        let bank_account = BankAccount {
            bic: Some("BYLADEM1001".into()),
            owner: Some("Erika Mustermann".into()),
            currency: Some(Currency::new("USD").unwrap()),
            account_type: Some(AccountType::Savings),
            ..remote("1", Some(IBAN), Some("202051"))
        };
        let decision = LinkDecision::Create { group: "Example Bank".into(), name: " Tagesgeld ".into() };

        let ids = db.link_bank_accounts(connection, &[(bank_account, decision)]).unwrap();

        let account = db.account(ids[0].unwrap()).unwrap();
        assert_eq!(account.name, "Tagesgeld");
        assert_eq!(account.account_type, AccountType::Savings);
        assert_eq!(account.balance, Money::from_minor(0, Currency::new("USD").unwrap()));
        assert_eq!(account.iban.as_deref(), Some(IBAN));
        assert_eq!(account.bic.as_deref(), Some("BYLADEM1001"));
        assert_eq!(account.bank_code.as_deref(), Some("12030000"));
        assert_eq!(account.owner.as_deref(), Some("Erika Mustermann"));
        let link = db.account_link(account.id).unwrap();
        assert_eq!((link.connection_id, link.backend_ref.as_deref()), (connection, Some("1")));
    }

    #[test]
    fn linking_fills_gaps_but_keeps_what_the_user_entered() {
        let (mut db, connection) = database();
        let giro = add(&mut db, "Giro", |a| a.owner = Some("Me".into()));
        let bank_account = BankAccount { owner: Some("Erika Mustermann".into()), ..remote("1", Some(IBAN), None) };
        db.link_bank_accounts(connection, &[(bank_account, LinkDecision::Link(giro))]).unwrap();
        let account = db.account(giro).unwrap();
        assert_eq!(account.owner.as_deref(), Some("Me"));
        assert_eq!(account.iban.as_deref(), Some(IBAN));
        assert_eq!(account.balance, eur(100), "linking never touches the balance");
    }

    #[test]
    fn linking_a_securities_account_converts_an_account_without_transactions() {
        let (mut db, connection) = database();
        let empty = add(&mut db, "Empty", |_| {});
        let busy = add(&mut db, "Busy", |_| {});
        db.add_transaction(busy, crate::Transaction::default()).unwrap();
        let depot =
            |number: &str| BankAccount { account_type: Some(AccountType::Depot), ..remote(number, None, Some(number)) };

        db.link_bank_accounts(
            connection,
            &[(depot("1"), LinkDecision::Link(empty)), (depot("2"), LinkDecision::Link(busy))],
        )
        .unwrap();

        assert_eq!(db.account(empty).unwrap().account_type, AccountType::Depot);
        assert_eq!(db.account(busy).unwrap().account_type, AccountType::Checking, "it has transactions");
    }

    #[test]
    fn invalid_decisions_change_nothing() {
        let (mut db, connection) = database();
        let giro = add(&mut db, "Giro", |_| {});
        let usd = add(&mut db, "Dollars", |a| a.balance = Money::from_minor(0, Currency::new("USD").unwrap()));
        let other = db.add_bank_connection("Other".into(), fints(), BackendId::new("fake").unwrap(), None);
        db.link_bank_accounts(other, &[(remote("9", None, Some("9")), LinkDecision::Link(giro))]).unwrap();
        let before = db.clone();
        let create = |name: &str| LinkDecision::Create { group: "G".into(), name: name.into() };

        let cases = [
            (99, vec![(remote("1", None, None), LinkDecision::Skip)], LinkError::UnknownConnection(99)),
            (connection, vec![(remote("1", None, None), LinkDecision::Link(42))], LinkError::UnknownAccount(42)),
            (
                connection,
                vec![(remote("1", None, None), LinkDecision::Link(giro))],
                LinkError::AccountAlreadyLinked(giro),
            ),
            (connection, vec![(remote("1", None, None), LinkDecision::Link(usd))], LinkError::CurrencyMismatch(usd)),
            (connection, vec![(remote("1", None, None), create("  "))], LinkError::EmptyName),
            (
                connection,
                vec![
                    (BankAccount { currency: None, ..remote("1", None, None) }, LinkDecision::Link(usd)),
                    (BankAccount { currency: None, ..remote("2", None, None) }, LinkDecision::Link(usd)),
                ],
                LinkError::DuplicateTarget(usd),
            ),
        ];
        for (connection, decisions, expected) in cases {
            // A valid decision first: it must not be applied either.
            let mut all = vec![(remote("0", None, None), create("New"))];
            all.extend(decisions);
            assert_eq!(db.link_bank_accounts(connection, &all), Err(expected));
            assert_eq!(db, before);
        }
    }

    #[test]
    fn relinking_and_skipping_replace_the_old_link() {
        let (mut db, connection) = database();
        let a = add(&mut db, "A", |_| {});
        let b = add(&mut db, "B", |_| {});
        let bank_account = remote("1", Some(IBAN), None);
        db.link_bank_accounts(connection, &[(bank_account.clone(), LinkDecision::Link(a))]).unwrap();
        // The same link again is fine.
        db.link_bank_accounts(connection, &[(bank_account.clone(), LinkDecision::Link(a))]).unwrap();
        assert_eq!(db.account_links.len(), 1);

        db.link_bank_accounts(connection, &[(bank_account.clone(), LinkDecision::Link(b))]).unwrap();
        assert_eq!(db.account_link(b).map(|l| l.connection_id), Some(connection));
        assert_eq!(db.account_link(a), None);

        db.link_bank_accounts(connection, &[(bank_account, LinkDecision::Skip)]).unwrap();
        assert!(db.account_links.is_empty());
    }

    #[test]
    fn a_renumbered_bank_account_stays_linked_by_its_iban_and_relinking_stores_the_new_reference() {
        let (mut db, connection) = database();
        let a = add(&mut db, "A", |_| {});
        db.link_bank_accounts(connection, &[(remote("1", Some(IBAN), None), LinkDecision::Link(a))]).unwrap();

        // The backend's state was rebuilt: the account is "2" now, and "1"
        // is another account.
        let renumbered = remote("2", Some(IBAN), None);
        let other = remote("1", Some("DE89370400440532013000"), None);
        let proposals = db.propose_account_links(Some(connection), &[renumbered.clone(), other]);
        assert_eq!(proposals[0], LinkProposal::Linked(a));
        assert_eq!(proposals[1], LinkProposal::New);

        db.link_bank_accounts(connection, &[(renumbered, LinkDecision::Link(a))]).unwrap();
        assert_eq!(db.account_links.len(), 1);
        assert_eq!(db.account_link(a).and_then(|l| l.backend_ref.as_deref()), Some("2"));
    }

    #[test]
    fn relinking_keeps_the_sync_progress_only_for_the_same_account() {
        let (mut db, connection) = database();
        let a = add(&mut db, "A", |_| {});
        let b = add(&mut db, "B", |_| {});
        let bank_account = remote("1", Some(IBAN), None);
        db.link_bank_accounts(connection, &[(bank_account.clone(), LinkDecision::Link(a))]).unwrap();
        let synced = (Some(crate::Timestamp(1_000)), Some(crate::Date::new(2026, 5, 3).unwrap()));
        let link = db.account_links.iter_mut().find(|l| l.account_id == a).unwrap();
        (link.last_sync, link.synced_through) = synced;
        link.backfill_due = true;
        let weekly = StatementFetch {
            schedule: Some(StatementSchedule::Weekly(Weekday::Monday)),
            last: Some(StatementAttempt { day: Date::new(2026, 12, 14).unwrap(), outcome: StatementOutcome::Done }),
            failed_days: 0,
        };
        link.statement_fetch = weekly;

        db.link_bank_accounts(connection, &[(bank_account.clone(), LinkDecision::Link(a))]).unwrap();
        let link = db.account_link(a).unwrap();
        assert_eq!((link.last_sync, link.synced_through), synced);
        assert!(link.backfill_due);
        assert_eq!(link.statement_fetch, weekly);

        db.link_bank_accounts(connection, &[(bank_account, LinkDecision::Link(b))]).unwrap();
        let link = db.account_link(b).unwrap();
        assert_eq!((link.last_sync, link.synced_through), (None, None));
        assert!(!link.backfill_due, "a first sync reads as much anyway");
        assert_eq!(link.statement_fetch, StatementFetch::default(), "nobody chose that for this account");
    }

    #[test]
    fn removing_a_connection_unlinks_but_keeps_the_accounts() {
        let (mut db, connection) = database();
        let giro = add(&mut db, "Giro", |_| {});
        let tx = crate::Transaction { counterparty: "Shop".into(), amount: eur(-5), ..Default::default() };
        db.add_transaction(giro, tx).unwrap();
        db.link_bank_accounts(connection, &[(remote("1", None, None), LinkDecision::Link(giro))]).unwrap();

        let removed = db.remove_bank_connection(connection).unwrap();

        assert_eq!(removed.id, connection);
        assert!(db.bank_connections.is_empty() && db.account_links.is_empty());
        assert!(db.account(giro).is_some());
        assert_eq!(db.transactions.len(), 1);
        assert_eq!(db.remove_bank_connection(connection), None);
    }

    #[test]
    fn removing_an_account_removes_its_link() {
        let (mut db, connection) = database();
        let giro = add(&mut db, "Giro", |_| {});
        db.link_bank_accounts(connection, &[(remote("1", None, None), LinkDecision::Link(giro))]).unwrap();
        assert!(db.remove_account(giro));
        assert!(db.account_links.is_empty());
    }

    #[test]
    fn tan_methods_are_stored_with_the_connection() {
        let (mut db, connection) = database();
        let method = FinTsTanMethod { function: 942, name: Some("pushTAN 2.0".into()) };
        assert!(db.set_connection_tan_method(connection, Some(method.clone()), Some("Phone".into())));
        let settings = db.bank_connection(connection).unwrap().kind.fints().unwrap();
        assert_eq!((settings.tan_method.clone(), settings.tan_medium.as_deref()), (Some(method), Some("Phone")));
        assert!(!db.set_connection_tan_method(99, None, None));
    }

    #[test]
    fn connection_ids_are_never_reused_while_present() {
        let (mut db, first) = database();
        let second = db.add_bank_connection("B".into(), fints(), BackendId::new("fake").unwrap(), Some("2".into()));
        assert_eq!((first, second), (1, 2));
        assert_eq!(db.bank_connection(second).unwrap().backend_ref.as_deref(), Some("2"));
        assert_eq!(db.bank_connection(second).unwrap().last_sync, None);
    }

    #[test]
    fn account_numbers_ignore_zero_padding() {
        assert_eq!(normalize_account_number("000123 4"), "1234");
        assert_eq!(normalize_account_number("0000"), "0");
        assert_eq!(normalize_account_number(""), "");
    }
}
