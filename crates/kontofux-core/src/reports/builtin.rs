/* builtin.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What ships with Kontofux: the default category tree and the built-in
// rules. Built-in rules live in code, not in the database, so improvements
// reach existing users; the user can switch each one off
// (`ReportSettings::disabled_builtin_rules`), and they target category keys,
// so they stop applying when the user deletes the category.

use super::model::{BuiltinCategory, Category, CategoryColor, CategoryRole, Direction};

impl BuiltinCategory {
    /// The English name, also the translation's msgid in the UI (which
    /// shows it translated until the user renames the category).
    pub fn label(self) -> &'static str {
        use BuiltinCategory::*;
        match self {
            Income => "Income",
            Salary => "Salary",
            Benefits => "Benefits",
            InterestDividends => "Interest & Dividends",
            Refunds => "Refunds",
            OtherIncome => "Other Income",
            Housing => "Housing",
            RentMortgage => "Rent & Mortgage",
            EnergyUtilities => "Energy & Utilities",
            InternetPhone => "Internet & Phone",
            BroadcastingFee => "Broadcasting Fee",
            Household => "Household",
            Groceries => "Groceries",
            Supermarket => "Supermarket",
            Drugstore => "Drugstore",
            EatingOut => "Eating Out",
            Mobility => "Mobility",
            FuelCharging => "Fuel & Charging",
            PublicTransport => "Public Transport",
            Car => "Car",
            TaxiSharing => "Taxi & Sharing",
            Insurance => "Insurance",
            Health => "Health",
            Pharmacy => "Pharmacy",
            Doctors => "Doctors",
            Shopping => "Shopping",
            Clothing => "Clothing",
            Electronics => "Electronics",
            OnlineShopping => "Online Shopping",
            Subscriptions => "Subscriptions & Media",
            Leisure => "Leisure",
            SportHobbies => "Sport & Hobbies",
            Travel => "Travel",
            CultureEvents => "Culture & Events",
            ChildrenFamily => "Children & Family",
            Education => "Education",
            Cash => "Cash",
            GiftsDonations => "Gifts & Donations",
            TaxesFees => "Taxes & Fees",
            Taxes => "Taxes",
            BankFees => "Bank Fees",
            SavingsInvestments => "Savings & Investments",
            Other => "Other",
            Transfers => "Transfers",
            OwnAccounts => "Own Accounts",
            CreditCardStatement => "Credit Card Statement",
        }
    }

    /// The top-level category this one belongs to in the default tree.
    pub fn parent(self) -> Option<BuiltinCategory> {
        use BuiltinCategory::*;
        Some(match self {
            Salary | Benefits | InterestDividends | Refunds | OtherIncome => Income,
            RentMortgage | EnergyUtilities | InternetPhone | BroadcastingFee | Household => Housing,
            Supermarket | Drugstore => Groceries,
            FuelCharging | PublicTransport | Car | TaxiSharing => Mobility,
            Pharmacy | Doctors => Health,
            Clothing | Electronics | OnlineShopping => Shopping,
            SportHobbies | Travel | CultureEvents => Leisure,
            Taxes | BankFees => TaxesFees,
            OwnAccounts | CreditCardStatement => Transfers,
            Income | Housing | Groceries | EatingOut | Mobility | Insurance | Health | Shopping | Subscriptions
            | Leisure | ChildrenFamily | Education | Cash | GiftsDonations | TaxesFees | SavingsInvestments | Other
            | Transfers => return None,
        })
    }

    /// The default role: the top-level category's.
    pub fn role(self) -> CategoryRole {
        match self.parent().unwrap_or(self) {
            BuiltinCategory::Income => CategoryRole::Income,
            BuiltinCategory::SavingsInvestments => CategoryRole::Saving,
            BuiltinCategory::Transfers => CategoryRole::Excluded,
            _ => CategoryRole::Spending,
        }
    }

    /// The default colour: the top-level category's. Red is left to the
    /// user, since reports use it for warnings.
    pub fn default_color(self) -> CategoryColor {
        use BuiltinCategory::*;
        match self.parent().unwrap_or(self) {
            Income | Leisure | SavingsInvestments => CategoryColor::Green,
            Housing | Education => CategoryColor::Blue,
            Groceries | Health => CategoryColor::Teal,
            EatingOut | Subscriptions => CategoryColor::Orange,
            Mobility | GiftsDonations => CategoryColor::Purple,
            Shopping | ChildrenFamily => CategoryColor::Pink,
            Insurance | TaxesFees => CategoryColor::Brown,
            Cash => CategoryColor::Yellow,
            _ => CategoryColor::Slate,
        }
    }
}

/// The default category tree with ids `1..`, in [`BuiltinCategory::ALL`]'s
/// order (parents before their children).
pub(crate) fn default_categories() -> Vec<Category> {
    let id_of = |key: BuiltinCategory| key as u64 + 1;
    BuiltinCategory::ALL
        .iter()
        .map(|&key| Category {
            id: id_of(key),
            parent_id: key.parent().map(id_of),
            builtin: Some(key),
            name: None,
            role: key.role(),
            color: key.default_color(),
        })
        .collect()
}

/// A rule that ships with Kontofux (see [`builtin_rules`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinRule {
    /// Stable id, kept in `ReportSettings::disabled_builtin_rules`.
    pub id: &'static str,
    pub target: BuiltinCategory,
    pub matcher: BuiltinMatcher,
    /// Only money in or out; `None` for both (a refund then lowers the
    /// spending in its category).
    pub direction: Option<Direction>,
}

/// What a [`BuiltinRule`] looks for. Texts are matched like a user rule's
/// "contains" (normalised, whole words).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinMatcher {
    /// In the counterparty or the purpose.
    Text(&'static str),
    /// In the counterparty only (short or ambiguous names).
    Counterparty(&'static str),
    /// The whole counterparty, normalised (names that would be initials
    /// or numbers inside other names, like "H&M").
    CounterpartyIs(&'static str),
    /// In the booking text or the purpose.
    BookingText(&'static str),
    /// The bank transaction code ("Geschäftsvorfallcode").
    TransactionCode(&'static str),
    /// The SEPA purpose code.
    PurposeCode(&'static str),
    /// In the counterparty, purpose or booking text, and only while the
    /// user has a credit card account (whose own bookings would otherwise
    /// count twice).
    CardStatement(&'static str),
}

impl BuiltinMatcher {
    /// The text or code it looks for.
    pub fn needle(self) -> &'static str {
        match self {
            BuiltinMatcher::Text(s)
            | BuiltinMatcher::Counterparty(s)
            | BuiltinMatcher::CounterpartyIs(s)
            | BuiltinMatcher::BookingText(s)
            | BuiltinMatcher::TransactionCode(s)
            | BuiltinMatcher::PurposeCode(s)
            | BuiltinMatcher::CardStatement(s) => s,
        }
    }
}

/// The built-in rules, tried after the user's. Among themselves the more
/// specific one wins (codes and a direction weigh more than a text alone,
/// a longer text more than a shorter one: "Aldi Talk" before "Aldi").
pub fn builtin_rules() -> &'static [BuiltinRule] {
    BUILTIN_RULES
}

const fn text(id: &'static str, target: BuiltinCategory, needle: &'static str) -> BuiltinRule {
    BuiltinRule { id, target, matcher: BuiltinMatcher::Text(needle), direction: None }
}

const fn party(id: &'static str, target: BuiltinCategory, needle: &'static str) -> BuiltinRule {
    BuiltinRule { id, target, matcher: BuiltinMatcher::Counterparty(needle), direction: None }
}

const fn exact(id: &'static str, target: BuiltinCategory, name: &'static str) -> BuiltinRule {
    BuiltinRule { id, target, matcher: BuiltinMatcher::CounterpartyIs(name), direction: None }
}

const fn with(rule: BuiltinRule, direction: Direction) -> BuiltinRule {
    BuiltinRule { direction: Some(direction), ..rule }
}

const fn code(id: &'static str, target: BuiltinCategory, code: &'static str, direction: Direction) -> BuiltinRule {
    BuiltinRule { id, target, matcher: BuiltinMatcher::TransactionCode(code), direction: Some(direction) }
}

const fn booking(id: &'static str, target: BuiltinCategory, needle: &'static str, direction: Direction) -> BuiltinRule {
    BuiltinRule { id, target, matcher: BuiltinMatcher::BookingText(needle), direction: Some(direction) }
}

const fn card(id: &'static str, needle: &'static str) -> BuiltinRule {
    BuiltinRule {
        id,
        target: BuiltinCategory::CreditCardStatement,
        matcher: BuiltinMatcher::CardStatement(needle),
        direction: None,
    }
}

const BUILTIN_RULES: &[BuiltinRule] = {
    use BuiltinCategory::*;
    use Direction::{In, Out};
    &[
        // Income.
        code("salary-gvc-153", Salary, "153", In),
        code("salary-gvc-053", Salary, "053", In),
        BuiltinRule {
            id: "salary-sala",
            target: Salary,
            matcher: BuiltinMatcher::PurposeCode("SALA"),
            direction: Some(In),
        },
        BuiltinRule {
            id: "salary-pens",
            target: Salary,
            matcher: BuiltinMatcher::PurposeCode("PENS"),
            direction: Some(In),
        },
        with(text("salary-gehalt", Salary, "Gehalt"), In),
        with(text("salary-lohn", Salary, "Lohn"), In),
        with(text("salary-bezuege", Salary, "Bezüge"), In),
        with(text("benefits-kindergeld", Benefits, "Kindergeld"), In),
        with(text("benefits-familienkasse", Benefits, "Familienkasse"), In),
        with(text("benefits-elterngeld", Benefits, "Elterngeld"), In),
        with(text("benefits-wohngeld", Benefits, "Wohngeld"), In),
        with(text("benefits-jobcenter", Benefits, "Jobcenter"), In),
        with(text("benefits-arbeitsagentur", Benefits, "Bundesagentur für Arbeit"), In),
        with(text("interest-zinsen", InterestDividends, "Zinsen"), In),
        with(text("interest-zinsgutschrift", InterestDividends, "Zinsgutschrift"), In),
        with(text("interest-habenzinsen", InterestDividends, "Habenzinsen"), In),
        with(text("interest-dividende", InterestDividends, "Dividende"), In),
        with(text("interest-ertragsgutschrift", InterestDividends, "Ertragsgutschrift"), In),
        with(text("interest-ausschuettung", InterestDividends, "Ausschüttung"), In),
        // Housing.
        with(text("rent-miete", RentMortgage, "Miete"), Out),
        with(text("rent-kaltmiete", RentMortgage, "Kaltmiete"), Out),
        with(text("rent-warmmiete", RentMortgage, "Warmmiete"), Out),
        with(text("rent-hausverwaltung", RentMortgage, "Hausverwaltung"), Out),
        with(text("rent-vonovia", RentMortgage, "Vonovia"), Out),
        with(text("rent-darlehen", RentMortgage, "Baufinanzierung"), Out),
        text("energy-stadtwerke", EnergyUtilities, "Stadtwerke"),
        text("energy-strom", EnergyUtilities, "Strom"),
        text("energy-nebenkosten", EnergyUtilities, "Nebenkosten"),
        text("energy-vattenfall", EnergyUtilities, "Vattenfall"),
        party("energy-eon", EnergyUtilities, "E.ON"),
        text("energy-enbw", EnergyUtilities, "EnBW"),
        party("energy-rwe", EnergyUtilities, "RWE"),
        text("energy-naturstrom", EnergyUtilities, "Naturstrom"),
        text("energy-lichtblick", EnergyUtilities, "LichtBlick"),
        text("energy-tibber", EnergyUtilities, "Tibber"),
        text("energy-ostrom", EnergyUtilities, "Ostrom"),
        text("energy-eprimo", EnergyUtilities, "eprimo"),
        text("energy-mainova", EnergyUtilities, "Mainova"),
        text("energy-gasag", EnergyUtilities, "GASAG"),
        text("phone-telekom", InternetPhone, "Telekom"),
        text("phone-vodafone", InternetPhone, "Vodafone"),
        party("phone-o2", InternetPhone, "o2"),
        text("phone-telefonica", InternetPhone, "Telefonica"),
        // "1&1" is "1 1" normalised, as in "Whg. 1/1": only the whole
        // name, or with its company names.
        exact("phone-1und1", InternetPhone, "1&1"),
        party("phone-1und1-telecom", InternetPhone, "1&1 Telecom"),
        party("phone-1und1-internet", InternetPhone, "1&1 Internet"),
        party("phone-1und1-versatel", InternetPhone, "1&1 Versatel"),
        text("phone-1und1-web", InternetPhone, "1und1"),
        text("phone-congstar", InternetPhone, "congstar"),
        text("phone-aldi-talk", InternetPhone, "Aldi Talk"),
        text("phone-fraenk", InternetPhone, "fraenk"),
        text("phone-freenet", InternetPhone, "freenet"),
        text("phone-mobilcom", InternetPhone, "mobilcom"),
        text("phone-pyur", InternetPhone, "PYUR"),
        text("phone-netcologne", InternetPhone, "NetCologne"),
        text("broadcasting-rundfunk", BroadcastingFee, "Rundfunk"),
        text("broadcasting-beitragsservice", BroadcastingFee, "Beitragsservice"),
        text("household-ikea", Household, "IKEA"),
        party("household-obi", Household, "OBI"),
        // Also the art school, its university and foundation.
        party("household-bauhaus", Household, "Bauhaus"),
        text("education-bauhaus-uni", Education, "Bauhaus-Universität"),
        text("culture-bauhaus-stiftung", CultureEvents, "Stiftung Bauhaus"),
        text("household-hornbach", Household, "Hornbach"),
        text("household-toom", Household, "toom Baumarkt"),
        text("household-hagebau", Household, "hagebau"),
        text("household-poco", Household, "POCO"),
        text("household-xxxlutz", Household, "XXXLutz"),
        text("household-jysk", Household, "JYSK"),
        party("household-tedi", Household, "TEDi"),
        // Groceries.
        text("supermarket-rewe", Supermarket, "REWE"),
        text("supermarket-edeka", Supermarket, "EDEKA"),
        text("supermarket-aldi", Supermarket, "ALDI"),
        text("supermarket-lidl", Supermarket, "LIDL"),
        // "netto" is also a common word ("Rechnung … netto 500,00").
        party("supermarket-netto", Supermarket, "Netto"),
        text("supermarket-netto-marken", Supermarket, "Netto Marken"),
        text("supermarket-penny", Supermarket, "PENNY"),
        text("supermarket-kaufland", Supermarket, "Kaufland"),
        text("supermarket-globus", Supermarket, "Globus"),
        text("supermarket-tegut", Supermarket, "tegut"),
        // Also a first name ("Norma Schulz").
        exact("supermarket-norma", Supermarket, "NORMA"),
        party("supermarket-norma-filiale", Supermarket, "NORMA Filiale"),
        party("supermarket-norma-gmbh", Supermarket, "NORMA Lebensmittelfilialbetrieb"),
        text("supermarket-marktkauf", Supermarket, "Marktkauf"),
        text("supermarket-famila", Supermarket, "famila"),
        text("supermarket-nahkauf", Supermarket, "nahkauf"),
        text("supermarket-denns", Supermarket, "denns BioMarkt"),
        text("supermarket-alnatura", Supermarket, "Alnatura"),
        text("supermarket-bio-company", Supermarket, "Bio Company"),
        text("supermarket-picnic", Supermarket, "Picnic"),
        text("supermarket-flink", Supermarket, "Flink"),
        text("supermarket-knuspr", Supermarket, "Knuspr"),
        text("drugstore-dm", Drugstore, "dm-drogerie"),
        party("drugstore-dm-filiale", Drugstore, "DM Fil"),
        // Also a surname ("Miete Fam. Rossmann").
        party("drugstore-rossmann", Drugstore, "Rossmann"),
        text("drugstore-mueller", Drugstore, "Müller Drogerie"),
        text("drugstore-budni", Drugstore, "Budni"),
        // Eating out.
        text("eating-mcdonalds", EatingOut, "McDonald's"),
        text("eating-mcdonalds-plain", EatingOut, "McDonalds"),
        text("eating-burger-king", EatingOut, "Burger King"),
        party("eating-kfc", EatingOut, "KFC"),
        text("eating-starbucks", EatingOut, "Starbucks"),
        text("eating-lieferando", EatingOut, "Lieferando"),
        party("eating-wolt", EatingOut, "Wolt"),
        text("eating-uber-eats", EatingOut, "Uber Eats"),
        text("eating-vapiano", EatingOut, "Vapiano"),
        // Also the sea ("Urlaub Nordsee").
        party("eating-nordsee", EatingOut, "Nordsee"),
        text("eating-dominos", EatingOut, "Domino's"),
        text("eating-backwerk", EatingOut, "BackWerk"),
        // Money in is rent or wages from a restaurant.
        with(text("eating-restaurant", EatingOut, "Restaurant"), Out),
        // Mobility.
        text("fuel-tankstelle", FuelCharging, "Tankstelle"),
        party("fuel-aral", FuelCharging, "Aral"),
        party("fuel-shell", FuelCharging, "Shell"),
        party("fuel-esso", FuelCharging, "Esso"),
        party("fuel-jet", FuelCharging, "JET"),
        text("fuel-totalenergies", FuelCharging, "TotalEnergies"),
        party("fuel-agip", FuelCharging, "Agip"),
        party("fuel-orlen", FuelCharging, "Orlen"),
        party("fuel-avia", FuelCharging, "AVIA"),
        text("fuel-ionity", FuelCharging, "IONITY"),
        text("fuel-enbw-mobility", FuelCharging, "EnBW mobility"),
        text("transport-deutsche-bahn", PublicTransport, "Deutsche Bahn"),
        text("transport-db-vertrieb", PublicTransport, "DB Vertrieb"),
        text("transport-db-fernverkehr", PublicTransport, "DB Fernverkehr"),
        text("transport-deutschlandticket", PublicTransport, "Deutschlandticket"),
        party("transport-bvg", PublicTransport, "BVG"),
        party("transport-mvg", PublicTransport, "MVG"),
        party("transport-hvv", PublicTransport, "HVV"),
        party("transport-rmv", PublicTransport, "RMV"),
        party("transport-vbb", PublicTransport, "VBB"),
        party("transport-kvb", PublicTransport, "KVB"),
        text("transport-flixbus", PublicTransport, "FlixBus"),
        text("transport-flixtrain", PublicTransport, "FlixTrain"),
        text("car-adac", Car, "ADAC"),
        party("car-atu", Car, "A.T.U"),
        text("car-dekra", Car, "DEKRA"),
        text("car-parkhaus", Car, "Parkhaus"),
        text("car-apcoa", Car, "APCOA"),
        text("car-easypark", Car, "EasyPark"),
        text("car-contipark", Car, "Contipark"),
        party("taxi-uber", TaxiSharing, "Uber"),
        text("taxi-free-now", TaxiSharing, "FREE NOW"),
        party("taxi-bolt", TaxiSharing, "Bolt"),
        text("taxi-share-now", TaxiSharing, "SHARE NOW"),
        text("taxi-miles", TaxiSharing, "MILES Mobility"),
        party("taxi-tier", TaxiSharing, "TIER"),
        party("taxi-lime", TaxiSharing, "Lime"),
        text("taxi-taxi", TaxiSharing, "Taxi"),
        // Insurance.
        text("insurance-versicherung", Insurance, "Versicherung"),
        text("insurance-krankenkasse", Insurance, "Krankenkasse"),
        text("insurance-allianz", Insurance, "Allianz"),
        text("insurance-huk", Insurance, "HUK-Coburg"),
        text("insurance-huk24", Insurance, "HUK24"),
        party("insurance-ergo", Insurance, "ERGO"),
        party("insurance-axa", Insurance, "AXA"),
        text("insurance-generali", Insurance, "Generali"),
        text("insurance-devk", Insurance, "DEVK"),
        text("insurance-debeka", Insurance, "Debeka"),
        text("insurance-signal-iduna", Insurance, "Signal Iduna"),
        text("insurance-tk", Insurance, "Techniker Krankenkasse"),
        party("insurance-aok", Insurance, "AOK"),
        text("insurance-barmer", Insurance, "Barmer"),
        // Health.
        text("pharmacy-apotheke", Pharmacy, "Apotheke"),
        text("pharmacy-docmorris", Pharmacy, "DocMorris"),
        text("doctors-arztpraxis", Doctors, "Arztpraxis"),
        text("doctors-zahnarzt", Doctors, "Zahnarzt"),
        text("doctors-zahnarztpraxis", Doctors, "Zahnarztpraxis"),
        text("doctors-physiotherapie", Doctors, "Physiotherapie"),
        text("doctors-dr-med", Doctors, "Dr. med."),
        // Shopping.
        text("clothing-zalando", Clothing, "Zalando"),
        // "H&M" is "h m" normalised, the initials in "H. M. Schmidt".
        exact("clothing-hm", Clothing, "H&M"),
        text("clothing-hennes-mauritz", Clothing, "Hennes & Mauritz"),
        text("clothing-primark", Clothing, "Primark"),
        party("clothing-zara", Clothing, "Zara"),
        text("clothing-tk-maxx", Clothing, "TK Maxx"),
        text("clothing-deichmann", Clothing, "Deichmann"),
        text("clothing-about-you", Clothing, "About You"),
        text("clothing-snipes", Clothing, "Snipes"),
        text("clothing-uniqlo", Clothing, "Uniqlo"),
        text("clothing-peek-cloppenburg", Clothing, "Peek & Cloppenburg"),
        text("electronics-mediamarkt", Electronics, "MediaMarkt"),
        text("electronics-media-markt", Electronics, "Media Markt"),
        party("electronics-saturn", Electronics, "Saturn"),
        text("electronics-cyberport", Electronics, "Cyberport"),
        text("electronics-notebooksbilliger", Electronics, "notebooksbilliger"),
        text("electronics-conrad", Electronics, "Conrad Electronic"),
        text("online-amazon", OnlineShopping, "Amazon"),
        text("online-amzn", OnlineShopping, "AMZN Mktp"),
        text("online-ebay", OnlineShopping, "eBay"),
        text("online-otto", OnlineShopping, "Otto GmbH"),
        text("online-temu", OnlineShopping, "Temu"),
        text("online-shein", OnlineShopping, "SHEIN"),
        text("online-aliexpress", OnlineShopping, "AliExpress"),
        text("online-etsy", OnlineShopping, "Etsy"),
        // Subscriptions and media.
        text("subscription-netflix", Subscriptions, "Netflix"),
        text("subscription-spotify", Subscriptions, "Spotify"),
        text("subscription-disney", Subscriptions, "Disney Plus"),
        text("subscription-dazn", Subscriptions, "DAZN"),
        text("subscription-sky", Subscriptions, "Sky Deutschland"),
        text("subscription-apple", Subscriptions, "Apple.com/bill"),
        text("subscription-itunes", Subscriptions, "iTunes"),
        text("subscription-audible", Subscriptions, "Audible"),
        text("subscription-amazon-prime", Subscriptions, "Amazon Prime"),
        text("subscription-prime-video", Subscriptions, "Prime Video"),
        text("subscription-youtube", Subscriptions, "YouTube Premium"),
        text("subscription-paramount", Subscriptions, "Paramount"),
        text("subscription-joyn", Subscriptions, "Joyn"),
        text("subscription-deezer", Subscriptions, "Deezer"),
        text("subscription-adobe", Subscriptions, "Adobe"),
        text("subscription-dropbox", Subscriptions, "Dropbox"),
        text("subscription-patreon", Subscriptions, "Patreon"),
        // Leisure.
        text("sport-mcfit", SportHobbies, "McFit"),
        text("sport-fitx", SportHobbies, "FitX"),
        text("sport-clever-fit", SportHobbies, "clever fit"),
        text("sport-urban-sports", SportHobbies, "Urban Sports"),
        text("sport-decathlon", SportHobbies, "Decathlon"),
        text("sport-intersport", SportHobbies, "Intersport"),
        text("sport-sportscheck", SportHobbies, "SportScheck"),
        text("sport-fitnessstudio", SportHobbies, "Fitnessstudio"),
        text("travel-booking", Travel, "Booking.com"),
        text("travel-airbnb", Travel, "Airbnb"),
        text("travel-lufthansa", Travel, "Lufthansa"),
        text("travel-eurowings", Travel, "Eurowings"),
        text("travel-ryanair", Travel, "Ryanair"),
        text("travel-easyjet", Travel, "easyJet"),
        // Also an insurer ("Condor Allgemeine Versicherungs-AG").
        party("travel-condor", Travel, "Condor"),
        party("insurance-condor", Insurance, "Condor Allgemeine"),
        party("insurance-condor-leben", Insurance, "Condor Lebensversicherung"),
        party("travel-tui", Travel, "TUI"),
        text("travel-expedia", Travel, "Expedia"),
        with(text("travel-hotel", Travel, "Hotel"), Out),
        text("culture-eventim", CultureEvents, "Eventim"),
        text("culture-ticketmaster", CultureEvents, "Ticketmaster"),
        text("culture-cinemaxx", CultureEvents, "CinemaxX"),
        text("culture-cineplex", CultureEvents, "Cineplex"),
        text("culture-kino", CultureEvents, "Kino"),
        text("culture-museum", CultureEvents, "Museum"),
        text("culture-theater", CultureEvents, "Theater"),
        // Family and education.
        with(text("family-kita", ChildrenFamily, "Kita"), Out),
        with(text("family-kindergarten", ChildrenFamily, "Kindergarten"), Out),
        text("family-mytoys", ChildrenFamily, "myToys"),
        text("family-smyths", ChildrenFamily, "Smyths Toys"),
        with(text("education-vhs", Education, "Volkshochschule"), Out),
        text("education-udemy", Education, "Udemy"),
        with(text("education-studierendenwerk", Education, "Studierendenwerk"), Out),
        with(text("education-studentenwerk", Education, "Studentenwerk"), Out),
        with(text("education-semesterbeitrag", Education, "Semesterbeitrag"), Out),
        // Cash.
        code("cash-gvc-083", Cash, "083", Out),
        booking("cash-bargeldauszahlung", Cash, "Bargeldauszahlung", Out),
        booking("cash-barauszahlung", Cash, "Barauszahlung", Out),
        booking("cash-geldautomat", Cash, "Geldautomat", Out),
        // Gifts and donations.
        with(text("donation-spende", GiftsDonations, "Spende"), Out),
        text("donation-unicef", GiftsDonations, "UNICEF"),
        text("donation-aerzte-ohne-grenzen", GiftsDonations, "Ärzte ohne Grenzen"),
        text("donation-wikimedia", GiftsDonations, "Wikimedia"),
        text("donation-greenpeace", GiftsDonations, "Greenpeace"),
        text("donation-caritas", GiftsDonations, "Caritas"),
        text("donation-diakonie", GiftsDonations, "Diakonie"),
        text("donation-sos-kinderdorf", GiftsDonations, "SOS-Kinderdorf"),
        text("donation-brot-fuer-die-welt", GiftsDonations, "Brot für die Welt"),
        text("donation-betterplace", GiftsDonations, "betterplace"),
        // Taxes and fees.
        text("taxes-finanzamt", Taxes, "Finanzamt"),
        text("taxes-bundeskasse", Taxes, "Bundeskasse"),
        text("taxes-hauptzollamt", Taxes, "Hauptzollamt"),
        with(text("fees-kontofuehrung", BankFees, "Kontoführung"), Out),
        with(text("fees-kontofuehrungsgebuehr", BankFees, "Kontoführungsgebühr"), Out),
        with(text("fees-kontoentgelt", BankFees, "Kontoentgelt"), Out),
        with(text("fees-kartengebuehr", BankFees, "Kartengebühr"), Out),
        with(text("fees-jahresgebuehr", BankFees, "Jahresgebühr"), Out),
        with(text("fees-auslandseinsatz", BankFees, "Auslandseinsatzentgelt"), Out),
        // Savings and investments.
        // Also "Sparplan Führerschein" for a grandchild, which no rule can
        // tell apart: the user files that one.
        text("savings-sparplan", SavingsInvestments, "Sparplan"),
        text("savings-wertpapiersparplan", SavingsInvestments, "Wertpapiersparplan"),
        text("savings-fondssparplan", SavingsInvestments, "Fondssparplan"),
        text("savings-etf-sparplan", SavingsInvestments, "ETF-Sparplan"),
        text("savings-sparplan-etf", SavingsInvestments, "Sparplan ETF"),
        text("savings-sparplanausfuehrung", SavingsInvestments, "Sparplanausführung"),
        text("savings-trade-republic", SavingsInvestments, "Trade Republic"),
        text("savings-scalable", SavingsInvestments, "Scalable Capital"),
        text("savings-bausparkasse", SavingsInvestments, "Bausparkasse"),
        text("savings-bausparvertrag", SavingsInvestments, "Bausparvertrag"),
        // Transfers.
        card("card-kreditkartenabrechnung", "Kreditkartenabrechnung"),
        card("card-kartenabrechnung", "Kartenabrechnung"),
        card("card-visa-abrechnung", "Visa Abrechnung"),
        card("card-mastercard-abrechnung", "Mastercard Abrechnung"),
        card("card-american-express", "American Express"),
    ]
};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::reports::text::normalize_text;

    #[test]
    fn every_key_is_listed_once_in_declaration_order() {
        for (index, key) in BuiltinCategory::ALL.iter().enumerate() {
            assert_eq!(*key as usize, index, "{key:?}");
        }
    }

    #[test]
    fn the_default_tree_has_two_levels_with_parents_first() {
        let categories = default_categories();
        let mut seen = HashSet::new();
        for category in &categories {
            if let Some(parent_id) = category.parent_id {
                let parent = categories.iter().find(|c| c.id == parent_id).expect("parent exists");
                assert!(seen.contains(&parent_id), "{category:?} comes after its parent");
                assert_eq!(parent.parent_id, None, "{category:?}: at most two levels");
                assert_eq!(category.role, parent.role, "{category:?}: children copy the role");
            }
            assert!(seen.insert(category.id), "unique id {}", category.id);
            assert_eq!(category.name, None);
            assert_ne!(category.color, CategoryColor::Red, "red is kept for warnings");
        }
        assert_eq!(categories.len(), BuiltinCategory::ALL.len());
    }

    #[test]
    fn sibling_labels_are_unique() {
        let mut seen = HashSet::new();
        for key in BuiltinCategory::ALL {
            assert!(seen.insert((key.parent(), key.label().to_lowercase())), "{key:?}");
            assert!(!key.label().is_empty() && key.label().chars().count() <= 60);
        }
    }

    #[test]
    fn roles_follow_the_top_level_category() {
        assert_eq!(BuiltinCategory::Salary.role(), CategoryRole::Income);
        assert_eq!(BuiltinCategory::SavingsInvestments.role(), CategoryRole::Saving);
        assert_eq!(BuiltinCategory::OwnAccounts.role(), CategoryRole::Excluded);
        assert_eq!(BuiltinCategory::Supermarket.role(), CategoryRole::Spending);
    }

    #[test]
    fn builtin_rules_have_unique_ids_and_usable_needles() {
        let mut ids = HashSet::new();
        let mut needles = HashSet::new();
        for rule in builtin_rules() {
            assert!(ids.insert(rule.id), "duplicate id {}", rule.id);
            assert!(rule.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "{}", rule.id);
            let needle = rule.matcher.needle();
            match rule.matcher {
                BuiltinMatcher::TransactionCode(code) | BuiltinMatcher::PurposeCode(code) => {
                    assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()), "{}", rule.id);
                }
                _ => {
                    let normalized = normalize_text(needle);
                    assert!(normalized.chars().count() >= 2, "{}: {normalized:?}", rule.id);
                    assert!(needles.insert(normalized.clone()), "{}: needle {normalized:?} used twice", rule.id);
                }
            }
            assert!(BuiltinCategory::ALL.contains(&rule.target));
        }
        assert!(builtin_rules().len() >= 150, "{}", builtin_rules().len());
    }
}
