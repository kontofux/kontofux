/* text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Text files: which encoding they are in, decoding them, and making their
//! texts plain.
//!
//! The encoding is the one asked for, else the one a byte order mark
//! names, else UTF-8 if the bytes are valid UTF-8, else Windows-1252 or ISO
//! 8859-15. Those two tell apart only by bytes they read differently:
//! 0x80–0x9F are letters and signs in Windows-1252 (0x80 is "€") and
//! control characters in ISO 8859-15, where 0xA4 is "€" ("¤" in
//! Windows-1252). Without any of these bytes both read the same.

use kontofux_banking::display;
use kontofux_banking::EncodingSource;
use kontofux_model::import_profile::TextEncoding;

/// A file's text and how it was decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    pub encoding: TextEncoding,
    pub source: EncodingSource,
}

fn encoding_rs(encoding: TextEncoding) -> &'static encoding_rs::Encoding {
    match encoding {
        TextEncoding::Utf8 => encoding_rs::UTF_8,
        TextEncoding::Utf16Le => encoding_rs::UTF_16LE,
        TextEncoding::Utf16Be => encoding_rs::UTF_16BE,
        TextEncoding::Windows1252 => encoding_rs::WINDOWS_1252,
        TextEncoding::Iso8859_15 => encoding_rs::ISO_8859_15,
    }
}

/// Decodes `data`, in the `requested` encoding or the one recognised.
/// Bytes that aren't valid in the encoding become U+FFFD.
pub fn decode(data: &[u8], requested: Option<TextEncoding>) -> Decoded {
    if let Some(encoding) = requested {
        let (text, _) = encoding_rs(encoding).decode_with_bom_removal(data);
        return Decoded { text: text.into_owned(), encoding, source: EncodingSource::Requested };
    }
    if let Some((found, bom_len)) = encoding_rs::Encoding::for_bom(data) {
        let encoding = if found == encoding_rs::UTF_16LE {
            TextEncoding::Utf16Le
        } else if found == encoding_rs::UTF_16BE {
            TextEncoding::Utf16Be
        } else {
            TextEncoding::Utf8
        };
        let rest = data.get(bom_len..).unwrap_or_default();
        let text = found.decode_without_bom_handling(rest).0.into_owned();
        return Decoded { text, encoding, source: EncodingSource::ByteOrderMark };
    }
    if let Ok(text) = std::str::from_utf8(data) {
        return Decoded { text: text.to_owned(), encoding: TextEncoding::Utf8, source: EncodingSource::ValidUtf8 };
    }
    let encoding = guess_single_byte(data);
    let text = encoding_rs(encoding).decode_without_bom_handling(data).0.into_owned();
    Decoded { text, encoding, source: EncodingSource::Guessed }
}

/// Windows-1252 or ISO 8859-15 (see the module's documentation).
pub fn guess_single_byte(data: &[u8]) -> TextEncoding {
    // 0x81, 0x8D, 0x8F, 0x90 and 0x9D are undefined in Windows-1252 too.
    let windows_letters =
        data.iter().any(|&b| (0x80..=0x9F).contains(&b) && ![0x81, 0x8D, 0x8F, 0x90, 0x9D].contains(&b));
    if !windows_letters && data.contains(&0xA4) {
        TextEncoding::Iso8859_15
    } else {
        TextEncoding::Windows1252
    }
}

/// Whether `text` reads as text and not as the decoding of a binary file:
/// no NUL character, and control characters other than tab, line breaks,
/// form feed and the old end-of-file mark are at most one in a hundred.
pub fn looks_like_text(text: &str) -> bool {
    let mut chars = 0usize;
    let mut controls = 0usize;
    for c in text.chars() {
        if c == '\0' {
            return false;
        }
        chars += 1;
        if c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{0C}' | '\u{1A}') {
            controls += 1;
        }
    }
    controls <= chars / 100
}

/// Appends `raw` to `out` as a single line of plain text of at most `max`
/// bytes ([`display::line`]): trimmed, line breaks and tabs as spaces,
/// invisible formatting dropped, other control characters replaced, cut
/// with "…" if too long.
pub fn push_line(out: &mut String, raw: &str, max: usize) {
    let trimmed = raw.trim();
    if trimmed.len() <= max && trimmed.chars().all(display::is_allowed) {
        out.push_str(trimmed);
    } else {
        out.push_str(&display::line(raw, max));
    }
}

/// `raw` as a single line of plain text of at most `max` bytes
/// ([`push_line`]).
pub fn line(raw: &str, max: usize) -> String {
    let mut out = String::new();
    push_line(&mut out, raw, max);
    out
}

/// `raw` as a single line ([`line()`]), `None` if that is empty.
pub fn opt_line(raw: &str, max: usize) -> Option<String> {
    Some(line(raw, max)).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_order_mark_names_the_encoding() {
        let utf8 = decode(b"\xEF\xBB\xBFBetrag \xE2\x82\xAC", None);
        assert_eq!(
            (utf8.text.as_str(), utf8.encoding, utf8.source),
            ("Betrag €", TextEncoding::Utf8, EncodingSource::ByteOrderMark)
        );
        let le = decode(b"\xFF\xFEB\0e\0t\0r\0a\0g\0", None);
        assert_eq!((le.text.as_str(), le.encoding), ("Betrag", TextEncoding::Utf16Le));
        let be = decode(b"\xFE\xFF\0B\0e\0t\0r\0a\0g", None);
        assert_eq!((be.text.as_str(), be.encoding), ("Betrag", TextEncoding::Utf16Be));
    }

    #[test]
    fn valid_utf8_is_utf8() {
        let decoded = decode("Empfänger;Betrag".as_bytes(), None);
        assert_eq!((decoded.encoding, decoded.source), (TextEncoding::Utf8, EncodingSource::ValidUtf8));
        assert_eq!(decoded.text, "Empfänger;Betrag");
    }

    #[test]
    fn the_euro_sign_tells_windows_1252_from_iso_8859_15() {
        // "Gebühr 5 €" in each.
        let windows = decode(b"Geb\xFChr 5 \x80", None);
        assert_eq!((windows.text.as_str(), windows.encoding), ("Gebühr 5 €", TextEncoding::Windows1252));
        assert_eq!(windows.source, EncodingSource::Guessed);
        let iso = decode(b"Geb\xFChr 5 \xA4", None);
        assert_eq!((iso.text.as_str(), iso.encoding), ("Gebühr 5 €", TextEncoding::Iso8859_15));
        // Typographic quotes are Windows-1252 even with a 0xA4 beside them.
        assert_eq!(guess_single_byte(b"\x84Zitat\x93 \xA4"), TextEncoding::Windows1252);
        // Only bytes both read the same: either is right.
        assert_eq!(guess_single_byte(b"Stra\xDFe"), TextEncoding::Windows1252);
        // Undefined in Windows-1252 too, so no sign of it.
        assert_eq!(guess_single_byte(b"\x81 \xA4"), TextEncoding::Iso8859_15);
    }

    #[test]
    fn the_requested_encoding_wins() {
        let decoded = decode(b"Geb\xFChr \xA4", Some(TextEncoding::Windows1252));
        assert_eq!((decoded.text.as_str(), decoded.source), ("Gebühr ¤", EncodingSource::Requested));
        // Its byte order mark goes, a wrong one stays as text.
        assert_eq!(decode(b"\xEF\xBB\xBFx", Some(TextEncoding::Utf8)).text, "x");
        assert_eq!(decode(b"\xFF\xFEx\0", Some(TextEncoding::Utf16Le)).text, "x");
        // Invalid bytes become replacement characters.
        assert_eq!(decode(b"a\xFFb", Some(TextEncoding::Utf8)).text, "a\u{fffd}b");
    }

    #[test]
    fn binary_data_isnt_text() {
        assert!(looks_like_text("Datum;Betrag\r\n01.01.2026;1,00\n\u{1A}"));
        assert!(!looks_like_text("PK\u{3}\u{4}\0\0"));
        assert!(!looks_like_text("a\0b"));
        let noisy: String = (0..200).map(|i| if i % 50 == 0 { '\u{7}' } else { 'a' }).collect();
        assert!(!looks_like_text(&noisy));
        let rare: String = (0..200).map(|i| if i == 0 { '\u{7}' } else { 'a' }).collect();
        assert!(looks_like_text(&rare));
    }

    #[test]
    fn lines_are_plain_trimmed_and_bounded() {
        assert_eq!(line("  Miete  ", 100), "Miete");
        assert_eq!(line("zwei\nZeilen\tund\u{202E}mehr\u{7}", 100), "zwei Zeilen undmehr\u{fffd}");
        assert_eq!(line("abcdef", 4), "a…");
        assert_eq!(opt_line("  ", 10), None);
        let mut out = String::from("x");
        push_line(&mut out, " y ", 10);
        assert_eq!(out, "xy");
    }
}
