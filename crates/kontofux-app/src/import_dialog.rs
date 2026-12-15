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
// exactly one account matches, or "New Account" on a first import — never
// guessed; one new account per account named; and the texts of the
// preview, the statements and the result.

use std::io::Read;

use kontofux_banking::FileFormat;
use kontofux_core::{
    sepa, AccountType, Currency, Database, ImportAccountMatch, ImportSummary, Money, ParsedStatement,
    MAX_IMPORT_FILE_LEN,
};

use crate::dates::format_date;
use crate::i18n::{gettext, ngettext};

/// Where a statement goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Skip,
    Existing(u64),
    /// A new account made from the statement's own details.
    NewAccount,
}

/// Why the user has to choose the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    SeveralMatch,
    NoneMatches,
    NotIdentified,
}

/// The preselected target for a match result, and a hint if the user must
/// decide. Only a unique match is preselected, and a new account for a
/// statement that names its account while there are no accounts at all
/// (a first import).
pub fn initial_choice(found: &ImportAccountMatch, has_accounts: bool) -> (Target, Option<Hint>) {
    match found {
        ImportAccountMatch::Matched(id) => (Target::Existing(*id), None),
        ImportAccountMatch::Ambiguous(_) => (Target::Skip, Some(Hint::SeveralMatch)),
        ImportAccountMatch::NoMatch if !has_accounts => (Target::NewAccount, None),
        ImportAccountMatch::NoMatch => (Target::Skip, Some(Hint::NoneMatches)),
        ImportAccountMatch::NoIdentifier => (Target::Skip, Some(Hint::NotIdentified)),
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
    total.reconciled_payments += summary.reconciled_payments;
    total.payments_executed_despite += summary.payments_executed_despite;
}

/// Imports each statement into its target (`targets[i]` for
/// `statements[i]`). "New Account" creates one account per account the
/// statements name, not one per statement: statements of an account that
/// this import already created go into it.
pub fn apply_import(
    db: &mut Database,
    statements: &[ParsedStatement],
    targets: &[Target],
    today: kontofux_core::Date,
    now: kontofux_core::Timestamp,
) -> ImportSummary {
    let mut created: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut total = ImportSummary::default();
    for (statement, target) in statements.iter().zip(targets) {
        let account_id = match *target {
            Target::Skip => continue,
            Target::Existing(id) if db.account(id).is_some() => id,
            Target::Existing(_) => continue,
            Target::NewAccount => match account_key(statement) {
                Some(key) => *created.entry(key).or_insert_with(|| create_account_from_statement(db, statement)),
                None => create_account_from_statement(db, statement),
            },
        };
        add_summary(&mut total, &db.import_transactions(statement, account_id, today, now));
    }
    total
}

pub fn hint_text(hint: Hint) -> String {
    match hint {
        Hint::SeveralMatch => gettext("Several accounts match this statement. Choose one."),
        Hint::NoneMatches => gettext("No account matches this statement. Choose one or create a new account."),
        Hint::NotIdentified => gettext("The file doesn't name the account. Choose one."),
    }
}

/// The combo row position of `target` (see `combo_items`).
pub fn target_position(target: Target, accounts: &[(u64, String)]) -> u32 {
    match target {
        Target::Skip => 0,
        Target::Existing(id) => accounts.iter().position(|(a, _)| *a == id).map_or(0, |i| i as u32 + 1),
        Target::NewAccount => accounts.len() as u32 + 1,
    }
}

/// The target at combo row position `position`.
pub fn target_at(position: u32, accounts: &[(u64, String)]) -> Target {
    match position as usize {
        0 => Target::Skip,
        i if i <= accounts.len() => Target::Existing(accounts[i - 1].0),
        _ => Target::NewAccount,
    }
}

/// What an import into an existing account would do.
pub fn preview_text(summary: &ImportSummary) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut parts = vec![
        ngettext("{n} new entry", "{n} new entries", count(summary.imported))
            .replace("{n}", &summary.imported.to_string()),
        ngettext("{n} already imported", "{n} already imported", count(summary.skipped_duplicates))
            .replace("{n}", &summary.skipped_duplicates.to_string()),
    ];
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
        "{n} entry skipped (no booking or no date)",
        "{n} entries skipped (no booking or no date)",
        u32::try_from(skipped).unwrap_or(u32::MAX),
    )
    .replace("{n}", &skipped.to_string())
}

