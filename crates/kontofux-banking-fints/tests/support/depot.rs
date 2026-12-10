/* support/depot.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A depot's statements as the mock bank sends them: holdings (MT 535)
//! and movements (MT 536) of the depot at the test bank.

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
