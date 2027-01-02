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

use crate::dates::in_words;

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

    /// The text for screen readers: the IBAN in blocks separated by spaces,
    /// dates with the names of their months.
    pub fn spoken(&self) -> String {
        match self.iban.clone().and_then(|range| Some((self.text.get(range.clone())?, range))) {
            Some((iban, range)) => {
                let (before, after) = (in_words(&self.text[..range.start]), in_words(&self.text[range.end..]));
                format!("{before}{}{after}", sepa::format_iban(iban))
            }
            None => in_words(&self.text).into_owned(),
        }
    }
}

/// Whether `c` separates the blocks of an IBAN as people write or copy it
/// (spaces of any kind, line breaks, dashes, dots, invisible joiners): never
/// part of the IBAN itself.
fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(c, '-' | '.' | '\u{2010}'..='\u{2015}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}')
}

/// What typing or pasting `text` into an IBAN field inserts instead: the
/// text without separators, upper case; `None` if it goes in as it is.
/// (Only ASCII letters change case: nothing else belongs in an IBAN, and
/// the field's check says so.)
pub fn cleaned_insertion(text: &str) -> Option<String> {
    let cleaned: String = text.chars().filter(|&c| !is_separator(c)).map(|c| c.to_ascii_uppercase()).collect();
    (cleaned != text).then_some(cleaned)
}

/// The byte ranges of the characters of `text[iban]` a gap follows: every
/// fourth one, but never the last. Empty if `iban` isn't a range of `text`
/// on character boundaries.
pub fn block_ends(text: &str, iban: Range<usize>) -> Vec<Range<usize>> {
    let Some(part) = text.get(iban.clone()) else { return Vec::new() };
    let starts: Vec<usize> = part.char_indices().map(|(offset, _)| iban.start + offset).collect();
    // A character ends where the next one starts; the last has no next one.
    starts.windows(2).skip(3).step_by(4).map(|pair| pair[0]..pair[1]).collect()
}

/// Whether a field's text is shown in blocks: an IBAN starts with its
/// country's letters (a bank code doesn't).
pub fn starts_like_iban(text: &str) -> bool {
    text.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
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
        let dated =
            IbanText::join([Piece::Iban("DE02120300000000202051".into()), Piece::Text("2026-05-01".into())], " · ");
        assert_eq!(dated.spoken(), "DE02 1203 0000 0000 2020 51 · 1 May 2026");
    }

    #[test]
    fn typed_and_pasted_text_loses_separators_and_is_upper_cased() {
        for (typed, inserted) in [
            ("D", None),
            ("DE02", None),
            ("de02", Some("DE02")),
            ("e", Some("E")),
            (" ", Some("")),
            ("DE02 1203 0000 0000 2020 51", Some(IBAN)),
            ("de02\u{a0}1203\u{202f}0000-0000.2020\u{2009}51\n", Some(IBAN)),
            ("\u{feff}DE02\u{200b}1203\u{2011}0000\u{2013}000020205\u{2060}1", Some(IBAN)),
            ("IBAN: DE02", Some("IBAN:DE02")),
            ("ß", None),
            ("", None),
        ] {
            assert_eq!(cleaned_insertion(typed).as_deref(), inserted, "{typed:?}");
        }
    }

    #[test]
    fn every_fourth_character_but_the_last_ends_a_block() {
        for (text, iban, ends) in [
            (IBAN, 0..22, vec![(3, 4), (7, 8), (11, 12), (15, 16), (19, 20)]),
            ("", 0..0, vec![]),
            ("D", 0..1, vec![]),
            ("DE0", 0..3, vec![]),
            // Nothing follows the last character, so neither does a gap.
            ("DE02", 0..4, vec![]),
            ("DE021", 0..5, vec![(3, 4)]),
            ("DE021203", 0..8, vec![(3, 4)]),
            ("DE0212030", 0..9, vec![(3, 4), (7, 8)]),
            // In a longer text, by bytes: "Grüße" has two 2-byte letters,
            // " · " a 2-byte dot.
            ("Grüße · DE02120300000000202051", 11..33, vec![(14, 15), (18, 19), (22, 23), (26, 27), (30, 31)]),
            ("DE0212 · Note", 0..6, vec![(3, 4)]),
            // Whatever is typed into a field, by characters.
            ("DEÄÖÜ", 0..8, vec![(4, 6)]),
            // Not a range of the text: nothing.
            ("DE02", 0..9, vec![]),
            ("Grüße", 3..5, vec![]),
        ] {
            let ends: Vec<Range<usize>> = ends.into_iter().map(|(start, end)| start..end).collect();
            assert_eq!(block_ends(text, iban.clone()), ends, "{text:?} {iban:?}");
        }
    }

    #[test]
    fn a_field_groups_what_starts_like_an_iban() {
        assert!(starts_like_iban("DE02"));
        assert!(starts_like_iban("d"));
        assert!(!starts_like_iban("12030000"));
        assert!(!starts_like_iban(""));
    }
}
