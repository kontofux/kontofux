/* add_button.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the "+" button above the transactions does for the selection shown.
// Accounts that are synchronized get their transactions from the bank, so
// there "+" starts a transfer; accounts kept by hand need "Add Transaction".

use kontofux_core::recipients::sends_transfers;
use kontofux_core::Database;

use crate::accounts::AccountFilter;
use crate::i18n::gettext;

/// What the "+" button and its menu offer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AddOptions {
    /// It adds a transaction, and has no menu: nothing shown sends transfers.
    #[default]
    Transaction,
    /// It adds a transaction; its menu has a new transfer from the account
    /// `from`.
    TransactionFirst { from: u64 },
    /// It starts a new transfer from the account `from`; its menu adds a
    /// transaction, and with `transfer_to` has "Transfer To".
    TransferFirst { from: u64, transfer_to: bool },
}

impl AddOptions {
    /// What is offered while the accounts of `filter` are shown.
    ///
    /// A transfer comes first for an account that sends transfers
    /// ([`sends_transfers`]), and for a group or all accounts if one of them
    /// does and none is kept by hand (linked to no bank). It then starts
    /// from the first that does.
    pub fn of(database: &Database, filter: AccountFilter) -> Self {
        let from = transfer_sender(database, filter);
        match (filter, from) {
            (_, None) => Self::Transaction,
            (AccountFilter::Account(_), Some(from)) => Self::TransferFirst { from, transfer_to: true },
            (AccountFilter::All | AccountFilter::Group(_), Some(from)) => {
                if shown_accounts(database, filter).all(|id| database.account_link(id).is_some()) {
                    Self::TransferFirst { from, transfer_to: false }
                } else {
                    Self::TransactionFirst { from }
                }
            }
        }
    }

    /// What pressing the button does, its name.
    pub fn label(self) -> String {
        match self {
            Self::Transaction | Self::TransactionFirst { .. } => gettext("Add Transaction"),
            Self::TransferFirst { .. } => gettext("New Transfer"),
        }
    }
}

/// The account a new transfer starts from while the accounts of `filter` are
/// shown: the first of them that sends transfers. `None` if none does: the
/// user chooses then, no other account is taken in its place.
pub fn transfer_sender(database: &Database, filter: AccountFilter) -> Option<u64> {
    shown_accounts(database, filter).find(|id| sends_transfers(database, *id))
}

/// The account New Transfer is opened from while the accounts of `filter` are
/// shown: the one that sends transfers, else the single account shown, so
/// that the form can say that it doesn't.
pub fn requested_sender(database: &Database, filter: AccountFilter) -> Option<u64> {
    transfer_sender(database, filter).or(match filter {
        AccountFilter::Account(shown) => Some(shown),
        AccountFilter::All | AccountFilter::Group(_) => None,
    })
}

/// The accounts of `filter`, in the sidebar's order.
fn shown_accounts(database: &Database, filter: AccountFilter) -> impl Iterator<Item = u64> + '_ {
    database.account_groups.iter().flat_map(move |group| {
        group.accounts.iter().map(|account| account.id).filter(move |id| match filter {
            AccountFilter::All => true,
            AccountFilter::Account(selected) => *id == selected,
            AccountFilter::Group(selected) => group.id == selected,
        })
    })
}

#[cfg(test)]
mod tests {
    use kontofux_core::test_support::no_bank_services;
    use kontofux_core::{
        offline_demo, AccountServices, AccountType, Availability, BackendId, BankAccount, Currency, LinkDecision, Money,
    };

    use super::*;
    use crate::payment_dialog::{cannot_send_text, sender_accounts};

    /// A database with groups of accounts, each linked to a FinTS login or
    /// kept by hand.
    struct Accounts {
        database: Database,
        connection: u64,
    }

    impl Accounts {
        fn new() -> Self {
            let mut database = Database::empty();
            let backend = BackendId::new(offline_demo::BACKEND_ID).unwrap();
            let kind = offline_demo::connection_kind();
            let connection = database.add_bank_connection("Bank".into(), kind, backend, Some("login".into()));
            Accounts { database, connection }
        }

        fn by_hand(&mut self, group: &str, kind: AccountType) -> u64 {
            self.database.add_account(group, "By Hand".into(), kind, Money::zero(Currency::EUR))
        }

        /// An account linked to the bank, which offers `transfers` for it.
        fn linked(&mut self, group: &str, kind: AccountType, transfers: Availability) -> u64 {
            let id = self.by_hand(group, kind);
            let account = BankAccount { account_number: Some(id.to_string()), ..BankAccount::default() };
            let link = [(account.clone(), LinkDecision::Link(id))];
            self.database.link_bank_accounts(self.connection, &link).unwrap();
            let services = AccountServices { transfers, ..no_bank_services() };
            assert!(self.database.set_link_services(self.connection, &account, services));
            id
        }

        fn group(&self, name: &str) -> AccountFilter {
            AccountFilter::Group(self.database.account_groups.iter().find(|group| group.name == name).unwrap().id)
        }

        fn options(&self, filter: AccountFilter) -> AddOptions {
            AddOptions::of(&self.database, filter)
        }
    }

    #[test]
    fn a_single_account_decides_by_whether_it_sends_transfers() {
        let mut accounts = Accounts::new();
        let giro = accounts.linked("Bank", AccountType::Checking, Availability::Offered);
        let unknown = accounts.linked("Bank", AccountType::Savings, Availability::BankDecides);
        let card = accounts.linked("Bank", AccountType::CreditCard, Availability::NotOffered);
        let depot = accounts.linked("Bank", AccountType::Depot, Availability::Offered);
        let wallet = accounts.by_hand("Bank", AccountType::Cash);
        let first = |from| AddOptions::TransferFirst { from, transfer_to: true };
        for (name, id, expected) in [
            ("sends transfers", giro, first(giro)),
            ("the bank decides", unknown, first(unknown)),
            ("the bank offers none", card, AddOptions::Transaction),
            ("a securities account", depot, AddOptions::Transaction),
            ("kept by hand", wallet, AddOptions::Transaction),
            ("gone", 999, AddOptions::Transaction),
        ] {
            assert_eq!(accounts.options(AccountFilter::Account(id)), expected, "{name}");
        }
    }

    #[test]
    fn several_accounts_start_a_transfer_only_if_none_is_kept_by_hand() {
        let mut accounts = Accounts::new();
        accounts.linked("Online", AccountType::CreditCard, Availability::NotOffered);
        let giro = accounts.linked("Online", AccountType::Checking, Availability::Offered);
        accounts.linked("Online", AccountType::Checking, Availability::Offered);
        accounts.linked("Cards", AccountType::CreditCard, Availability::NotOffered);
        // The first that sends, not the first.
        let transfer = AddOptions::TransferFirst { from: giro, transfer_to: false };
        assert_eq!(accounts.options(accounts.group("Online")), transfer);
        assert_eq!(accounts.options(accounts.group("Cards")), AddOptions::Transaction);
        assert_eq!(accounts.options(AccountFilter::All), transfer);

        accounts.by_hand("Wallet", AccountType::Cash);
        assert_eq!(accounts.options(AccountFilter::All), AddOptions::TransactionFirst { from: giro });
        assert_eq!(accounts.options(accounts.group("Wallet")), AddOptions::Transaction);
        assert_eq!(accounts.options(accounts.group("Online")), transfer, "only its own accounts count");
    }

    #[test]
    fn a_transfer_never_starts_from_an_account_that_is_not_shown() {
        let mut accounts = Accounts::new();
        let wallet = accounts.by_hand("Wallet", AccountType::Cash);
        let giro = accounts.linked("Bank", AccountType::Checking, Availability::Offered);
        let savings = accounts.linked("Bank", AccountType::Savings, Availability::Offered);
        let sender = |filter| transfer_sender(&accounts.database, filter);
        assert_eq!(sender(AccountFilter::Account(savings)), Some(savings));
        assert_eq!(sender(AccountFilter::Account(wallet)), None);
        assert_eq!(sender(accounts.group("Wallet")), None);
        assert_eq!(sender(AccountFilter::All), Some(giro));
        assert_eq!(transfer_sender(&Database::empty(), AccountFilter::All), None);
    }

    /// Regression: the form offered accounts the "+" button wouldn't start a
    /// transfer from, and the bank would have refused.
    #[test]
    fn the_transfer_form_offers_the_accounts_that_send_transfers_and_says_which_does_not() {
        let mut accounts = Accounts::new();
        let wallet = accounts.by_hand("Wallet", AccountType::Cash);
        let giro = accounts.linked("Bank", AccountType::Checking, Availability::Offered);
        let card = accounts.linked("Bank", AccountType::CreditCard, Availability::NotOffered);
        let depot = accounts.linked("Bank", AccountType::Depot, Availability::Offered);
        let savings = accounts.linked("Bank", AccountType::Savings, Availability::BankDecides);
        let database = &accounts.database;

        let offered: Vec<u64> = sender_accounts(database).into_iter().map(|(id, _, _)| id).collect();
        assert_eq!(offered, [giro, savings]);

        for id in [wallet, card, depot] {
            let requested = requested_sender(database, AccountFilter::Account(id));
            assert_eq!(requested, Some(id));
            let text = cannot_send_text(database, requested).expect("said why none is selected");
            assert_eq!(text, "Transfers can't be sent from “By Hand”.");
        }
        for filter in [AccountFilter::Account(giro), AccountFilter::Account(savings), AccountFilter::All] {
            let requested = requested_sender(database, filter);
            assert!(requested.is_some_and(|id| offered.contains(&id)), "{filter:?}");
            assert_eq!(cannot_send_text(database, requested), None, "{filter:?}");
        }
        assert_eq!(requested_sender(database, accounts.group("Wallet")), None);
        assert_eq!(cannot_send_text(database, None), None);
    }

    #[test]
    fn the_name_says_what_pressing_it_does() {
        assert_eq!(AddOptions::Transaction.label(), "Add Transaction");
        assert_eq!(AddOptions::TransactionFirst { from: 1 }.label(), "Add Transaction");
        assert_eq!(AddOptions::TransferFirst { from: 1, transfer_to: true }.label(), "New Transfer");
    }
}