/// Whether an import left every transaction as it was.
pub fn changed_nothing(total: &ImportSummary) -> bool {
    total.imported == 0 && total.replaced_pending == 0 && total.completed == 0
}

/// The result of the whole import, for a toast.
pub fn result_text(total: &ImportSummary) -> String {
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
fn statement_description(statement: &ParsedStatement, format: FileFormat) -> String {
    let mut parts = vec![format_name(format).to_owned()];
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

/// Format, statement count, entry count and date range of a group of
/// statements of one account.
pub fn group_description(statements: &[&ParsedStatement], format: FileFormat) -> String {
    let [single] = statements else {
        let mut parts = vec![format_name(format).to_owned()];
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

/// Creates an account from a statement's own details (in the "Imported
/// Accounts" group; the user can move it later).
pub fn create_account_from_statement(db: &mut Database, statement: &ParsedStatement) -> u64 {
    let name = statement
        .account_name
        .clone()
        .or_else(|| statement.iban.clone())
        .or_else(|| statement.account_number.clone())
        .unwrap_or_else(|| gettext("Imported Account"));
    let currency = statement
        .closing_balance
        .map(Money::currency)
        .or_else(|| statement.currency.as_deref().and_then(|c| Currency::new(c.trim()).ok()))
        .or_else(|| statement.transactions.first().map(|t| t.amount.currency()))
        .unwrap_or(Currency::EUR);
    let id = db.add_account(&gettext("Imported Accounts"), name, AccountType::Checking, Money::zero(currency));
    if let Some(account) = db.account_mut(id) {
        account.iban = statement.iban.as_deref().map(sepa::normalize_iban);
        account.bic = statement.bic.clone();
        account.bank_code = statement.bank_code.clone();
        account.account_number = statement.account_number.clone();
    }
    id
}

/// Reads a file of at most [`MAX_IMPORT_FILE_LEN`] bytes.
pub fn read_limited(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    file.take(MAX_IMPORT_FILE_LEN as u64 + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() > MAX_IMPORT_FILE_LEN {
        return Err(gettext("The file is too large."));
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts() -> Vec<(u64, String)> {
        vec![(4, "Giro (Bank)".into()), (9, "Savings (Bank)".into())]
    }

    #[test]
    fn only_a_unique_match_is_preselected() {
        assert_eq!(initial_choice(&ImportAccountMatch::Matched(4), true), (Target::Existing(4), None));
        assert_eq!(
            initial_choice(&ImportAccountMatch::Ambiguous(vec![4, 9]), true),
            (Target::Skip, Some(Hint::SeveralMatch))
        );
        assert_eq!(initial_choice(&ImportAccountMatch::NoMatch, true), (Target::Skip, Some(Hint::NoneMatches)));
        assert_eq!(initial_choice(&ImportAccountMatch::NoIdentifier, true), (Target::Skip, Some(Hint::NotIdentified)));
    }

    #[test]
    fn a_first_import_preselects_a_new_account_for_identified_statements() {
        assert_eq!(initial_choice(&ImportAccountMatch::NoMatch, false), (Target::NewAccount, None));
        assert_eq!(
            initial_choice(&ImportAccountMatch::NoIdentifier, false),
            (Target::Skip, Some(Hint::NotIdentified)),
            "nothing to name the account after"
        );
    }

    fn daily_statement(iban: Option<&str>, day: u32, purpose: &str) -> ParsedStatement {
        ParsedStatement {
            iban: iban.map(Into::into),
            transactions: vec![kontofux_core::Transaction {
                purpose: purpose.into(),
                amount: Money::from_minor(-500, Currency::EUR),
                booking_date: kontofux_core::Date::new(2026, 5, day).unwrap(),
                ..kontofux_core::Transaction::default()
            }],
            ..ParsedStatement::default()
        }
    }

    #[test]
    fn statements_of_one_account_are_grouped() {
        let statements = [
            daily_statement(Some("DE89370400440532013000"), 1, "a"),
            daily_statement(None, 1, "b"),
            daily_statement(Some("DE89 3704 0044 0532 0130 00"), 2, "c"),
            daily_statement(None, 2, "d"),
            daily_statement(Some("DE02120300000000202051"), 2, "e"),
        ];

        assert_eq!(group_statements(&statements), [vec![0, 2], vec![1], vec![3], vec![4]]);
    }

    #[test]
    fn new_account_for_several_statements_of_one_account_creates_one_account() {
        let mut db = Database::default();
        let statements = [
            daily_statement(Some("DE89370400440532013000"), 1, "rent"),
            daily_statement(Some("DE89370400440532013000"), 2, "power"),
        ];
        let today = kontofux_core::Date::new(2026, 11, 16).unwrap();

        let summary = apply_import(
            &mut db,
            &statements,
            &[Target::NewAccount, Target::NewAccount],
            today,
            kontofux_core::Timestamp(0),
        );

        let accounts: Vec<u64> = db.account_groups.iter().flat_map(|g| &g.accounts).map(|a| a.id).collect();
        assert_eq!(accounts.len(), 1);
        assert_eq!(summary.imported, 2);
        assert!(db.transactions.iter().all(|tx| tx.account_id == accounts[0]));
    }

    #[test]
    fn new_account_never_reuses_an_account_the_import_did_not_create() {
        let mut db = Database::default();
        let existing = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        db.account_mut(existing).unwrap().iban = Some("DE89370400440532013000".into());
        let statements = [daily_statement(Some("DE89370400440532013000"), 1, "rent")];
        let today = kontofux_core::Date::new(2026, 11, 16).unwrap();

        apply_import(&mut db, &statements, &[Target::NewAccount], today, kontofux_core::Timestamp(0));

        assert_eq!(db.account_groups.iter().flat_map(|g| &g.accounts).count(), 2, "the user asked for a new one");
        assert!(db.transactions.iter().all(|tx| tx.account_id != existing));
    }

    #[test]
    fn combo_positions_round_trip() {
        let accounts = accounts();
        for target in [Target::Skip, Target::Existing(4), Target::Existing(9), Target::NewAccount] {
            assert_eq!(target_at(target_position(target, &accounts), &accounts), target);
        }
        assert_eq!(target_position(Target::Existing(77), &accounts), 0, "a vanished account is not chosen");
    }

    #[test]
    fn previews_and_results_count_what_happens() {
        let summary = ImportSummary {
            imported: 3,
            skipped_duplicates: 1,
            completed: 0,
            replaced_pending: 0,
            skipped_entries: 0,
            reconciled_payments: 0,
            payments_executed_despite: 0,
            balance_updated: true,
        };
        assert_eq!(preview_text(&summary), "3 new entries · 1 already imported");
        let with_pending = ImportSummary { replaced_pending: 2, ..summary };
        assert!(preview_text(&with_pending).ends_with("2 pending entries replaced"));
        let with_skipped = ImportSummary { skipped_entries: 1, ..summary };
        assert!(preview_text(&with_skipped).ends_with("1 entry skipped (no booking or no date)"));
        let with_payment = ImportSummary { reconciled_payments: 1, ..summary };
        assert!(preview_text(&with_payment).ends_with("1 sent payment recognised"));
        let completing = ImportSummary { imported: 0, skipped_duplicates: 4, completed: 2, ..summary };
        assert_eq!(
            result_text(&completing),
            "Imported: 0 new entries · 4 already imported · 2 completed with more details"
        );
        assert_eq!(result_text(&ImportSummary::default()), "Nothing new to import");
        assert!(result_text(&summary).starts_with("Imported: 3 new entries"));
    }

    #[test]
    fn new_accounts_take_the_statements_details() {
        let mut db = Database::default();
        let statement = ParsedStatement {
            bank_code: Some("12030000".into()),
            account_number: Some("202051".into()),
            currency: Some("CHF".into()),
            ..ParsedStatement::default()
        };
        let id = create_account_from_statement(&mut db, &statement);
        let account = db.account(id).unwrap();
        assert_eq!(account.name, "202051");
        assert_eq!(account.bank_code.as_deref(), Some("12030000"));
        assert_eq!(account.currency().as_str(), "CHF");
        assert_eq!(statement_title(&statement, 0), "12030000 / 202051");
    }
}
