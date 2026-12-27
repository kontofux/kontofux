/* source_switch.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// One source per account, as the app says and does it: when a connection
// (being set up, or its account list refreshed) reports an account another
// connection keeps up to date, the accounts page asks which should keep it
// up to date ("Keep …", "Switch to …", "Keep as a Separate Account", for a
// card that only may be the same "This Is Another Card"); before a switch,
// a question lists what the account loses and, if its source never
// fetched anything, from which day the new one adds bookings; the switch
// is stored with a backup before it and can be undone; and the summary
// and a sync's notices say what became of the bookings. The rules are
// `kontofux_core::Database::switch_account_source` and its sync overlap.

use kontofux_core::{
    BackendId, BackupReason, BankAccount, ConnectionKind, Database, Date, LinkDecision, LinkError, LinkProposal,
    PinStorage, SwitchRefusal, SwitchStart,
};

use crate::application::App;
use crate::bank_setup::Choice;
use crate::change::Change;
use crate::date_row::DateRules;
use crate::dates::format_date;
use crate::i18n::{gettext, ngettext};
use crate::undo::UndoToken;
use kontofux_core::Settings;

/// The accounts of `proposal` another connection keeps up to date that may
/// switch to the connection `connection_id` (`None`: being set up), which
/// reports the account as `remote`.
pub fn switchable(
    database: &Database,
    connection_id: Option<u64>,
    remote: &BankAccount,
    proposal: &LinkProposal,
) -> Vec<u64> {
    linked_elsewhere(proposal)
        .iter()
        .filter(|at| database.switch_refusal(at.account, connection_id, remote).is_none())
        .map(|at| at.account)
        .collect()
}

/// Why the accounts of `proposal` another connection keeps up to date
/// can't switch to the connection `connection_id` (`None`: being set up),
/// which reports the account as `remote`: those that can't, in id order.
pub fn refusals(
    database: &Database,
    connection_id: Option<u64>,
    remote: &BankAccount,
    proposal: &LinkProposal,
) -> Vec<(u64, SwitchRefusal)> {
    linked_elsewhere(proposal)
        .iter()
        .filter_map(|at| Some((at.account, database.switch_refusal(at.account, connection_id, remote)?)))
        .collect()
}

/// The title of the field for a switched account's first day.
pub fn first_day_label() -> String {
    gettext("First Day of Bookings")
}

/// What that field takes: no day after `first`, the one preselected (see
/// [`SwitchQuestion::start`]).
pub fn first_day_rules(first: Date) -> DateRules {
    // Translators: {date} is the latest day that can be chosen.
    let too_late = gettext("The first day can be {date} at the latest.").replace("{date}", &format_date(first));
    DateRules::new(&first_day_label()).until(move |_| first, &too_late)
}

fn linked_elsewhere(proposal: &LinkProposal) -> &[kontofux_core::LinkedAt] {
    match proposal {
        LinkProposal::LinkedElsewhere { linked, .. } | LinkProposal::MaybeLinkedElsewhere(linked) => linked,
        _ => &[],
    }
}

/// What the accounts page says about a bank account another connection
/// may keep up to date already: the title and description of its group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictTexts {
    pub title: String,
    pub description: String,
}

/// The texts for a bank account with `proposal`, reported by the
/// connection named `source`; `None` unless another connection keeps (or
/// may keep) the account up to date. `refusals` are the reasons the
/// accounts it names can't switch (see `Database::switch_refusal`).
pub fn conflict_texts(
    database: &Database,
    proposal: &LinkProposal,
    source: &str,
    refusals: &[(u64, SwitchRefusal)],
) -> Option<ConflictTexts> {
    let (linked, maybe) = match proposal {
        LinkProposal::LinkedElsewhere { linked, .. } => (linked, false),
        LinkProposal::MaybeLinkedElsewhere(linked) => (linked, true),
        _ => return None,
    };
    let first = linked.first()?;
    let account = account_name(database, first.account);
    let connection = connection_name(database, first.connection);
    let title = match (maybe, linked.len()) {
        // Translators: {account} is an account's name, {connection} a bank
        // connection's.
        (false, 1) => gettext("“{account}” is already kept up to date by {connection}")
            .replace("{account}", &account)
            .replace("{connection}", &connection),
        (false, _) => gettext("Several accounts with this IBAN are already kept up to date"),
        // Translators: {account} is an account's name, {connection} a bank
        // connection's.
        (true, _) => gettext("This card may be “{account}”, which {connection} keeps up to date")
            .replace("{account}", &account)
            .replace("{connection}", &connection),
    };
    let mut description = vec![
        // Translators: {source} is the name of the bank connection being
        // set up or refreshed.
        gettext("Which should keep it up to date, {source} or the connection that does now? Kept as a separate account, its bookings appear twice in totals and reports.")
            .replace("{source}", source),
    ];
    description.extend(refusals.iter().map(|(id, refusal)| refusal_text(&account_name(database, *id), *refusal)));
    Some(ConflictTexts { title, description: description.join("\n\n") })
}

/// Why the account `account` can't switch, as a sentence.
pub fn refusal_text(account: &str, refusal: SwitchRefusal) -> String {
    match refusal {
        // Translators: {account} is an account's name.
        SwitchRefusal::Depot => gettext("“{account}” is a securities account: it keeps its connection."),
        SwitchRefusal::PaymentOpen | SwitchRefusal::OrderInDoubt => gettext(
            "“{account}” can’t switch yet: check the outcome of the payment first; it would lose its link to the bank.",
        ),
        SwitchRefusal::NotLinkedElsewhere => gettext("“{account}” isn’t kept up to date by another connection."),
    }
    .replace("{account}", account)
}

/// How the accounts page names `choice` for a bank account reported by the
/// connection named `source`.
pub fn choice_label(database: &Database, choice: Choice, source: &str) -> String {
    match choice {
        Choice::Undecided => gettext("Choose…"),
        Choice::New => gettext("Add as New Account"),
        Choice::Skip => gettext("Don’t Add"),
        // Translators: {} is the name of an existing account.
        Choice::Existing(id) => gettext("Link to “{}”").replace("{}", &account_name(database, id)),
        // Translators: {connection} is a bank connection's name.
        Choice::Keep(at) => {
            gettext("Keep {connection}").replace("{connection}", &connection_name(database, at.connection))
        }
        // Translators: {account} is an account's name, {source} the
        // connection being set up or refreshed.
        Choice::Switch(at) => gettext("Switch “{account}” to {source}")
            .replace("{account}", &account_name(database, at.account))
            .replace("{source}", source),
        Choice::Separate(_) => gettext("Keep as a Separate Account"),
        Choice::AnotherCard => gettext("This Is Another Card"),
    }
}

/// What the summary says will become of a bank account.
pub fn summary_text(database: &Database, decision: &LinkDecision) -> String {
    match decision {
        LinkDecision::Create { .. } => gettext("Added as a new account"),
        LinkDecision::Skip => gettext("Not added"),
        // Translators: {} is the name of an existing account.
        LinkDecision::Link(id) => gettext("Linked to “{}”").replace("{}", &account_name(database, *id)),
        // Translators: {} is the name of an existing account.
        LinkDecision::Separate { original, .. } => gettext("Added as a separate account; “{}” stays as it is")
            .replace("{}", &account_name(database, database.bank_account_of(*original))),
        LinkDecision::Switch { account, .. } => {
            let from = database.account_link(*account).map(|link| connection_name(database, link.connection_id));
            // Translators: {account} is an account's name, {connection}
            // the bank connection that kept it up to date until now.
            gettext("“{account}” switches from {connection}")
                .replace("{account}", &account_name(database, *account))
                .replace("{connection}", &from.unwrap_or_default())
        }
    }
}

/// The question before switching an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchQuestion {
    pub heading: String,
    pub body: String,
    /// Its source never fetched transactions: the user chooses the first
    /// day the new one adds bookings for, preselected (today).
    pub first_day: Option<Date>,
    pub confirm: String,
}

impl SwitchQuestion {
    /// The question before switching the account `account_id` to the
    /// connection named `source` of `kind`, switching as `start` says;
    /// `None` for an account no connection keeps up to date.
    pub fn of(
        database: &Database,
        account_id: u64,
        source: &str,
        kind: &ConnectionKind,
        start: SwitchStart,
    ) -> Option<Self> {
        let link = database.account_link(account_id)?;
        let account = account_name(database, account_id);
        let old = connection_name(database, link.connection_id);
        // Translators: {account} is an account's name, {source} a bank
        // connection's.
        let heading =
            gettext("Switch “{account}” to {source}?").replace("{account}", &account).replace("{source}", source);
        let bookings = match (start, database.switch_day(account_id, start)) {
            (SwitchStart::Continue, Some(first)) => {
                // Translators: {old} and {source} are bank connections'
                // names, {date} a date.
                gettext("Its bookings until {date} stay as {old} fetched them; {source} adds those from then on and marks any it may have twice.")
                    .replace("{date}", &format_date(first.add_days(-1)))
            }
            (_, first) => {
                let latest = database.latest_booking(account_id);
                let first = format_date(first.unwrap_or_else(crate::dates::today));
                match latest {
                    // Translators: {old} and {source} are bank connections'
                    // names, {date} and {first} dates.
                    Some(latest) => gettext("{old} never fetched a whole range of its transactions. Its bookings so far go until {date}. Choose the first day {source} adds bookings for, {first} at the latest.")
                        .replace("{date}", &format_date(latest)),
                    // Translators: {old} and {source} are bank connections'
                    // names, {first} a date.
                    None => gettext("{old} never fetched its transactions. Choose the first day {source} adds bookings for, {first} at the latest."),
                }
                .replace("{first}", &first)
            }
        }
        .replace("{old}", &old)
        .replace("{source}", source);
        let mut body = vec![bookings];
        let losses = losses(database, account_id, kind);
        if !losses.is_empty() {
            let listed: Vec<String> = losses.iter().map(|loss| format!("• {loss}")).collect();
            body.push(format!("{}\n{}", gettext("It loses:"), listed.join("\n")));
        }
        body.push(gettext("A backup is made first, and the account can switch back at any time."));
        let first_day = match start {
            SwitchStart::From(day) => Some(day),
            SwitchStart::Continue => None,
        };
        Some(Self { heading, body: body.join("\n\n"), first_day, confirm: gettext("_Switch") })
    }

    /// How the switch starts with the day the user `picked` (if asked):
    /// never later than the day preselected, which leaves no day to no
    /// source.
    pub fn start(&self, picked: Option<Date>) -> SwitchStart {
        match self.first_day {
            Some(first) => SwitchStart::From(picked.map_or(first, |picked| picked.min(first))),
            None => SwitchStart::Continue,
        }
    }
}

/// What the account `account_id` loses by switching from the connection
/// that keeps it up to date to one of `kind`: what online banking offers
/// that an account service (a plugin) doesn't, and its statement schedule.
pub fn losses(database: &Database, account_id: u64, kind: &ConnectionKind) -> Vec<String> {
    let Some(link) = database.account_link(account_id) else {
        return Vec::new();
    };
    let from_fints = database.bank_connection(link.connection_id).is_some_and(|c| c.kind.fints().is_some());
    let mut losses = Vec::new();
    if from_fints && kind.fints().is_none() {
        losses.extend([
            gettext("transfers and instant transfers from it"),
            gettext("standing orders and scheduled transfers"),
            gettext("fetching its electronic statements"),
            gettext("its bank’s other services, such as payee verification"),
        ]);
    } else if link.statement_fetch.schedule.is_some() {
        losses.push(gettext("fetching its electronic statements automatically (set it up again)"));
    }
    losses
}

/// What a sync's summary notes about the bookings of an account that has
/// some from another source, one sentence each: what a new source's first
/// sync left out of the days before it (said once per switch), which
/// bookings the sync took for ones from another source and left out, and how
/// many it marked because they may be.
pub fn sync_notes(summary: &kontofux_core::SyncSummary, settings: Settings) -> Vec<String> {
    let (left_out, matched, marked) =
        (summary.switch_left_out, &summary.matched_elsewhere, summary.possible_duplicates);
    let mut notes = Vec::new();
    if let Some(left_out) = left_out {
        if left_out.known > 0 {
            notes.push(
                ngettext(
                    "{n} older booking was left out: the account has it from its earlier connection.",
                    "{n} older bookings were left out: the account has them from its earlier connection.",
                    crate::bank_sync::count(left_out.known),
                )
                .replace("{n}", &left_out.known.to_string()),
            );
        }
        if left_out.other > 0 {
            notes.push(
                // Translators: {date} is a date.
                ngettext(
                    "{n} booking before {date} was left out: the account takes this connection’s bookings from then on.",
                    "{n} bookings before {date} were left out: the account takes this connection’s bookings from then on.",
                    crate::bank_sync::count(left_out.other),
                )
                .replace("{n}", &left_out.other.to_string())
                .replace("{date}", &format_date(left_out.first_day)),
            );
        }
    }
    if matched.count > 0 {
        let named: Vec<String> = matched.first.iter().map(|entry| left_out_entry(entry, settings)).collect();
        let text = match matched.count > named.len() {
            false => ngettext(
                // Translators: {list} names each by day, amount and counterparty.
                "{n} booking was left out as one the account has from another source: {list}",
                "{n} bookings were left out as ones the account has from another source: {list}",
                crate::bank_sync::count(matched.count),
            ),
            true => ngettext(
                // Translators: {list} names the latest three by day, amount
                // and counterparty.
                "{n} booking was left out as one the account has from another source, the latest: {list}",
                "{n} bookings were left out as ones the account has from another source, the latest: {list}",
                crate::bank_sync::count(matched.count),
            ),
        };
        notes.push(text.replace("{n}", &matched.count.to_string()).replace("{list}", &named.join("; ")));
    }
    if marked > 0 {
        notes.push(
            ngettext(
                "{n} booking may already be in the account from another source: it is marked as a possible duplicate.",
                "{n} bookings may already be in the account from another source: they are marked as possible duplicates.",
                crate::bank_sync::count(marked),
            )
            .replace("{n}", &marked.to_string()),
        );
    }
    notes
}

/// The longest name in the list of what was left out, in characters.
const MAX_NAME: usize = 40;

/// "2026-05-12, -7,00 €, REWE": an entry the bank sent that was left out.
fn left_out_entry(entry: &kontofux_core::LeftOutEntry, settings: Settings) -> String {
    let words: Vec<&str> = entry.counterparty.split_whitespace().collect();
    let mut name = words.join(" ");
    if name.chars().count() > MAX_NAME {
        name = name.chars().take(MAX_NAME - 1).chain(['…']).collect();
    }
    let mut parts = vec![format_date(entry.day), crate::report_text::money_text(settings, entry.amount)];
    parts.extend((!name.is_empty()).then_some(name));
    parts.join(", ")
}

fn account_name(database: &Database, id: u64) -> String {
    database.account(id).map(|account| account.name.clone()).unwrap_or_default()
}

fn connection_name(database: &Database, id: u64) -> String {
    database.bank_connection(id).map(|connection| connection.name.clone()).unwrap_or_default()
}

/// What linking did: the Kontofux account per decision (`None` for skipped
/// ones), and the undo of a switch.
#[derive(Debug, PartialEq, Eq)]
pub struct Linked {
    pub accounts: Vec<Option<u64>>,
    /// Set when an account switched: the change can be undone.
    pub undo: Option<UndoToken>,
}

/// A connection the assistant set up, to be stored.
#[derive(Debug)]
pub struct NewConnection {
    pub name: String,
    pub kind: ConnectionKind,
    pub backend: BackendId,
    pub backend_ref: String,
    pub pin: PinStorage,
}

/// Applies the link decisions for the accounts of the stored connection
/// `connection_id`, all or nothing: with a backup before it and undoable if
/// an account switches its source, else as any change. `None` while
/// locked.
pub fn link_accounts(
    app: &App,
    connection_id: u64,
    decisions: &[(BankAccount, LinkDecision)],
) -> Option<Result<Linked, LinkError>> {
    let linked = link_accounts_with(app, decisions, |database| {
        let linked = database.link_bank_accounts(connection_id, decisions)?;
        kontofux_banking_app::reference::preset_all(database, connection_id);
        Ok(linked)
    })?;
    Some(linked.map(|(accounts, undo)| Linked { accounts, undo }))
}

/// Stores the new connection `connection` with its account links, all or
/// nothing; its id, and what linking did. `None` while locked.
pub fn add_connection(
    app: &App,
    connection: NewConnection,
    decisions: &[(BankAccount, LinkDecision)],
) -> Option<Result<(u64, Linked), LinkError>> {
    let NewConnection { name, kind, backend, backend_ref, pin } = connection;
    let added = link_accounts_with(app, decisions, |database| {
        let id = database.add_bank_connection(name, kind, backend, Some(backend_ref));
        if let Some(connection) = database.bank_connection_mut(id) {
            connection.pin = pin;
        }
        let linked = database.link_bank_accounts(id, decisions)?;
        kontofux_banking_app::reference::preset_all(database, id);
        Ok((id, linked))
    })?;
    Some(added.map(|((id, accounts), undo)| (id, Linked { accounts, undo })))
}

/// Runs `change`, which applies `decisions`: with a backup before it and
/// undoable if an account switches its source, else as any change. Nothing
/// is changed if it fails.
fn link_accounts_with<T>(
    app: &App,
    decisions: &[(BankAccount, LinkDecision)],
    change: impl FnOnce(&mut Database) -> Result<T, LinkError>,
) -> Option<Result<(T, Option<UndoToken>), LinkError>> {
    let switches = decisions.iter().any(|(_, decision)| matches!(decision, LinkDecision::Switch { .. }));
    if !switches {
        return app.try_mutate(Change::Ledger, change).map(|result| result.map(|value| (value, None)));
    }
    let changed = app.with_backup(BackupReason::BeforeSourceSwitch, |app| app.mutate_with_undo(Change::Ledger, change));
    changed.map(|result| result.map(|(value, token)| (value, Some(token))))
}

/// The toast after a switch, with its undo.
pub fn switched_text(count: usize) -> String {
    ngettext("Account switched", "{n} accounts switched", crate::bank_sync::count(count))
        .replace("{n}", &count.to_string())
}

#[cfg(test)]
mod tests;
