/* redact.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Takes every secret the host handed to the plugin in this operation out
//! of the plugin's log lines before they leave the host.
//!
//! A secret is replaced in each of these forms: as it is; percent-encoded
//! (upper- and lower-case hex); base64 in the standard and the URL-safe
//! alphabet, at each of the three byte offsets it can have inside a longer
//! encoded text, with and without padding; as a JSON string escapes it
//! (`\"`, `\\`, `\/` or `/`, control characters, non-ASCII as `\uXXXX` in
//! either case or as is); and as hex in either case. Of a credential bundle
//! also each value inside it ([`Redactor::add_bundle`]).
//!
//! Best effort only: a plugin can always transform a secret some other
//! way. That is why plugin log lines are dropped unless the user names the
//! plugin in `KONTOFUX_LOG`, and never forwarded by a default rule.

use zeroize::Zeroizing;

/// What a secret is replaced with.
pub const REDACTED: &str = "[redacted]";

/// Encodings shorter than this are not replaced: replacing every
/// occurrence of a one- to three-byte string would mangle ordinary text
/// (and say which letters the secret has). A secret that short is not
/// protected in the plugin's log, which is why that log is off unless the
/// user names the plugin (docs/threat-model.md).
pub const MIN_NEEDLE_LEN: usize = 4;

/// The parts of a credential bundle shorter than this aren't secrets of
/// their own (field names, short numbers).
const MIN_BUNDLE_PART_LEN: usize = 8;

/// The secrets of one operation, in every form they are replaced in.
#[derive(Default)]
pub struct Redactor {
    /// Longest first, so a longer form is replaced before a part of it.
    needles: Vec<Zeroizing<Vec<u8>>>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Redactor({} forms)", self.needles.len())
    }
}

impl Redactor {
    /// Adds `secret` in all its forms.
    pub fn add(&mut self, secret: &[u8]) {
        for needle in forms(secret) {
            if needle.len() >= MIN_NEEDLE_LEN && !self.needles.iter().any(|known| **known == *needle) {
                self.needles.push(needle);
            }
        }
        self.needles.sort_by_key(|needle| std::cmp::Reverse(needle.len()));
    }

    /// Adds a credential bundle: the whole of it, and each value inside it
    /// (the parts between JSON's structural characters, white space and
    /// escaped line breaks, such as an API key or a line of a private key,
    /// but not JSON keys; and a PEM block's body joined into one line).
    pub fn add_bundle(&mut self, bundle: &[u8]) {
        self.add(bundle);
        let text = String::from_utf8_lossy(bundle).replace("\\n", "\n").replace("\\r", "\n");
        let parts = text.split(|c: char| "{}[],:\"".contains(c) || c.is_whitespace());
        // JSON keys (`"name":`) are field names, not secrets.
        let is_key = |part: &str| {
            let quoted = format!("\"{part}\"");
            text.match_indices(&quoted).any(|(at, _)| text[at + quoted.len()..].trim_start().starts_with(':'))
        };
        for part in parts.filter(|part| part.len() >= MIN_BUNDLE_PART_LEN && !is_key(part)) {
            self.add(part.as_bytes());
        }
        // A PEM body as one line (it may be logged without its breaks).
        for block in text.split("-----").filter(|block| block.contains('\n')) {
            let joined: String = block.split_whitespace().collect();
            if joined.len() >= MIN_BUNDLE_PART_LEN {
                self.add(joined.as_bytes());
            }
        }
    }

    /// `text` with every known secret replaced by [`REDACTED`].
    pub fn redact(&self, text: &str) -> String {
        let mut bytes = text.as_bytes().to_vec();
        for needle in &self.needles {
            bytes = replace_all(&bytes, needle, REDACTED.as_bytes());
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn replace_all(haystack: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut rest = haystack;
    while let Some(at) = find(rest, needle) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(with);
        rest = &rest[at + needle.len()..];
    }
    out.extend_from_slice(rest);
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Every form of `secret` that is replaced (see the module docs).
fn forms(secret: &[u8]) -> Vec<Zeroizing<Vec<u8>>> {
    let mut forms = vec![Zeroizing::new(secret.to_vec())];
    for upper in [true, false] {
        forms.push(Zeroizing::new(percent(secret, upper)));
        forms.push(Zeroizing::new(hex(secret, upper)));
    }
    for alphabet in [STANDARD, URL_SAFE] {
        forms.push(Zeroizing::new(base64(secret, alphabet, true)));
        for offset in 0..3 {
            forms.push(Zeroizing::new(base64_inner(secret, alphabet, offset)));
        }
    }
    if let Ok(text) = std::str::from_utf8(secret) {
        for escape in [JsonEscape::Minimal, JsonEscape::Slash, JsonEscape::AsciiLower, JsonEscape::AsciiUpper] {
            forms.push(Zeroizing::new(json(text, escape).into_bytes()));
        }
    }
    forms
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// `bytes` in base64, padded or not.
fn base64(bytes: &[u8], alphabet: &[u8; 64], padded: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let chars = chunk.len() + 1;
        for i in 0..4 {
            if i < chars {
                out.push(alphabet[((n >> (18 - 6 * i)) & 63) as usize]);
            } else if padded {
                out.push(b'=');
            }
        }
    }
    out
}

/// The characters of a base64 text that only `secret` determines, when it
/// starts `offset` bytes into the encoded data (0, 1 or 2): what a longer
/// encoded text holding it always contains.
fn base64_inner(secret: &[u8], alphabet: &[u8; 64], offset: usize) -> Vec<u8> {
    let mut data = vec![0u8; offset];
    data.extend_from_slice(secret);
    let encoded = base64(&data, alphabet, false);
    data.iter_mut().for_each(|b| *b = 0);
    // Character i covers bits 6i..6i+6 of the data; those of the secret
    // run from 8·offset to 8·(offset + len).
    let first = (8 * offset).div_ceil(6);
    let end = (8 * (offset + secret.len())) / 6;
    encoded.get(first..end.max(first)).map(<[u8]>::to_vec).unwrap_or_default()
}

fn percent(bytes: &[u8], upper: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b);
        } else {
            out.push(b'%');
            out.extend_from_slice(&hex(&[b], upper));
        }
    }
    out
}

fn hex(bytes: &[u8], upper: bool) -> Vec<u8> {
    let digits: &[u8; 16] = if upper { b"0123456789ABCDEF" } else { b"0123456789abcdef" };
    bytes.iter().flat_map(|&b| [digits[usize::from(b >> 4)], digits[usize::from(b & 15)]]).collect()
}

/// How a JSON encoder may write a string.
#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonEscape {
    /// Only what must be escaped.
    Minimal,
    /// And `/` as `\/`.
    Slash,
    /// And everything beyond ASCII as `\uXXXX`, lower-case hex.
    AsciiLower,
    /// The same, upper-case hex.
    AsciiUpper,
}

fn json(text: &str, escape: JsonEscape) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let upper = escape == JsonEscape::AsciiUpper;
    let unicode = |out: &mut String, unit: u16| {
        let digits = hex(&unit.to_be_bytes(), upper);
        out.push_str("\\u");
        out.push_str(&String::from_utf8_lossy(&digits));
    };
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' if escape == JsonEscape::Slash => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => unicode(&mut out, c as u16),
            c if !c.is_ascii() && matches!(escape, JsonEscape::AsciiLower | JsonEscape::AsciiUpper) => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    unicode(&mut out, *unit);
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "s3cr3t/Pässwörd+\"x\"";

    fn redactor() -> Redactor {
        let mut redactor = Redactor::default();
        redactor.add(SECRET.as_bytes());
        redactor
    }

    fn assert_redacted(line: &str) {
        let redacted = redactor().redact(line);
        assert!(redacted.contains(REDACTED), "{line:?} became {redacted:?}");
        // No run of 6 characters of the encoded secret survives.
        for form in forms(SECRET.as_bytes()).iter().filter(|form| form.len() >= 6) {
            for window in form.windows(6) {
                let window = String::from_utf8_lossy(window);
                assert!(!redacted.contains(&*window), "{line:?} kept {window:?} in {redacted:?}");
            }
        }
    }

    #[test]
    fn the_literal_secret_is_replaced() {
        assert_eq!(redactor().redact(&format!("login with {SECRET} ok")), format!("login with {REDACTED} ok"));
        assert_eq!(redactor().redact("nothing secret here"), "nothing secret here");
    }

    #[test]
    fn percent_and_hex_forms_are_replaced_in_both_cases() {
        for upper in [true, false] {
            let percent = String::from_utf8(percent(SECRET.as_bytes(), upper)).unwrap();
            assert!(percent.contains('%'));
            assert_redacted(&format!("GET /login?password={percent}&x=1"));
            let hex = String::from_utf8(hex(SECRET.as_bytes(), upper)).unwrap();
            assert_redacted(&format!("key={hex};"));
        }
    }

    /// The secret inside a longer base64 text, at every byte offset, in
    /// both alphabets, padded or not: e.g. an HTTP Basic header.
    #[test]
    fn base64_forms_are_replaced_at_every_offset() {
        for alphabet in [STANDARD, URL_SAFE] {
            for prefix in ["", "u:", "ab:"] {
                for suffix in ["", "!", "!!"] {
                    let data = format!("{prefix}{SECRET}{suffix}");
                    for padded in [true, false] {
                        let encoded = String::from_utf8(base64(data.as_bytes(), alphabet, padded)).unwrap();
                        assert_redacted(&format!("Authorization: Basic {encoded}"));
                    }
                }
            }
        }
    }

    #[test]
    fn base64_matches_a_known_encoder() {
        assert_eq!(base64(b"any carnal pleas", STANDARD, true), b"YW55IGNhcm5hbCBwbGVhcw==");
        assert_eq!(base64(b"any carnal pleasu", STANDARD, false), b"YW55IGNhcm5hbCBwbGVhc3U");
        assert_eq!(base64(&[0xfb, 0xff], URL_SAFE, true), b"-_8=");
        assert_eq!(base64(&[0xfb, 0xff], STANDARD, true), b"+/8=");
    }

    #[test]
    fn json_escaped_forms_are_replaced() {
        for escape in [JsonEscape::Minimal, JsonEscape::Slash, JsonEscape::AsciiLower, JsonEscape::AsciiUpper] {
            let escaped = json(SECRET, escape);
            assert_redacted(&format!("{{\"password\":\"{escaped}\"}}"));
        }
        assert_eq!(json("a/ä\"\n\u{1}", JsonEscape::Slash), "a\\/ä\\\"\\n\\u0001");
        assert_eq!(json("ä😀", JsonEscape::AsciiUpper), "\\u00E4\\uD83D\\uDE00");
        assert_eq!(json("ä", JsonEscape::AsciiLower), "\\u00e4");
    }

    #[test]
    fn a_bundle_s_values_are_replaced_one_by_one() {
        let bundle = "{\"api_key\": \"ak_live_1234567890abcdef\", \"private_key\": \"-----BEGIN PRIVATE KEY-----\\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49\\nAwEHBG0wawIBAQQg0123456789abcdef\\n-----END PRIVATE KEY-----\\n\"}";
        let mut redactor = Redactor::default();
        redactor.add_bundle(bundle.as_bytes());
        let line = redactor.redact("using key ak_live_1234567890abcdef and MIGHAgEAMBMGByqGSM49AgEGCCqGSM49");
        assert_eq!(line, format!("using key {REDACTED} and {REDACTED}"));
        let joined = redactor.redact("pem=MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg0123456789abcdef");
        assert_eq!(joined, format!("pem={REDACTED}"));
        assert_eq!(redactor.redact("api_key private_key"), "api_key private_key", "short names stay");
    }

    #[test]
    fn short_forms_are_not_replaced() {
        let mut redactor = Redactor::default();
        redactor.add(b"ab");
        assert_eq!(redactor.redact("abc ab"), "abc ab");
        assert_eq!(base64_inner(b"a", STANDARD, 1), b"", "no character of one byte at offset 1 is its own alone");
    }
}
