/* statements_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The Statements tab (the GNOME app's `statements_view` shows it): the
// statements of the sidebar's selection (`Scope`), newest first with a
// heading per year, how each is titled, what the bank has to tell with it,
// and what the tab says without any.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::rc::Rc;

use kontofux_banking_app::statements::{may_have_statements, StatementScope};
use kontofux_core::extras::keys;
use kontofux_core::{Attachment, AttachmentKind, Database, Date, StatementInfo, Timestamp};
use kontofux_platform::time;

use crate::accounts::AccountFilter;
use crate::bank_details::plain_row;
use crate::dates::{format_date, format_long_date, format_timestamp, in_words};
use crate::detail_row::DetailTexts;
use crate::i18n::gettext;
use crate::message::{Question, UserMessage};

/// How a statement is listed: by number, else period, else the day it was
/// made or its period ended, else the name its file came with, else arrival.
pub fn statement_title(info: Option<&StatementInfo>, received: Timestamp) -> String {
    let info = info.cloned().unwrap_or_default();
    match (info.number, info.year, info.period_start, info.period_end) {
        (Some(number), Some(year), ..) => {
            // Translators: an account statement's number and year, e.g. "Statement 5/2026".
            gettext("Statement {number}/{year}")
                .replace("{number}", &number.to_string())
                .replace("{year}", &year.to_string())
        }
        (_, _, Some(start), Some(end)) => {
            // Translators: an account statement's period, e.g. "Statement 01.05.2026 – 31.05.2026".
            gettext("Statement {start} – {end}")
                .replace("{start}", &format_date(start))
                .replace("{end}", &format_date(end))
        }
        _ => {
            let created = info.extras.get(keys::CREATED_ON).or(info.period_end).map(format_date);
            if let (None, Some(name)) = (&created, info.extras.text(keys::FILE_NAME)) {
                return name.to_owned();
            }
            // Translators: a statement without number or period, by when the
            // bank made it or it arrived.
            gettext("Statement of {date}").replace("{date}", &created.unwrap_or_else(|| format_timestamp(received)))
        }
    }
}

/// What the bank has to tell with a statement: about the closing of the
/// account, which starts the time to object to it, and about its terms.
pub fn notes(info: Option<&StatementInfo>) -> Vec<DetailTexts> {
    let Some(extras) = info.map(|info| &info.extras) else { return Vec::new() };
    [
        // Translators: what a bank has to say about the closing of an
        // account, with the time to object ("Informationen zum
        // Rechnungsabschluss").
        plain_row(gettext("Information on the Closing of the Account"), extras.text(keys::CLOSING_INFORMATION)),
        // Translators: what a bank says about its terms and conditions
        // ("Informationen zu Kundenbedingungen").
        plain_row(gettext("Information on the Terms and Conditions"), extras.text(keys::TERMS)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Asks before the statement titled `title` is deleted.
pub fn delete_question(title: &str) -> Question {
    Question {
        message: UserMessage::alert(
            gettext("Delete This Statement?"),
            // Translators: {statement} is a statement's title, e.g.
            // "Statement 5/2026".
            gettext(
                "“{statement}”: your bank may not send it a second time. You can undo this right afterwards; later, only a backup brings it back.",
            )
            .replace("{statement}", title),
        ),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Delete"),
        destructive: true,
    }
}

/// What a toast says once it was deleted.
pub fn deleted_text(title: &str) -> String {
    gettext("“{statement}” deleted").replace("{statement}", title)
}

/// Whether an account's statements can be fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetching {
    /// The account isn't linked to a bank.
    NotLinked,
    /// The bank said that it offers none for the account.
    NotOffered,
    Possible,
}

/// One account of a [`Scope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeAccount {
    pub id: u64,
    /// What its statements' rows name it, unless the scope is that account
    /// alone: its name, among all accounts with its group, as accounts of
    /// different banks often have the same name.
    pub label: Option<Rc<str>>,
    pub fetching: Fetching,
}

/// What the Statements tab shows: the statements of one account, of a
/// group's accounts or of all accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub filter: AccountFilter,
    /// The accounts covered, in the sidebar's order.
    pub accounts: Vec<ScopeAccount>,
}

impl Scope {
    /// The scope of `filter` in `database`; `None` if its group or account
    /// is gone.
    pub fn of(database: &Database, filter: AccountFilter) -> Option<Self> {
        let scoped = |account: &kontofux_core::Account, label: Option<String>| ScopeAccount {
            id: account.id,
            label: label.map(Into::into),
            fetching: match database.account_link(account.id) {
                None => Fetching::NotLinked,
                Some(link) if may_have_statements(link) => Fetching::Possible,
                Some(_) => Fetching::NotOffered,
            },
        };
        let accounts = match filter {
            AccountFilter::All => {
                let groups = database.account_groups.iter();
                groups
                    .flat_map(|group| group.accounts.iter().map(move |account| (account, &group.name)))
                    .map(|(account, group)| scoped(account, Some(account_in_group(&account.name, group))))
                    .collect()
            }
            AccountFilter::Group(id) => {
                let group = database.group(id)?;
                group.accounts.iter().map(|account| scoped(account, Some(account.name.clone()))).collect()
            }
            AccountFilter::Account(id) => vec![scoped(database.account(id)?, None)],
        };
        Some(Scope { filter, accounts })
    }

    /// Whether "Fetch New" is offered: for some account in scope.
    pub fn offers_fetch(&self) -> bool {
        self.accounts.iter().any(|account| account.fetching == Fetching::Possible)
    }

    /// What "Fetch New" fetches.
    pub fn statement_scope(&self) -> StatementScope {
        statement_scope(self.filter)
    }

    /// Why the tab lists no statements, while there are none.
    pub fn empty_description(&self) -> String {
        let single = matches!(self.filter, AccountFilter::Account(_));
        if self.accounts.is_empty() {
            gettext("This group has no accounts yet.")
        } else if self.offers_fetch() {
            gettext("Electronic statements from your bank appear here once they have been fetched.")
        } else if self.accounts.iter().any(|account| account.fetching == Fetching::NotOffered) {
            none_offered_text(self.statement_scope())
        } else if single {
            gettext("Link this account to a bank connection to fetch its electronic statements.")
        } else {
            gettext("Link an account to a bank connection to fetch its electronic statements.")
        }
    }
}

fn account_in_group(account: &str, group: &str) -> String {
    // Translators: an account and, in brackets, its group, e.g.
    // "Girokonto (Sparkasse)".
    let pattern = gettext("{account} ({group})");
    // The group first: an account's name may contain "{group}".
    let (before, after) = pattern.split_once("{account}").unwrap_or(("", ""));
    [&before.replace("{group}", group), account, &after.replace("{group}", group)].concat()
}

/// One line of the tab's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatementItem {
    /// The heading of a year's statements.
    Year(i32),
    Statement(StatementRow),
}

/// A statement as the list shows it. Its texts are made when its row comes
/// into view ([`Self::texts`]): there can be thousands. It holds no key of
/// the document; opening it takes the attachment from the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementRow {
    /// The attachment.
    pub id: u64,
    /// See [`ScopeAccount::label`].
    pub(crate) account: Option<Rc<str>>,
    pub(crate) info: StatementInfo,
    pub(crate) received: Timestamp,
    /// The document's size in bytes.
    pub size: u64,
}

/// What a statement's row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementTexts {
    pub title: String,
    pub subtitle: String,
    /// Not opened yet: marked as "New".
    pub new: bool,
    /// All of it, for screen readers.
    pub accessible: String,
}

impl StatementRow {
    /// The texts of its row; `size` is its size as the desktop writes it,
    /// e.g. "182 kB".
    pub fn texts(&self, size: &str) -> StatementTexts {
        let title = statement_title(Some(&self.info), self.received);
        // Translators: "Received <date> · <file size>".
        let received = gettext("Received {date} · {size}")
            .replace("{date}", &format_long_date(received_on(self.received)))
            .replace("{size}", size);
        let subtitle = match &self.account {
            Some(account) => format!("{account} · {received}"),
            None => received,
        };
        let new = !self.info.viewed;
        let mut accessible = format!("{title}, {subtitle}");
        if new {
            accessible = format!("{accessible}, {}", new_text());
        }
        let accessible = in_words(&accessible).into_owned();
        StatementTexts { title, subtitle, new, accessible }
    }

    /// What the bank has to tell with it, see [`notes`].
    pub fn notes(&self) -> Vec<DetailTexts> {
        notes(Some(&self.info))
    }

    pub fn has_notes(&self) -> bool {
        !self.notes().is_empty()
    }
}

/// The mark of a statement that wasn't opened yet.
pub fn new_text() -> String {
    gettext("New")
}

/// The local day `timestamp` is on.
pub(crate) fn received_on(timestamp: Timestamp) -> Date {
    time::local_time(timestamp)
        .map_or_else(|| Date::from_day_number(timestamp.0.div_euclid(24 * 60 * 60)), |time| time.date)
}

/// The statements of `scope`'s accounts together, newest first, with a
/// heading before each year's: by the year the bank numbers it in, else of
/// its period; within a year by the end of its period, or when it was made
/// or arrived, and by its number.
pub fn statement_items(database: &Database, scope: &Scope) -> Vec<StatementItem> {
    let labels: HashMap<u64, &Option<Rc<str>>> =
        scope.accounts.iter().map(|account| (account.id, &account.label)).collect();
    let mut statements: Vec<(i32, Date, StatementRow)> = database
        .attachments
        .iter()
        .filter(|attachment| attachment.kind == AttachmentKind::BankStatement)
        .filter_map(|attachment| {
            let account = labels.get(&attachment.account_id?)?;
            let Attachment { id, size, created_at: received, .. } = *attachment;
            let info = attachment.statement.clone().unwrap_or_default();
            let about = info.period_end.or(info.period_start).or(info.extras.get(keys::CREATED_ON));
            let day = about.unwrap_or_else(|| received_on(received));
            let year = info.year.unwrap_or_else(|| day.year());
            Some((year, day, StatementRow { id, account: (*account).clone(), info, received, size }))
        })
        .collect();
    statements.sort_by_key(|(year, day, row)| Reverse((*year, *day, row.info.number, row.received, row.id)));
    let mut items = Vec::with_capacity(statements.len() + 16);
    let mut shown = None;
    for (year, _, row) in statements {
        if shown.replace(year) != Some(year) {
            items.push(StatementItem::Year(year));
        }
        items.push(StatementItem::Statement(row));
    }
    items
}

/// Which accounts fetching statements for the sidebar's `filter` covers.
pub fn statement_scope(filter: AccountFilter) -> StatementScope {
    match filter {
        AccountFilter::All => StatementScope::All,
        AccountFilter::Group(id) => StatementScope::Group(id),
        AccountFilter::Account(id) => StatementScope::Account(id),
    }
}

/// What a fetch for `scope` says when the bank offers no statements there.
pub fn none_offered_text(scope: StatementScope) -> String {
    match scope {
        StatementScope::Account(_) => gettext("Your bank offers no electronic statements for this account."),
        StatementScope::All | StatementScope::Group(_) => {
            gettext("No bank offers electronic statements for these accounts.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database with a linked "Giro" and an unlinked "Savings" in "Bank",
    /// and "Cash" in "Wallet".
    fn database() -> (kontofux_core::Database, u64, u64, u64) {
        use kontofux_core::{
            AccountType, BackendId, BankAccount, ConnectionKind, Currency, FinTsPinTan, LinkDecision, Money,
        };
        let mut db = kontofux_core::Database::default();
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        let cash = db.add_account("Wallet", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR));
        let remote =
            BankAccount { backend_ref: Some("10".into()), currency: Some(Currency::EUR), ..Default::default() };
        db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(giro))]).unwrap();
        (db, giro, savings, cash)
    }

    fn ids(scope: &Scope) -> Vec<u64> {
        scope.accounts.iter().map(|account| account.id).collect()
    }

    /// Has the bank say whether it offers statements for `account`.
    fn offer(db: &mut kontofux_core::Database, account: u64, statements: kontofux_core::Availability) {
        let services = kontofux_core::AccountServices { statements, ..kontofux_core::test_support::no_bank_services() };
        db.account_links.iter_mut().find(|link| link.account_id == account).unwrap().services = Some(services);
    }

    #[test]
    fn a_scope_covers_the_accounts_of_the_sidebar_selection() {
        let (db, giro, savings, cash) = database();
        let (bank, wallet) = (db.account_groups[0].id, db.account_groups[1].id);
        for (filter, accounts) in [
            (AccountFilter::All, vec![giro, savings, cash]),
            (AccountFilter::Group(bank), vec![giro, savings]),
            (AccountFilter::Group(wallet), vec![cash]),
            (AccountFilter::Account(cash), vec![cash]),
        ] {
            assert_eq!(ids(&Scope::of(&db, filter).unwrap()), accounts, "{filter:?}");
        }
        assert!(Scope::of(&db, AccountFilter::Account(999)).is_none(), "a deleted account");
        assert!(Scope::of(&db, AccountFilter::Group(999)).is_none(), "a deleted group");
    }

    #[test]
    fn fetching_is_offered_where_the_bank_may_have_statements_for_an_account_in_scope() {
        use kontofux_core::Availability;
        let (mut db, giro, savings, _) = database();
        let wallet = db.account_groups[1].id;
        let offers = |db: &kontofux_core::Database, filter| Scope::of(db, filter).unwrap().offers_fetch();
        assert!(offers(&db, AccountFilter::All), "the bank didn't say: tried");
        assert!(offers(&db, AccountFilter::Account(giro)));
        assert!(!offers(&db, AccountFilter::Account(savings)), "not linked");
        assert!(!offers(&db, AccountFilter::Group(wallet)));
        offer(&mut db, giro, Availability::BankDecides);
        assert!(offers(&db, AccountFilter::Account(giro)), "the bank decides when asked");
        offer(&mut db, giro, Availability::NotOffered);
        assert!(!offers(&db, AccountFilter::Account(giro)) && !offers(&db, AccountFilter::All));
    }

    #[test]
    fn the_empty_tab_tells_why_there_are_no_statements() {
        let (mut db, giro, savings, _) = database();
        let wallet = db.account_groups[1].id;
        let empty = db.add_group("Empty").unwrap();
        let text = |db: &kontofux_core::Database, filter| Scope::of(db, filter).unwrap().empty_description();
        let fetched = "Electronic statements from your bank appear here once they have been fetched.";
        assert_eq!(text(&db, AccountFilter::Account(giro)), fetched);
        assert_eq!(text(&db, AccountFilter::All), fetched);
        assert_eq!(
            text(&db, AccountFilter::Account(savings)),
            "Link this account to a bank connection to fetch its electronic statements."
        );
        assert_eq!(
            text(&db, AccountFilter::Group(wallet)),
            "Link an account to a bank connection to fetch its electronic statements."
        );
        assert_eq!(text(&db, AccountFilter::Group(empty)), "This group has no accounts yet.");
        offer(&mut db, giro, kontofux_core::Availability::NotOffered);
        assert_eq!(
            text(&db, AccountFilter::Account(giro)),
            "Your bank offers no electronic statements for this account."
        );
        assert_eq!(text(&db, AccountFilter::All), "No bank offers electronic statements for these accounts.");
    }

    /// Stores a statement of `account`, received at `received`.
    fn store(db: &mut kontofux_core::Database, account: u64, info: StatementInfo, received: i64) -> u64 {
        use kontofux_core::{BlobId, BlobKey, NewStatement, StoredBlob};
        let n = db.attachments.len() as u8;
        let blob =
            StoredBlob { id: BlobId([n; 16]), key: BlobKey::from_bytes(&[n; 32]), size: 5, content_hash: [n; 32] };
        let (file_name, media_type) = ("a.pdf".to_owned(), "application/pdf".to_owned());
        let new = NewStatement { account_id: account, file_name, media_type, info };
        db.add_statement(new, blob, Timestamp(received)).unwrap()
    }

    fn numbered(year: i32, number: u32) -> StatementInfo {
        StatementInfo { year: Some(year), number: Some(number), ..StatementInfo::default() }
    }

    fn until(year: i32, month: u32, day: u32) -> StatementInfo {
        StatementInfo { period_end: Date::new(year, month, day), ..StatementInfo::default() }
    }

    /// Noon UTC on 2 June 2026.
    const JUNE: i64 = 1_780_401_600;

    #[test]
    fn the_statements_of_all_accounts_are_listed_by_year_newest_first() {
        let (mut db, giro, savings, _) = database();
        let march = store(&mut db, savings, until(2026, 3, 31), JUNE);
        let april = store(&mut db, giro, until(2026, 4, 30), JUNE);
        // Fetched together, so only their numbers tell them apart.
        let second = store(&mut db, giro, numbered(2026, 2), JUNE);
        let tenth = store(&mut db, giro, numbered(2026, 10), JUNE);
        let december = store(&mut db, giro, until(2025, 12, 31), JUNE);
        // Of last year, though it was received in this one.
        let last_year = store(&mut db, savings, numbered(2025, 12), JUNE);
        let undated = store(&mut db, savings, StatementInfo::default(), JUNE + 24 * 60 * 60);

        let listed = |filter| -> Vec<Result<u64, i32>> {
            statement_items(&db, &Scope::of(&db, filter).unwrap())
                .into_iter()
                .map(|item| match item {
                    StatementItem::Year(year) => Err(year),
                    StatementItem::Statement(row) => Ok(row.id),
                })
                .collect()
        };

        let this_year = [Err(2026), Ok(undated), Ok(tenth), Ok(second), Ok(april), Ok(march)];
        assert_eq!(listed(AccountFilter::All), [&this_year[..], &[Err(2025), Ok(last_year), Ok(december)]].concat());
        assert_eq!(
            listed(AccountFilter::Account(savings)),
            [Err(2026), Ok(undated), Ok(march), Err(2025), Ok(last_year)]
        );
        assert_eq!(listed(AccountFilter::Group(db.account_groups[1].id)), []);
    }

    #[test]
    fn other_documents_are_no_statements() {
        let (mut db, giro, ..) = database();
        store(&mut db, giro, numbered(2026, 1), JUNE);
        db.attachments[0].kind = AttachmentKind::Receipt;
        assert_eq!(statement_items(&db, &Scope::of(&db, AccountFilter::All).unwrap()), []);
    }

    /// The texts of the only statement in the scope of `filter`.
    fn texts(db: &kontofux_core::Database, filter: AccountFilter) -> StatementTexts {
        let items = statement_items(db, &Scope::of(db, filter).unwrap());
        let [StatementItem::Year(_), StatementItem::Statement(row)] = &items[..] else { panic!("{items:?}") };
        row.texts("182 kB")
    }

    #[test]
    fn deleting_a_statement_is_asked_with_its_title_and_what_it_means() {
        let question = delete_question("Statement 5/2026");
        assert!(question.destructive);
        assert_eq!(question.message.heading.as_deref(), Some("Delete This Statement?"));
        for part in ["“Statement 5/2026”", "may not send it a second time", "backup"] {
            assert!(question.message.body.contains(part), "{part}");
        }
        assert_eq!(deleted_text("Statement 5/2026"), "“Statement 5/2026” deleted");
    }

    #[test]
    fn a_row_names_its_account_only_among_several() {
        let (mut db, giro, ..) = database();
        let id = store(&mut db, giro, numbered(2026, 5), JUNE);
        let bank = db.account_groups[0].id;
        let received = "Received 2 June 2026 · 182 kB";
        assert_eq!(texts(&db, AccountFilter::Account(giro)).subtitle, received);
        assert_eq!(texts(&db, AccountFilter::Group(bank)).subtitle, format!("Giro · {received}"));
        let all = texts(&db, AccountFilter::All);
        assert_eq!(all.subtitle, format!("Giro (Bank) · {received}"), "two banks may have a Giro each");
        assert_eq!((all.title.as_str(), all.new), ("Statement 5/2026", true));
        assert_eq!(all.accessible, format!("Statement 5/2026, Giro (Bank) · {received}, New"));

        db.mark_statement_viewed(id);

        let opened = texts(&db, AccountFilter::All);
        assert!(!opened.new && !opened.accessible.contains("New"));
    }

    #[test]
    fn names_with_placeholders_are_shown_as_they_are() {
        assert_eq!(account_in_group("{group}", "{account}"), "{group} ({account})");
    }

    #[test]
    fn the_fetch_scope_follows_the_selection() {
        assert_eq!(statement_scope(AccountFilter::All), StatementScope::All);
        assert_eq!(statement_scope(AccountFilter::Group(3)), StatementScope::Group(3));
        assert_eq!(statement_scope(AccountFilter::Account(4)), StatementScope::Account(4));
        assert_eq!(
            none_offered_text(StatementScope::Account(4)),
            "Your bank offers no electronic statements for this account."
        );
        assert_eq!(none_offered_text(StatementScope::All), none_offered_text(StatementScope::Group(3)));
    }

    #[test]
    fn statements_are_titled_by_what_is_known() {
        let numbered = StatementInfo { year: Some(2026), number: Some(5), ..StatementInfo::default() };
        assert_eq!(statement_title(Some(&numbered), Timestamp(0)), "Statement 5/2026");
        let received = statement_title(None, Timestamp(1_780_000_000));
        assert!(received.starts_with("Statement of "), "{received}");
        let mut extras = kontofux_core::BankExtras::builder();
        extras.put(keys::CREATED_ON, kontofux_core::Date::new(2026, 6, 1));
        let created = StatementInfo { extras: extras.build(), ..StatementInfo::default() };
        assert_eq!(statement_title(Some(&created), Timestamp(1_780_000_000)), "Statement of 2026-06-01");
        let named = |date| {
            let mut extras = kontofux_core::BankExtras::builder();
            extras.text(keys::FILE_NAME, "Auszug.pdf").put(keys::CREATED_ON, date);
            let info = StatementInfo { extras: extras.build(), ..StatementInfo::default() };
            statement_title(Some(&info), Timestamp(1_780_000_000))
        };
        assert_eq!(named(None), "Auszug.pdf");
        assert_eq!(statement_title(Some(&until(2026, 5, 31)), Timestamp(0)), "Statement of 2026-05-31");
        assert_eq!(named(kontofux_core::Date::new(2026, 6, 1)), "Statement of 2026-06-01");
    }
}
