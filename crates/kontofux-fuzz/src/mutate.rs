/* mutate.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Byte-level mutations in the style of AFL/libFuzzer: bit flips,
//! interesting values (boundaries of integers, XML and text syntax
//! characters), variable-length integers claiming huge lengths, insertions,
//! deletions, repeated chunks (deep nesting, long runs), dictionary tokens
//! and splicing of two corpus entries.

use crate::rng::Rng;

/// Single bytes that tend to hit boundaries: integer limits, LEB128 varint
/// continuation bytes (0x80 and above: more bytes follow), syntax
/// characters of XML and text formats, UTF-8 lead bytes.
const INTERESTING_BYTES: &[u8] = &[
    0, 1, 2, 0x7f, 0x80, 0x81, 0xfe, 0xff, b'0', b'9', b'<', b'>', b'/', b'&', b';', b'"', b'\'', b' ', b'\n', b'\r',
    b':', b'-', b'.', b',', 0xc3, 0xe2, 0xf0,
];

/// 32-bit values at boundaries, including frame and size limits.
const INTERESTING_U32: &[u32] =
    &[0, 1, 0x7f, 0xff, 0x100, 0xffff, 0x1_0000, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff, 64 << 20, (64 << 20) + 1];

/// Derives inputs from a corpus.
pub struct Mutator<'a> {
    rng: Rng,
    corpus: &'a [Vec<u8>],
    dictionary: &'a [Vec<u8>],
    max_len: usize,
}

impl<'a> Mutator<'a> {
    /// A mutator over `corpus` (not empty) producing inputs of at most
    /// `max_len` bytes.
    pub fn new(rng: Rng, corpus: &'a [Vec<u8>], dictionary: &'a [Vec<u8>], max_len: usize) -> Self {
        assert!(!corpus.is_empty(), "the corpus is empty");
        Self { rng, corpus, dictionary, max_len }
    }

    /// A corpus entry with one to eight stacked mutations.
    pub fn next_input(&mut self) -> Vec<u8> {
        let mut input = self.rng.pick(self.corpus).clone();
        let rounds = 1 + self.rng.below(8);
        for _ in 0..rounds {
            self.mutate(&mut input);
        }
        input.truncate(self.max_len);
        input
    }

    fn mutate(&mut self, input: &mut Vec<u8>) {
        match self.rng.below(14) {
            0 => self.flip_bit(input),
            1 => {
                let byte = *self.rng.pick(INTERESTING_BYTES);
                self.set_byte(input, byte);
            }
            2 => {
                let byte = self.rng.next_u64() as u8;
                self.set_byte(input, byte);
            }
            3 => self.add_to_byte(input),
            4 => self.delete_range(input),
            5 => self.insert_random(input),
            6 => self.repeat_chunk(input),
            7 => self.overwrite_u32(input),
            8 => self.insert_token(input),
            9 => self.overwrite_with_token(input),
            10 => self.splice(input),
            11 => {
                let at = self.rng.below(input.len() + 1);
                input.truncate(at);
            }
            12 => self.overwrite_varint(input),
            _ => self.swap_bytes(input),
        }
    }

    fn position(&mut self, input: &[u8]) -> Option<usize> {
        (!input.is_empty()).then(|| self.rng.below(input.len()))
    }

    /// A length for a range, mostly short, sometimes long.
    fn span(&mut self, available: usize) -> usize {
        let long = self.rng.one_in(8);
        let max = if long { available } else { available.min(16) };
        1 + self.rng.below(max.max(1))
    }

    fn flip_bit(&mut self, input: &mut [u8]) {
        if let Some(at) = self.position(input) {
            input[at] ^= 1 << self.rng.below(8);
        }
    }

    fn set_byte(&mut self, input: &mut [u8], byte: u8) {
        if let Some(at) = self.position(input) {
            input[at] = byte;
        }
    }

    fn add_to_byte(&mut self, input: &mut [u8]) {
        if let Some(at) = self.position(input) {
            let delta = 1 + self.rng.below(35) as u8;
            input[at] = if self.rng.one_in(2) { input[at].wrapping_add(delta) } else { input[at].wrapping_sub(delta) };
        }
    }

    fn delete_range(&mut self, input: &mut Vec<u8>) {
        if let Some(at) = self.position(input) {
            let len = self.span(input.len() - at);
            input.drain(at..(at + len).min(input.len()));
        }
    }

    fn insert_random(&mut self, input: &mut Vec<u8>) {
        let at = self.rng.below(input.len() + 1);
        let len = self.span(32);
        let bytes: Vec<u8> = (0..len).map(|_| self.rng.next_u64() as u8).collect();
        input.splice(at..at, bytes);
    }

    /// Copies a chunk and inserts it several times: nesting, long runs.
    fn repeat_chunk(&mut self, input: &mut Vec<u8>) {
        let Some(start) = self.position(input) else { return };
        let len = self.span(input.len() - start);
        let chunk = input[start..(start + len).min(input.len())].to_vec();
        let most = if self.rng.one_in(4) { 256 } else { 4 };
        let times = 1 + self.rng.below(most);
        let at = self.rng.below(input.len() + 1);
        let repeated: Vec<u8> = chunk.iter().copied().cycle().take(chunk.len().saturating_mul(times)).collect();
        if input.len().saturating_add(repeated.len()) <= self.max_len {
            input.splice(at..at, repeated);
        }
    }

    fn overwrite_u32(&mut self, input: &mut [u8]) {
        if input.len() < 4 {
            return;
        }
        let value = *self.rng.pick(INTERESTING_U32);
        let bytes = if self.rng.one_in(2) { value.to_le_bytes() } else { value.to_be_bytes() };
        let at = self.rng.below(input.len() - 3);
        input[at..at + 4].copy_from_slice(&bytes);
    }

    /// Replaces one or two bytes with a LEB128 varint (how postcard writes
    /// integers, string lengths and element counts) of a boundary value, so
    /// decoders meet claims of huge lengths and counts.
    fn overwrite_varint(&mut self, input: &mut Vec<u8>) {
        let value = if self.rng.one_in(4) { u64::MAX } else { u64::from(*self.rng.pick(INTERESTING_U32)) };
        let at = self.rng.below(input.len() + 1);
        let end = (at + 1 + self.rng.below(2)).min(input.len());
        input.splice(at..end, leb128(value));
    }

    fn insert_token(&mut self, input: &mut Vec<u8>) {
        if self.dictionary.is_empty() {
            return self.insert_random(input);
        }
        let token = self.rng.pick(self.dictionary).clone();
        let at = self.rng.below(input.len() + 1);
        input.splice(at..at, token);
    }

    fn overwrite_with_token(&mut self, input: &mut Vec<u8>) {
        if self.dictionary.is_empty() {
            return self.flip_bit(input);
        }
        let token = self.rng.pick(self.dictionary).clone();
        let at = self.rng.below(input.len() + 1);
        let end = (at + token.len()).min(input.len());
        input.splice(at..end, token);
    }

    /// The start of this input followed by the end of another entry.
    fn splice(&mut self, input: &mut Vec<u8>) {
        let other = self.rng.pick(self.corpus);
        let keep = self.rng.below(input.len() + 1);
        let from = self.rng.below(other.len() + 1);
        input.truncate(keep);
        input.extend_from_slice(&other[from..]);
    }

    fn swap_bytes(&mut self, input: &mut [u8]) {
        if let (Some(a), Some(b)) = (self.position(input), self.position(input)) {
            input.swap(a, b);
        }
    }
}

/// The unsigned LEB128 encoding of `value`: 7 bits per byte, least
/// significant first, the high bit set on every byte but the last.
pub fn leb128(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(10);
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            bytes.push(low);
            return bytes;
        }
        bytes.push(low | 0x80);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leb128_matches_known_encodings() {
        assert_eq!(leb128(0), [0]);
        assert_eq!(leb128(0x7f), [0x7f]);
        assert_eq!(leb128(0x80), [0x80, 0x01]);
        assert_eq!(leb128(300), [0xac, 0x02]);
        assert_eq!(leb128(u64::MAX), [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
    }

    #[test]
    fn inputs_respect_the_length_limit_and_vary() {
        let corpus = vec![b"<Document><Amt Ccy=\"EUR\">1.00</Amt></Document>".to_vec(), Vec::new()];
        let dictionary = vec![b"<Ntry>".to_vec()];
        let mut mutator = Mutator::new(Rng::new(3), &corpus, &dictionary, 100);
        let inputs: Vec<Vec<u8>> = (0..2000).map(|_| mutator.next_input()).collect();
        assert!(inputs.iter().all(|input| input.len() <= 100));
        let distinct: std::collections::HashSet<_> = inputs.iter().collect();
        assert!(distinct.len() > 1000, "only {} distinct inputs", distinct.len());
        assert!(inputs.iter().any(|input| input.windows(6).any(|w| w == b"<Ntry>")));
    }
}
