/* recipients.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Who a transfer can be sent to without typing the details: the user's
//! own accounts, in Kontofux and outside it (`Database::other_accounts`),
//! and the contacts of the address book (`Database::contacts`). The
//! payment form offers them in a picker ([`recipient_choices`]) and names
//! the account a typed IBAN belongs to ([`known_recipient`]). An account's
//! "Transfer To" shortcut offers some of the user's own accounts
//! ([`transfer_targets`]).
//!
//! Choosing one only fills the form: what is sent is what the form holds,
//! checked and reviewed like anything typed. The account the money leaves
//! from is never offered, by id or by IBAN.
//!
//! Names, IBANs and notes are personal data: [`RecipientChoice`]'s `Debug`
//! shows none of them.

use std::collections::HashSet;
use std::fmt;

use crate::contacts::Contact;
use crate::sepa::{normalize_iban, validate_bic, validate_iban};
use crate::{Account, AccountType, BankService, Currency, Database, MoreServices};

/// Where a [`RecipientChoice`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecipientSource {
    /// An account in Kontofux, by id.
    Account(u64),
    /// One of the user's accounts outside Kontofux, by id.
    OtherAccount(u64),
    /// A contact of the address book, by id.
    Contact(u64),
}

/// The part of the picker a choice is listed in, in the order shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecipientSection {
    /// The user's own accounts, in Kontofux and outside it.
    YourAccounts,
    /// The contacts of the address book.
    AddressBook,
}

/// One recipient the payment form offers.
#[derive(Clone, PartialEq, Eq)]
pub struct RecipientChoice {
    pub source: RecipientSource,
    /// What the user calls it: the account's name, or the contact's.
    pub label: String,
    /// The account holder's name to send to, if known (trimmed, not
    /// empty). For an own account without one, the sending account's
    /// holder: it is the same person.
    pub holder: Option<String>,
    /// Normalised and a valid SEPA IBAN.
    pub iban: String,
    /// A valid BIC, if known.
    pub bic: Option<String>,
    /// A purpose to propose for an empty purpose row: a contact's default
    /// purpose. Own accounts have none.
    pub purpose: Option<String>,
    /// The user's note on a contact, never sent. Own accounts have none.
    pub note: Option<String>,
}

impl RecipientChoice {
    pub fn section(&self) -> RecipientSection {
        match self.source {
            RecipientSource::Account(_) | RecipientSource::OtherAccount(_) => RecipientSection::YourAccounts,
            RecipientSource::Contact(_) => RecipientSection::AddressBook,
        }
    }

    /// Whether the choice shows for `search` (see [`RecipientSearch::finds`]
    /// in its label, holder, note and IBAN).
    pub fn matches(&self, search: &RecipientSearch) -> bool {
        let texts = [Some(self.label.as_str()), self.holder.as_deref(), self.note.as_deref()];
        search.finds(texts.into_iter().flatten(), &self.iban)
    }
}

/// Names and IBANs stay out of logs and panic messages.
impl fmt::Debug for RecipientChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecipientChoice").field("source", &self.source).finish_non_exhaustive()
    }
}

/// What the user typed into the picker's search, prepared once for
/// [`RecipientChoice::matches`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RecipientSearch {
    /// Trimmed, lower case.
    text: String,
    /// The text as an IBAN (normalised); empty if it can't be part of one.
    iban: String,
}

/// The search is part of a name, note or IBAN: its `Debug` shows only
/// whether there is one.
impl fmt::Debug for RecipientSearch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecipientSearch").field("is_empty", &self.text.is_empty()).finish_non_exhaustive()
    }
}

impl RecipientSearch {
    pub fn new(input: &str) -> Self {
        let text = input.trim().to_lowercase();
        let iban = normalize_iban(&text);
        let iban = if iban.chars().all(|c| c.is_ascii_alphanumeric()) { iban } else { String::new() };
        RecipientSearch { text, iban }
    }

    /// Whether an entry with the names `texts` and the normalised `iban`
    /// shows for this search: an empty search shows every entry; otherwise
    /// one of the texts contains the search (case ignored), or the IBAN
    /// contains it with spaces ignored.
    pub fn finds<'a>(&self, texts: impl IntoIterator<Item = &'a str>, iban: &str) -> bool {
        if self.text.is_empty() {
            return true;
        }
        texts.into_iter().any(|text| text.to_lowercase().contains(&self.text))
            || (!self.iban.is_empty() && iban.contains(&self.iban))
    }

    /// Whether `contact` shows for this search: by its name, note or IBAN.
    pub fn finds_contact(&self, contact: &Contact) -> bool {
        let texts = [Some(contact.name.as_str()), contact.note.as_deref()];
        self.finds(texts.into_iter().flatten(), &contact.iban)
    }
}

/// The normalised IBANs of the account `account_id`: its own and its bank
/// link's, without duplicates. Empty for an unknown account.
pub fn account_ibans(db: &Database, account_id: u64) -> Vec<String> {
    let own = db.account(account_id).and_then(|account| account.iban.as_deref());
    let linked = db.account_link(account_id).and_then(|link| link.iban.as_deref());
    let mut ibans: Vec<String> = own.into_iter().chain(linked).map(normalize_iban).filter(|i| !i.is_empty()).collect();
    ibans.dedup();
    ibans
}

/// Every recipient the payment form offers when sending from `sender`:
/// the accounts in Kontofux (in sidebar order) that can receive a SEPA
/// transfer — in euro, with a valid SEPA IBAN (the account's own, else its
/// bank link's), not securities accounts — then the user's accounts
/// outside Kontofux with a SEPA IBAN, then the contacts of the address
/// book by name. The sender is left out by id and by IBAN; each IBAN is
/// listed once, the first time it occurs (so a contact whose IBAN became
/// one of the user's accounts' shows as theirs). An account kept twice is
/// offered as its original only ([`Database::bank_account_of`]), and not
/// at all when it is the sender.
pub fn recipient_choices(db: &Database, sender: Option<u64>) -> Vec<RecipientChoice> {
    let mut taken: HashSet<String> = sender.map(|id| account_ibans(db, id)).unwrap_or_default().into_iter().collect();
    let sender_holder = sender.and_then(|id| db.account(id)).and_then(holder_of);
    let sender_at_bank = sender.map(|id| db.bank_account_of(id));

    let own = db
        .accounts()
        .filter(|account| db.original_of(account.id).is_none() && Some(account.id) != sender_at_bank)
        .filter_map(|account| own_account_choice(db, account, sender_holder.as_deref()));
    let others = db.other_accounts().iter().filter_map(|other| {
        Some(RecipientChoice {
            source: RecipientSource::OtherAccount(other.id),
            label: other.name.clone(),
            holder: sender_holder.clone(),
            iban: validate_iban(&other.iban).ok()?,
            bic: None,
            purpose: None,
            note: None,
        })
    });
    let own_ibans = own_recipient_ibans(db);
    let contacts =
        contacts_by_name(db).into_iter().filter_map(contact_choice).filter(|choice| !own_ibans.contains(&choice.iban));
    own.chain(others).chain(contacts).filter(|choice| taken.insert(choice.iban.clone())).collect()
}

/// `account` as a recipient, if it can receive a SEPA transfer (see
/// [`recipient_choices`]); without a holder of its own, it gets
/// `fallback_holder`, the sender's.
fn own_account_choice(db: &Database, account: &Account, fallback_holder: Option<&str>) -> Option<RecipientChoice> {
    if !can_receive(account) {
        return None;
    }
    let iban = account_ibans(db, account.id).into_iter().find(|iban| validate_iban(iban).is_ok())?;
    Some(RecipientChoice {
        source: RecipientSource::Account(account.id),
        label: account.name.clone(),
        holder: holder_of(account).or_else(|| fallback_holder.map(str::to_owned)),
        iban,
        bic: account.bic.as_deref().and_then(|bic| validate_bic(bic).ok()),
        purpose: None,
        note: None,
    })
}

/// The IBANs that make a payee one of the user's own accounts, normalised:
/// every valid SEPA IBAN of an account that can receive a transfer (its
/// own and its bank link's) and of the accounts outside Kontofux. Each
/// belongs to an account [`recipient_choices`] offers as the user's, so
/// these are never offered, recognised or stored as contacts. IBANs of
/// accounts that can't receive a SEPA transfer (other currencies,
/// securities accounts) aren't among them: they can be contacts.
pub fn own_recipient_ibans(db: &Database) -> HashSet<String> {
    let accounts =
        db.accounts().filter(|account| can_receive(account)).flat_map(|account| account_ibans(db, account.id));
    let others = db.other_accounts().iter().map(|other| normalize_iban(&other.iban));
    accounts.chain(others).filter(|iban| validate_iban(iban).is_ok()).collect()
}

/// The address book sorted by name (case ignored), then by id.
pub fn contacts_by_name(db: &Database) -> Vec<&Contact> {
    let mut contacts: Vec<(String, &Contact)> =
        db.contacts().iter().map(|contact| (contact.name.to_lowercase(), contact)).collect();
    contacts.sort_by(|(a, first), (b, second)| a.cmp(b).then(first.id.cmp(&second.id)));
    contacts.into_iter().map(|(_, contact)| contact).collect()
}

/// `contact` as a recipient; `None` if its IBAN isn't a valid SEPA IBAN
/// (the address book only stores valid ones; checked again like the
/// accounts').
fn contact_choice(contact: &Contact) -> Option<RecipientChoice> {
    Some(RecipientChoice {
        source: RecipientSource::Contact(contact.id),
        label: contact.name.clone(),
        holder: Some(contact.name.clone()),
        iban: validate_iban(&contact.iban).ok()?,
        bic: contact.bic.as_deref().and_then(|bic| validate_bic(bic).ok()),
        purpose: contact.purpose.clone(),
        note: contact.note.clone(),
    })
}

/// Whether the payee with `iban` could be added to the address book: the
/// IBAN is a valid SEPA IBAN, none of the user's own accounts' (see
/// [`own_recipient_ibans`]) and no contact's yet. For offering "Save to
/// Address Book" only; adding checks everything again.
pub fn is_new_payee(db: &Database, iban: &str) -> bool {
    validate_iban(iban)
        .is_ok_and(|iban| !own_recipient_ibans(db).contains(&iban) && db.contact_by_iban(&iban).is_none())
}

/// The recipient `iban` belongs to, if it is one [`recipient_choices`]
/// offers when sending from `sender`.
pub fn known_recipient(db: &Database, sender: Option<u64>, iban: &str) -> Option<RecipientChoice> {
    let iban = validate_iban(iban).ok()?;
    recipient_choices(db, sender).into_iter().find(|choice| choice.iban == iban)
}

/// Whether the account `account_id` sends transfers, and so has a
/// "Transfer To" shortcut: it is in euro, not a securities account and
/// linked to a FinTS login (plugins only read) whose bank offers transfers
/// for it, or hasn't said yet.
pub fn sends_transfers(db: &Database, account_id: u64) -> bool {
    let Some(link) = db.account_link(account_id) else { return false };
    let connection = db.bank_connection(link.connection_id);
    connection.is_some_and(|connection| connection.kind.fints().is_some())
        && link.services.is_none_or(|services| services.transfers.is_usable())
        && db
            .account(account_id)
            .is_some_and(|account| account.currency() == Currency::EUR && account.account_type != AccountType::Depot)
}

/// Whether the account `account_id` can send an internal transfer to `iban`:
/// its bank offers them for it, by its last report (never tried to see), and
/// `iban` is another of the user's accounts with the same login that can
/// receive a transfer. The bank has the last word on its own accounts, and
/// says which it takes only when one is sent.
pub fn offers_internal_transfer(db: &Database, account_id: u64, iban: &str) -> bool {
    let (Some(link), Ok(iban)) = (db.account_link(account_id), validate_iban(iban)) else { return false };
    let reported = link.services.map(|services| services.more);
    let mut same_login = db.account_links.iter().filter(|other| other.connection_id == link.connection_id);
    MoreServices::availability(reported, BankService::InternalTransfer).is_usable()
        && sends_transfers(db, account_id)
        && !account_ibans(db, account_id).contains(&iban)
        && same_login.any(|other| {
            db.account(other.account_id).is_some_and(can_receive) && account_ibans(db, other.account_id).contains(&iban)
        })
}

/// The recipients the "Transfer To" shortcut of the account `from` offers
/// (see [`sends_transfers`]; none for an account that doesn't send any):
/// only the user's own accounts, never contacts. Savings accounts usually
/// send only to their reference account: one with a (valid) reference
/// account offers only that, and nothing if it can't receive a transfer
/// or has the sender's IBAN. Any other account, and a savings account
/// without one, offers every own account [`recipient_choices`] lists.
///
/// Only the shortcut is restricted: the transfer form offers every
/// recipient, since banks differ.
pub fn transfer_targets(db: &Database, from: u64) -> Vec<RecipientChoice> {
    if !sends_transfers(db, from) {
        return Vec::new();
    }
    match only_target(db, from) {
        // Built directly rather than picked from `recipient_choices`: that
        // lists an IBAN under the first account that has it, which may be
        // another entry of the same bank account.
        Some(reference) => {
            let sender_ibans = account_ibans(db, from);
            let sender_holder = db.account(from).and_then(holder_of);
            own_account_choice(db, reference, sender_holder.as_deref())
                .filter(|choice| !sender_ibans.contains(&choice.iban))
                .into_iter()
                .collect()
        }
        None => recipient_choices(db, Some(from))
            .into_iter()
            .filter(|choice| choice.section() == RecipientSection::YourAccounts)
            .collect(),
    }
}

/// The one account the shortcut of `from` is restricted to, if any: a
/// savings account's reference account.
fn only_target(db: &Database, from: u64) -> Option<&Account> {
    let is_savings = db.account(from)?.account_type == AccountType::Savings;
    db.reference_account(from).filter(|_| is_savings)
}

/// Whether a SEPA transfer can go to `account`: in euro and not a
/// securities account (which holds securities, not money).
fn can_receive(account: &Account) -> bool {
    account.currency() == Currency::EUR && account.account_type != AccountType::Depot
}

/// The account holder's name, trimmed, if known.
fn holder_of(account: &Account) -> Option<String> {
    account.owner.as_deref().map(str::trim).filter(|owner| !owner.is_empty()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{PluginId, PluginLogin, PluginSettings, SignerId};
    use crate::reports::OtherAccountKind;
    use crate::test_support::no_bank_services;
    use crate::{offline_demo, AccountLink, AccountServices, Availability, BackendId, ConnectionKind, Money};

    const GIRO: &str = "DE89370400440532013000";
    const SAVINGS: &str = "DE02120300000000202051";
    const OTHER: &str = "DE02500105170137075030";
    const AUSTRIAN: &str = "AT611904300234573201";

    struct Setup {
        db: Database,
        /// The FinTS login accounts are linked to.
        connection: u64,
    }

    impl Setup {
        fn new() -> Self {
            let mut db = Database::empty();
            let connection = Self::connect(&mut db, offline_demo::connection_kind());
            Setup { db, connection }
        }

        fn connect(db: &mut Database, kind: ConnectionKind) -> u64 {
            let backend = BackendId::new("example").unwrap();
            db.add_bank_connection("Bank".into(), kind, backend, Some("login".into()))
        }

        fn account(&mut self, name: &str, kind: AccountType, iban: Option<&str>, owner: Option<&str>) -> u64 {
            let id = self.db.add_account("Bank", name.into(), kind, Money::zero(Currency::EUR));
            let account = self.db.account_mut(id).unwrap();
            account.iban = iban.map(str::to_owned);
            account.owner = owner.map(str::to_owned);
            id
        }

        fn link(&mut self, account_id: u64, iban: &str) {
            self.db.account_links.push(AccountLink {
                source_start: None,
                extras: Default::default(),
                account_id,
                connection_id: self.connection,
                backend_ref: None,
                iban: Some(iban.into()),
                account_number: None,
                sub_account_id: None,
                last_sync: None,
                synced_through: None,
                services: None,
                depot_synced_through: None,
                backfill_due: false,
                statement_fetch: Default::default(),
            });
        }

        fn sources(&self, sender: Option<u64>) -> Vec<RecipientSource> {
            recipient_choices(&self.db, sender).iter().map(|choice| choice.source).collect()
        }
    }

    #[test]
    fn own_accounts_are_offered_in_sidebar_order_then_other_accounts() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), Some("Erika Mustermann"));
        let savings = setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), None);
        let other = setup.db.add_other_account("Building society", OTHER, OtherAccountKind::Savings).unwrap();

        let choices = recipient_choices(&setup.db, None);

        let sources: Vec<RecipientSource> = choices.iter().map(|choice| choice.source).collect();
        assert_eq!(
            sources,
            [RecipientSource::Account(giro), RecipientSource::Account(savings), RecipientSource::OtherAccount(other)]
        );
        assert!(choices.iter().all(|choice| choice.section() == RecipientSection::YourAccounts));
        assert_eq!(choices[2].label, "Building society");
        assert_eq!(choices[2].iban, OTHER);
    }

    #[test]
    fn the_sender_is_left_out_by_id_and_by_iban() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        // The same bank account entered twice, and one whose link has it.
        let copy = setup.account("Giro (import)", AccountType::Checking, Some("de89 3704 0044 0532 0130 00"), None);
        let linked = setup.account("Giro (linked)", AccountType::Checking, None, None);
        setup.link(linked, GIRO);
        let savings = setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), None);
        let other_copy = setup.db.add_other_account("Old entry", AUSTRIAN, OtherAccountKind::Everyday).unwrap();

        assert_eq!(
            setup.sources(Some(giro)),
            [RecipientSource::Account(savings), RecipientSource::OtherAccount(other_copy)]
        );
        assert_eq!(
            setup.sources(Some(copy)),
            [RecipientSource::Account(savings), RecipientSource::OtherAccount(other_copy)]
        );
        // The sender's IBAN only through its link.
        let austrian = setup.account("Austrian", AccountType::Checking, None, None);
        setup.link(austrian, AUSTRIAN);
        assert_eq!(
            setup.sources(Some(austrian)),
            [RecipientSource::Account(giro), RecipientSource::Account(savings)],
            "the other account with the sender's IBAN is left out too"
        );
    }

    #[test]
    fn each_iban_is_offered_once() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        setup.account("Giro again", AccountType::Checking, Some(GIRO), None);
        assert_eq!(setup.sources(None), [RecipientSource::Account(giro)]);
    }

    #[test]
    fn accounts_that_cant_receive_a_sepa_transfer_are_left_out() {
        let mut setup = Setup::new();
        setup.account("Depot", AccountType::Depot, Some(GIRO), None);
        setup.account("No IBAN", AccountType::Checking, None, None);
        setup.account("Typo", AccountType::Checking, Some("DE89370400440532013001"), None);
        let dollars = setup.account("Dollars", AccountType::Checking, Some(SAVINGS), None);
        setup.db.account_mut(dollars).unwrap().balance = Money::zero(Currency::new("USD").unwrap());
        let non_sepa = "BR1800360305000010009795493C1";
        assert!(crate::sepa::validate_any_iban(non_sepa).is_ok() && validate_iban(non_sepa).is_err());
        setup.db.add_other_account("Brazil", non_sepa, OtherAccountKind::Everyday).unwrap();
        setup.account("Brazil too", AccountType::Checking, Some(non_sepa), None);

        assert_eq!(setup.sources(None), []);
    }

    #[test]
    fn the_link_iban_stands_in_for_a_missing_or_invalid_one() {
        let mut setup = Setup::new();
        let missing = setup.account("Missing", AccountType::Checking, None, None);
        setup.link(missing, GIRO);
        let invalid = setup.account("Invalid", AccountType::Savings, Some("DE00 1234"), None);
        setup.link(invalid, "de02 1203 0000 0000 2020 51");

        let ibans: Vec<String> = recipient_choices(&setup.db, None).into_iter().map(|choice| choice.iban).collect();

        assert_eq!(ibans, [GIRO, SAVINGS]);
    }

    #[test]
    fn the_holder_falls_back_to_the_senders() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), Some(" Erika Mustermann "));
        let joint = setup.account("Joint", AccountType::Checking, Some(SAVINGS), Some("Erika und Max Mustermann"));
        let unnamed = setup.account("Tagesgeld", AccountType::Savings, Some(AUSTRIAN), Some("  "));
        setup.db.add_other_account("Elsewhere", OTHER, OtherAccountKind::Savings).unwrap();
        let holder = |sender: Option<u64>, source: RecipientSource| {
            recipient_choices(&setup.db, sender).into_iter().find(|choice| choice.source == source).unwrap().holder
        };

        assert_eq!(holder(Some(giro), RecipientSource::Account(joint)).as_deref(), Some("Erika und Max Mustermann"));
        assert_eq!(holder(Some(giro), RecipientSource::Account(unnamed)).as_deref(), Some("Erika Mustermann"));
        assert_eq!(holder(Some(unnamed), RecipientSource::Account(giro)).as_deref(), Some("Erika Mustermann"));
        let elsewhere = RecipientSource::OtherAccount(setup.db.other_accounts()[0].id);
        assert_eq!(holder(Some(joint), elsewhere).as_deref(), Some("Erika und Max Mustermann"));
        assert_eq!(holder(None, RecipientSource::Account(unnamed)), None);
        assert_eq!(holder(Some(unnamed), elsewhere), None, "the sender has no holder either");
    }

    #[test]
    fn only_a_valid_bic_is_offered() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        setup.db.account_mut(giro).unwrap().bic = Some("cobadeffxxx".into());
        let savings = setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), None);
        setup.db.account_mut(savings).unwrap().bic = Some("not a bic".into());

        let bics: Vec<Option<String>> = recipient_choices(&setup.db, None).into_iter().map(|c| c.bic).collect();

        assert_eq!(bics, [Some("COBADEFFXXX".to_owned()), None]);
    }

    #[test]
    fn the_search_looks_at_names_and_ibans() {
        let mut setup = Setup::new();
        setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), Some("Erika Mustermann"));
        setup.db.add_other_account("Bausparen", OTHER, OtherAccountKind::Savings).unwrap();
        let choices = recipient_choices(&setup.db, None);
        let shown = |needle: &str| -> Vec<String> {
            let search = RecipientSearch::new(needle);
            choices.iter().filter(|choice| choice.matches(&search)).map(|choice| choice.label.clone()).collect()
        };

        for (needle, expected) in [
            ("", vec!["Tagesgeld", "Bausparen"]),
            ("  ", vec!["Tagesgeld", "Bausparen"]),
            ("tages", vec!["Tagesgeld"]),
            ("BAUSP", vec!["Bausparen"]),
            ("erika", vec!["Tagesgeld"]),
            ("de02 1203", vec!["Tagesgeld"]),
            ("de0212030000", vec!["Tagesgeld"]),
            ("5001 0517", vec!["Bausparen"]),
            ("DE02", vec!["Tagesgeld", "Bausparen"]),
            ("2020 51", vec!["Tagesgeld"]),
            ("Max", vec![]),
            ("Erika, Tagesgeld", vec![]),
        ] {
            assert_eq!(shown(needle), expected, "{needle:?}");
        }
    }

    #[test]
    fn a_typed_iban_is_recognised_only_if_offered() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        let savings = setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), None);

        let known = known_recipient(&setup.db, Some(giro), "de02 1203 0000 0000 2020 51");
        assert_eq!(known.map(|choice| choice.source), Some(RecipientSource::Account(savings)));
        assert_eq!(known_recipient(&setup.db, Some(giro), GIRO), None, "the sender");
        assert_eq!(known_recipient(&setup.db, Some(giro), OTHER), None, "unknown");
        assert_eq!(known_recipient(&setup.db, Some(giro), "DE02 1203"), None, "incomplete");
    }

    const RENT: &str = "DE53123456780000004300";
    const CLUB: &str = "DE26123456780000004301";

    fn contact<'a>(name: &'a str, iban: &'a str, note: &'a str) -> crate::contacts::ContactInput<'a> {
        crate::contacts::ContactInput { name, iban, note, ..Default::default() }
    }

    #[test]
    fn contacts_follow_the_own_accounts_by_name() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        let other = setup.db.add_other_account("Bausparen", OTHER, OtherAccountKind::Savings).unwrap();
        let club = setup.db.add_contact(&contact("sportverein Musterstadt", CLUB, "")).unwrap();
        let rent = setup
            .db
            .add_contact(&crate::contacts::ContactInput {
                name: "Hausverwaltung Schmidt",
                iban: RENT,
                bic: "COBADEFFXXX",
                purpose: "Miete",
                note: "Vermieter",
            })
            .unwrap();

        let choices = recipient_choices(&setup.db, None);

        let sources: Vec<RecipientSource> = choices.iter().map(|choice| choice.source).collect();
        assert_eq!(
            sources,
            [
                RecipientSource::Account(giro),
                RecipientSource::OtherAccount(other),
                RecipientSource::Contact(rent),
                RecipientSource::Contact(club),
            ]
        );
        assert_eq!(choices[2].section(), RecipientSection::AddressBook);
        let expected = RecipientChoice {
            source: RecipientSource::Contact(rent),
            label: "Hausverwaltung Schmidt".into(),
            holder: Some("Hausverwaltung Schmidt".into()),
            iban: RENT.into(),
            bic: Some("COBADEFFXXX".into()),
            purpose: Some("Miete".into()),
            note: Some("Vermieter".into()),
        };
        assert_eq!(choices[2], expected);
    }

    #[test]
    fn a_contact_with_an_own_or_the_senders_iban_isnt_offered_as_a_contact() {
        let mut setup = Setup::new();
        let rent = setup.db.add_contact(&contact("Hausverwaltung Schmidt", RENT, "")).unwrap();
        let club = setup.db.add_contact(&contact("Sportverein", CLUB, "")).unwrap();
        // Both IBANs became the user's own accounts' after they were added.
        let giro = setup.account("Giro", AccountType::Checking, Some(RENT), None);
        let savings = setup.account("Tagesgeld", AccountType::Savings, Some(CLUB), None);

        assert_eq!(setup.sources(None), [RecipientSource::Account(giro), RecipientSource::Account(savings)]);
        assert_eq!(setup.sources(Some(giro)), [RecipientSource::Account(savings)], "the sender's IBAN");
        setup.db.account_mut(giro).unwrap().iban = None;
        setup.db.account_mut(savings).unwrap().iban = None;
        assert_eq!(setup.sources(None), [RecipientSource::Contact(rent), RecipientSource::Contact(club)]);
    }

    #[test]
    fn the_search_looks_at_a_contacts_note_too() {
        let mut setup = Setup::new();
        setup.db.add_contact(&contact("Hausverwaltung Schmidt", RENT, "Vermieter")).unwrap();
        setup.db.add_contact(&contact("Erika Mustermann", CLUB, "")).unwrap();
        let choices = recipient_choices(&setup.db, None);
        let shown = |needle: &str| -> Vec<String> {
            let search = RecipientSearch::new(needle);
            choices.iter().filter(|choice| choice.matches(&search)).map(|choice| choice.label.clone()).collect()
        };

        for (needle, expected) in [
            ("vermiet", vec!["Hausverwaltung Schmidt"]),
            ("ERIKA", vec!["Erika Mustermann"]),
            ("1234 5678", vec!["Erika Mustermann", "Hausverwaltung Schmidt"]),
            ("4301", vec!["Erika Mustermann"]),
            ("Landlord", vec![]),
        ] {
            assert_eq!(shown(needle), expected, "{needle:?}");
        }
        let search = RecipientSearch::new("vermieter");
        let found: Vec<&str> =
            setup.db.contacts().iter().filter(|c| search.finds_contact(c)).map(|c| c.name.as_str()).collect();
        assert_eq!(found, ["Hausverwaltung Schmidt"]);
    }

    #[test]
    fn a_typed_contact_iban_is_recognised() {
        let mut setup = Setup::new();
        let rent = setup.db.add_contact(&contact("Hausverwaltung Schmidt", RENT, "")).unwrap();

        let known = known_recipient(&setup.db, None, "de53 1234 5678 0000 0043 00");

        assert_eq!(known.map(|choice| choice.source), Some(RecipientSource::Contact(rent)));
    }

    #[test]
    fn the_transfer_shortcut_never_offers_contacts() {
        let mut t = Targets::new();
        t.setup.db.add_contact(&contact("Hausverwaltung Schmidt", RENT, "")).unwrap();

        let targets = t.targets(t.giro);

        assert!(!targets.is_empty());
        assert!(targets.iter().all(|source| !matches!(source, RecipientSource::Contact(_))), "{targets:?}");
    }

    #[test]
    fn own_accounts_are_those_the_picker_offers() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        setup.link(giro, AUSTRIAN);
        setup.db.add_other_account("Bausparen", OTHER, OtherAccountKind::Savings).unwrap();
        let depot = setup.account("Depot", AccountType::Depot, None, None);
        setup.link(depot, RENT);
        let dollars = setup.account("Dollars", AccountType::Checking, Some(CLUB), None);
        setup.db.account_mut(dollars).unwrap().balance = Money::zero(Currency::new("USD").unwrap());

        let own = own_recipient_ibans(&setup.db);

        let mut own: Vec<&str> = own.iter().map(String::as_str).collect();
        own.sort_unstable();
        assert_eq!(own, [AUSTRIAN, OTHER, GIRO]);
        for (iban, new_payee) in [(RENT, true), (CLUB, true), (GIRO, false), (AUSTRIAN, false), (OTHER, false)] {
            assert_eq!(is_new_payee(&setup.db, iban), new_payee, "{iban}");
        }
    }

    #[test]
    fn a_contact_for_a_depot_or_foreign_currency_iban_is_offered() {
        let mut setup = Setup::new();
        let depot = setup.account("Depot", AccountType::Depot, None, None);
        setup.link(depot, RENT);
        let dollars = setup.account("Dollars", AccountType::Checking, Some(CLUB), None);
        setup.db.account_mut(dollars).unwrap().balance = Money::zero(Currency::new("USD").unwrap());
        let clearing = setup.db.add_contact(&contact("Depot clearing", RENT, "")).unwrap();
        let usd = setup.db.add_contact(&contact("Dollar account", CLUB, "")).unwrap();

        assert_eq!(setup.sources(None), [RecipientSource::Contact(clearing), RecipientSource::Contact(usd)]);
        let known = known_recipient(&setup.db, None, CLUB);
        assert_eq!(known.map(|choice| choice.source), Some(RecipientSource::Contact(usd)));
    }

    #[test]
    fn a_contact_with_an_own_accounts_second_iban_isnt_offered() {
        let mut setup = Setup::new();
        let rent = setup.db.add_contact(&contact("Hausverwaltung Schmidt", RENT, "")).unwrap();
        let club = setup.db.add_contact(&contact("Sportverein", CLUB, "")).unwrap();
        // The account is offered under its own IBAN; its link's became the
        // contact's after it was added.
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        setup.link(giro, RENT);

        assert_eq!(setup.sources(None), [RecipientSource::Account(giro), RecipientSource::Contact(club)]);
        assert!(setup.db.contact(rent).is_some(), "kept, only not offered");
    }

    /// "Keep as a Separate Account": one account at the bank, kept twice,
    /// is one recipient, and none when it sends.
    #[test]
    fn an_account_kept_twice_is_one_recipient_and_none_from_itself() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        let savings = setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), None);
        // The copy without an IBAN of its own, known by its link's.
        let copy = setup.account("Giro (open-banking.io)", AccountType::Checking, None, None);
        setup.link(copy, GIRO);
        setup.db.set_same_as(copy, Some(giro)).unwrap();

        assert_eq!(setup.sources(None), [RecipientSource::Account(giro), RecipientSource::Account(savings)]);
        assert_eq!(setup.sources(Some(copy)), [RecipientSource::Account(savings)], "not to its original");
        assert_eq!(setup.sources(Some(giro)), [RecipientSource::Account(savings)], "not to its copy");
        // A copy that knows no IBAN at all still doesn't send to its original.
        let unknown = setup.account("Giro (unknown)", AccountType::Checking, None, None);
        setup.db.set_same_as(unknown, Some(giro)).unwrap();
        assert_eq!(setup.sources(Some(unknown)), [RecipientSource::Account(savings)]);
        assert_eq!(own_recipient_ibans(&setup.db), HashSet::from([GIRO.to_owned(), SAVINGS.to_owned()]));
    }

    /// The payment form names a contact by the address book as it is now
    /// (it asks again when the address book closes), and the result page
    /// offers saving a payee again after the save was undone.
    #[test]
    fn a_changed_or_removed_contact_is_named_and_offered_as_it_is_now() {
        let mut setup = Setup::new();
        let rent = setup.db.add_contact(&contact("Hausverwaltung Schmidt", RENT, "")).unwrap();
        let label = |db: &Database| known_recipient(db, None, RENT).map(|choice| choice.label);
        assert_eq!(label(&setup.db).as_deref(), Some("Hausverwaltung Schmidt"));
        assert!(!is_new_payee(&setup.db, RENT));

        setup.db.update_contact(rent, &contact("Hausverwaltung Meyer", RENT, "")).unwrap();
        assert_eq!(label(&setup.db).as_deref(), Some("Hausverwaltung Meyer"));
        setup.db.remove_contact(rent).unwrap();

        assert_eq!(label(&setup.db), None);
        assert!(is_new_payee(&setup.db, RENT));
    }

    #[test]
    fn only_a_new_valid_sepa_iban_is_a_new_payee() {
        let mut setup = Setup::new();
        setup.account("Giro", AccountType::Checking, Some(GIRO), None);
        setup.db.add_other_account("Bausparen", OTHER, OtherAccountKind::Savings).unwrap();
        setup.db.add_contact(&contact("Hausverwaltung Schmidt", RENT, "")).unwrap();

        for (iban, expected) in [
            ("de26 1234 5678 0000 0043 01", true),
            (GIRO, false),
            (OTHER, false),
            (RENT, false),
            ("DE26123456780000004302", false),
            ("BR1800360305000010009795493C1", false),
            ("", false),
        ] {
            assert_eq!(is_new_payee(&setup.db, iban), expected, "{iban:?}");
        }
    }

    #[test]
    fn names_and_ibans_stay_out_of_debug_output() {
        let mut setup = Setup::new();
        setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), Some("Erika Mustermann"));
        setup.db.add_contact(&contact("Max Mustermann", RENT, "Vermieter")).unwrap();
        let debug = format!("{:?} {:?}", recipient_choices(&setup.db, None), RecipientSearch::new("Erika DE02"));
        assert!(debug.contains("is_empty: false"), "{debug}");
        for secret in ["Tagesgeld", "Erika", "Max", "Vermieter", SAVINGS, RENT, "DE02", "DE53"] {
            assert!(!debug.contains(secret), "{debug}");
        }
    }

    /// Linked accounts "Giro", "Tagesgeld" and "Depot", the unlinked
    /// "Wallet" (with an IBAN) and "Card" (without), and one other account.
    struct Targets {
        setup: Setup,
        giro: u64,
        savings: u64,
        depot: u64,
        wallet: u64,
        card: u64,
        other: u64,
    }

    impl Targets {
        fn new() -> Self {
            let mut setup = Setup::new();
            let giro = setup.account("Giro", AccountType::Checking, Some(GIRO), None);
            setup.link(giro, GIRO);
            let savings = setup.account("Tagesgeld", AccountType::Savings, None, None);
            setup.link(savings, SAVINGS);
            let depot = setup.account("Depot", AccountType::Depot, None, None);
            setup.link(depot, "DE12500105170648489890");
            let wallet = setup.account("Wallet", AccountType::Cash, Some(AUSTRIAN), None);
            let card = setup.account("Card", AccountType::CreditCard, None, None);
            let other = setup.db.add_other_account("Building society", OTHER, OtherAccountKind::Savings).unwrap();
            Targets { setup, giro, savings, depot, wallet, card, other }
        }

        fn targets(&self, from: u64) -> Vec<RecipientSource> {
            transfer_targets(&self.setup.db, from).iter().map(|choice| choice.source).collect()
        }
    }

    #[test]
    fn the_transfer_shortcut_is_restricted_only_for_savings_with_a_reference() {
        use RecipientSource::{Account, OtherAccount};
        enum Offers {
            AllBut(u64),
            Only(u64),
        }
        type Arrange = fn(&mut Targets);
        // Every `Targets::new()` has the same ids.
        let t = Targets::new();
        let cases: [(&str, Arrange, u64, Offers); 6] = [
            ("checking: unrestricted", |_| {}, t.giro, Offers::AllBut(t.giro)),
            ("savings without a reference: unrestricted", |_| {}, t.savings, Offers::AllBut(t.savings)),
            (
                "savings with a reference: only it",
                |t| t.setup.db.set_reference_account(t.savings, Some(t.giro)).unwrap(),
                t.savings,
                Offers::Only(t.giro),
            ),
            (
                "a cleared reference: unrestricted",
                |t| {
                    t.setup.db.set_reference_account(t.savings, Some(t.giro)).unwrap();
                    t.setup.db.set_reference_account(t.savings, None).unwrap();
                },
                t.savings,
                Offers::AllBut(t.savings),
            ),
            (
                "a checking account's reference restricts nothing",
                |t| t.setup.db.set_reference_account(t.giro, Some(t.savings)).unwrap(),
                t.giro,
                Offers::AllBut(t.giro),
            ),
            (
                "an invalid stored reference is ignored",
                |t| {
                    t.setup.db.account_mut(t.savings).unwrap().reference =
                        crate::model::ReferenceChoice::Account(t.depot)
                },
                t.savings,
                Offers::AllBut(t.savings),
            ),
        ];
        for (name, arrange, from, offers) in cases {
            let mut targets = Targets::new();
            arrange(&mut targets);
            let expected: Vec<RecipientSource> = match offers {
                Offers::Only(reference) => vec![Account(reference)],
                Offers::AllBut(sender) => {
                    [Account(t.giro), Account(t.savings), Account(t.wallet), OtherAccount(t.other)]
                        .into_iter()
                        .filter(|source| *source != Account(sender))
                        .collect()
                }
            };
            assert_eq!(targets.targets(from), expected, "{name}");
        }
    }

    #[test]
    fn the_reference_is_offered_even_if_another_entry_of_its_bank_account_comes_first() {
        let mut setup = Setup::new();
        // The same Giro entered by hand, earlier in the sidebar than the
        // linked one the savings account's reference is.
        let copy = setup.account("Giro (import)", AccountType::Checking, Some(GIRO), None);
        let giro = setup.account("Giro", AccountType::Checking, None, None);
        setup.link(giro, GIRO);
        let savings = setup.account("Tagesgeld", AccountType::Savings, None, None);
        setup.link(savings, SAVINGS);
        setup.db.set_reference_account(savings, Some(giro)).unwrap();
        assert_eq!(setup.sources(Some(savings)), [RecipientSource::Account(copy)], "the IBAN is listed once");

        let targets = transfer_targets(&setup.db, savings);

        assert_eq!(targets.len(), 1);
        assert_eq!((targets[0].source, targets[0].label.as_str()), (RecipientSource::Account(giro), "Giro"));
        assert_eq!(targets[0].iban, GIRO);
    }

    #[test]
    fn a_reference_with_the_senders_iban_leaves_the_shortcut_empty() {
        let mut t = Targets::new();
        let copy = t.setup.account("Tagesgeld (by hand)", AccountType::Savings, Some(SAVINGS), None);
        t.setup.db.set_reference_account(t.savings, Some(copy)).unwrap();

        assert_eq!(t.targets(t.savings), []);
    }

    #[test]
    fn a_reference_that_cant_receive_a_transfer_leaves_the_shortcut_empty() {
        let mut t = Targets::new();
        t.setup.db.set_reference_account(t.savings, Some(t.card)).unwrap();

        assert_eq!(t.targets(t.savings), []);
    }

    #[test]
    fn only_linked_euro_accounts_that_arent_depots_have_a_transfer_shortcut() {
        let mut t = Targets::new();
        let dollars = t.setup.account("Dollars", AccountType::Checking, None, None);
        t.setup.link(dollars, "DE75512108001245126199");
        t.setup.db.account_mut(dollars).unwrap().balance = Money::zero(Currency::new("USD").unwrap());

        for (name, from) in [("a depot", t.depot), ("unlinked", t.wallet), ("not in euro", dollars), ("unknown", 999)] {
            assert!(!sends_transfers(&t.setup.db, from), "{name}");
            assert_eq!(t.targets(from), [], "{name}");
        }
        assert!(sends_transfers(&t.setup.db, t.giro) && sends_transfers(&t.setup.db, t.savings));
    }

    #[test]
    fn an_account_whose_bank_offers_no_transfers_sends_none() {
        let mut t = Targets::new();
        for (transfers, sends) in
            [(Availability::Offered, true), (Availability::BankDecides, true), (Availability::NotOffered, false)]
        {
            let link = t.setup.db.account_links.iter_mut().find(|link| link.account_id == t.giro).unwrap();
            link.services = Some(AccountServices { transfers, ..no_bank_services() });
            assert_eq!(sends_transfers(&t.setup.db, t.giro), sends, "{transfers:?}");
            assert_eq!(t.targets(t.giro).is_empty(), !sends, "{transfers:?}");
        }
    }

    #[test]
    fn an_internal_transfer_goes_only_to_an_own_account_of_the_same_login() {
        let mut t = Setup::new();
        let giro = t.account("Main", AccountType::Checking, None, None);
        let savings = t.account("Savings", AccountType::Savings, Some(SAVINGS), None);
        let depot = t.account("Depot", AccountType::Depot, None, None);
        let elsewhere = t.account("Elsewhere", AccountType::Checking, None, None);
        t.account("By Hand", AccountType::Checking, Some("DE75512108001245126199"), None);
        t.link(giro, GIRO);
        t.link(savings, SAVINGS);
        t.link(depot, "DE68210501700012345678");
        t.connection = Setup::connect(&mut t.db, offline_demo::connection_kind());
        t.link(elsewhere, OTHER);
        let offered = |db: &Database, iban| offers_internal_transfer(db, giro, iban);
        let report = |db: &mut Database, transfers, internal| {
            let mut more = MoreServices::default();
            more.set(BankService::InternalTransfer, internal, false);
            let link = db.account_links.iter_mut().find(|link| link.account_id == giro).unwrap();
            link.services = Some(AccountServices { transfers, more, ..no_bank_services() });
        };
        use Availability::{BankDecides, NotOffered, Offered};

        assert!(!offered(&t.db, SAVINGS), "nothing reported");
        for (transfers, internal, expected) in [
            (Offered, Offered, true),
            (Offered, BankDecides, true),
            (Offered, NotOffered, false),
            (NotOffered, Offered, false),
        ] {
            report(&mut t.db, transfers, internal);
            assert_eq!(offered(&t.db, SAVINGS), expected, "{transfers:?} {internal:?}");
        }
        report(&mut t.db, Offered, Offered);
        assert!(offered(&t.db, "de02 1203 0000 0000 2020 51"));
        for (iban, what) in [
            (GIRO, "itself"),
            (OTHER, "another login's"),
            ("DE68210501700012345678", "a depot"),
            ("DE75512108001245126199", "kept by hand"),
            (AUSTRIAN, "a stranger's"),
            ("DE021203", "not complete"),
        ] {
            assert!(!offered(&t.db, iban), "{what}");
        }
        assert!(!offers_internal_transfer(&t.db, savings, GIRO), "its bank didn't report it for this one");
        assert!(!offers_internal_transfer(&t.db, 999, SAVINGS));
    }

    #[test]
    fn an_account_of_a_plugin_sends_no_transfers() {
        let mut t = Targets::new();
        let plugin = ConnectionKind::Plugin(PluginLogin {
            plugin: PluginId::new("example").unwrap(),
            signer: SignerId::from_bytes([0; 32]),
            settings: PluginSettings::default(),
        });
        t.setup.connection = Setup::connect(&mut t.setup.db, plugin);
        let card = t.setup.account("Card Account", AccountType::Checking, None, None);
        t.setup.link(card, "DE75512108001245126199");

        assert!(!sends_transfers(&t.setup.db, card));
        assert!(sends_transfers(&t.setup.db, t.giro), "another login's");
    }

    #[test]
    fn an_accounts_ibans_are_its_own_and_its_links() {
        let mut setup = Setup::new();
        let giro = setup.account("Giro", AccountType::Checking, Some("de89 3704 0044 0532 0130 00"), None);
        assert_eq!(account_ibans(&setup.db, giro), [GIRO]);
        setup.link(giro, GIRO);
        assert_eq!(account_ibans(&setup.db, giro), [GIRO], "the same once");
        let linked = setup.account("Linked", AccountType::Checking, Some(SAVINGS), None);
        setup.link(linked, AUSTRIAN);
        assert_eq!(account_ibans(&setup.db, linked), [SAVINGS, AUSTRIAN]);
        assert!(account_ibans(&setup.db, 999).is_empty());
    }
}
