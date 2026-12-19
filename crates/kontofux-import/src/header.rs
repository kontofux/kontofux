/* header.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The words of a table's header and of the labels before it: how they are
//! normalised to be compared, and what known words (German and English)
//! say a column or a preamble row holds.

use kontofux_model::import_profile::{ColumnRole, PreambleField, StatusMeaning};

/// A header cell as a profile keeps it: trimmed, inner white space one
/// space.
pub fn normalize_cell(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words of `text` for comparing: lower case, umlauts and `ß` written
/// out (`Währung` and `Waehrung` compare equal), everything but letters
/// and digits a word break. `Betrag (€)` → `betrag`, `Zahlungspflichtige*r`
/// → `zahlungspflichtige r`.
pub fn token(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        let spelled = match c {
            'ä' => "ae",
            'ö' => "oe",
            'ü' => "ue",
            'ß' => "ss",
            c if c.is_alphanumeric() => {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                out.push(c);
                continue;
            }
            _ => {
                space = true;
                continue;
            }
        };
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push_str(spelled);
    }
    out
}

/// The label of a preamble row from its first cell, as profiles keep it:
/// the words before the first one with a digit (`Kontostand vom
/// 31.12.2026:` → `Kontostand vom`), without a trailing colon. `None` if
/// nothing is left.
pub fn preamble_label(first_cell: &str) -> Option<String> {
    let words: Vec<&str> =
        first_cell.split_whitespace().take_while(|word| !word.contains(|c: char| c.is_ascii_digit())).collect();
    let label = words.join(" ");
    let label = label.trim_end_matches([':', ' ']).trim();
    (!label.is_empty() && label.chars().any(char::is_alphabetic)).then(|| label.to_owned())
}

/// How strongly a header names a role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strength {
    /// One of the role's words among others (`Betrag (EUR)`, `Buchungsdatum
    /// Konto`).
    Partial,
    /// Exactly a word for the role.
    Exact,
}

/// Header words and the role they name. A later, longer entry may say more
/// than a shorter one inside it: matching takes the best.
const ROLE_WORDS: &[(&str, ColumnRole)] = {
    use ColumnRole::*;
    &[
        ("buchungstag", BookingDate),
        ("buchung", BookingDate),
        ("buchungsdatum", BookingDate),
        ("booking date", BookingDate),
        ("date", BookingDate),
        ("datum", BookingDate),
        ("completed date", BookingDate),
        ("posting date", BookingDate),
        ("transaction date", BookingDate),
        ("wertstellung", ValueDate),
        ("valuta", ValueDate),
        ("valutadatum", ValueDate),
        ("wert", ValueDate),
        ("value date", ValueDate),
        ("wertstellungsdatum", ValueDate),
        ("belegdatum", ValueDate),
        ("started date", ValueDate),
        ("betrag", Amount),
        ("amount", Amount),
        ("buchungsbetrag", Amount),
        ("umsatz", Amount),
        ("netto", Amount),
        ("net", Amount),
        ("net amount", Amount),
        ("soll", Debit),
        ("debit", Debit),
        ("belastung", Debit),
        ("ausgang", Debit),
        ("money out", Debit),
        ("paid out", Debit),
        ("haben", Credit),
        ("credit", Credit),
        ("gutschrift", Credit),
        ("eingang", Credit),
        ("money in", Credit),
        ("paid in", Credit),
        ("soll haben", Direction),
        ("s h", Direction),
        ("direction", Direction),
        ("debit credit", Direction),
        ("credit debit", Direction),
        ("balance impact", Direction),
        ("auswirkung auf guthaben", Direction),
        ("waehrung", Currency),
        ("currency", Currency),
        ("buchungswaehrung", Currency),
        ("whrg", Currency),
        ("auftraggeber empfaenger", Counterparty),
        ("auftraggeber beguenstigter", Counterparty),
        ("beguenstigter auftraggeber", Counterparty),
        ("beguenstigter zahlungspflichtiger", Counterparty),
        ("zahlungspflichtiger beguenstigter", Counterparty),
        ("sender empfaenger", Counterparty),
        ("empfaenger", Counterparty),
        ("beguenstigter", Counterparty),
        ("payee", Counterparty),
        ("partner name", Counterparty),
        ("name", Counterparty),
        ("counterparty", Counterparty),
        ("merchant", Counterparty),
        ("zahlungspflichtige r", Payer),
        ("zahlungspflichtiger", Payer),
        ("payer", Payer),
        ("payer name", Payer),
        ("zahlungsempfaenger in", Payee),
        ("zahlungsempfaenger", Payee),
        ("payee name", Payee),
        ("iban", CounterpartyIban),
        ("kontonummer iban", CounterpartyIban),
        ("iban kontonummer", CounterpartyIban),
        ("partner iban", CounterpartyIban),
        ("counterparty iban", CounterpartyIban),
        ("account number", CounterpartyIban),
        ("kontonummer", CounterpartyIban),
        ("payee account number", CounterpartyIban),
        ("bic", CounterpartyBic),
        ("bic swift code", CounterpartyBic),
        ("swift", CounterpartyBic),
        ("bic swift", CounterpartyBic),
        ("verwendungszweck", Purpose),
        ("payment reference", Purpose),
        ("purpose", Purpose),
        ("description", Purpose),
        ("beschreibung", Purpose),
        ("transaktionsbeschreibung", Purpose),
        ("transaktionsbeschreibung zusatz", Purpose),
        ("betreff", Purpose),
        ("memo", Purpose),
        ("buchungstext", BookingText),
        ("umsatzart", BookingText),
        ("umsatztyp", BookingText),
        ("transaction type", BookingText),
        ("transaktionstyp", BookingText),
        ("type", BookingText),
        ("typ", BookingText),
        ("art", BookingText),
        ("kundenreferenz end to end", EndToEndReference),
        ("kundenreferenz", EndToEndReference),
        ("end to end referenz", EndToEndReference),
        ("end to end reference", EndToEndReference),
        ("end to end id", EndToEndReference),
        ("mandatsreferenz", MandateReference),
        ("mandate reference", MandateReference),
        ("glaeubiger id", CreditorId),
        ("glaeubigerid", CreditorId),
        ("glaeubiger identifikationsnummer", CreditorId),
        ("creditor id", CreditorId),
        ("buchungsreferenz", Reference),
        ("transaktionscode", Reference),
        ("transaction id", Reference),
        ("transferwise id", Reference),
        ("id", Reference),
        ("status", Status),
        ("state", Status),
        ("info", Status),
        ("saldo", Balance),
        ("kontostand", Balance),
        ("balance", Balance),
        ("running balance", Balance),
        ("saldo nach buchung", Balance),
        ("guthaben", Balance),
        ("gebuehr", Fee),
        ("gebuehren", Fee),
        ("entgelt", Fee),
        ("fee", Fee),
        ("fees", Fee),
        ("total fees", Fee),
        ("originalbetrag", OriginalAmount),
        ("original amount", OriginalAmount),
        ("amount foreign currency", OriginalAmount),
        ("betrag fremdwaehrung", OriginalAmount),
        ("originalwaehrung", OriginalCurrency),
        ("original currency", OriginalCurrency),
        ("type foreign currency", OriginalCurrency),
        ("fremdwaehrung", OriginalCurrency),
        ("karteninhaber", CardHolder),
        ("card holder", CardHolder),
        ("cardholder", CardHolder),
        ("umsatz getaetigt von", CardHolder),
        ("card holder full name", CardHolder),
        // Columns that are read by none of the roles, so a word inside them
        // ("Betrag" in "Fremde Gebühren", "Kurs") doesn't count.
        ("kategorie", Ignore),
        ("category", Ignore),
        ("exchange rate", Ignore),
        ("umrechnungskurs", Ignore),
        ("wechselkurs", Ignore),
        ("uhrzeit", Ignore),
        ("time", Ignore),
        ("zeitzone", Ignore),
        ("timezone", Ignore),
        ("product", Ignore),
        ("fremde gebuehren", Ignore),
        ("gebuehrenschluessel", Ignore),
        ("laenderkennzeichen", Ignore),
        ("abrechnungskennzeichen", Ignore),
        ("anzahl der auftraege", Ignore),
        ("anzahl der schecks", Ignore),
        ("abweichender empfaenger", Ignore),
        ("sammlerreferenz", Ignore),
        ("lastschrift ursprungsbetrag", Ignore),
        ("auslagenersatz ruecklastschrift", Ignore),
        ("auftragskonto", Ignore),
        ("account name", Ignore),
        ("brutto", Ignore),
        ("gross", Ignore),
        ("receipt id", Ignore),
        ("reference txn id", Ignore),
        ("zugehoeriger transaktionscode", Ignore),
        ("empfangsnummer", Ignore),
        ("absender e mail adresse", Ignore),
        ("empfaenger e mail adresse", Ignore),
        ("from email address", Ignore),
        ("to email address", Ignore),
        ("card last four digits", Ignore),
        ("exchange from", Ignore),
        ("exchange to", Ignore),
        ("attachment", Ignore),
        ("note", Ignore),
    ]
};

/// The roles a header cell names, with how strongly: an exact word, or
/// the words of a role's word among the cell's (`Betrag (EUR)` holds
/// `betrag`). An exact match of any role hides the partial ones.
pub fn roles_named(header: &str) -> Vec<(ColumnRole, Strength)> {
    let header = token(header);
    if header.is_empty() {
        return Vec::new();
    }
    let exact: Vec<_> =
        ROLE_WORDS.iter().filter(|(word, _)| *word == header).map(|&(_, role)| (role, Strength::Exact)).collect();
    if !exact.is_empty() {
        return exact;
    }
    let words: Vec<&str> = header.split(' ').collect();
    let mut partial: Vec<(ColumnRole, Strength, usize)> = Vec::new();
    for &(word, role) in ROLE_WORDS {
        let wanted: Vec<&str> = word.split(' ').collect();
        if contains_run(&words, &wanted) {
            partial.push((role, Strength::Partial, wanted.len()));
        }
    }
    // The longest word found wins ("fremde gebuehren" over "gebuehren").
    let longest = partial.iter().map(|&(_, _, len)| len).max().unwrap_or(0);
    let mut roles: Vec<_> =
        partial.into_iter().filter(|&(_, _, len)| len == longest).map(|(role, strength, _)| (role, strength)).collect();
    roles.dedup();
    roles
}

/// Whether `words` holds `wanted` as consecutive words.
fn contains_run(words: &[&str], wanted: &[&str]) -> bool {
    !wanted.is_empty() && words.windows(wanted.len()).any(|window| window == wanted)
}

/// Labels of preamble rows (as [`token`]s) and what their values are.
const PREAMBLE_WORDS: &[(&str, Option<PreambleField>)] = &[
    ("iban", Some(PreambleField::Iban)),
    ("kontonummer", Some(PreambleField::Iban)),
    ("konto", Some(PreambleField::Iban)),
    ("account", Some(PreambleField::Iban)),
    ("account number", Some(PreambleField::Iban)),
    ("zeitraum", Some(PreambleField::Period)),
    ("period", Some(PreambleField::Period)),
    ("von", Some(PreambleField::Period)),
    ("bis", Some(PreambleField::Period)),
    ("from", Some(PreambleField::Period)),
    ("to", Some(PreambleField::Period)),
    ("saldo", Some(PreambleField::Balance)),
    ("kontostand", Some(PreambleField::Balance)),
    ("kontostand vom", Some(PreambleField::Balance)),
    ("balance", Some(PreambleField::Balance)),
    ("endsaldo", Some(PreambleField::Balance)),
    ("neuer saldo", Some(PreambleField::Balance)),
    ("closing balance", Some(PreambleField::Balance)),
    // Labels that say nothing Kontofux reads, but are part of a format.
    ("umsatzanzeige", None),
    ("kontoname", None),
    ("bank", None),
    ("kunde", None),
    ("sortierung", None),
    ("letztes update", None),
    ("kontoinhaber", None),
    ("umsaetze girokonto", None),
    ("kontoauszug", None),
    ("alter kontostand", None),
    ("neuer kontostand", Some(PreambleField::Balance)),
    ("girokonto", None),
    ("tagesgeld", None),
    ("kreditkarte", None),
    ("datei erstellt am", None),
];

/// Whether `label` (a [`preamble_label`]) is one of the labels Kontofux
/// knows, and what its row holds. Only known labels go into a profile, so
/// a preamble row that starts with a name or another value never does.
pub fn known_preamble_label(label: &str) -> Option<Option<PreambleField>> {
    let label = token(label);
    PREAMBLE_WORDS.iter().find(|(word, _)| *word == label).map(|&(_, field)| field)
}

/// Status texts (as [`token`]s) and what they mean.
const STATUS_WORDS: &[(&str, StatusMeaning)] = &[
    ("gebucht", StatusMeaning::Booked),
    ("umsatz gebucht", StatusMeaning::Booked),
    ("booked", StatusMeaning::Booked),
    ("completed", StatusMeaning::Booked),
    ("abgeschlossen", StatusMeaning::Booked),
    ("ausgefuehrt", StatusMeaning::Booked),
    ("erledigt", StatusMeaning::Booked),
    ("settled", StatusMeaning::Booked),
    ("vorgemerkt", StatusMeaning::Pending),
    ("umsatz vorgemerkt", StatusMeaning::Pending),
    ("pending", StatusMeaning::Pending),
    ("ausstehend", StatusMeaning::Pending),
    ("in bearbeitung", StatusMeaning::Pending),
    ("offen", StatusMeaning::Pending),
    ("declined", StatusMeaning::Skip),
    ("reverted", StatusMeaning::Skip),
    ("failed", StatusMeaning::Skip),
    ("cancelled", StatusMeaning::Skip),
    ("canceled", StatusMeaning::Skip),
    ("abgelehnt", StatusMeaning::Skip),
    ("storniert", StatusMeaning::Skip),
    ("fehlgeschlagen", StatusMeaning::Skip),
];

/// What a status text means, if Kontofux knows it.
pub fn known_status(text: &str) -> Option<StatusMeaning> {
    let text = token(text);
    STATUS_WORDS.iter().find(|(word, _)| *word == text).map(|&(_, meaning)| meaning)
}

/// Which way a direction text points: `Some(true)` for money out.
pub fn known_direction(text: &str) -> Option<bool> {
    match token(text).as_str() {
        "s" | "soll" | "d" | "dbit" | "debit" | "belastung" | "ausgang" | "out" | "dr" => Some(true),
        "h" | "haben" | "c" | "crdt" | "credit" | "gutschrift" | "eingang" | "in" | "cr" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ColumnRole::*;

    #[test]
    fn tokens_compare_spellings_of_one_word() {
        assert_eq!(token("Währung"), token("Waehrung"));
        assert_eq!(token("  Betrag (€) "), "betrag");
        assert_eq!(token("Zahlungspflichtige*r"), "zahlungspflichtige r");
        assert_eq!(token("Auftraggeber / Begünstigter"), "auftraggeber beguenstigter");
        assert_eq!(token("BIC (SWIFT-Code)"), "bic swift code");
        assert_eq!(token("GROSS"), "gross");
        assert_eq!(token("€"), "");
        assert_eq!(normalize_cell("  Betrag \u{a0} (EUR) "), "Betrag (EUR)");
    }

    #[test]
    fn preamble_labels_stop_before_data() {
        assert_eq!(preamble_label("Kontostand vom 31.12.2026:").as_deref(), Some("Kontostand vom"));
        assert_eq!(preamble_label("Kontonummer:").as_deref(), Some("Kontonummer"));
        assert_eq!(preamble_label("IBAN").as_deref(), Some("IBAN"));
        assert_eq!(preamble_label("31.12.2026"), None);
        assert_eq!(preamble_label("  "), None);
        assert_eq!(preamble_label("::"), None);
        assert_eq!(known_preamble_label("Kontostand vom"), Some(Some(PreambleField::Balance)));
        assert_eq!(known_preamble_label("Kunde"), Some(None));
        assert_eq!(known_preamble_label("Erika Mustermann"), None);
    }

    #[test]
    fn header_words_name_roles() {
        assert_eq!(roles_named("Buchungstag"), [(BookingDate, Strength::Exact)]);
        assert_eq!(roles_named("Betrag (€)"), [(Amount, Strength::Exact)]);
        assert_eq!(roles_named("Amount (EUR)"), [(Amount, Strength::Partial)]);
        assert_eq!(roles_named("Waehrung"), [(Currency, Strength::Exact)]);
        assert_eq!(roles_named("Fremde Gebühren"), [(Ignore, Strength::Exact)]);
        assert_eq!(roles_named("Amount (Foreign Currency)"), [(OriginalAmount, Strength::Exact)]);
        assert_eq!(roles_named("Kundenreferenz (End-to-End)"), [(EndToEndReference, Strength::Exact)]);
        assert_eq!(roles_named("Zahlungsempfänger*in"), [(Payee, Strength::Exact)]);
        // The longest word found says most.
        assert_eq!(roles_named("Betrag Fremdwährung (USD)"), [(OriginalAmount, Strength::Partial)]);
        assert!(roles_named("Lorem").is_empty() && roles_named("").is_empty());
    }

    #[test]
    fn statuses_and_directions() {
        assert_eq!(known_status(" Vorgemerkt "), Some(StatusMeaning::Pending));
        assert_eq!(known_status("COMPLETED"), Some(StatusMeaning::Booked));
        assert_eq!(known_status("Umsatz gebucht"), Some(StatusMeaning::Booked));
        assert_eq!(known_status("maybe"), None);
        assert_eq!(
            (known_direction("S"), known_direction("Haben"), known_direction("x")),
            (Some(true), Some(false), None)
        );
    }
}
