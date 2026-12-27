/* text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Rules for text that is shown to the user or stored for showing.

/// Whether `c` is invisible formatting that can reorder, hide or break text:
/// bidirectional controls and marks, zero-width characters, line and
/// paragraph separators, word joiners and invisible operators, the byte
/// order mark and interlinear annotation controls.
pub fn is_invisible_format(c: char) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bidi_controls_and_zero_width_characters_are_invisible_formatting() {
        for c in ['\u{061C}', '\u{200B}', '\u{200F}', '\u{2028}', '\u{202E}', '\u{2060}', '\u{2066}', '\u{2069}'] {
            assert!(is_invisible_format(c), "{c:?}");
        }
        for c in ['\u{FEFF}', '\u{FFF9}', '\u{FFFB}'] {
            assert!(is_invisible_format(c), "{c:?}");
        }
        for c in ['a', 'ä', '€', ' ', '\u{2027}', '\u{2065}', '\u{FFFC}', '\u{200A}'] {
            assert!(!is_invisible_format(c), "{c:?}");
        }
    }
}
