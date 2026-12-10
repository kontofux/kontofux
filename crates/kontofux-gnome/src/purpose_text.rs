/* purpose_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// How a transaction's purpose (the bank's remittance text) is shown. Display
// only: the stored text stays as the bank sent it, because search, rules and
// the duplicate-detection fingerprints read it.
//
// The purpose arrives as pieces separated by `\n`: each camt `Ustrd` element,
// each keyword-less MT940 `:86:` subfield, the MT940 `SVWZ+` text as one piece
// (continued over subfields without anything added). No standard defines line
// breaks inside a piece. The "lines" people know come from fixed-width entry
// forms (4x35, formerly 27 characters): the sender's software pads each line
// with spaces and concatenates them, so a run of whitespace inside a piece is
// where a line ended. That is a heuristic, so the text is never cut by
// position alone, which would cut words.

/// Widths of the fixed-width forms whose lines may end mid-word: a piece
/// of exactly this many characters may continue in the next one.
const FIXED_WIDTHS: [usize; 2] = [27, 35];

/// The lines of `purpose` as the bank's statement shows them: one per piece
/// (split at `\n`), each piece split again where a run of two or more
/// whitespace characters pads a line; lines trimmed, empty ones left out.
pub(crate) fn purpose_lines(purpose: &str) -> Vec<&str> {
    purpose.split('\n').flat_map(piece_lines).collect()
}

/// `purpose` as one paragraph, for a row's subtitle: its lines joined by a
/// space, except where a piece filled a fixed-width line up to its end with
/// a word that the next piece continues, so a word cut there is whole again.
pub(crate) fn purpose_summary(purpose: &str) -> String {
    let mut summary = String::with_capacity(purpose.len());
    let mut previous_cut_mid_word = false;
    for piece in purpose.split('\n') {
        let continues_word = previous_cut_mid_word && piece.chars().next().is_some_and(|c| !c.is_whitespace());
        for (index, line) in piece_lines(piece).enumerate() {
            let glued = index == 0 && continues_word;
            if !summary.is_empty() && !glued {
                summary.push(' ');
            }
            summary.push_str(line);
        }
        previous_cut_mid_word = is_fixed_width_cut(piece);
    }
    summary
}

/// `text` with every run of whitespace (line breaks included) one space and
/// none at either end: what the search compares, so a search for "rent
/// january" finds a padded "Rent      January".
pub(crate) fn collapse_whitespace(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    collapsed
}

/// The lines of one piece: split at runs of two or more whitespace
/// characters, trimmed, without empty ones.
fn piece_lines(piece: &str) -> impl Iterator<Item = &str> {
    let mut lines = Vec::new();
    let mut line_start = 0;
    // Byte offset and length (in characters) of the current whitespace run.
    let mut run: Option<(usize, usize)> = None;
    for (offset, c) in piece.char_indices() {
        if c.is_whitespace() {
            let (start, length) = run.unwrap_or((offset, 0));
            run = Some((start, length + 1));
            continue;
        }
        if let Some((start, length)) = run.take() {
            if length >= 2 {
                lines.push(&piece[line_start..start]);
                line_start = offset;
            }
        }
    }
    lines.push(&piece[line_start..]);
    lines.into_iter().map(str::trim).filter(|line| !line.is_empty())
}

/// Whether `piece` filled a fixed-width line up to its last character, so
/// the next piece may continue its last word.
fn is_fixed_width_cut(piece: &str) -> bool {
    piece.chars().last().is_some_and(|c| !c.is_whitespace()) && FIXED_WIDTHS.contains(&piece.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `lines` padded with spaces to `width` characters each and
    /// concatenated, as a fixed-width entry form sends them.
    fn padded(lines: &[&str], width: usize) -> String {
        lines.iter().map(|line| format!("{line:<width$}")).collect()
    }

    #[test]
    fn a_padded_camt_purpose_of_four_lines_shows_four_lines() {
        let purpose = padded(&["Miete Januar 2026", "Wohnung 3. OG links", "Mieternummer 4711", "Danke"], 35);
        assert_eq!(purpose.chars().count(), 140);

        assert_eq!(purpose_lines(&purpose), ["Miete Januar 2026", "Wohnung 3. OG links", "Mieternummer 4711", "Danke"]);
        assert_eq!(purpose_summary(&purpose), "Miete Januar 2026 Wohnung 3. OG links Mieternummer 4711 Danke");
    }

    #[test]
    fn each_piece_is_a_line_of_its_own() {
        let purpose = "Rechnung 2026-117\nKundennummer 815\nVielen Dank";

        assert_eq!(purpose_lines(purpose), ["Rechnung 2026-117", "Kundennummer 815", "Vielen Dank"]);
        assert_eq!(purpose_summary(purpose), "Rechnung 2026-117 Kundennummer 815 Vielen Dank");
    }

    #[test]
    fn an_svwz_text_continued_mid_word_stays_one_word() {
        // The library joins the SVWZ+ text over its 27-character subfields
        // without a separator, so the cut "Versicher|ung" is whole already.
        let purpose = "Beitrag Hausrat Versicherung Vertrag 4711";

        assert_eq!(purpose_lines(purpose), [purpose]);
        assert_eq!(purpose_summary(purpose), purpose);
    }

    #[test]
    fn a_mid_word_cut_between_full_width_pieces_is_whole_in_the_summary_only() {
        // Keyword-less MT940 subfields: 27 characters each, cut mid-word.
        let first = "Abschlagszahlung Strom Janu";
        assert_eq!(first.chars().count(), 27);
        let purpose = format!("{first}\nar 2026 Vertrag 99");

        assert_eq!(purpose_lines(&purpose), [first, "ar 2026 Vertrag 99"]);
        assert_eq!(purpose_summary(&purpose), "Abschlagszahlung Strom Januar 2026 Vertrag 99");
    }

    #[test]
    fn summary_joins_with_a_space_after_a_shorter_or_padded_piece() {
        let full = "x".repeat(35);
        let shorter = "x".repeat(34);
        let padded_full = format!("{} ", "x".repeat(34));

        assert_eq!(purpose_summary(&format!("{full}\nyy")), format!("{full}yy"));
        assert_eq!(purpose_summary(&format!("{shorter}\nyy")), format!("{shorter} yy"));
        assert_eq!(purpose_summary(&format!("{padded_full}\nyy")), format!("{} yy", "x".repeat(34)));
        assert_eq!(purpose_summary(&format!("{full}\n yy")), format!("{full} yy"));
        assert_eq!(purpose_summary(&format!("{full}\n\nyy")), format!("{full} yy"));
    }

    #[test]
    fn a_full_width_piece_ending_at_a_word_end_glues_in_the_summary() {
        // A known failure mode of the heuristic: the lines stay right.
        let first = format!("{:>35}", "Abschlag Strom Januar");
        let purpose = format!("{first}\n2026");

        assert_eq!(purpose_lines(&purpose), ["Abschlag Strom Januar", "2026"]);
        assert_eq!(purpose_summary(&purpose), "Abschlag Strom Januar2026");
    }

    #[test]
    fn a_double_space_inside_a_line_becomes_a_break() {
        assert_eq!(purpose_lines("Danke  und Gruss"), ["Danke", "und Gruss"]);
        assert_eq!(purpose_summary("Danke  und Gruss"), "Danke und Gruss");
    }

    #[test]
    fn trailing_padding_and_single_whitespace_are_kept_out_or_kept() {
        assert_eq!(purpose_lines("Rent December           "), ["Rent December"]);
        assert_eq!(purpose_lines("  Rent\tDecember"), ["Rent\tDecember"]);
        assert_eq!(purpose_summary("Rent December           \n"), "Rent December");
    }

    #[test]
    fn an_empty_purpose_has_no_lines() {
        for purpose in ["", "     ", "\n", "  \n \t \n"] {
            assert!(purpose_lines(purpose).is_empty(), "{purpose:?}");
            assert_eq!(purpose_summary(purpose), "", "{purpose:?}");
        }
    }

    #[test]
    fn widths_count_characters_not_bytes() {
        // 35 characters, more bytes: still a full-width line.
        let first = format!("Gebühr für Überweisung Nr. {}", "ä".repeat(8));
        assert_eq!(first.chars().count(), 35);
        assert!(first.len() > 35);
        let purpose = format!("{first}\nßx");

        assert_eq!(purpose_summary(&purpose), format!("{first}ßx"));
        assert_eq!(purpose_lines(&padded(&["Grüße aus Köln", "Straße"], 35)), ["Grüße aus Köln", "Straße"]);
    }

    #[test]
    fn whitespace_runs_collapse_to_one_space() {
        assert_eq!(collapse_whitespace("  Miete      Januar\n2026\t "), "Miete Januar 2026");
        assert_eq!(collapse_whitespace(" \n "), "");
    }
}
