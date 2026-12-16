/* statements_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the "Statements" dialog covers and says (the GNOME app's
// `statements_view` is the dialog): the accounts of the sidebar's
// selection (`Scope`), how a statement is titled, what the bank has to
// tell with it, and what became of a statement the database was asked to
// record (one of a deleted account is not kept, so the bank offers it
// again).

use kontofux_banking_app::statements::StatementScope;
use kontofux_core::extras::keys;
use kontofux_core::{AttachmentError, StatementInfo, Timestamp};

use crate::accounts::AccountFilter;
use crate::bank_details::plain_row;
use crate::dates::{format_date, format_timestamp};
use crate::detail_row::DetailTexts;
use crate::i18n::gettext;

/// How a statement is listed: by number, else period, else arrival.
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
            let created = info.extras.get(keys::CREATED_ON).map(format_date);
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

/// One account a statements dialog covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeAccount {
    pub id: u64,
    pub name: String,
    /// The account's group in the sidebar, where the dialog covers all
    /// groups: accounts of different banks often have the same name.
    pub group: Option<String>,
    /// Linked to a bank: its statements can be fetched.
    pub linked: bool,
}

/// What a statements dialog shows: the statements of one account, of a
/// group's accounts or of all accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub filter: AccountFilter,
    pub title: String,
    /// The accounts covered, in the sidebar's order.
    pub accounts: Vec<ScopeAccount>,
}

impl Scope {
    /// The scope of `filter` in `database`; `None` if its group or account
    /// is gone.
    pub fn of(database: &kontofux_core::Database, filter: AccountFilter) -> Option<Self> {
        let scoped = |account: &kontofux_core::Account, group: Option<&str>| ScopeAccount {
            id: account.id,
            name: account.name.clone(),
            group: group.map(str::to_owned),
            linked: database.account_link(account.id).is_some(),
        };
        let groups = &database.account_groups;
        let (name, accounts) = match filter {
            AccountFilter::All => {
                let accounts = groups.iter().flat_map(|group| group.accounts.iter().map(move |a| (a, &group.name)));
                (None, accounts.map(|(account, group)| scoped(account, Some(group))).collect())
            }
            AccountFilter::Group(id) => {
                let group = groups.iter().find(|group| group.id == id)?;
                (Some(group.name.as_str()), group.accounts.iter().map(|account| scoped(account, None)).collect())
            }
            AccountFilter::Account(id) => {
                let found = database.account(id)?;
                (Some(found.name.as_str()), vec![scoped(found, None)])
            }
        };
        let title = match name {
            // Translators: dialog title, e.g. "Statements – Girokonto" (an account's or a group's name).
            Some(name) => gettext("Statements – {account}").replace("{account}", name),
            None => gettext("Statements"),
        };
        Some(Scope { filter, title, accounts })
    }

    /// One account: its statements are listed without a heading, and an
    /// empty list speaks of "this account".
    fn is_single_account(&self) -> bool {
        matches!(self.filter, AccountFilter::Account(_))
    }

    /// Whether "Fetch New" is offered: some account in scope is linked.
    pub fn offers_fetch(&self) -> bool {
        self.accounts.iter().any(|account| account.linked)
    }

    /// What "Fetch New" fetches.
    pub fn statement_scope(&self) -> StatementScope {
        statement_scope(self.filter)
    }

    /// What the dialog says while there are no statements.
    pub fn empty_description(&self) -> String {
        if self.offers_fetch() {
            gettext("Electronic statements from your bank appear here once they have been fetched.")
        } else if self.is_single_account() {
            gettext("Link this account to a bank connection to fetch its electronic statements.")
        } else {
            gettext("Link an account to a bank connection to fetch its electronic statements.")
        }
    }

    /// The heading of an account's statements, and the line below it: its
    /// name and, among all accounts, its group; nothing if the dialog is
    /// about that account alone.
    pub fn heading<'a>(&self, account: &'a ScopeAccount) -> (&'a str, &'a str) {
        if self.is_single_account() {
            ("", "")
        } else {
            (&account.name, account.group.as_deref().unwrap_or_default())
        }
    }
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

/// What became of a statement the database was asked to record.
#[derive(Debug, PartialEq, Eq)]
pub enum Recorded {
    Stored,
    /// The same document is stored already.
    AlreadyStored,
    /// Its account was deleted meanwhile, or the database locked: not
    /// kept, so the bank must offer it again.
    NotKept,
}

pub fn recorded(added: Option<Result<u64, AttachmentError>>) -> Recorded {
    match added {
        Some(Ok(_)) => Recorded::Stored,
        Some(Err(AttachmentError::Duplicate(_))) => Recorded::AlreadyStored,
        Some(Err(AttachmentError::UnknownAccount(_))) | None => Recorded::NotKept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a statement of an account deleted while the fetch ran
    /// counted as neither stored nor failed, so the bank was told it had
    /// arrived.
    #[test]
    fn a_statement_of_a_deleted_account_is_not_kept() {
        assert_eq!(recorded(Some(Err(AttachmentError::UnknownAccount(3)))), Recorded::NotKept);
        assert_eq!(recorded(None), Recorded::NotKept);
        assert_eq!(recorded(Some(Err(AttachmentError::Duplicate(1)))), Recorded::AlreadyStored);
        assert_eq!(recorded(Some(Ok(1))), Recorded::Stored);
    }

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

    #[test]
    fn a_scope_covers_the_accounts_of_the_sidebar_selection() {
        let (db, giro, savings, cash) = database();
        let (bank, wallet) = (db.account_groups[0].id, db.account_groups[1].id);

        let all = Scope::of(&db, AccountFilter::All).unwrap();
        assert_eq!((all.title.as_str(), ids(&all)), ("Statements", vec![giro, savings, cash]));
        let group = Scope::of(&db, AccountFilter::Group(bank)).unwrap();
        assert_eq!((group.title.as_str(), ids(&group)), ("Statements – Bank", vec![giro, savings]));
        let account = Scope::of(&db, AccountFilter::Account(cash)).unwrap();
        assert_eq!((account.title.as_str(), ids(&account)), ("Statements – Cash", vec![cash]));
        assert_eq!(ids(&Scope::of(&db, AccountFilter::Group(wallet)).unwrap()), [cash]);
    }

    #[test]
    fn a_scope_of_a_deleted_group_or_account_is_none() {
        let (db, ..) = database();
        assert!(Scope::of(&db, AccountFilter::Account(999)).is_none());
        assert!(Scope::of(&db, AccountFilter::Group(999)).is_none());
    }

    #[test]
    fn fetching_is_offered_where_an_account_in_scope_is_linked() {
        let (db, giro, savings, _) = database();
        let wallet = db.account_groups[1].id;
        let offers = |filter| Scope::of(&db, filter).unwrap().offers_fetch();
        assert!(offers(AccountFilter::All));
        assert!(offers(AccountFilter::Account(giro)));
        assert!(!offers(AccountFilter::Account(savings)));
        assert!(!offers(AccountFilter::Group(wallet)));
    }

    #[test]
    fn an_empty_dialog_tells_how_statements_get_there() {
        let (db, giro, savings, _) = database();
        let wallet = db.account_groups[1].id;
        let text = |filter| Scope::of(&db, filter).unwrap().empty_description();
        let fetched = "Electronic statements from your bank appear here once they have been fetched.";
        assert_eq!(text(AccountFilter::Account(giro)), fetched);
        assert_eq!(text(AccountFilter::All), fetched);
        assert_eq!(
            text(AccountFilter::Account(savings)),
            "Link this account to a bank connection to fetch its electronic statements."
        );
        assert_eq!(
            text(AccountFilter::Group(wallet)),
            "Link an account to a bank connection to fetch its electronic statements."
        );
    }

    #[test]
    fn statements_are_headed_by_their_account_unless_the_dialog_is_about_one() {
        let (db, giro, ..) = database();
        let all = Scope::of(&db, AccountFilter::All).unwrap();
        assert_eq!(all.heading(&all.accounts[0]), ("Giro", "Bank"));
        let group = Scope::of(&db, AccountFilter::Group(db.account_groups[0].id)).unwrap();
        assert_eq!(group.heading(&group.accounts[0]), ("Giro", ""), "the title names the group");
        let single = Scope::of(&db, AccountFilter::Account(giro)).unwrap();
        assert_eq!(single.heading(&single.accounts[0]), ("", ""));
    }

    #[test]
    fn accounts_of_the_same_name_at_two_banks_are_told_apart() {
        use kontofux_core::{AccountType, Currency, Money};
        let (mut db, ..) = database();
        db.add_account("Other Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));

        let all = Scope::of(&db, AccountFilter::All).unwrap();

        let giros: Vec<_> = all.accounts.iter().map(|a| all.heading(a)).filter(|(name, _)| *name == "Giro").collect();
        assert_eq!(giros, [("Giro", "Bank"), ("Giro", "Other Bank")]);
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
    }
}
