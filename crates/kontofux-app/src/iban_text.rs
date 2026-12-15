/* iban_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// A text that may show an IBAN, and where: what the GNOME app's
// `iban_text` shows in blocks (see there for how), and screen readers get
// in its printed form.

use std::ops::Range;

use kontofux_core::sepa;

/// The shortest IBAN there is (Norway's), so that a short code that
/// happens to have matching check digits isn't taken for one.
const SHORTEST_IBAN: usize = 15;

/// One piece of a text that shows an IBAN (see [`IbanText::join`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    /// An IBAN, shown plain (see `sepa::normalize_iban`).
    Iban(String),
}

/// A text that may show an IBAN, and where (its byte range).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IbanText {
    pub text: String,
    pub iban: Option<Range<usize>>,
}

impl IbanText {
    /// `text`, showing no IBAN.
    pub fn plain(text: impl Into<String>) -> Self {
        IbanText { text: text.into(), iban: None }
    }

    /// `text`, as an IBAN if it is exactly one (plain, with valid check
    /// digits): for rows that show any kind of value.
    pub fn detect(text: &str) -> Self {
        let is_iban = text.len() >= SHORTEST_IBAN && sepa::validate_any_iban(text).is_ok_and(|iban| iban == text);
        IbanText { text: text.to_owned(), iban: is_iban.then_some(0..text.len()) }
    }

    /// `template` (e.g. a translation) with its first `placeholder`
    /// replaced by `iban`, plain.
    pub fn fill(template: &str, placeholder: &str, iban: &str) -> Self {
        let Some(at) = template.find(placeholder) else { return IbanText::plain(template) };
        let iban = sepa::normalize_iban(iban);
        let text = format!("{}{iban}{}", &template[..at], &template[at + placeholder.len()..]);
        IbanText { text, iban: Some(at..at + iban.len()) }
    }

    /// `pieces` joined by `separator`; the last IBAN among them is the one
    /// shown in blocks.
    pub fn join(pieces: impl IntoIterator<Item = Piece>, separator: &str) -> Self {
        let mut joined = IbanText::plain(String::new());
        for (index, piece) in pieces.into_iter().enumerate() {
            if index > 0 {
                joined.text.push_str(separator);
            }
            match piece {
                Piece::Text(text) => joined.text.push_str(&text),
                Piece::Iban(iban) => {
                    let iban = sepa::normalize_iban(&iban);
                    let start = joined.text.len();
                    joined.text.push_str(&iban);
                    joined.iban = Some(start..joined.text.len());
                }
            }
        }
        joined
    }

    /// The text for screen readers: the IBAN in blocks separated by
    /// spaces.
    pub fn spoken(&self) -> String {
        match self.iban.clone().and_then(|range| Some((self.text.get(range.clone())?, range))) {
            Some((iban, range)) => {
                format!("{}{}{}", &self.text[..range.start], sepa::format_iban(iban), &self.text[range.end..])
            }
            None => self.text.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBAN: &str = "DE02120300000000202051";

    #[test]
    fn a_text_knows_where_its_iban_is_and_shows_it_plain() {
        let own = IbanText::fill("Your account · {iban}", "{iban}", "de02 1203 0000 0000 2020 51");
        assert_eq!(own.text, format!("Your account · {IBAN}"));
        assert_eq!(&own.text[own.iban.clone().unwrap()], IBAN);
        assert_eq!(IbanText::fill("{iban} first", "{iban}", IBAN).iban, Some(0..22));
        assert_eq!(IbanText::fill("No placeholder", "{iban}", IBAN), IbanText::plain("No placeholder"));

        let joined = IbanText::join(
            [Piece::Text("Grüße".into()), Piece::Iban("DE02 1203 0000 0000 2020 51".into()), Piece::Text("3".into())],
            " · ",
        );
        assert_eq!(joined.text, format!("Grüße · {IBAN} · 3"));
        assert_eq!(joined.iban, Some(11..33));
        assert_eq!(IbanText::join([Piece::Text("a".into())], " · "), IbanText::plain("a"));

        let only = IbanText::join([Piece::Iban("de02 1203 0000 0000 2020 51".into())], " · ");
        assert_eq!(only, IbanText { text: IBAN.into(), iban: Some(0..22) });
    }

    #[test]
    fn only_a_whole_plain_iban_is_detected() {
        assert_eq!(IbanText::detect(IBAN).iban, Some(0..22));
        // Norway's IBANs are the shortest; a non-SEPA IBAN counts too.
        assert_eq!(IbanText::detect("NO9386011117947").iban, Some(0..15));
        assert_eq!(IbanText::detect("BR1800360305000010009795493C1").iban, Some(0..29));
        for text in [
            "DE02 1203 0000 0000 2020 51",
            "de02120300000000202051",
            "DE02120300000000202052",
            "DE98ZZZ09999999999",
            "Hausverwaltung",
            "",
            "GB82",
        ] {
            assert_eq!(IbanText::detect(text).iban, None, "{text:?}");
        }
    }

    #[test]
    fn screen_readers_get_the_iban_in_blocks() {
        let joined = IbanText::join([Piece::Text("Grüße".into()), Piece::Iban(IBAN.into())], " · ");
        assert_eq!(joined.spoken(), "Grüße · DE02 1203 0000 0000 2020 51");
        assert_eq!(IbanText::plain("Rent").spoken(), "Rent");
    }
}
