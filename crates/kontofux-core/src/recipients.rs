/* recipients.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Who a transfer can be sent to without typing the details: the user's
//! own accounts, in Kontofux and outside it (`Database::other_accounts`).
//! The payment form offers them in a picker ([`recipient_choices`]) and
//! names the account a typed IBAN belongs to ([`known_recipient`]). An
//! account's "Transfer To" shortcut offers some of them
//! ([`transfer_targets`]).
//!
//! Choosing one only fills the form: what is sent is what the form holds,
//! checked and reviewed like anything typed. The account the money leaves
//! from is never offered, by id or by IBAN.
//!
//! Names and IBANs are personal data: [`RecipientChoice`]'s `Debug` shows
//! neither.

use std::collections::HashSet;
use std::fmt;

use crate::sepa::{normalize_iban, validate_bic, validate_iban};
use crate::{Account, AccountType, Currency, Database};

/// Where a [`RecipientChoice`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecipientSource {
    /// An account in Kontofux, by id.
    Account(u64),
    /// One of the user's accounts outside Kontofux, by id.
    OtherAccount(u64),
}

/// The part of the picker a choice is listed in, in the order shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecipientSection {
    /// The user's own accounts, in Kontofux and outside it.
    YourAccounts,
}

/// One recipient the payment form offers.
#[derive(Clone, PartialEq, Eq)]
pub struct RecipientChoice {
    pub source: RecipientSource,
    /// What the user calls it: the account's name.
    pub label: String,
    /// The account holder's name to send to, if known (trimmed, not
    /// empty). For an own account without one, the sending account's
    /// holder: it is the same person.
    pub holder: Option<String>,
    /// Normalised and a valid SEPA IBAN.
    pub iban: String,
    /// A valid BIC, if known.
    pub bic: Option<String>,
    /// A purpose to propose for an empty purpose row. Own accounts have
    /// none.
    pub purpose: Option<String>,
}

impl RecipientChoice {
    pub fn section(&self) -> RecipientSection {
        match self.source {
            RecipientSource::Account(_) | RecipientSource::OtherAccount(_) => RecipientSection::YourAccounts,
        }
    }

    /// Whether the choice shows for `search`: an empty search matches
    /// every choice; otherwise its label or holder contains the text (case
    /// ignored), or its IBAN contains it with spaces ignored.
    pub fn matches(&self, search: &RecipientSearch) -> bool {
        if search.text.is_empty() {
            return true;
        }
        let contains = |field: &str| field.to_lowercase().contains(&search.text);
        contains(&self.label)
            || self.holder.as_deref().is_some_and(contains)
            || (!search.iban.is_empty() && self.iban.contains(&search.iban))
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecipientSearch {
    /// Trimmed, lower case.
    text: String,
    /// The text as an IBAN (normalised); empty if it can't be part of one.
    iban: String,
}

impl RecipientSearch {
    pub fn new(input: &str) -> Self {
        let text = input.trim().to_lowercase();
        let iban = normalize_iban(&text);
        let iban = if iban.chars().all(|c| c.is_ascii_alphanumeric()) { iban } else { String::new() };
        RecipientSearch { text, iban }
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
/// outside Kontofux with a SEPA IBAN. The sender is left out by id and by
/// IBAN; each IBAN is listed once, the first time it occurs.
pub fn recipient_choices(db: &Database, sender: Option<u64>) -> Vec<RecipientChoice> {
    let mut taken: HashSet<String> = sender.map(|id| account_ibans(db, id)).unwrap_or_default().into_iter().collect();
    let sender_holder = sender.and_then(|id| db.account(id)).and_then(holder_of);

    let own =
        db.accounts().filter(|account| Some(account.id) != sender && can_receive(account)).filter_map(|account| {
            let iban = account_ibans(db, account.id).into_iter().find(|iban| validate_iban(iban).is_ok())?;
            Some(RecipientChoice {
                source: RecipientSource::Account(account.id),
                label: account.name.clone(),
                holder: holder_of(account).or_else(|| sender_holder.clone()),
                iban,
                bic: account.bic.as_deref().and_then(|bic| validate_bic(bic).ok()),
                purpose: None,
            })
        });
    let others = db.other_accounts().iter().filter_map(|other| {
        Some(RecipientChoice {
            source: RecipientSource::OtherAccount(other.id),
            label: other.name.clone(),
            holder: sender_holder.clone(),
            iban: validate_iban(&other.iban).ok()?,
            bic: None,
            purpose: None,
        })
    });
    own.chain(others).filter(|choice| taken.insert(choice.iban.clone())).collect()
}

/// The recipient `iban` belongs to, if it is one [`recipient_choices`]
/// offers when sending from `sender`.
pub fn known_recipient(db: &Database, sender: Option<u64>, iban: &str) -> Option<RecipientChoice> {
    let iban = validate_iban(iban).ok()?;
    recipient_choices(db, sender).into_iter().find(|choice| choice.iban == iban)
}

/// Whether the account `account_id` sends transfers, and so has a
/// "Transfer To" shortcut: it is linked to a bank, in euro and not a
/// securities account.
pub fn sends_transfers(db: &Database, account_id: u64) -> bool {
    db.account_link(account_id).is_some()
        && db
            .account(account_id)
            .is_some_and(|account| account.currency() == Currency::EUR && account.account_type != AccountType::Depot)
}

/// The recipients the "Transfer To" shortcut of the account `from` offers
/// (see [`sends_transfers`]; none for an account that doesn't send any).
/// Savings accounts usually send only to their reference account: one
/// with a (valid) reference account offers only that, and nothing if it
/// can't receive a transfer. Any other account, and a savings account
/// without one, offers every own account [`recipient_choices`] lists.
///
/// Only the shortcut is restricted: the transfer form offers every
/// recipient, since banks differ.
pub fn transfer_targets(db: &Database, from: u64) -> Vec<RecipientChoice> {
    if !sends_transfers(db, from) {
        return Vec::new();
    }
    let choices = recipient_choices(db, Some(from));
    match only_target(db, from) {
        Some(reference) => choices.into_iter().filter(|choice| choice.source == reference).collect(),
        None => choices,
    }
}

/// The one recipient the shortcut of `from` is restricted to, if any: a
/// savings account's reference account.
fn only_target(db: &Database, from: u64) -> Option<RecipientSource> {
    let is_savings = db.account(from)?.account_type == AccountType::Savings;
    let reference = db.reference_account(from).filter(|_| is_savings)?;
    Some(RecipientSource::Account(reference.id))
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
    use crate::reports::OtherAccountKind;
    use crate::{AccountLink, Money};

    const GIRO: &str = "DE89370400440532013000";
    const SAVINGS: &str = "DE02120300000000202051";
    const OTHER: &str = "DE02500105170137075030";
    const AUSTRIAN: &str = "AT611904300234573201";

    struct Setup {
        db: Database,
    }

    impl Setup {
        fn new() -> Self {
            Setup { db: Database::empty() }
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
                account_id,
                connection_id: 1,
                backend_ref: None,
                iban: Some(iban.into()),
                account_number: None,
                sub_account_id: None,
                last_sync: None,
                synced_through: None,
                services: None,
                depot_synced_through: None,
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

    #[test]
    fn names_and_ibans_stay_out_of_debug_output() {
        let mut setup = Setup::new();
        setup.account("Tagesgeld", AccountType::Savings, Some(SAVINGS), Some("Erika Mustermann"));
        let debug = format!("{:?}", recipient_choices(&setup.db, None));
        for secret in ["Tagesgeld", "Erika", SAVINGS, "DE02"] {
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
