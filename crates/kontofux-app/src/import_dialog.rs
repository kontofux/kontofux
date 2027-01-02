/* import_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What "Import Transactions from File" decides and says (the GNOME app's
// `import_dialog` is the dialog): the file is read with a size limit; the
// statements of one account are grouped (one choice for a file holding a
// statement per day); the account they go to is preselected only when
// exactly one account matches, or a new account where none does — never
// guessed. A new account is prefilled from the file (`FileAccount`,
// `NewAccountDraft`) and created only by the import itself: the accounts,
// their groups and the entries are one change with one backup and one undo
// (`App::import_statements`), recorded for the import history
// (`kontofux_core::ImportBatch`). Possible duplicates of bookings from other
// sources are imported or left out as the user decided
// (`ImportPlan::decisions`, from `DuplicateChoices`); one the user didn't
// decide about is imported and marked. A table file's columns are mapped
// first (`crate::import_table`); its mapping can be saved as a profile
// with the import (`ImportPlan::profile`). Also the texts of the preview,
// the statements, the possible duplicates and the result.

use std::io::Read;

use std::collections::HashMap;

use kontofux_banking::{BankErrorKind, FileContent, FileFormat, ImportedFile, RequestProblem, Response, TableRead};
use kontofux_core::import_profile::ImportProfile;
use kontofux_core::{
    sepa, AccountType, BackupReason, Currency, Database, Date, DuplicateDecision, DuplicateDecisions,
    ImportAccountMatch, ImportPart, ImportRecord, ImportSummary, Money, ParsedStatement, PossibleDuplicate,
    ProfileUsed, Settings, Timestamp, Transaction, TransactionSource, MAX_IMPORT_FILE_LEN,
};

use crate::application::App;
use crate::bank_service::{request_problem_text, BankFailure};
use crate::change::Change;
use crate::dates::{format_date, format_long_date, in_words};
use crate::i18n::{gettext, ngettext};
use crate::undo::UndoToken;

/// What the "Import Into" list offers, in its order: nothing, a new
/// account, then the accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Skip,
    NewAccount,
    Existing(u64),
}

/// Where the statements of one account go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Skip,
    Existing(u64),
    /// A new account, as the user filled it in.
    New(NewAccountDraft),
}

/// A new account for the statements of one account, as the dialog shows it
/// (prefilled, see [`NewAccountDraft::suggested`]) and the user changes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccountDraft {
    pub name: String,
    pub account_type: AccountType,
    /// An existing group's name, or a new one.
    pub group: String,
    /// The account's balance today, where the file has none (`None`: 0).
    pub balance: Option<Money>,
    pub details: FileAccount,
}

/// What the statements of one account say about it, the first that says
/// each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileAccount {
    pub iban: Option<String>,
    pub bic: Option<String>,
    pub bank_code: Option<String>,
    pub account_number: Option<String>,
    pub holder: Option<String>,
    pub currency: Option<Currency>,
    /// One of them has a closing balance (in the account's currency): the
    /// import sets the account's balance from it.
    pub has_balance: bool,
}

fn first_text(statements: &[&ParsedStatement], field: impl Fn(&ParsedStatement) -> &Option<String>) -> Option<String> {
    statements
        .iter()
        .find_map(|statement| field(statement).as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned))
}

impl FileAccount {
    /// The account the statements `members` (of one account) describe.
    pub fn of(members: &[&ParsedStatement]) -> Self {
        let currency = members
            .iter()
            .find_map(|s| s.closing_balance.map(Money::currency))
            .or_else(|| members.iter().find_map(|s| s.currency.as_deref().and_then(|c| Currency::new(c.trim()).ok())))
            .or_else(|| members.iter().find_map(|s| s.transactions.first().map(|t| t.amount.currency())));
        FileAccount {
            iban: first_text(members, |s| &s.iban).map(|iban| sepa::normalize_iban(&iban)),
            bic: first_text(members, |s| &s.bic),
            bank_code: first_text(members, |s| &s.bank_code),
            account_number: first_text(members, |s| &s.account_number),
            holder: first_text(members, |s| &s.account_name),
            has_balance: members.iter().any(|s| s.closing_balance.is_some_and(|b| Some(b.currency()) == currency)),
            currency,
        }
    }

    pub fn currency(&self) -> Currency {
        self.currency.unwrap_or(Currency::EUR)
    }

    /// The German bank code, to look the bank's name up by.
    pub fn bank_code(&self) -> Option<String> {
        self.bank_code
            .as_deref()
            .map(|code| code.split_whitespace().collect::<String>())
            .filter(|code| code.len() == 8 && code.bytes().all(|b| b.is_ascii_digit()))
            .or_else(|| self.iban.as_deref().and_then(sepa::german_bank_code))
    }

    /// What the new account takes over from the file, in one line.
    pub fn summary(&self) -> String {
        let number = self.account_number.as_ref().map(|number| match &self.bank_code {
            // Translators: a bank code and an account number.
            Some(code) => {
                gettext("Bank code {code}, account {number}").replace("{code}", code).replace("{number}", number)
            }
            None => number.clone(),
        });
        let parts = [
            self.iban.as_deref().map(sepa::format_iban),
            self.bic.clone(),
            number.filter(|_| self.iban.is_none()),
            self.holder.clone(),
            // Only what the file says: a currency it names none of is chosen.
            self.currency.map(|currency| currency.as_str().to_owned()),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    /// Whether `account` is at the same bank.
    fn same_bank(&self, account: &kontofux_core::Account) -> bool {
        let code = |iban: Option<&str>, code: Option<&str>| {
            code.map(|c| c.split_whitespace().collect::<String>())
                .filter(|c| !c.is_empty())
                .or_else(|| iban.and_then(sepa::german_bank_code))
        };
        // An account's BIC is free text, and the file's comes from outside:
        // only well-formed ones count, by their bank and place (8 ASCII
        // letters and digits; also never a slice inside a character).
        let bic = |bic: Option<&str>| {
            bic.and_then(|bic| sepa::validate_bic(bic).ok()).map(|mut bic| {
                bic.truncate(8);
                bic
            })
        };
        let ours = code(self.iban.as_deref(), self.bank_code.as_deref());
        let theirs = code(account.iban.as_deref(), account.bank_code.as_deref());
        if ours.is_some() && theirs.is_some() {
            return ours == theirs;
        }
        let ours = bic(self.bic.as_deref());
        ours.is_some() && ours == bic(account.bic.as_deref())
    }
}

impl NewAccountDraft {
    /// The new account the dialog suggests for `details` in `database`,
    /// with the bank's name once known (`bank`). `taken` are the names the
    /// file's other new accounts have: two accounts of one bank get a number
    /// each.
    pub fn suggested(database: &Database, details: FileAccount, bank: Option<&str>, taken: &[String]) -> Self {
        let bank = bank.map(str::trim).filter(|bank| !bank.is_empty());
        let base = bank
            .map(str::to_owned)
            .or_else(|| details.holder.clone())
            .or_else(|| details.iban.as_deref().map(sepa::format_iban))
            .or_else(|| details.account_number.clone())
            .unwrap_or_else(|| gettext("Imported Account"));
        let name = distinct(base, taken);
        NewAccountDraft {
            name,
            account_type: AccountType::Checking,
            group: suggested_group(database, &details, bank),
            balance: None,
            details,
        }
    }

    /// Why it can't be created yet.
    pub fn problem(&self) -> Option<DraftProblem> {
        if self.name.trim().is_empty() {
            Some(DraftProblem::NoName)
        } else if self.group.trim().is_empty() {
            Some(DraftProblem::NoGroup)
        } else {
            None
        }
    }

    /// Creates the account in `database`, at the balance the user gave (as
    /// of `today`), if the file has none.
    fn create(&self, database: &mut Database, today: Date) -> u64 {
        let currency = self.details.currency();
        let balance = self.balance.filter(|balance| balance.currency() == currency && !self.details.has_balance);
        let id = database.add_account(
            self.group.trim(),
            self.name.trim().to_owned(),
            self.account_type,
            balance.unwrap_or(Money::zero(currency)),
        );
        if let Some(account) = database.account_mut(id) {
            let details = &self.details;
            account.iban = details.iban.clone();
            account.bic = details.bic.clone();
            account.bank_code = details.bank_code.clone();
            account.account_number = details.account_number.clone();
            account.owner = details.holder.clone();
            account.balance_date = balance.map(|_| today);
        }
        id
    }
}

/// Why a new account can't be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftProblem {
    NoName,
    NoGroup,
}

/// `name`, or with " 2", " 3", … whichever isn't `taken`.
fn distinct(name: String, taken: &[String]) -> String {
    if !taken.contains(&name) {
        return name;
    }
    (2..).map(|n| format!("{name} {n}")).find(|candidate| !taken.contains(candidate)).unwrap_or(name)
}

/// The group of an account at the same bank, else a group named after the
/// bank, else "Imported Accounts".
fn suggested_group(database: &Database, details: &FileAccount, bank: Option<&str>) -> String {
    let same_bank = database
        .account_groups
        .iter()
        .find(|group| group.accounts.iter().any(|account| details.same_bank(account)))
        .map(|group| group.name.clone());
    same_bank.or_else(|| bank.map(str::to_owned)).unwrap_or_else(|| gettext("Imported Accounts"))
}

/// Why the user has to choose the account, or check the choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hint {
    SeveralMatch,
    NotIdentified,
    /// A new account, though these accounts match.
    AlreadyThere(Vec<u64>),
    /// The account is in another currency than the file's amounts.
    OtherCurrency {
        file: Currency,
        account: Currency,
    },
}

/// [`Hint::OtherCurrency`] if the amounts of `members` (the statements of
/// one group) aren't all in `account`: such bookings would be left out
/// (`Database::import_transactions`). A QIF file names no currency, its
/// amounts are read as euros.
pub fn currency_hint(members: &[&ParsedStatement], account: Currency) -> Option<Hint> {
    let file = members.iter().flat_map(|s| &s.transactions).map(|tx| tx.amount.currency()).find(|c| *c != account)?;
    Some(Hint::OtherCurrency { file, account })
}

/// What the dialog does with the bank helper's answer to reading a file.
// Built once per reading and moved on.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    /// Statements to import.
    Statements(ImportedFile),
    /// A table, whose columns the user checks (`crate::import_table`).
    Table(TableRead),
    /// The format isn't recognised: the user may name it (camt, MT940,
    /// MT942).
    AskFormat,
    /// A QIF file whose dates leave the order of day and month open: the
    /// user chooses it, and the helper reads the file again.
    AskDateOrder,
    /// Nothing to import: this is what to tell the user.
    Failed(String),
}

/// What to do with `read`, the answer to reading a file as `asked` (`None`:
/// as recognised).
pub fn read_outcome(asked: Option<FileFormat>, read: Result<Response, BankFailure>) -> ReadOutcome {
    match read {
        Ok(Response::Imported(FileContent::Statements(file))) if file.accounts.is_empty() => {
            ReadOutcome::Failed(gettext("The file contains no statements."))
        }
        Ok(Response::Imported(FileContent::Statements(file))) => ReadOutcome::Statements(file),
        Ok(Response::Imported(FileContent::Table(table))) if table.rows.is_empty() => {
            ReadOutcome::Failed(gettext("The file contains no statements."))
        }
        Ok(Response::Imported(FileContent::Table(table))) => ReadOutcome::Table(table),
        Ok(_) => ReadOutcome::Failed(gettext("The bank helper did not respond correctly.")),
        Err(BankFailure::Bank(error)) => match (error.problem, error.kind) {
            (Some(RequestProblem::UnknownFormat), _) => ReadOutcome::AskFormat,
            (Some(RequestProblem::AmbiguousDateOrder), _) => ReadOutcome::AskDateOrder,
            (_, BankErrorKind::InvalidRequest) => {
                log::warn!("Could not read a statement file: {error}");
                ReadOutcome::Failed(match asked {
                    Some(format) => {
                        gettext("The file is not a valid {format} statement.").replace("{format}", format_name(format))
                    }
                    None => gettext("The file is not a valid bank statement."),
                })
            }
            (_, BankErrorKind::Unsupported) => {
                log::warn!("Could not read a statement file: {error}");
                ReadOutcome::Failed(gettext("Kontofux can't import this kind of statement file."))
            }
            _ => ReadOutcome::Failed(BankFailure::Bank(error).user_message()),
        },
        Err(failure) => ReadOutcome::Failed(failure.user_message()),
    }
}

/// What the dialog asks about the order of day and month in a QIF file's
/// dates.
pub fn date_order_text() -> String {
    request_problem_text(RequestProblem::AmbiguousDateOrder)
}

/// The orders of day and month offered, with how each reads 03/04/2026: with
/// the month's name, as in numbers the answer may look like the question.
pub fn date_order_choices() -> [(kontofux_banking::DateOrder, String); 2] {
    use kontofux_banking::DateOrder;
    let day = |date: Date| format_long_date(date);
    [
        // Translators: {date} is e.g. "3 April 2026".
        (
            DateOrder::DayMonth,
            gettext("Day First (03/04/2026 is {date})")
                .replace("{date}", &day(Date::new(2026, 4, 3).unwrap_or(Date::MIN))),
        ),
        (
            DateOrder::MonthDay,
            gettext("Month First (03/04/2026 is {date})")
                .replace("{date}", &day(Date::new(2026, 3, 4).unwrap_or(Date::MIN))),
        ),
    ]
}

/// The choice a table file's statement starts with: what its IBAN match
/// `found` says, else the account the profile it was recognised by last
/// went into (`last_account`), if offered. The match itself stays what the
/// IBAN says: a profile's last account is no reason to warn that a new
/// account is "already in Kontofux".
pub fn table_choice(found: &ImportAccountMatch, last_account: Option<u64>, accounts: &[(u64, String)]) -> Choice {
    match (found, last_account) {
        (ImportAccountMatch::NoIdentifier, Some(last)) if accounts.iter().any(|(id, _)| *id == last) => {
            Choice::Existing(last)
        }
        (found, _) => initial_choice(found),
    }
}

/// A reading of a file again in another currency: for which Statements
/// page ([`StatementPages`]), which reading of it, in which currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadToken {
    page: u64,
    reading: u64,
    pub currency: Currency,
}

/// Which currency a file's statements are read in, and the reading again
/// in another one that is under way. A file whose amounts name no currency
/// (QIF, a table without a currency column) follows the account its
/// statements go into: an existing account's currency, or the one chosen
/// for a new account. Only the answer to the latest reading for the page
/// the dialog shows counts: one for an earlier choice, or for a page left
/// meanwhile, is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencyReading {
    page: u64,
    names_currency: bool,
    read_in: Currency,
    readings: u64,
    pending: Option<ReadToken>,
}

/// Numbers the dialog's Statements pages: each page's readings are its
/// own, so a reading for a page that was left (Back, another mapping, another
/// file) is never applied to the one shown.
#[derive(Debug, Default)]
pub struct StatementPages {
    shown: u64,
}

impl StatementPages {
    /// The readings of a new Statements page, whose statements are read in
    /// `read_in`; `names_currency` if the file says its currency.
    pub fn page(&mut self, names_currency: bool, read_in: Currency) -> CurrencyReading {
        self.shown += 1;
        CurrencyReading { page: self.shown, names_currency, read_in, readings: 0, pending: None }
    }
}

impl CurrencyReading {
    /// Whether the user may choose a new account's currency: the file
    /// names none.
    pub fn chooses_currency(&self) -> bool {
        !self.names_currency
    }

    /// The currency the statements are read in (or are being read in).
    pub fn currency(&self) -> Currency {
        self.pending.map_or(self.read_in, |pending| pending.currency)
    }

    /// The statements now go into an account in `target` (`None`: nowhere,
    /// or several places): the reading to start, if they must be read in
    /// another currency. Going back to the currency they are in drops a
    /// reading under way.
    pub fn follow(&mut self, target: Option<Currency>) -> Option<ReadToken> {
        let wanted = target.filter(|_| !self.names_currency)?;
        if wanted == self.currency() {
            return None;
        }
        if wanted == self.read_in {
            self.pending = None;
            return None;
        }
        self.readings += 1;
        let token = ReadToken { page: self.page, reading: self.readings, currency: wanted };
        self.pending = Some(token);
        Some(token)
    }

    /// The reading `token` is done: whether its statements are the ones to
    /// show (else they are dropped).
    pub fn finished(&mut self, token: ReadToken) -> bool {
        if self.pending != Some(token) {
            return false;
        }
        self.pending = None;
        self.read_in = token.currency;
        true
    }

    /// The reading `token` failed: the statements stay as they were.
    pub fn failed(&mut self, token: ReadToken) {
        if self.pending == Some(token) {
            self.pending = None;
        }
    }

    pub fn is_reading(&self) -> bool {
        self.pending.is_some()
    }
}

/// What the preview says while the file is read again in `currency`.
pub fn rereading_text(currency: Currency) -> String {
    // Translators: {currency} is a currency code, e.g. "USD".
    gettext("Reading the file again in {currency}…").replace("{currency}", currency.as_str())
}

/// The currency the statements of the only group go into, by its target:
/// an existing account's, or a new account's as chosen.
pub fn target_currency(database: &Database, target: &Target) -> Option<Currency> {
    match target {
        Target::Skip => None,
        Target::Existing(id) => database.account(*id).map(kontofux_core::Account::currency),
        Target::New(draft) => Some(draft.details.currency()),
    }
}

/// The preselected choice for a match result: a unique match, else a new
/// account where the file names one that isn't there. Where several match
/// or the file names none, the user decides.
pub fn initial_choice(found: &ImportAccountMatch) -> Choice {
    match found {
        ImportAccountMatch::Matched(id) => Choice::Existing(*id),
        ImportAccountMatch::NoMatch => Choice::NewAccount,
        ImportAccountMatch::Ambiguous(_) | ImportAccountMatch::NoIdentifier => Choice::Skip,
    }
}

/// The accounts of `found` the dialog offers (`accounts`, see
/// [`import_accounts`]): a match that isn't offered (a securities account)
/// is none, so that "Create New Account" is preselected rather than
/// nothing.
pub fn offered_match(found: ImportAccountMatch, accounts: &[(u64, String)]) -> ImportAccountMatch {
    let offered = |id: &u64| accounts.iter().any(|(account, _)| account == id);
    let ids = match found {
        ImportAccountMatch::Matched(id) => vec![id],
        ImportAccountMatch::Ambiguous(ids) => ids,
        other => return other,
    };
    let mut ids: Vec<u64> = ids.into_iter().filter(offered).collect();
    match ids.len() {
        0 => ImportAccountMatch::NoMatch,
        1 => ImportAccountMatch::Matched(ids.remove(0)),
        _ => ImportAccountMatch::Ambiguous(ids),
    }
}

/// What the dialog says below the choice `choice` for the match `found`.
pub fn hint(found: &ImportAccountMatch, choice: Choice) -> Option<Hint> {
    match (found, choice) {
        (ImportAccountMatch::Ambiguous(ids), Choice::NewAccount) => Some(Hint::AlreadyThere(ids.clone())),
        (ImportAccountMatch::Matched(id), Choice::NewAccount) => Some(Hint::AlreadyThere(vec![*id])),
        (ImportAccountMatch::Ambiguous(_), Choice::Skip) => Some(Hint::SeveralMatch),
        (ImportAccountMatch::NoIdentifier, Choice::Skip) => Some(Hint::NotIdentified),
        _ => None,
    }
}

/// The account a statement names, comparable between statements: its IBAN,
/// else bank code and account number (leading zeros ignored). `None` if it
/// names none.
fn account_key(statement: &ParsedStatement) -> Option<String> {
    fn non_empty(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }
    if let Some(iban) = non_empty(&statement.iban) {
        return Some(format!("iban:{}", sepa::normalize_iban(iban)));
    }
    match (non_empty(&statement.bank_code), non_empty(&statement.account_number)) {
        (Some(code), Some(number)) => Some(format!("account:{code}/{}", number.trim_start_matches('0'))),
        _ => None,
    }
}

/// The statements of a file grouped by the account they name, in file
/// order (statements naming no account stay alone): a file often holds one
/// statement per day of the same account, which takes one choice.
pub fn group_statements(statements: &[ParsedStatement]) -> Vec<Vec<usize>> {
    let mut groups: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    for (index, statement) in statements.iter().enumerate() {
        let key = account_key(statement);
        match groups.iter_mut().find(|(group_key, _)| key.is_some() && *group_key == key) {
            Some((_, members)) => members.push(index),
            None => groups.push((key, vec![index])),
        }
    }
    groups.into_iter().map(|(_, members)| members).collect()
}

/// Adds `summary` to `total`.
pub fn add_summary(total: &mut ImportSummary, summary: &ImportSummary) {
    total.imported += summary.imported;
    total.skipped_duplicates += summary.skipped_duplicates;
    total.completed += summary.completed;
    total.skipped_entries += summary.skipped_entries;
    total.replaced_pending += summary.replaced_pending;
    total.possible_duplicates += summary.possible_duplicates;
    total.left_out += summary.left_out;
    total.reconciled_payments += summary.reconciled_payments;
    total.payments_executed_despite += summary.payments_executed_despite;
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportResult {
    pub summary: ImportSummary,
    /// The names of the accounts it created.
    pub created: Vec<String>,
    /// The record of the import (`None` if nothing went anywhere).
    pub batch: Option<u64>,
    /// The possible duplicates it found, named by the statements' indices
    /// in [`ImportPlan::statements`].
    pub possible_duplicates: Vec<PossibleDuplicate>,
}

impl ImportResult {
    /// Whether it left everything as it was.
    pub fn changed_nothing(&self) -> bool {
        self.created.is_empty() && changed_nothing(&self.summary)
    }
}

/// What an import does with the user's import profiles: a table file's
/// mapping saved as a new profile or as the recognised one's new settings,
/// or only the account the recognised one's file went into noted. Applied
/// with the import, as part of the same change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileSave {
    New(ImportProfile),
    Update { id: u64, profile: ImportProfile },
    LastAccount(u64),
}

impl ProfileSave {
    /// Saves it, with `account` as the account to preselect next time;
    /// the profile's id, unless it is gone.
    fn apply(&self, db: &mut Database, account: u64) -> Option<u64> {
        match self {
            ProfileSave::New(profile) => {
                let name = distinct_profile_name(db, &profile.name, None);
                Some(db.add_import_profile(ImportProfile { name, ..profile.clone() }, Some(account)))
            }
            // Deleted meanwhile (from the profiles page): saved anew rather
            // than lost.
            ProfileSave::Update { id, profile } if db.import_profile(*id).is_none() => {
                ProfileSave::New(profile.clone()).apply(db, account)
            }
            ProfileSave::Update { id, profile } => {
                let name = distinct_profile_name(db, &profile.name, Some(*id));
                db.update_import_profile(*id, ImportProfile { name, ..profile.clone() }, Some(account)).then_some(*id)
            }
            ProfileSave::LastAccount(id) => {
                let profile = db.import_profile(*id)?.profile.clone();
                db.update_import_profile(*id, profile, Some(account)).then_some(*id)
            }
        }
    }
}

/// `name`, or with " 2", " 3", … whichever no other of the user's profiles
/// (than `own`) has.
pub(crate) fn distinct_profile_name(db: &Database, name: &str, own: Option<u64>) -> String {
    let taken: Vec<String> = db
        .import_profiles()
        .iter()
        .filter(|saved| Some(saved.id) != own)
        .map(|saved| saved.profile.name.clone())
        .collect();
    distinct(name.to_owned(), &taken)
}

/// Imports as `plan` says: the statements of each of its groups into the
/// group's target (a new account is created once for its group, also for
/// statements without entries), as one import of the file
/// (`Database::import_file`), with what it says about the user's import
/// profiles ([`ImportPlan::profile`]).
pub fn apply_import(db: &mut Database, plan: &ImportPlan, today: Date, now: Timestamp) -> ImportResult {
    let mut result = ImportResult::default();
    let mut parts = Vec::new();
    for (members, target) in plan.groups.iter().zip(&plan.targets) {
        let account_id = match target {
            Target::Skip => continue,
            Target::Existing(id) if db.account(*id).is_some() => *id,
            Target::Existing(_) => continue,
            Target::New(draft) => {
                result.created.push(draft.name.trim().to_owned());
                draft.create(db, today)
            }
        };
        for &position in members {
            if let Some(statement) = plan.statements.get(position) {
                parts.push(ImportPart { position, statement, account_id });
            }
        }
    }
    let Some(first) = parts.first() else {
        return result;
    };
    let mut file = plan.file.clone();
    if let Some(saved) = plan.profile.as_ref().and_then(|save| save.apply(db, first.account_id)) {
        file.profile = Some(ProfileUsed::Saved(saved));
    }
    let outcome = db.import_file(&file, &parts, &plan.decisions, today, now);
    for summary in &outcome.summaries {
        add_summary(&mut result.summary, summary);
    }
    result.batch = outcome.batch;
    result.possible_duplicates = outcome.possible_duplicates;
    result
}

/// What importing `statements` (each with its index in the file) into the
/// account `account_id` would do, as previewed on `snapshot`
/// (`Database::account_snapshot`), which it changes.
pub fn preview_import(
    snapshot: &mut Database,
    statements: &[(usize, ParsedStatement)],
    account_id: u64,
    decisions: &DuplicateDecisions,
    today: Date,
    now: Timestamp,
) -> ImportResult {
    let parts: Vec<ImportPart> = statements
        .iter()
        .map(|(position, statement)| ImportPart { position: *position, statement, account_id })
        .collect();
    let outcome = snapshot.import_parts(&parts, decisions, today, now);
    let mut result = ImportResult { possible_duplicates: outcome.possible_duplicates, ..ImportResult::default() };
    for summary in &outcome.summaries {
        add_summary(&mut result.summary, summary);
    }
    result
}

/// The most previews made to reach the pairs the user's choices are about.
const MOST_PREVIEW_PASSES: usize = 4;

/// What importing `statements` (each with its index in the file) into the
/// account `account_id` would do with the user's `choices` about possible
/// duplicates, previewed on copies of `snapshot`, starting from the pairs
/// `known` of the last preview. The decisions name pairs, and leaving an
/// entry out can pair another one anew: the preview is made again until it
/// finds the pairs its decisions were made for (at most
/// `MOST_PREVIEW_PASSES` times). The import then decides about exactly
/// those pairs ([`DuplicateChoices::decisions`] of the result's).
pub fn preview_with_choices(
    snapshot: &Database,
    statements: &[(usize, ParsedStatement)],
    account_id: u64,
    choices: &DuplicateChoices,
    known: &[PossibleDuplicate],
    today: Date,
    now: Timestamp,
) -> ImportResult {
    settle(known, choices, |decisions| {
        let mut copy = snapshot.clone();
        preview_import(&mut copy, statements, account_id, decisions, today, now)
    })
}

/// Previews with `preview` until the pairs found are those the decisions
/// were made for. With today's merge the pairs don't depend on the
/// decisions (they are found before any is applied, and the statements of
/// one file share their source), so two passes settle; the loop doesn't
/// rely on that. One that doesn't settle is the last pass's result, said
/// in the log: the import then decides about the pairs it shows.
fn settle(
    known: &[PossibleDuplicate],
    choices: &DuplicateChoices,
    mut preview: impl FnMut(&DuplicateDecisions) -> ImportResult,
) -> ImportResult {
    let mut known = known.to_vec();
    let mut result = ImportResult::default();
    for _ in 0..MOST_PREVIEW_PASSES {
        result = preview(&choices.decisions(&known));
        if result.possible_duplicates == known {
            return result;
        }
        known.clone_from(&result.possible_duplicates);
    }
    log::warn!("The preview of an import found other possible duplicates on each of {MOST_PREVIEW_PASSES} passes");
    result
}

/// An import, ready to go: the file's statements, grouped by account, and
/// where each group goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    pub statements: Vec<ParsedStatement>,
    pub groups: Vec<Vec<usize>>,
    pub targets: Vec<Target>,
    /// What the import is recorded as.
    pub file: ImportRecord,
    /// The user's decisions about possible duplicates, which name the
    /// statements by their index in `statements`.
    pub decisions: DuplicateDecisions,
    /// What the import does with the user's import profiles.
    pub profile: Option<ProfileSave>,
}

impl ImportPlan {
    /// The import of `statements`, `groups` of them into `targets`, recorded
    /// as `file`, with no decision about possible duplicates made yet.
    pub fn new(
        statements: Vec<ParsedStatement>,
        groups: Vec<Vec<usize>>,
        targets: Vec<Target>,
        file: ImportRecord,
    ) -> Self {
        ImportPlan { statements, groups, targets, file, decisions: DuplicateDecisions::default(), profile: None }
    }

    /// Whether Import can be pressed: something goes somewhere, and every
    /// new account can be created.
    pub fn is_ready(&self) -> bool {
        let new_ok =
            self.targets.iter().all(|target| !matches!(target, Target::New(draft) if draft.problem().is_some()));
        new_ok && self.targets.iter().any(|target| *target != Target::Skip)
    }

    /// [`Self::is_ready`], and no group goes into an account (existing in
    /// `database`, or new) in another currency than its amounts
    /// ([`currency_hint`]): none would be imported.
    pub fn is_ready_in(&self, database: &Database) -> bool {
        let fits = self.groups.iter().zip(&self.targets).all(|(group, target)| match target {
            Target::Existing(id) => database.account(*id).is_some_and(|account| {
                let members: Vec<&ParsedStatement> = group.iter().filter_map(|&i| self.statements.get(i)).collect();
                currency_hint(&members, account.currency()).is_none()
            }),
            // Else every entry would be left out of the new account.
            Target::New(draft) => {
                let members: Vec<&ParsedStatement> = group.iter().filter_map(|&i| self.statements.get(i)).collect();
                currency_hint(&members, draft.details.currency()).is_none()
            }
            Target::Skip => true,
        });
        fits && self.is_ready()
    }
}

/// One side of a possible duplicate, as its row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairSide {
    /// The counterparty, else what the bank calls the booking, else its
    /// purpose.
    pub title: String,
    /// The day, and where it comes from (of the stored booking).
    pub subtitle: String,
    pub amount: String,
    pub negative: bool,
}

/// An entry of the file and the booking of another source it may be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicatePair {
    pub candidate: PossibleDuplicate,
    pub entry: PairSide,
    pub existing: PairSide,
    /// Why the switch starts off, for a pair Kontofux is sure about.
    pub note: Option<String>,
}

fn pair_side(tx: &Transaction, source: Option<String>, settings: Settings) -> PairSide {
    let title = [tx.counterparty.as_str(), tx.booking_text.as_deref().unwrap_or_default(), tx.purpose.as_str()]
        .into_iter()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    PairSide {
        title: crate::purpose_text::purpose_summary(title),
        subtitle: [Some(format_date(tx.booking_date)), source].into_iter().flatten().collect::<Vec<_>>().join(" · "),
        amount: crate::transaction_rows::amount_text(tx.amount, settings),
        negative: tx.amount.is_negative(),
    }
}

/// Where a stored booking came from, as the review of possible duplicates
/// names it.
fn source_text(source: TransactionSource) -> String {
    match source {
        TransactionSource::Manual => gettext("Entered by hand"),
        TransactionSource::BankSync { .. } => gettext("From the bank"),
        // Translators: {format} is a file format, e.g. "CSV" or "camt".
        TransactionSource::FileImport(format) => {
            gettext("From a {format} file").replace("{format}", crate::import_history::import_format_name(format))
        }
    }
}

/// The pairs of `found` (by the positions of `statements` in the file) and
/// the stored bookings of `snapshot` they may be, as rows; a pair whose
/// side is gone (the database changed) is left out.
pub fn duplicate_pairs(
    statements: &[(usize, ParsedStatement)],
    snapshot: &Database,
    found: &[PossibleDuplicate],
    settings: Settings,
) -> Vec<DuplicatePair> {
    found
        .iter()
        .filter_map(|candidate| {
            let (_, statement) = statements.iter().find(|(position, _)| *position == candidate.statement)?;
            let entry = statement.transactions.get(candidate.entry)?;
            let existing = snapshot.transaction(candidate.existing)?;
            Some(DuplicatePair {
                candidate: *candidate,
                entry: pair_side(entry, None, settings),
                existing: pair_side(existing, Some(source_text(existing.provenance.source)), settings),
                note: (candidate.confidence == kontofux_core::DuplicateConfidence::Strong)
                    .then(|| gettext("Very likely the same booking: left out unless you switch it on.")),
            })
        })
        .collect()
}

/// What the user chose about possible duplicates, by pair: switched on,
/// the entry is imported; off, it is left out as the booking the account
/// has. A strong pair starts off, a weak one on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateChoices {
    chosen: HashMap<(usize, usize, u64), DuplicateDecision>,
}

fn pair_key(candidate: &PossibleDuplicate) -> (usize, usize, u64) {
    (candidate.statement, candidate.entry, candidate.existing)
}

impl DuplicateChoices {
    /// Whether `candidate`'s entry is imported.
    pub fn imports(&self, candidate: &PossibleDuplicate) -> bool {
        self.chosen.get(&pair_key(candidate)).copied().unwrap_or(candidate.preselected()) == DuplicateDecision::Import
    }

    pub fn set(&mut self, candidate: &PossibleDuplicate, import: bool) {
        let decision = if import { DuplicateDecision::Import } else { DuplicateDecision::Skip };
        self.chosen.insert(pair_key(candidate), decision);
    }

    /// The decisions for the import of `found`: every pair switched off is
    /// left out, one the user switched on is imported; one left on without
    /// the user's choice is undecided, so the import brings it and marks it
    /// as a possible duplicate, to be checked later.
    pub fn decisions(&self, found: &[PossibleDuplicate]) -> DuplicateDecisions {
        let mut decisions = DuplicateDecisions::default();
        for candidate in found {
            match self.chosen.get(&pair_key(candidate)) {
                Some(decision) => decisions.decide(candidate, *decision),
                None if candidate.preselected() == DuplicateDecision::Skip => {
                    decisions.decide(candidate, DuplicateDecision::Skip);
                }
                None => {}
            }
        }
        decisions
    }
}

/// What the row that opens the review of `found` says: how many there are
/// and how many of them are left out.
pub fn duplicates_text(found: &[PossibleDuplicate], choices: &DuplicateChoices) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let left_out = found.iter().filter(|candidate| !choices.imports(candidate)).count();
    let imported = found.len() - left_out;
    // Translators: possible duplicates of bookings Kontofux has, e.g. "3
    // left out, 1 imported".
    let left_out_text = ngettext("{n} left out", "{n} left out", count(left_out)).replace("{n}", &left_out.to_string());
    let imported_text = ngettext("{n} imported", "{n} imported", count(imported)).replace("{n}", &imported.to_string());
    gettext("{left_out}, {imported}").replace("{left_out}", &left_out_text).replace("{imported}", &imported_text)
}

/// What the review of possible duplicates explains above the pairs.
pub fn duplicates_explanation() -> String {
    gettext(
        "The account has bookings from another source that look like these entries of the file. Switched off, an entry is left out as the same booking; switched on, it is imported. Those Kontofux is sure about start switched off. An entry imported without your choice is marked as a possible duplicate, to check later.",
    )
}

/// The accessible description of a pair's switch.
pub fn pair_description(pair: &DuplicatePair) -> String {
    // Translators: describes an entry of an imported file and the stored
    // booking it may be, for screen readers.
    let text =
        gettext("{entry}, {entry_amount}, {entry_day}. Looks like: {existing}, {existing_amount}, {existing_day}.")
            .replace("{entry}", &pair.entry.title)
            .replace("{entry_amount}", &pair.entry.amount)
            .replace("{entry_day}", &pair.entry.subtitle)
            .replace("{existing}", &pair.existing.title)
            .replace("{existing_amount}", &pair.existing.amount)
            .replace("{existing_day}", &pair.existing.subtitle);
    in_words(&text).into_owned()
}

impl App {
    /// Imports as `plan` says, on the local day `today`, as one change: the
    /// new accounts, their groups and the entries, with a backup before it.
    /// The undo of the change, unless nothing changed. `None` while locked.
    pub fn import_statements(&self, plan: &ImportPlan, today: Date) -> Option<(ImportResult, Option<UndoToken>)> {
        let imported = self.with_backup(BackupReason::BeforeImport, |app| {
            app.mutate_with_undo(Change::Ledger, |db| {
                Ok::<_, std::convert::Infallible>(apply_import(db, plan, today, Timestamp::now()))
            })
        });
        let Some(Ok((result, token))) = imported else { return None };
        if result.changed_nothing() {
            // Nothing worth undoing (only the record of the import, which
            // says so): don't keep the copy for it.
            self.forget_undo(token);
            return Some((result, None));
        }
        Some((result, Some(token)))
    }
}

/// What the dialog says about `hint`; `accounts` names the accounts.
pub fn hint_text(hint: &Hint, accounts: &[(u64, String)]) -> String {
    match hint {
        Hint::SeveralMatch => gettext("Several accounts match this statement. Choose one."),
        Hint::NotIdentified => gettext("The file doesn't name the account. Choose one."),
        Hint::AlreadyThere(ids) => {
            let names: Vec<&str> = ids
                .iter()
                .filter_map(|id| accounts.iter().find(|(a, _)| a == id))
                .map(|(_, name)| name.as_str())
                .collect();
            // Translators: {accounts} are one or more account names.
            gettext("This account is in Kontofux already: {accounts}.").replace("{accounts}", &names.join(", "))
        }
        // Translators: {file} and {account} are currency codes, e.g. "EUR".
        Hint::OtherCurrency { file, account } => {
            gettext("The file's amounts are in {file}, but this account's are in {account}. Choose another account.")
                .replace("{file}", file.as_str())
                .replace("{account}", account.as_str())
        }
    }
}

/// Why a new account can't be created, as the dialog says it.
pub fn draft_problem_text(problem: DraftProblem) -> String {
    match problem {
        DraftProblem::NoName => gettext("Please enter a name."),
        DraftProblem::NoGroup => gettext("Please enter a group name."),
    }
}

/// The "Import Into" list's position of `choice` (see [`Choice`]).
pub fn choice_position(choice: Choice, accounts: &[(u64, String)]) -> u32 {
    match choice {
        Choice::Skip => 0,
        Choice::NewAccount => 1,
        Choice::Existing(id) => accounts.iter().position(|(a, _)| *a == id).map_or(0, |i| i as u32 + 2),
    }
}

/// The choice at position `position` of the "Import Into" list.
pub fn choice_at(position: u32, accounts: &[(u64, String)]) -> Choice {
    match position as usize {
        0 => Choice::Skip,
        1 => Choice::NewAccount,
        i => accounts.get(i - 2).map_or(Choice::Skip, |(id, _)| Choice::Existing(*id)),
    }
}

/// The accounts the "Import Into" list offers, `(id, "Name (Group)")`:
/// every account that holds transactions (no securities account).
pub fn import_accounts(database: &Database) -> Vec<(u64, String)> {
    database
        .account_groups
        .iter()
        .flat_map(|group| group.accounts.iter().map(move |account| (account, group)))
        .filter(|(account, _)| account.account_type != AccountType::Depot)
        .map(|(account, group)| (account.id, format!("{} ({})", account.name, group.name)))
        .collect()
}

/// What an import into an existing account would do.
pub fn preview_text(summary: &ImportSummary) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let new = summary.certainly_new();
    let mut parts = vec![ngettext("{n} new entry", "{n} new entries", count(new)).replace("{n}", &new.to_string())];
    let possible = summary.possible_duplicates.saturating_sub(summary.left_out);
    if possible > 0 {
        // Translators: entries that may be bookings Kontofux has from
        // another source (a bank synchronization, another file).
        parts.push(
            ngettext("{n} possible duplicate", "{n} possible duplicates", count(possible))
                .replace("{n}", &possible.to_string()),
        );
    }
    if summary.left_out > 0 {
        parts.push(
            ngettext("{n} duplicate left out", "{n} duplicates left out", count(summary.left_out))
                .replace("{n}", &summary.left_out.to_string()),
        );
    }
    if summary.skipped_duplicates > 0 {
        parts.push(
            ngettext("{n} already imported", "{n} already imported", count(summary.skipped_duplicates))
                .replace("{n}", &summary.skipped_duplicates.to_string()),
        );
    }
    if summary.completed > 0 {
        parts.push(completed_text(summary.completed));
    }
    if summary.replaced_pending > 0 {
        parts.push(
            ngettext("{n} pending entry replaced", "{n} pending entries replaced", count(summary.replaced_pending))
                .replace("{n}", &summary.replaced_pending.to_string()),
        );
    }
    if summary.skipped_entries > 0 {
        parts.push(skipped_text(summary.skipped_entries));
    }
    if summary.reconciled_payments > 0 {
        parts.push(
            ngettext("{n} sent payment recognised", "{n} sent payments recognised", count(summary.reconciled_payments))
                .replace("{n}", &summary.reconciled_payments.to_string()),
        );
    }
    parts.join(" · ")
}

/// How many stored transactions learned something the bank says about
/// them.
pub(crate) fn completed_text(completed: usize) -> String {
    // Translators: {n} transactions that were there already.
    ngettext(
        "{n} completed with more details",
        "{n} completed with more details",
        u32::try_from(completed).unwrap_or(u32::MAX),
    )
    .replace("{n}", &completed.to_string())
}

/// How many entries of a file were not importable.
fn skipped_text(skipped: usize) -> String {
    ngettext(
        "{n} entry left out (unreadable, or in another currency)",
        "{n} entries left out (unreadable, or in another currency)",
        u32::try_from(skipped).unwrap_or(u32::MAX),
    )
    .replace("{n}", &skipped.to_string())
}

/// Whether an import left every transaction as it was.
fn changed_nothing(total: &ImportSummary) -> bool {
    total.imported == 0 && total.replaced_pending == 0 && total.completed == 0
}

/// The result of the whole import, for a toast: the accounts created, and
/// what came into them and the others.
pub fn result_text(result: &ImportResult) -> String {
    let created = match &result.created[..] {
        [] => return summary_text(&result.summary),
        // Translators: {name} is the name of an account the import created.
        [name] => gettext("Created “{name}”").replace("{name}", name),
        several => {
            let n = u32::try_from(several.len()).unwrap_or(u32::MAX);
            ngettext("Created {n} account", "Created {n} accounts", n).replace("{n}", &several.len().to_string())
        }
    };
    // Translators: e.g. "Created “Sparkasse” · 124 new entries".
    gettext("{created} · {summary}").replace("{created}", &created).replace("{summary}", &preview_text(&result.summary))
}

fn summary_text(total: &ImportSummary) -> String {
    if changed_nothing(total) {
        let nothing = gettext("Nothing new to import");
        return match total.skipped_entries {
            0 => nothing,
            skipped => format!("{nothing} · {}", skipped_text(skipped)),
        };
    }
    // Translators: e.g. "Imported: 12 new entries · 3 already imported".
    gettext("Imported: {summary}").replace("{summary}", &preview_text(total))
}

pub fn format_name(format: FileFormat) -> &'static str {
    match format {
        FileFormat::Camt => "camt",
        FileFormat::Mt940 => "MT940",
        FileFormat::Mt942 => "MT942",
        FileFormat::Ofx => "OFX",
        FileFormat::Qif => "QIF",
    }
}

/// A statement's title: its account holder, IBAN, account number, or
/// ordinal.
pub fn statement_title(statement: &ParsedStatement, index: usize) -> String {
    statement
        .account_name
        .clone()
        .or_else(|| statement.iban.clone())
        .or_else(|| {
            statement.account_number.as_ref().map(|number| match &statement.bank_code {
                Some(code) => format!("{code} / {number}"),
                None => number.clone(),
            })
        })
        .unwrap_or_else(|| gettext("Statement {n}").replace("{n}", &(index + 1).to_string()))
}

/// Format, entry count and date range of a statement.
fn statement_description(statement: &ParsedStatement, format: &str) -> String {
    let mut parts = vec![format.to_owned()];
    if statement.account_name.is_some() {
        if let Some(iban) = &statement.iban {
            parts.push(iban.clone());
        }
    }
    let count = statement.transactions.len();
    parts.push(
        ngettext("{n} entry", "{n} entries", u32::try_from(count).unwrap_or(u32::MAX))
            .replace("{n}", &count.to_string()),
    );
    let first = statement.transactions.iter().map(|t| t.booking_date).min();
    let last = statement.transactions.iter().map(|t| t.booking_date).max();
    if let (Some(first), Some(last)) = (first, last) {
        // Translators: a range of dates, e.g. "01.05.2026 – 31.05.2026".
        parts.push(
            gettext("{first} – {last}").replace("{first}", &format_date(first)).replace("{last}", &format_date(last)),
        );
    }
    parts.join(" · ")
}

/// Format (as [`format_name`] or [`crate::import_history::import_format_name`]
/// names it), statement count, entry count and date range of a group of
/// statements of one account.
pub fn group_description(statements: &[&ParsedStatement], format: &str) -> String {
    let [single] = statements else {
        let mut parts = vec![format.to_owned()];
        if let Some(first) = statements.first() {
            if first.account_name.is_some() {
                if let Some(iban) = &first.iban {
                    parts.push(iban.clone());
                }
            }
        }
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        parts.push(
            ngettext("{n} statement", "{n} statements", count(statements.len()))
                .replace("{n}", &statements.len().to_string()),
        );
        let entries: usize = statements.iter().map(|s| s.transactions.len()).sum();
        parts.push(ngettext("{n} entry", "{n} entries", count(entries)).replace("{n}", &entries.to_string()));
        let dates = || statements.iter().flat_map(|s| s.transactions.iter().map(|t| t.booking_date));
        if let (Some(first), Some(last)) = (dates().min(), dates().max()) {
            parts.push(
                gettext("{first} – {last}")
                    .replace("{first}", &format_date(first))
                    .replace("{last}", &format_date(last)),
            );
        }
        return parts.join(" · ");
    };
    statement_description(single, format)
}

/// Reads a file of at most [`MAX_IMPORT_FILE_LEN`] bytes.
pub fn read_limited(path: &std::path::Path) -> Result<Vec<u8>, String> {
    read_at_most(path, MAX_IMPORT_FILE_LEN)
}

/// Reads a file of at most `limit` bytes (never more into memory).
pub fn read_at_most(path: &std::path::Path, limit: usize) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() > limit {
        return Err(gettext("The file is too large."));
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBAN: &str = "DE89370400440532013000";
    const TODAY: Date = Date::new(2026, 11, 16).unwrap();

    fn plan(statements: Vec<ParsedStatement>, groups: Vec<Vec<usize>>, targets: Vec<Target>) -> ImportPlan {
        let file = ImportRecord {
            file_name: "statement.xml".into(),
            format: kontofux_core::ImportFormat::Camt,
            profile: None,
        };
        ImportPlan::new(statements, groups, targets, file)
    }

    fn apply(
        db: &mut Database,
        statements: &[ParsedStatement],
        groups: &[Vec<usize>],
        targets: &[Target],
    ) -> ImportResult {
        apply_import(db, &plan(statements.to_vec(), groups.to_vec(), targets.to_vec()), TODAY, Timestamp(0))
    }

    fn accounts() -> Vec<(u64, String)> {
        vec![(4, "Giro (Bank)".into()), (9, "Savings (Bank)".into())]
    }

    #[test]
    fn a_unique_match_or_else_a_new_account_is_preselected() {
        assert_eq!(initial_choice(&ImportAccountMatch::Matched(4)), Choice::Existing(4));
        assert_eq!(initial_choice(&ImportAccountMatch::NoMatch), Choice::NewAccount, "one click on Import");
        assert_eq!(initial_choice(&ImportAccountMatch::Ambiguous(vec![4, 9])), Choice::Skip);
        assert_eq!(initial_choice(&ImportAccountMatch::NoIdentifier), Choice::Skip);
    }

    /// A securities account isn't offered: matching one is no match.
    #[test]
    fn only_offered_accounts_count_as_a_match() {
        use ImportAccountMatch::{Ambiguous, Matched, NoIdentifier, NoMatch};
        let offered = |found| offered_match(found, &accounts());
        assert_eq!(offered(Matched(4)), Matched(4));
        assert_eq!(offered(Matched(7)), NoMatch);
        assert_eq!(initial_choice(&offered(Matched(7))), Choice::NewAccount);
        assert_eq!(offered(Ambiguous(vec![4, 7])), Matched(4));
        assert_eq!(offered(Ambiguous(vec![4, 7, 9])), Ambiguous(vec![4, 9]));
        assert_eq!(offered(Ambiguous(vec![7, 8])), NoMatch);
        assert_eq!(offered(NoIdentifier), NoIdentifier);
    }

    #[test]
    fn the_dialog_says_why_to_choose_and_that_a_new_account_may_be_one_too_many() {
        let several = ImportAccountMatch::Ambiguous(vec![4, 9]);
        let text = |found, choice| hint(found, choice).map(|hint| hint_text(&hint, &accounts()));
        assert_eq!(text(&several, Choice::Skip).as_deref(), Some("Several accounts match this statement. Choose one."));
        assert_eq!(text(&several, Choice::Existing(4)), None);
        assert_eq!(
            text(&several, Choice::NewAccount).as_deref(),
            Some("This account is in Kontofux already: Giro (Bank), Savings (Bank).")
        );
        let one = ImportAccountMatch::Matched(9);
        assert_eq!(
            text(&one, Choice::NewAccount).as_deref(),
            Some("This account is in Kontofux already: Savings (Bank).")
        );
        assert_eq!(text(&ImportAccountMatch::NoMatch, Choice::NewAccount), None);
        assert!(text(&ImportAccountMatch::NoIdentifier, Choice::Skip).is_some());
    }

    #[test]
    fn new_account_is_the_second_choice() {
        let accounts = accounts();
        for choice in [Choice::Skip, Choice::NewAccount, Choice::Existing(4), Choice::Existing(9)] {
            assert_eq!(choice_at(choice_position(choice, &accounts), &accounts), choice);
        }
        assert_eq!(choice_position(Choice::NewAccount, &accounts), 1);
        assert_eq!(choice_position(Choice::Existing(77), &accounts), 0, "a vanished account is not chosen");
        assert_eq!(choice_at(9, &accounts), Choice::Skip);
    }

    #[test]
    fn securities_accounts_take_no_transactions() {
        let mut db = Database::default();
        let zero = Money::zero(Currency::EUR);
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, zero);
        db.add_account("Bank", "Depot".into(), AccountType::Depot, zero);
        assert_eq!(import_accounts(&db), [(giro, "Giro (Bank)".to_owned())]);
    }

    fn statement(iban: Option<&str>, day: u32, purpose: &str) -> ParsedStatement {
        ParsedStatement {
            iban: iban.map(Into::into),
            transactions: vec![kontofux_core::Transaction {
                purpose: purpose.into(),
                amount: Money::from_minor(-500, Currency::EUR),
                booking_date: Date::new(2026, 5, day).unwrap(),
                ..kontofux_core::Transaction::default()
            }],
            ..ParsedStatement::default()
        }
    }

    #[test]
    fn a_file_in_another_currency_than_the_account_is_refused() {
        let euros = statement(None, 1, "QIF, read as euros");
        let usd = Currency::new("USD").unwrap();
        assert_eq!(currency_hint(&[&euros], Currency::EUR), None);
        let hint = currency_hint(&[&euros], usd);
        assert_eq!(hint, Some(Hint::OtherCurrency { file: Currency::EUR, account: usd }));
        let text = hint_text(&hint.unwrap(), &accounts());
        assert!(text.contains("EUR") && text.contains("USD"), "{text}");

        let mut database = Database::default();
        let euro_account =
            database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let dollar_account = database.add_account("Bank", "Dollars".into(), AccountType::Checking, Money::zero(usd));
        let plan = |target| plan(vec![euros.clone()], vec![vec![0]], vec![target]);
        assert!(plan(Target::Existing(euro_account)).is_ready_in(&database));
        assert!(!plan(Target::Existing(dollar_account)).is_ready_in(&database));
        assert!(plan(Target::Existing(dollar_account)).is_ready(), "only the database tells");
    }

    fn read_failed(error: kontofux_banking::BankError) -> ReadOutcome {
        read_outcome(None, Err(BankFailure::Bank(error)))
    }

    #[test]
    fn what_the_helper_read_decides_the_next_step() {
        use kontofux_banking::{BankError, Dialect, EncodingSource, TableRead};
        use kontofux_core::import_profile::{Delimiter, TextEncoding};

        let file = ImportedFile { format: FileFormat::Qif, accounts: vec![] };
        let empty = read_outcome(None, Ok(Response::Imported(FileContent::Statements(file))));
        assert_eq!(empty, ReadOutcome::Failed(gettext("The file contains no statements.")));

        // A table goes to its columns; one without rows has nothing.
        let empty = TableRead {
            encoding: TextEncoding::Utf8,
            encoding_source: EncodingSource::ValidUtf8,
            dialect: Dialect { delimiter: Delimiter::Semicolon, quoted: true },
            delimiter_requested: false,
            candidates: vec![],
            rows: vec![],
        };
        let table =
            TableRead { rows: vec![kontofux_banking::TableRow::from_cells(["Datum", "Betrag"])], ..empty.clone() };
        let read = |table: TableRead| read_outcome(None, Ok(Response::Imported(FileContent::Table(table))));
        assert_eq!(read(table.clone()), ReadOutcome::Table(table));
        assert_eq!(read(empty), ReadOutcome::Failed(gettext("The file contains no statements.")));
        let unknown = BankError::invalid_request(RequestProblem::UnknownFormat, "unknown");
        assert_eq!(read_failed(unknown), ReadOutcome::AskFormat);

        // The order of a QIF file's dates is asked.
        let ambiguous = BankError::invalid_request(RequestProblem::AmbiguousDateOrder, "dates");
        assert_eq!(read_failed(ambiguous), ReadOutcome::AskDateOrder);
        let [(day_first, day_text), (month_first, _)] = date_order_choices();
        assert_eq!(
            (day_first, month_first),
            (kontofux_banking::DateOrder::DayMonth, kontofux_banking::DateOrder::MonthDay)
        );
        assert_eq!(day_text, "Day First (03/04/2026 is 3 April 2026)");

        let invalid = BankError::new(BankErrorKind::InvalidRequest, "broken");
        assert_eq!(
            read_outcome(Some(FileFormat::Mt940), Err(BankFailure::Bank(invalid.clone()))),
            ReadOutcome::Failed(gettext("The file is not a valid {format} statement.").replace("{format}", "MT940"))
        );
        assert_eq!(read_failed(invalid), ReadOutcome::Failed(gettext("The file is not a valid bank statement.")));
        let unsupported = BankError::unsupported("spreadsheets");
        assert_eq!(
            read_failed(unsupported),
            ReadOutcome::Failed(gettext("Kontofux can't import this kind of statement file."))
        );
        assert_eq!(
            read_outcome(
                None,
                Ok(Response::Capabilities(kontofux_banking::Capabilities {
                    backend: kontofux_core::BackendId::new("x").unwrap(),
                    backend_name: String::new(),
                    components: vec![],
                    protocols: vec![],
                    verification_of_payee: false,
                    operations: kontofux_banking::SupportedOperations::default(),
                    tan_kinds: kontofux_banking::SupportedTanKinds::default(),
                }))
            ),
            ReadOutcome::Failed(gettext("The bank helper did not respond correctly."))
        );
    }

    #[test]
    fn a_table_goes_where_its_profile_s_last_file_went_unless_its_iban_says() {
        use ImportAccountMatch::{Matched, NoIdentifier, NoMatch};
        assert_eq!(table_choice(&NoIdentifier, Some(9), &accounts()), Choice::Existing(9));
        assert_eq!(table_choice(&NoIdentifier, Some(77), &accounts()), Choice::Skip, "not offered");
        assert_eq!(table_choice(&NoMatch, Some(9), &accounts()), Choice::NewAccount, "the IBAN says another");
        assert_eq!(table_choice(&Matched(4), Some(9), &accounts()), Choice::Existing(4));
        // Choosing a new account then is no reason to say it is there.
        assert_eq!(hint(&NoIdentifier, Choice::NewAccount), None);
    }

    /// Only the answer to the latest reading for the page shown counts:
    /// one for an earlier choice, or for a page left meanwhile, is dropped
    /// (review of slice 5, 1; re-check 1: Back, another mapping of the same
    /// file, Continue made a page whose readings had the same numbers).
    #[test]
    fn only_the_latest_reading_again_counts() {
        let usd = Currency::new("USD").unwrap();
        let chf = Currency::new("CHF").unwrap();
        let mut pages = StatementPages::default();
        let mut reading = pages.page(false, Currency::EUR);
        assert!(reading.chooses_currency());
        let to_usd = reading.follow(Some(usd)).expect("read again");
        assert!(reading.is_reading());
        assert_eq!(reading.follow(Some(usd)), None, "already under way");
        let to_chf = reading.follow(Some(chf)).expect("another account");
        assert!(!reading.finished(to_usd), "the earlier choice's answer");
        assert!(reading.finished(to_chf));
        assert_eq!((reading.currency(), reading.is_reading()), (chf, false));

        // The same file mapped again: a page of its own, with the same
        // choices; the earlier page's reading is refused.
        let mut earlier = pages.page(false, Currency::EUR);
        let stale = earlier.follow(Some(usd)).unwrap();
        let mut next = pages.page(false, Currency::EUR);
        let current = next.follow(Some(usd)).unwrap();
        assert!(!next.finished(stale), "of the page left");
        assert!(next.finished(current));
        // Back to the currency the statements are in: nothing to read.
        let back = next.follow(Some(chf)).unwrap();
        assert_eq!(next.follow(Some(usd)), None);
        assert!(!next.is_reading() && !next.finished(back));
        let failed = next.follow(Some(chf)).unwrap();
        next.failed(failed);
        assert_eq!(next.currency(), usd);
        // A file that names its currency is never read again.
        assert_eq!(pages.page(true, Currency::EUR).follow(Some(usd)), None);
    }

    /// A file without a currency follows its target: an existing account's
    /// currency, preselected too (review 3), or the one chosen for a new
    /// account; a new account whose currency the amounts aren't in keeps
    /// Import off (review 2).
    #[test]
    fn a_new_account_takes_the_currency_chosen_for_it() {
        let usd = Currency::new("USD").unwrap();
        let mut database = Database::default();
        let dollars = database.add_account("Bank", "Dollars".into(), AccountType::Checking, Money::zero(usd));
        let euros = statement(None, 1, "QIF, read as euros");
        let mut reading = StatementPages::default().page(false, Currency::EUR);
        let preselected = Target::Existing(dollars);
        assert_eq!(reading.follow(target_currency(&database, &preselected)).map(|t| t.currency), Some(usd));

        let mut draft = NewAccountDraft::suggested(&database, FileAccount::of(&[&euros]), None, &[]);
        draft.details.currency = Some(usd);
        let in_dollars = plan(vec![euros.clone()], vec![vec![0]], vec![Target::New(draft.clone())]);
        assert!(!in_dollars.is_ready_in(&database), "every entry would be left out");
        assert_eq!(target_currency(&database, &Target::New(draft.clone())), Some(usd));
        draft.details.currency = Some(Currency::EUR);
        assert!(plan(vec![euros], vec![vec![0]], vec![Target::New(draft)]).is_ready_in(&database));
        assert_eq!(target_currency(&database, &Target::Skip), None);
    }

    /// The preview is made again until its pairs are those its decisions
    /// name: a strong pair the first pass finds is left out in the result
    /// (review 7).
    #[test]
    fn the_preview_settles_on_the_pairs_its_decisions_name() {
        let mut db = Database::default();
        let zero = Money::zero(Currency::EUR);
        let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, zero);
        let booked = Transaction {
            counterparty: "Stadtwerke".into(),
            amount: Money::from_minor(-500, Currency::EUR),
            booking_date: Date::new(2026, 5, 1).unwrap(),
            provenance: kontofux_core::TransactionProvenance {
                source: TransactionSource::BankSync { connection_id: 1 },
                ..Default::default()
            },
            ..Transaction::default()
        };
        db.add_transaction(account, booked).unwrap();
        let mut entry = statement(None, 1, "Abschlag");
        entry.transactions[0].counterparty = "STADTWERKE".into();
        entry.transactions[0].provenance.source = TransactionSource::FileImport(kontofux_core::ImportFormat::Csv);
        let statements = [(0, entry)];
        let snapshot = db.account_snapshot(account).unwrap();
        let choices = DuplicateChoices::default();

        let result = preview_with_choices(&snapshot, &statements, account, &choices, &[], TODAY, Timestamp(0));

        let [pair] = result.possible_duplicates[..] else { panic!("{:?}", result.possible_duplicates) };
        assert_eq!(pair.confidence, kontofux_core::DuplicateConfidence::Strong, "{pair:?}");
        assert_eq!((result.summary.left_out, result.summary.imported), (1, 0), "as the switch starts");
        let mut on = DuplicateChoices::default();
        on.set(&pair, true);
        let imported = preview_with_choices(&snapshot, &statements, account, &on, &[pair], TODAY, Timestamp(0));
        assert_eq!((imported.summary.left_out, imported.summary.imported), (0, 1));
    }

    /// The loop previews again until the pairs are those its decisions name:
    /// a preview whose pairs follow the decisions settles on the third pass,
    /// one that never settles stops after the last (re-check 5).
    #[test]
    fn previews_are_made_again_until_their_pairs_settle() {
        use kontofux_core::DuplicateConfidence::Strong;
        let pair = |entry| PossibleDuplicate { statement: 0, entry, existing: 100 + entry as u64, confidence: Strong };
        let result =
            |pairs: Vec<PossibleDuplicate>| ImportResult { possible_duplicates: pairs, ..ImportResult::default() };
        let choices = DuplicateChoices::default();
        // Leaving out entry 0 pairs entry 1 anew.
        let mut passes = Vec::new();
        let settled = settle(&[], &choices, |decisions| {
            let skipped = |entry| decisions.decision(&pair(entry)) == Some(DuplicateDecision::Skip);
            let found = if skipped(0) { vec![pair(0), pair(1)] } else { vec![pair(0)] };
            passes.push(found.len());
            result(found)
        });
        assert_eq!(passes, [1, 2, 2], "the third pass finds the second pass's pairs");
        assert_eq!(settled.possible_duplicates, [pair(0), pair(1)]);

        let mut count = 0;
        let unsettled = settle(&[], &choices, |_| {
            count += 1;
            result(vec![pair(count)])
        });
        assert_eq!((count, unsettled.possible_duplicates.as_slice()), (MOST_PREVIEW_PASSES, &[pair(4)][..]));
    }

    /// A profile deleted while the dialog was open is saved anew, not lost.
    #[test]
    fn updating_a_deleted_profile_saves_it_anew() {
        let mut db = Database::default();
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let profile = ImportProfile {
            name: "My Bank".into(),
            header: vec!["Datum".into(), "Betrag".into()],
            preamble_labels: vec![],
            encoding: None,
            delimiter: None,
            date_format: kontofux_core::import_profile::DateFormat::YearMonthDay(
                kontofux_core::import_profile::DateSeparator::Dash,
            ),
            number_format: kontofux_core::import_profile::NumberFormat::DecimalComma,
            sign: kontofux_core::import_profile::SignRule::Signed,
            columns: vec![
                kontofux_core::import_profile::ColumnRole::BookingDate,
                kontofux_core::import_profile::ColumnRole::Amount,
            ],
            status_values: vec![],
            metadata: vec![],
        };
        let saved = ProfileSave::Update { id: 42, profile }.apply(&mut db, giro);
        let kept = db.import_profiles().first().expect("saved anew");
        assert_eq!((saved, kept.last_account), (Some(kept.id), Some(giro)));
        assert_eq!(ProfileSave::LastAccount(99).apply(&mut db, giro), None);
    }

    #[test]
    fn possible_duplicates_are_left_out_or_imported_as_the_switches_say() {
        use kontofux_core::DuplicateConfidence::{Strong, Weak};
        let pair =
            |entry, confidence| PossibleDuplicate { statement: 0, entry, existing: 100 + entry as u64, confidence };
        let found = [pair(0, Strong), pair(1, Weak), pair(2, Weak), pair(3, Strong)];
        let mut choices = DuplicateChoices::default();
        assert_eq!(duplicates_text(&found, &choices), "2 left out, 2 imported");
        choices.set(&found[2], true);
        choices.set(&found[3], true);
        choices.set(&found[1], false);

        let decisions = choices.decisions(&found);
        assert_eq!(decisions.decision(&found[0]), Some(DuplicateDecision::Skip), "preselected");
        assert_eq!(decisions.decision(&found[1]), Some(DuplicateDecision::Skip));
        assert_eq!(decisions.decision(&found[2]), Some(DuplicateDecision::Import));
        assert_eq!(decisions.decision(&found[3]), Some(DuplicateDecision::Import));
        let untouched = DuplicateChoices::default().decisions(&found);
        assert_eq!(untouched.decision(&found[1]), None, "imported and marked");
        assert!(!choices.imports(&found[0]) && choices.imports(&found[3]));
        assert_eq!(duplicates_text(&found, &choices), "2 left out, 2 imported");
    }

    #[test]
    fn a_pair_shows_both_sides_and_where_the_stored_one_comes_from() {
        let mut db = Database::default();
        let zero = Money::zero(Currency::EUR);
        let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, zero);
        let synced = Transaction {
            counterparty: "REWE Markt".into(),
            amount: Money::from_minor(-5_410, Currency::EUR),
            booking_date: Date::new(2026, 5, 2).unwrap(),
            provenance: kontofux_core::TransactionProvenance {
                source: TransactionSource::BankSync { connection_id: 1 },
                ..Default::default()
            },
            ..Transaction::default()
        };
        let existing = db.add_transaction(account, synced).unwrap();
        let entry = statement(None, 1, "REWE SAGT DANKE");
        let found = [PossibleDuplicate {
            statement: 3,
            entry: 0,
            existing,
            confidence: kontofux_core::DuplicateConfidence::Weak,
        }];
        let gone = PossibleDuplicate { existing: 999, ..found[0] };
        let pairs = duplicate_pairs(&[(3, entry)], &db, &[found[0], gone], Settings::default());
        assert_eq!(pairs.len(), 1, "a stored booking that is gone");
        let pair = &pairs[0];
        assert_eq!(pair.entry.title, "REWE SAGT DANKE");
        assert_eq!(pair.existing.title, "REWE Markt");
        assert!(pair.existing.subtitle.ends_with("From the bank"), "{}", pair.existing.subtitle);
        assert!(pair.entry.negative && pair.existing.negative);
        assert!(pair_description(pair).contains("Looks like: REWE Markt"));
    }

    /// A table's mapping saved with the import names the account it went
    /// into, and the record names the profile; an undo of the import would
    /// take both back.
    #[test]
    fn a_profile_saved_with_the_import_remembers_its_account() {
        let mut db = Database::default();
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let profile = ImportProfile {
            name: "My Bank".into(),
            header: vec!["Datum".into(), "Betrag".into()],
            preamble_labels: vec![],
            encoding: None,
            delimiter: None,
            date_format: kontofux_core::import_profile::DateFormat::YearMonthDay(
                kontofux_core::import_profile::DateSeparator::Dash,
            ),
            number_format: kontofux_core::import_profile::NumberFormat::DecimalComma,
            sign: kontofux_core::import_profile::SignRule::Signed,
            columns: vec![
                kontofux_core::import_profile::ColumnRole::BookingDate,
                kontofux_core::import_profile::ColumnRole::Amount,
            ],
            status_values: vec![],
            metadata: vec![],
        };
        db.add_import_profile(ImportProfile { name: "My Bank".into(), ..profile.clone() }, None);
        let mut plan = plan(vec![statement(None, 1, "rent")], vec![vec![0]], vec![Target::Existing(giro)]);
        plan.profile = Some(ProfileSave::New(profile));

        let result = apply_import(&mut db, &plan, TODAY, Timestamp(0));

        let saved = db.import_profiles().last().unwrap();
        assert_eq!((saved.profile.name.as_str(), saved.last_account), ("My Bank 2", Some(giro)), "a name of its own");
        let record = db.import_batch(result.batch.unwrap()).unwrap();
        assert_eq!(record.profile, Some(ProfileUsed::Saved(saved.id)));

        let id = saved.id;
        plan.profile = Some(ProfileSave::LastAccount(id));
        plan.targets = vec![Target::Skip];
        apply_import(&mut db, &plan, TODAY, Timestamp(0));
        assert_eq!(db.import_profile(id).unwrap().last_account, Some(giro), "nothing imported: nothing noted");
    }

    #[test]
    fn statements_of_one_account_are_grouped() {
        let statements = [
            statement(Some(IBAN), 1, "a"),
            statement(None, 1, "b"),
            statement(Some("DE89 3704 0044 0532 0130 00"), 2, "c"),
            statement(None, 2, "d"),
            statement(Some("DE02120300000000202051"), 2, "e"),
        ];

        assert_eq!(group_statements(&statements), [vec![0, 2], vec![1], vec![3], vec![4]]);
    }

    /// What a file of an MT940 statement says about its account.
    fn mt940() -> ParsedStatement {
        ParsedStatement {
            bank_code: Some("37040044".into()),
            account_number: Some("0532013000".into()),
            bic: Some("COBADEFFXXX".into()),
            account_name: Some("Max Mustermann".into()),
            currency: Some("EUR".into()),
            ..statement(None, 1, "rent")
        }
    }

    fn details(statement: &ParsedStatement) -> FileAccount {
        FileAccount::of(&[statement])
    }

    #[test]
    fn a_new_account_is_named_by_its_bank_else_by_what_the_file_says() {
        let db = Database::default();
        let name =
            |statement: &ParsedStatement, bank| NewAccountDraft::suggested(&db, details(statement), bank, &[]).name;
        assert_eq!(name(&mt940(), Some("Commerzbank Köln")), "Commerzbank Köln");
        assert_eq!(name(&mt940(), Some("  ")), "Max Mustermann", "a blank name from the directory");
        assert_eq!(name(&statement(Some(IBAN), 1, "x"), None), "DE89 3704 0044 0532 0130 00");
        let number_only = ParsedStatement { account_number: Some("202051".into()), ..ParsedStatement::default() };
        assert_eq!(name(&number_only, None), "202051");
        assert_eq!(name(&ParsedStatement::default(), None), "Imported Account");
        let taken = ["Commerzbank Köln".to_owned(), "Commerzbank Köln 2".to_owned()];
        let third = NewAccountDraft::suggested(&db, details(&mt940()), Some("Commerzbank Köln"), &taken);
        assert_eq!(third.name, "Commerzbank Köln 3", "two accounts of one bank in one file");
    }

    #[test]
    fn a_new_account_joins_the_group_of_an_account_at_its_bank() {
        let mut db = Database::default();
        let zero = Money::zero(Currency::EUR);
        let other = db.add_account("Other Bank", "Giro".into(), AccountType::Checking, zero);
        db.account_mut(other).unwrap().iban = Some("DE02120300000000202051".into());
        let group = |db: &Database, bank| NewAccountDraft::suggested(db, details(&mt940()), bank, &[]).group;
        assert_eq!(group(&db, None), "Imported Accounts");
        assert_eq!(group(&db, Some("Commerzbank")), "Commerzbank", "a new group with the bank's name");

        let same = db.add_account("Commerzbank Accounts", "Savings".into(), AccountType::Savings, zero);
        db.account_mut(same).unwrap().iban = Some("DE62370400440532013001".into());
        assert_eq!(group(&db, Some("Commerzbank")), "Commerzbank Accounts", "by the bank code in the IBAN");
        db.account_mut(same).unwrap().iban = None;
        db.account_mut(same).unwrap().bic = Some("COBADEFF".into());
        assert_eq!(group(&db, None), "Commerzbank Accounts", "by the BIC without its branch");
    }

    /// An account's BIC is free text, a file's comes from outside: one
    /// with a character of two bytes across byte 8 once crashed the dialog.
    #[test]
    fn a_bic_that_is_no_bic_matches_nothing_and_breaks_nothing() {
        let mut db = Database::default();
        let zero = Money::zero(Currency::EUR);
        let typed = db.add_account("Typed", "Savings".into(), AccountType::Savings, zero);
        db.account_mut(typed).unwrap().bic = Some("Société Générale".into());
        let foreign = ParsedStatement { bank_code: None, bic: Some("SOCIéTéGéNéRALE".into()), ..mt940() };

        assert_eq!(NewAccountDraft::suggested(&db, details(&foreign), None, &[]).group, "Imported Accounts");
        assert_eq!(NewAccountDraft::suggested(&db, details(&mt940()), None, &[]).group, "Imported Accounts");
    }

    #[test]
    fn a_new_account_takes_over_what_the_file_says_about_it() {
        let statement = ParsedStatement {
            closing_balance: Some(Money::from_minor(12_345, Currency::new("CHF").unwrap())),
            currency: Some("EUR".into()),
            ..mt940()
        };
        let file = details(&statement);
        assert_eq!(file.currency, Some(Currency::new("CHF").unwrap()), "the closing balance's");
        assert!(file.has_balance);
        assert_eq!(file.bank_code().as_deref(), Some("37040044"));
        assert_eq!(file.summary(), "COBADEFFXXX · Bank code 37040044, account 0532013000 · Max Mustermann · CHF");
        let iban = details(&statement_with_iban());
        assert_eq!(iban.bank_code().as_deref(), Some("37040044"), "from a German IBAN");
        assert_eq!(iban.summary(), "DE89 3704 0044 0532 0130 00 · EUR");

        let mut db = Database::default();
        let draft = NewAccountDraft {
            name: " Giro ".into(),
            group: " Bank ".into(),
            ..NewAccountDraft::suggested(&db, file, None, &[])
        };
        let result = apply(&mut db, &[statement], &[vec![0]], &[Target::New(draft)]);

        assert_eq!(result.created, ["Giro"]);
        let account = db.account_groups.iter().find(|g| g.name == "Bank").unwrap().accounts[0].clone();
        assert_eq!(account.name, "Giro");
        assert_eq!(account.owner.as_deref(), Some("Max Mustermann"), "the holder is kept as such");
        assert_eq!(
            (account.bank_code.as_deref(), account.account_number.as_deref()),
            (Some("37040044"), Some("0532013000"))
        );
        assert_eq!(account.bic.as_deref(), Some("COBADEFFXXX"));
        assert_eq!(account.balance, Money::from_minor(12_345, Currency::new("CHF").unwrap()), "set by the import");
    }

    fn statement_with_iban() -> ParsedStatement {
        statement(Some("de89 3704 0044 0532 0130 00"), 1, "x")
    }

    #[test]
    fn without_a_balance_in_the_file_the_one_the_user_gives_is_today_s() {
        let mut db = Database::default();
        let file = details(&statement_with_iban());
        assert!(!file.has_balance);
        let balance = Money::from_minor(250_000, Currency::EUR);
        let draft = NewAccountDraft { balance: Some(balance), ..NewAccountDraft::suggested(&db, file, None, &[]) };

        apply(&mut db, &[statement_with_iban()], &[vec![0]], &[Target::New(draft)]);

        let account = db.account_groups[0].accounts[0].clone();
        assert_eq!((account.balance, account.balance_date), (balance, Some(TODAY)), "its bookings are part of it");
        assert_eq!(account.iban.as_deref(), Some(IBAN));
    }

    #[test]
    fn several_statements_of_one_account_make_one_account() {
        let mut db = Database::default();
        let statements = [statement(Some(IBAN), 1, "rent"), statement(Some(IBAN), 2, "power")];
        let groups = group_statements(&statements);
        let draft = NewAccountDraft::suggested(&db, details(&statements[0]), None, &[]);

        let result = apply(&mut db, &statements, &groups, &[Target::New(draft)]);

        let accounts: Vec<u64> = db.account_groups.iter().flat_map(|g| &g.accounts).map(|a| a.id).collect();
        assert_eq!((accounts.len(), result.summary.imported), (1, 2));
        assert!(db.transactions.iter().all(|tx| tx.account_id == accounts[0]));
        assert_eq!(result_text(&result), "Created “DE89 3704 0044 0532 0130 00” · 2 new entries");
    }

    #[test]
    fn two_new_accounts_may_name_the_same_new_group() {
        let mut db = Database::default();
        let statements = [statement(Some(IBAN), 1, "rent"), statement(Some("DE62370400440532013001"), 1, "save")];
        let groups = group_statements(&statements);
        let draft = |name: &str| {
            Target::New(NewAccountDraft {
                name: name.into(),
                ..NewAccountDraft::suggested(&db, details(&statements[0]), Some("Commerzbank"), &[])
            })
        };
        let targets = [draft("Giro"), draft("Savings")];

        let result = apply(&mut db, &statements, &groups, &targets);

        assert_eq!(db.account_groups.len(), 1);
        assert_eq!(db.account_groups[0].name, "Commerzbank");
        assert_eq!(result_text(&result), "Created 2 accounts · 2 new entries");
    }

    #[test]
    fn a_new_account_for_a_statement_without_entries_is_a_change() {
        let mut db = Database::default();
        let empty = ParsedStatement { iban: Some(IBAN.into()), ..ParsedStatement::default() };
        let draft = NewAccountDraft::suggested(&db, details(&empty), None, &[]);

        let result = apply(&mut db, &[empty], &[vec![0]], &[Target::New(draft)]);

        assert!(!result.changed_nothing(), "to be undone like any other");
        assert_eq!(result_text(&result), "Created “DE89 3704 0044 0532 0130 00” · 0 new entries");
    }

    #[test]
    fn a_new_account_is_made_even_if_the_same_one_exists() {
        let mut db = Database::default();
        let existing = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        db.account_mut(existing).unwrap().iban = Some(IBAN.into());
        let statements = [statement(Some(IBAN), 1, "rent")];
        let draft = NewAccountDraft::suggested(&db, details(&statements[0]), None, &[]);

        apply(&mut db, &statements, &[vec![0]], &[Target::New(draft)]);

        assert_eq!(db.account_groups.iter().flat_map(|g| &g.accounts).count(), 2, "the user asked for a new one");
        assert!(db.transactions.iter().all(|tx| tx.account_id != existing));
    }

    #[test]
    fn import_waits_for_a_name_and_a_group_and_for_something_to_import() {
        let db = Database::default();
        let draft = NewAccountDraft::suggested(&db, FileAccount::default(), None, &[]);
        let plan = |targets| plan(vec![], vec![], targets);
        assert!(plan(vec![Target::New(draft.clone())]).is_ready());
        assert!(!plan(vec![Target::Skip]).is_ready());
        let unnamed = NewAccountDraft { name: "  ".into(), ..draft.clone() };
        assert_eq!(unnamed.problem(), Some(DraftProblem::NoName));
        assert!(!plan(vec![Target::Existing(1), Target::New(unnamed)]).is_ready());
        let no_group = NewAccountDraft { group: String::new(), ..draft };
        assert_eq!(no_group.problem(), Some(DraftProblem::NoGroup));
    }

    #[test]
    fn previews_and_results_count_what_happens() {
        let summary = ImportSummary {
            imported: 3,
            skipped_duplicates: 1,
            completed: 0,
            possible_duplicates: 0,
            left_out: 0,
            replaced_pending: 0,
            skipped_entries: 0,
            reconciled_payments: 0,
            payments_executed_despite: 0,
            balance_updated: true,
        };
        assert_eq!(preview_text(&summary), "3 new entries · 1 already imported");
        // Possible duplicates aren't counted as new; those left out aren't
        // imported at all.
        let possible = ImportSummary { possible_duplicates: 2, ..summary };
        assert_eq!(preview_text(&possible), "1 new entry · 2 possible duplicates · 1 already imported");
        let decided = ImportSummary { imported: 2, possible_duplicates: 2, left_out: 1, ..summary };
        assert_eq!(
            preview_text(&decided),
            "1 new entry · 1 possible duplicate · 1 duplicate left out · 1 already imported"
        );
        assert_eq!(preview_text(&ImportSummary { skipped_duplicates: 0, ..summary }), "3 new entries");
        let with_pending = ImportSummary { replaced_pending: 2, ..summary };
        assert!(preview_text(&with_pending).ends_with("2 pending entries replaced"));
        let with_skipped = ImportSummary { skipped_entries: 1, ..summary };
        assert!(preview_text(&with_skipped).ends_with("1 entry left out (unreadable, or in another currency)"));
        let with_payment = ImportSummary { reconciled_payments: 1, ..summary };
        assert!(preview_text(&with_payment).ends_with("1 sent payment recognised"));
        let result = |summary| ImportResult { summary, ..ImportResult::default() };
        let completing = ImportSummary { imported: 0, skipped_duplicates: 4, completed: 2, ..summary };
        assert_eq!(
            result_text(&result(completing)),
            "Imported: 0 new entries · 4 already imported · 2 completed with more details"
        );
        assert_eq!(result_text(&result(ImportSummary::default())), "Nothing new to import");
        assert!(result_text(&result(summary)).starts_with("Imported: 3 new entries"));
        assert_eq!(statement_title(&mt940(), 0), "Max Mustermann");
        let unnamed = ParsedStatement { account_name: None, ..mt940() };
        assert_eq!(statement_title(&unnamed, 0), "37040044 / 0532013000");
    }
}
