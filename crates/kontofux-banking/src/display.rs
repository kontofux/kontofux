/* display.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Text from the bank or the banking backend that the app shows the user.
//!
//! Such text appears as dialog headings, button labels, notices and log
//! lines in the app, so it must not be able to look like something else:
//! control characters, line breaks where one line is expected, and
//! invisible characters that reorder or hide text (bidirectional controls,
//! zero-width characters, line and paragraph separators) are not allowed,
//! and its size is bounded.
//!
//! The helper makes such text fit ([`line()`], [`message()`]) before sending it;
//! the protocol's validation ([`crate::validate`]) refuses anything that
//! doesn't ([`is_line`], [`is_message`]), so the app can show whatever
//! arrives as plain text without further cleaning.

/// Longest single line (a heading, button label, choice, name), in bytes.
pub const MAX_LINE: usize = 256;
/// Longest message (a prompt's or the bank's text, a notice, a log line),
/// in bytes.
pub const MAX_MESSAGE: usize = 8 << 10;
/// Most lines of a message.
pub const MAX_MESSAGE_LINES: usize = 64;

/// What replaces a character that can't be shown.
const REPLACEMENT: char = '\u{fffd}';
/// Marks text that was cut.
const ELLIPSIS: char = '…';

/// Whether `c` is invisible formatting that can reorder, hide or break text:
/// bidirectional controls and marks, zero-width characters, line and
/// paragraph separators, word joiners and invisible operators, the byte
/// order mark and interlinear annotation controls.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

/// Whether `c` may appear in shown text at all (a line break only in a
/// message).
pub fn is_allowed(c: char) -> bool {
    !c.is_control() && !is_invisible_format(c)
}

/// Whether `text` is a valid single line of at most `max` bytes.
pub fn is_line(text: &str, max: usize) -> bool {
    text.len() <= max && text.chars().all(is_allowed)
}

/// Whether `text` is a valid message of at most `max` bytes: lines
/// separated by `\n`, at most [`MAX_MESSAGE_LINES`] of them.
pub fn is_message(text: &str, max: usize) -> bool {
    text.len() <= max
        && text.chars().all(|c| c == '\n' || is_allowed(c))
        && text.split('\n').count() <= MAX_MESSAGE_LINES
}

/// `text` as a single line of at most `max` bytes: line breaks and tabs
/// become spaces, invisible formatting is dropped, other control characters
/// are replaced, and text that is too long is cut (ending in "…").
pub fn line(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .filter(|&c| !is_invisible_format(c) || is_break(c))
        .map(|c| match c {
            c if is_break(c) || c == '\t' => ' ',
            c if c.is_control() => REPLACEMENT,
            c => c,
        })
        .collect();
    cut(cleaned.trim(), max)
}

/// `text` as a message of at most `max` bytes and [`MAX_MESSAGE_LINES`]
/// lines: line breaks of any kind become `\n` (surplus lines are joined with
/// spaces), tabs become spaces, invisible formatting is dropped, other
/// control characters are replaced, and text that is too long is cut.
pub fn message(text: &str, max: usize) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut cleaned = String::with_capacity(normalized.len().min(max));
    let mut lines = 1;
    for c in normalized.trim().chars() {
        let c = match c {
            c if is_break(c) => {
                lines += 1;
                if lines > MAX_MESSAGE_LINES {
                    ' '
                } else {
                    '\n'
                }
            }
            '\t' => ' ',
            c if is_invisible_format(c) => continue,
            c if c.is_control() => REPLACEMENT,
            c => c,
        };
        cleaned.push(c);
        if cleaned.len() > max {
            break;
        }
    }
    cut(&cleaned, max)
}

/// Line and paragraph breaks.
fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `text` cut to at most `max` bytes at a character boundary, ending in
/// "…" if anything was cut.
fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let marked = max >= ELLIPSIS.len_utf8();
    let mut end = if marked { max - ELLIPSIS.len_utf8() } else { max };
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = text[..end].to_owned();
    if marked {
        cut.push(ELLIPSIS);
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_lose_breaks_controls_and_invisible_formatting() {
        assert_eq!(line("PIN for\r\nBank\tA", MAX_LINE), "PIN for  Bank A");
        assert_eq!(line("bell\u{7}", MAX_LINE), "bell\u{fffd}");
        // Right-to-left override and zero-width space: gone, not reordered.
        assert_eq!(line("PIN f\u{202E}or\u{200B} Bank", MAX_LINE), "PIN for Bank");
        assert_eq!(line("a\u{2028}b\u{2029}c", MAX_LINE), "a b c");
        assert_eq!(line("  padded  ", MAX_LINE), "padded");
        for text in ["PIN for\r\nBank\tA", "bell\u{7}", "PIN f\u{202E}or", "a\u{2028}b", "x\u{FEFF}"] {
            assert!(is_line(&line(text, MAX_LINE), MAX_LINE), "{text:?}");
            assert!(!is_line(text, MAX_LINE), "{text:?}");
        }
    }

    #[test]
    fn messages_keep_line_breaks_but_nothing_else() {
        assert_eq!(message("one\r\ntwo\rthree\u{2028}four", MAX_MESSAGE), "one\ntwo\nthree\nfour");
        assert_eq!(message("a\tb\u{1b}[31mc\u{2066}d", MAX_MESSAGE), "a b\u{fffd}[31mcd");
        assert!(is_message("one\ntwo", MAX_MESSAGE));
        assert!(!is_message("one\r\ntwo", MAX_MESSAGE));
        assert!(!is_message("a\u{202D}b", MAX_MESSAGE));
    }

    #[test]
    fn messages_have_a_bounded_number_of_lines() {
        let many = "x\n".repeat(MAX_MESSAGE_LINES * 2);
        assert!(!is_message(&many, MAX_MESSAGE));
        let fitted = message(&many, MAX_MESSAGE);
        assert_eq!(fitted.split('\n').count(), MAX_MESSAGE_LINES);
        assert!(is_message(&fitted, MAX_MESSAGE));
    }

    #[test]
    fn long_text_is_cut_at_a_character_boundary_with_an_ellipsis() {
        let fitted = line(&"ä".repeat(MAX_LINE), MAX_LINE);
        assert!(fitted.len() <= MAX_LINE, "{}", fitted.len());
        assert!(fitted.ends_with('…'));
        assert!(is_line(&fitted, MAX_LINE));
        let fitted = message(&"ü".repeat(MAX_MESSAGE * 2), MAX_MESSAGE);
        assert!(fitted.len() <= MAX_MESSAGE && fitted.ends_with('…'));
        assert_eq!(line("short", MAX_LINE), "short");
        assert_eq!(cut("abc", 1), "a", "no room for the ellipsis");
        assert!(!is_line(&"a".repeat(MAX_LINE + 1), MAX_LINE));
    }
}
