/* support/depot.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A depot's statements as the mock bank sends them: holdings (MT 535)
//! and movements (MT 536) of the depot at the test bank, and how the app
//! asks for them.

use kontofux_banking::types::{AccountData, AccountFetch, AccountRef, DateRange, FetchRequest, RemoteAccount};
use kontofux_banking::{BankBackend, BankError, SetupRequest, SetupResponse, Validate};
use kontofux_fints_testkit::fixtures;
use kontofux_model::Date;

use super::app::{answers, connection, App};

/// The depot's account: national number `9900000001` at the test bank.
pub const DEPOT_IBAN: &str = "DE97000000009900000001";
pub const DEPOT_NUMBER: &str = "9900000001";

/// The first message of an MT 535: a share with the bank's details and a
/// fund valued in euro and in dollars; page `page` ("1/MORE", "1/ONLY").
pub fn shares_and_fund(page: &str, total: &str) -> String {
    format!(
        "\r\n:16R:GENL\r\n:28E:{page}\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n:98C::STAT//20261203173000\r\n\
:22F::STTY//CUST\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n:16S:GENL\r\n\
:16R:FIN\r\n:35B:ISIN DE0005140008\r\n/DE/514000\r\nBeispiel AG Namensaktien\r\n\
:90B::MRKT//ACTU/EUR123,45\r\n:98A::PRIC//20261202\r\n:93B::AGGR//UNIT/25,5\r\n\
:16R:SUBBAL\r\n:93C::TAVI//UNIT/AVAI/25,5\r\n:16S:SUBBAL\r\n:19A::HOLD//EUR3147,98\r\n\
:70E::HOLD//1STK+111+00081+DE+20250115\r\n2101,2+EUR\r\n:16S:FIN\r\n\
:16R:FIN\r\n:35B:/DE/A0RPWH\r\nBeispiel Weltfonds\r\n:90B::INDC//ACTU/USD45,6789\r\n\
:93B::AGGR//UNIT/12,345\r\n:16R:SUBBAL\r\n:93C::TAVI//UNIT/AVAI/12,345\r\n:16S:SUBBAL\r\n\
:19A::HOLD//EUR531,47\r\n:19A::HOLD//USD563,91\r\n:92B::EXCH//USD/EUR/0,94248\r\n:16S:FIN\r\n\
{total}-"
    )
}

/// The second message: a bond held as a nominal amount at a percent price.
pub fn bond(page: &str, total: &str) -> String {
    format!(
        "\r\n:16R:GENL\r\n:28E:{page}\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n:98A::STAT//20261203\r\n\
:22F::STTY//CUST\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n:16S:GENL\r\n\
:16R:FIN\r\n:35B:ISIN XS1234567896\r\nBeispiel Finance 4,25% 2024(2031)\r\n:90A::MRKT//PRCT/101,375\r\n\
:93B::AGGR//FAMT/5000,\r\n:16R:SUBBAL\r\n:93C::TAVI//FAMT/AVAI/5000,\r\n:16S:SUBBAL\r\n\
:19A::HOLD//EUR5068,75\r\n:70E::HOLD//1EUR+141+00024+DE+20240301+20310301\r\n299,5++4,25\r\n:16S:FIN\r\n\
{total}-"
    )
}

pub fn total(value: &str) -> String {
    format!(":16R:ADDINFO\r\n:19A::HOLP//EUR{value}\r\n:16S:ADDINFO\r\n")
}

/// An MT 536 of November: a purchase, a sale the bank reversed, a bond
/// received in a corporate action.
pub const MOVEMENTS: &str = "\r\n:16R:GENL\r\n:28E:1/ONLY\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n\
:69A::STAT//20261101/20261130\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n:16S:GENL\r\n\
:16R:FIN\r\n:35B:ISIN DE0005140008\r\n/DE/514000\r\nBeispiel AG Namensaktien\r\n:90B::MRKT//ACTU/EUR120,\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//UNIT/15,5\r\n\
:19A::PSTA//NEUR1860,\r\n:22F::TRAN//SETT\r\n:22H::REDE//RECE\r\n:22H::PAYM//FREE\r\n\
:98C::ESET//20261110091512\r\n:98A::SETT//20261112\r\n:70E::TRDE//Kauf ueber XETRA\r\nOrdernummer 4711\r\n\
:16S:TRANSDET\r\n:16S:TRAN\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//UNIT/2,\r\n\
:19A::PSTA//EUR250,\r\n:22F::TRAN//SETT\r\n:22H::REDE//DELI\r\n:22H::PAYM//FREE\r\n:98A::ESET//20261120\r\n\
:98A::SETT//20261124\r\n:25D::MOVE//REVE\r\n:16S:TRANSDET\r\n:16S:TRAN\r\n:16S:FIN\r\n\
:16R:FIN\r\n:35B:ISIN XS1234567896\r\nBeispiel Finance 4,25% 2024(2031)\r\n:90A::MRKT//PRCT/101,\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//FAMT/2000,\r\n\
:19A::PSTA//NEUR2020,\r\n:22F::TRAN//CORP\r\n:22H::REDE//RECE\r\n:22H::PAYM//FREE\r\n:98A::ESET//20261116\r\n\
:16S:TRANSDET\r\n:16S:TRAN\r\n:16S:FIN\r\n-";

/// The head of a statement of holdings, after its page.
const HEAD: &str = ":13A::STAT//001\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n:98C::PREP//20261204120000\r\n\
:98A::STAT//20261203\r\n:22F::STTY//CUST\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n:16S:GENL\r\n";

/// A share of which a part is blocked; a bond with accrued interest, also
/// in another currency; an option; a security to be delivered; one with a
/// name only and no currency; and parts whose totals don't add up.
pub fn detailed_holdings() -> String {
    let first = format!(
        "\r\n:16R:GENL\r\n:28E:1/MORE\r\n{HEAD}\
:16R:FIN\r\n:35B:ISIN DE0005140008\r\n/DE/514000\r\nBeispiel AG Namensaktien\r\n:90B::INDC//ACTU/EUR123,45\r\n\
:94B::PRIC//LMAR/XETR\r\n:98C::PRIC//20261203173000\r\n:93B::AGGR//UNIT/25,5\r\n\
:16R:SUBBAL\r\n:93C::TAVI//UNIT/AVAI/20,5\r\n:94C::SAFE//DE\r\n:70C::SUBB//1DK-0001\r\n21+Clearstream Frankfurt\r\n\
:16S:SUBBAL\r\n:16R:SUBBAL\r\n:93C::BLOK//UNIT/NAVL/5,\r\n:94C::SAFE//DE\r\n:70C::SUBB//1DK-0002\r\n\
21+Clearstream Frankfurt+20270630\r\n3Verpfaendet fuer Darlehen\r\n4bis zur Rueckzahlung\r\n:16S:SUBBAL\r\n\
:19A::HOLD//EUR3147,98\r\n:70E::HOLD//1STK+111+00081+DE+20250115\r\n2101,2+EUR\r\n:16S:FIN\r\n\
:16R:ADDINFO\r\n:19A::HOLP//EUR3147,98\r\n:16S:ADDINFO\r\n-"
    );
    let second = format!(
        "\r\n:16R:GENL\r\n:28E:2/LAST\r\n{HEAD}\
:16R:FIN\r\n:35B:ISIN XS1234567896\r\nBeispiel Finance 4,25% 2024(2031)\r\n:90A::MRKT//PRCT/101,375\r\n\
:94B::PRIC//VEND/WMDATEN\r\n:98A::PRIC//20261202\r\n:93B::AGGR//FAMT/5000,\r\n\
:16R:SUBBAL\r\n:93C::TAVI//FAMT/AVAI/5000,\r\n:16S:SUBBAL\r\n:99A::DAAC//117\r\n:19A::HOLD//EUR5068,75\r\n\
:19A::HOLD//USD5372,875\r\n:19A::ACRU//EUR68,12\r\n:19A::ACRU//USD72,2\r\n:92B::EXCH//USD/EUR/0,94248\r\n\
:70E::HOLD//1EUR+141+00024+LU+20240301+20310301\r\n299,5++4,25\r\n:16S:FIN\r\n\
:16R:FIN\r\n:35B:/DE/TEST04\r\nBTX Put\r\n:93B::AGGR//UNIT/2,\r\n:16R:SUBBAL\r\n:93C::TAVI//UNIT/AVAI/2,\r\n\
:16S:SUBBAL\r\n:70E::HOLD//1KON+857+00170+DE+20260302+20270618\r\n2312,4+EUR\r\n\
3P+202706+2+100+BTX+514000\r\n4DE0005140008+17,5+EUR\r\n:16S:FIN\r\n\
:16R:FIN\r\n:35B:Unbekannte Anleihe\r\n:90A::INDC//PRCT/98,5\r\n:93B::AGGR//FAMT/1000,\r\n\
:16R:SUBBAL\r\n:93C::BLOK//FAMT/NAVL/1000,\r\n:94C::SAFE//CH\r\n:16S:SUBBAL\r\n:99A::DAAC//12\r\n:16S:FIN\r\n\
:16R:ADDINFO\r\n:19A::HOLP//USD5372,87\r\n:16S:ADDINFO\r\n-"
    );
    first + &second
}

/// A bond sold with accrued interest at a given time, with the holding
/// before and after it, and a movement without a date.
pub const SALES: &str = "\r\n:16R:GENL\r\n:28E:1/ONLY\r\n:13A::STAT//008\r\n:20C::SEME//NONREF\r\n:23G:NEWM\r\n\
:98A::PREP//20261201\r\n:69A::STAT//20261101/20261130\r\n:97A::SAFE//00000000/9900000001\r\n:17B::ACTI//Y\r\n\
:16S:GENL\r\n:16R:FIN\r\n:35B:/DE/TEST09\r\nBeispiel Energie Anleihe\r\n:90A::INDC//PRCT/102,\r\n\
:94B::PRIC//LMAR/XSTU\r\n:98A::PRIC//20261119\r\n:93B::FIOP//FAMT/10000,\r\n:93B::FICL//FAMT/6000,\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//FAMT/4000,\r\n\
:99A::DAAC//112\r\n:19A::PSTA//EUR4080,\r\n:19A::ACRU//EUR43,56\r\n:22F::TRAN//SETT\r\n:22H::REDE//DELI\r\n\
:22H::PAYM//APMT\r\n:98C::ESET//20261119091512\r\n:98A::SETT//20261121\r\n:16S:TRANSDET\r\n:16S:TRAN\r\n\
:16R:TRAN\r\n:16R:LINK\r\n:20C::RELA//NONREF\r\n:16S:LINK\r\n:16R:TRANSDET\r\n:36B::PSTA//FAMT/500,\r\n\
:19A::PSTA//EUR510,005\r\n:19A::ACRU//EUR5,4\r\n:22F::TRAN//COLL\r\n:22H::REDE//DELI\r\n:22H::PAYM//APMT\r\n\
:98A::ESET//20261120\r\n:70E::TRDE//Sicherheit\r\n:16S:TRANSDET\r\n:16S:TRAN\r\n:16S:FIN\r\n-";

/// The login's accounts, as the setup lists them.
pub fn accounts(app: &mut App) -> Vec<RemoteAccount> {
    let request = SetupRequest::RefreshAccounts { connection: connection() };
    let response = app.run(|script| answers(script, &[fixtures::PIN]), |backend, op| backend.setup(op, &request));
    match response {
        Ok(SetupResponse::Accounts(accounts)) => accounts,
        other => panic!("not accounts: {other:?}"),
    }
}

pub fn depot_account(app: &mut App) -> RemoteAccount {
    let accounts = accounts(app);
    accounts.into_iter().find(|account| account.reference.account_number.as_deref() == Some(DEPOT_NUMBER)).unwrap()
}

/// November, as the movements are asked for.
pub fn november() -> DateRange {
    DateRange { from: Date::new(2026, 11, 1).unwrap(), to: Date::new(2026, 11, 30) }
}

pub fn depot_fetch(account: &AccountRef, holdings: bool, movements: Option<DateRange>) -> AccountFetch {
    AccountFetch {
        account: account.clone(),
        balances: false,
        transactions: None,
        holdings,
        pending_list: true,
        depot_movements: movements,
    }
}

/// Fetches `fetch`, answering the PIN and a TAN for each page a bank that
/// wants one may send.
pub fn fetch(app: &mut App, accounts: Vec<AccountFetch>) -> Vec<Result<AccountData, BankError>> {
    fetch_all(
        app,
        FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts,
            movements_without_tan: false,
            statements: vec![],
        },
    )
}

/// [`fetch`] as a synchronization of all accounts asks.
pub fn fetch_without_tan(app: &mut App, accounts: Vec<AccountFetch>) -> Vec<Result<AccountData, BankError>> {
    fetch_all(
        app,
        FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts,
            movements_without_tan: true,
            statements: vec![],
        },
    )
}

fn fetch_all(app: &mut App, request: FetchRequest) -> Vec<Result<AccountData, BankError>> {
    let results = app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN, fixtures::TAN, fixtures::TAN, fixtures::TAN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &request),
    );
    let results = results.unwrap().accounts;
    for result in &results {
        assert!(result.validate().is_ok(), "what the backend sends is valid: {result:?}");
    }
    results.into_iter().map(|result| result.outcome).collect()
}
