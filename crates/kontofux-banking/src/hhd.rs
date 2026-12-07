/* hhd.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! chipTAN challenges ("Hand-Held Device" protocol, HHD 1.3 and 1.4): the
//! data a TAN generator needs, its optical transmission as a flicker code,
//! and its parts for manual entry.
//!
//! A chipTAN challenge consists of a *start code* (digits), optional
//! *control bytes* (HHD 1.4 only) and up to three *data elements* (e.g. the
//! recipient's account number and the amount), each either BCD (digits) or
//! ASCII. It reaches Kontofux in one of two forms:
//!
//! - The bank's raw challenge ("Challenge HHD_UC" of the FinTS TAN
//!   response): decimal lengths and plain characters, e.g.
//!   `039870110490631098765432100812345678041,00` —
//!   [`FlickerCode::from_challenge`].
//! - The encoded *flicker payload* that is actually transmitted, as
//!   hexadecimal text: `LC LS [control bytes] start code (LDE DE)… checksums`
//!   with binary lengths, BCD/ASCII data and a Luhn and an XOR checksum, e.g.
//!   `1784011049063F059876543210041234567844312C303019` —
//!   [`FlickerCode::from_payload`]. Banking libraries hand this form to
//!   their user interface, and the protocol carries it
//!   ([`crate::TanChallenge::Flicker`]).
//!
//! Both are parsed strictly into the same [`FlickerCode`], whose
//! [`payload`](FlickerCode::payload) re-encodes it and whose
//! [`frames`](FlickerCode::frames) are the images to flash. Anything
//! malformed is an [`HhdError`]; the UI then falls back to the bank's text
//! for manual entry.
//!
//! The flicker images follow the established implementations (HBCI4Java's
//! `FlickerRenderer`, the Sparkassen' `flickercode.js`): the sync
//! identifier `0FFF` precedes the payload; every byte is sent low half-byte
//! first; each half-byte is shown twice, with the clock bar on and then
//! off; bar 0 is the clock, bars 1 to 4 carry the half-byte's bits 0 to 3.

use std::fmt;

/// HHD allows up to three data elements.
pub const MAX_DATA_ELEMENTS: usize = 3;

/// The sync identifier sent before every payload.
const SYNC: [u8; 2] = [0x0F, 0xFF];

/// Flag of the length byte LS: control bytes follow (HHD 1.4).
const CONTROL_FLAG: u8 = 0x80;

/// The version of the HHD protocol a challenge uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HhdVersion {
    /// HHD 1.3: no control bytes, 4-bit lengths.
    V1_3,
    /// HHD 1.4: at least one control byte, 6-bit lengths.
    V1_4,
}

impl HhdVersion {
    /// The bits of a length byte that hold the length.
    fn length_mask(self) -> u8 {
        match self {
            Self::V1_3 => 0x0F,
            Self::V1_4 => 0x3F,
        }
    }

    /// The bit of a length byte that marks ASCII data.
    fn ascii_flag(self) -> u8 {
        match self {
            Self::V1_3 => 0x10,
            Self::V1_4 => 0x40,
        }
    }
}

/// How a data element is encoded in the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// Digits, two per byte, padded with `F`.
    Bcd,
    /// Printable ASCII, one character per byte.
    Ascii,
}

/// One data element of a challenge (e.g. an account number or an amount),
/// as the user would type it into the TAN generator.
#[derive(Clone, PartialEq, Eq)]
pub struct DataElement {
    encoding: Encoding,
    value: String,
}

impl DataElement {
    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// The element's characters: digits for BCD, printable ASCII otherwise.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Bytes the element takes in the payload (without its length byte).
    fn encoded_len(&self) -> usize {
        match self.encoding {
            Encoding::Bcd => self.value.len().div_ceil(2),
            Encoding::Ascii => self.value.len(),
        }
    }
}

/// A chipTAN challenge; see the module documentation.
#[derive(Clone, PartialEq, Eq)]
pub struct FlickerCode {
    control_bytes: Vec<u8>,
    start_code: String,
    data_elements: Vec<DataElement>,
}

// The challenge contains transaction details (account numbers, amounts):
// never in logs.
impl fmt::Debug for FlickerCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlickerCode")
            .field("version", &self.version())
            .field("data_elements", &self.data_elements.len())
            .finish_non_exhaustive()
    }
}

/// Why a challenge can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HhdError {
    /// Empty input.
    Empty,
    /// A character that doesn't belong there (e.g. no hex digit in a
    /// payload, no decimal digit in a length).
    InvalidCharacter,
    /// The input ends before the structure it announces.
    Truncated,
    /// The declared total length doesn't match the input.
    LengthMismatch,
    /// The start code is missing or not made of digits.
    InvalidStartCode,
    /// A data element is malformed (bad length byte, bad BCD, non-printable
    /// ASCII, too long).
    InvalidDataElement,
    /// More than [`MAX_DATA_ELEMENTS`] data elements.
    TooManyDataElements,
    /// The challenge doesn't fit into a payload (at most 255 bytes).
    TooLong,
    /// The Luhn checksum doesn't match.
    LuhnChecksum,
    /// The XOR checksum doesn't match.
    XorChecksum,
}

impl fmt::Display for HhdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "empty challenge",
            Self::InvalidCharacter => "invalid character",
            Self::Truncated => "challenge is truncated",
            Self::LengthMismatch => "declared length doesn't match",
            Self::InvalidStartCode => "invalid start code",
            Self::InvalidDataElement => "invalid data element",
            Self::TooManyDataElements => "too many data elements",
            Self::TooLong => "challenge too long",
            Self::LuhnChecksum => "Luhn checksum mismatch",
            Self::XorChecksum => "XOR checksum mismatch",
        })
    }
}

impl std::error::Error for HhdError {}

type Result<T> = std::result::Result<T, HhdError>;

/// One image of the flicker code: the clock bar and four data bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FlickerFrame {
    /// The clock bar (leftmost).
    pub clock: bool,
    /// The half-byte shown, 0 to 15; bit 0 is the bar right of the clock.
    pub data: u8,
}

impl FlickerFrame {
    /// The five bars from left to right; `true` is light.
    pub fn bars(self) -> [bool; 5] {
        let bit = |n: u8| self.data & (1 << n) != 0;
        [self.clock, bit(0), bit(1), bit(2), bit(3)]
    }
}

impl FlickerCode {
    /// Builds a challenge from its parts, checking that it can be encoded:
    /// a non-empty start code of digits, at most three data elements
    /// (digits are encoded as BCD, anything else printable as ASCII), and
    /// lengths that fit the version's length bytes and the payload.
    /// Control bytes make it HHD 1.4; the last one must not have bit 7 set,
    /// all others must.
    pub fn new(control_bytes: Vec<u8>, start_code: &str, data_elements: &[&str]) -> Result<Self> {
        let code = Self {
            control_bytes,
            start_code: start_code.to_owned(),
            data_elements: data_elements
                .iter()
                .map(|value| DataElement {
                    encoding: if is_digits(value) { Encoding::Bcd } else { Encoding::Ascii },
                    value: (*value).to_owned(),
                })
                .collect(),
        };
        code.check()?;
        Ok(code)
    }

    /// Parses the bank's raw challenge (HHD_UC): a 3- or 2-digit decimal
    /// total length (3 is tried first, then 2, as other FinTS clients do),
    /// LS as two hex digits (bit 7: control bytes follow, as hex pairs),
    /// the start code, then data elements, each a 2-digit decimal length
    /// and its characters. A data element with any non-digit is ASCII.
    pub fn from_challenge(challenge: &str) -> Result<Self> {
        if challenge.is_empty() {
            return Err(HhdError::Empty);
        }
        if !challenge.is_ascii() {
            return Err(HhdError::InvalidCharacter);
        }
        Self::from_challenge_with_length(challenge, 3).or_else(|first| {
            Self::from_challenge_with_length(challenge, 2).map_err(|second| {
                // Report the error of the reading that got further.
                if first == HhdError::LengthMismatch {
                    second
                } else {
                    first
                }
            })
        })
    }

    fn from_challenge_with_length(challenge: &str, length_digits: usize) -> Result<Self> {
        let mut reader = TextReader { text: challenge.as_bytes(), pos: 0 };
        let total = reader.decimal(length_digits)?;
        if total != reader.remaining() {
            return Err(HhdError::LengthMismatch);
        }
        let ls = reader.hex_byte()?;
        let mut control_bytes = Vec::new();
        if ls & CONTROL_FLAG != 0 {
            loop {
                let byte = reader.hex_byte()?;
                control_bytes.push(byte);
                if byte & CONTROL_FLAG == 0 {
                    break;
                }
            }
        }
        // The raw form counts characters with six bits in both versions
        // (as FinTS clients read it); bit 6 would mark an ASCII start code.
        if ls & 0x40 != 0 {
            return Err(HhdError::InvalidStartCode);
        }
        let start_code = reader.take(usize::from(ls & 0x3F)).map_err(|_| HhdError::InvalidStartCode)?;
        let mut data_elements = Vec::new();
        while reader.remaining() > 0 {
            let len = reader.decimal(2).map_err(|_| HhdError::InvalidDataElement)?;
            let value = reader.take(len).map_err(|_| HhdError::InvalidDataElement)?;
            data_elements.push(value);
        }
        Self::new(control_bytes, start_code, &data_elements)
    }

    /// Parses an encoded flicker payload (hex digits, either case) and
    /// verifies its structure and both checksums.
    pub fn from_payload(payload: &str) -> Result<Self> {
        let bytes = decode_hex(payload)?;
        let (&lc, rest) = bytes.split_first().ok_or(HhdError::Empty)?;
        if usize::from(lc) != rest.len() {
            return Err(HhdError::LengthMismatch);
        }
        // LS and the checksum byte at least.
        let Some((&checksums, body)) = rest.split_last() else {
            return Err(HhdError::Truncated);
        };
        let mut reader = ByteReader { bytes: body, pos: 0 };
        let ls = reader.byte()?;
        let mut control_bytes = Vec::new();
        if ls & CONTROL_FLAG != 0 {
            loop {
                let byte = reader.byte()?;
                control_bytes.push(byte);
                if byte & CONTROL_FLAG == 0 {
                    break;
                }
            }
        }
        let version = version_of(&control_bytes);
        if ls & !(CONTROL_FLAG | version.length_mask()) != 0 {
            // Unknown flags, or an ASCII start code: not a valid LS.
            return Err(HhdError::InvalidStartCode);
        }
        let start = reader.slice(usize::from(ls & version.length_mask())).map_err(|_| HhdError::InvalidStartCode)?;
        let start_code = decode_bcd(start).ok_or(HhdError::InvalidStartCode)?;

        let mut data_elements = Vec::new();
        while !reader.is_empty() {
            if data_elements.len() == MAX_DATA_ELEMENTS {
                return Err(HhdError::TooManyDataElements);
            }
            let lde = reader.byte()?;
            if lde & !(version.ascii_flag() | version.length_mask()) != 0 {
                return Err(HhdError::InvalidDataElement);
            }
            let data = reader.slice(usize::from(lde & version.length_mask())).map_err(|_| HhdError::Truncated)?;
            let element = if lde & version.ascii_flag() != 0 {
                DataElement { encoding: Encoding::Ascii, value: decode_ascii(data)? }
            } else {
                DataElement { encoding: Encoding::Bcd, value: decode_bcd(data).ok_or(HhdError::InvalidDataElement)? }
            };
            data_elements.push(element);
        }

        let code = Self { control_bytes, start_code, data_elements };
        code.check()?;
        let without_checksums = &bytes[..bytes.len() - 1];
        if checksums >> 4 != code.luhn_checksum() {
            return Err(HhdError::LuhnChecksum);
        }
        if checksums & 0x0F != xor_checksum(without_checksums) {
            return Err(HhdError::XorChecksum);
        }
        Ok(code)
    }

    /// HHD 1.4 if the challenge has control bytes, else 1.3.
    pub fn version(&self) -> HhdVersion {
        version_of(&self.control_bytes)
    }

    pub fn control_bytes(&self) -> &[u8] {
        &self.control_bytes
    }

    /// The start code to type into the TAN generator (digits).
    pub fn start_code(&self) -> &str {
        &self.start_code
    }

    pub fn data_elements(&self) -> &[DataElement] {
        &self.data_elements
    }

    /// The encoded payload as uppercase hex digits, checksums included.
    pub fn payload(&self) -> String {
        encode_hex(&self.payload_bytes())
    }

    /// The images of one complete transmission (sync identifier and
    /// payload), to be shown in a loop at a steady rate.
    pub fn frames(&self) -> Vec<FlickerFrame> {
        let bytes = self.payload_bytes();
        SYNC.iter()
            .chain(&bytes)
            .flat_map(|&byte| [byte & 0x0F, byte >> 4])
            .flat_map(|data| [FlickerFrame { clock: true, data }, FlickerFrame { clock: false, data }])
            .collect()
    }

    /// Checks the invariants [`new`](Self::new) documents.
    fn check(&self) -> Result<()> {
        let version = self.version();
        let mask = usize::from(version.length_mask());
        if self.start_code.is_empty() || !is_digits(&self.start_code) || self.start_code.len().div_ceil(2) > mask {
            return Err(HhdError::InvalidStartCode);
        }
        if let Some((last, others)) = self.control_bytes.split_last() {
            if last & CONTROL_FLAG != 0 || others.iter().any(|byte| byte & CONTROL_FLAG == 0) {
                return Err(HhdError::InvalidStartCode);
            }
        }
        if self.data_elements.len() > MAX_DATA_ELEMENTS {
            return Err(HhdError::TooManyDataElements);
        }
        for element in &self.data_elements {
            let valid = match element.encoding {
                Encoding::Bcd => is_digits(&element.value),
                Encoding::Ascii => element.value.bytes().all(is_printable),
            };
            if !valid || element.encoded_len() > mask {
                return Err(HhdError::InvalidDataElement);
            }
        }
        // LC counts every byte after it; it is a single byte.
        if self.body_len() + 1 > usize::from(u8::MAX) {
            return Err(HhdError::TooLong);
        }
        Ok(())
    }

    /// Bytes between LC and the checksums.
    fn body_len(&self) -> usize {
        1 + self.control_bytes.len()
            + self.start_code.len().div_ceil(2)
            + self.data_elements.iter().map(|element| 1 + element.encoded_len()).sum::<usize>()
    }

    /// The Luhn checksum over control bytes, start code and data (not the
    /// length bytes): per byte, its high half plus the digit sum of twice
    /// its low half; the checksum completes the total to a multiple of 10.
    fn luhn_checksum(&self) -> u8 {
        let mut data = self.control_bytes.clone();
        data.extend(encode_bcd(&self.start_code));
        for element in &self.data_elements {
            data.extend(encode_data(element));
        }
        let sum: u32 = data.iter().map(|&byte| u32::from(byte >> 4) + digit_sum(2 * u32::from(byte & 0x0F))).sum();
        // Always below 10.
        ((10 - sum % 10) % 10) as u8
    }

    fn payload_bytes(&self) -> Vec<u8> {
        let version = self.version();
        let start = encode_bcd(&self.start_code);
        let has_control = if self.control_bytes.is_empty() { 0 } else { CONTROL_FLAG };
        // check() guarantees that every length fits its byte.
        let mut body = Vec::with_capacity(self.body_len());
        body.push(start.len() as u8 | has_control);
        body.extend(&self.control_bytes);
        body.extend(start);
        for element in &self.data_elements {
            let flag = match element.encoding {
                Encoding::Bcd => 0,
                Encoding::Ascii => version.ascii_flag(),
            };
            body.push(element.encoded_len() as u8 | flag);
            body.extend(encode_data(element));
        }
        let mut bytes = Vec::with_capacity(body.len() + 2);
        bytes.push((body.len() + 1) as u8);
        bytes.extend(body);
        let checksums = self.luhn_checksum() << 4 | xor_checksum(&bytes);
        bytes.push(checksums);
        bytes
    }
}

fn version_of(control_bytes: &[u8]) -> HhdVersion {
    if control_bytes.is_empty() {
        HhdVersion::V1_3
    } else {
        HhdVersion::V1_4
    }
}

fn is_digits(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit())
}

fn is_printable(byte: u8) -> bool {
    (0x20..=0x7E).contains(&byte)
}

fn digit_sum(mut value: u32) -> u32 {
    let mut sum = 0;
    while value > 0 {
        sum += value % 10;
        value /= 10;
    }
    sum
}

/// XOR of all half-bytes.
fn xor_checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |sum, byte| sum ^ (byte >> 4) ^ (byte & 0x0F))
}

/// Digits, two per byte (first digit in the high half), an odd count
/// padded with `F`.
fn encode_bcd(digits: &str) -> Vec<u8> {
    digits
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let high = pair[0] - b'0';
            let low = pair.get(1).map_or(0x0F, |digit| digit - b'0');
            high << 4 | low
        })
        .collect()
}

/// The digits of BCD bytes; `F` is only allowed as the very last half-byte.
fn decode_bcd(bytes: &[u8]) -> Option<String> {
    let mut digits = String::with_capacity(bytes.len() * 2);
    let halves = bytes.iter().flat_map(|byte| [byte >> 4, byte & 0x0F]);
    let count = bytes.len() * 2;
    for (index, half) in halves.enumerate() {
        match half {
            0..=9 => digits.push(char::from(b'0' + half)),
            0x0F if index == count - 1 => {}
            _ => return None,
        }
    }
    Some(digits)
}

fn decode_ascii(bytes: &[u8]) -> Result<String> {
    if bytes.iter().all(|&byte| is_printable(byte)) {
        // Printable ASCII is valid UTF-8.
        Ok(bytes.iter().map(|&byte| char::from(byte)).collect())
    } else {
        Err(HhdError::InvalidDataElement)
    }
}

fn encode_data(element: &DataElement) -> Vec<u8> {
    match element.encoding {
        Encoding::Bcd => encode_bcd(&element.value),
        Encoding::Ascii => element.value.as_bytes().to_vec(),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    bytes
        .iter()
        .flat_map(|byte| [DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 0x0F)]])
        .map(char::from)
        .collect()
}

fn decode_hex(text: &str) -> Result<Vec<u8>> {
    if text.is_empty() {
        return Err(HhdError::Empty);
    }
    if !text.len().is_multiple_of(2) {
        return Err(HhdError::Truncated);
    }
    text.as_bytes().chunks(2).map(|pair| Ok(hex_digit(pair[0])? << 4 | hex_digit(pair[1])?)).collect()
}

fn hex_digit(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(HhdError::InvalidCharacter),
    }
}

/// Reads the bank's raw (text) challenge.
struct TextReader<'a> {
    text: &'a [u8],
    pos: usize,
}

impl<'a> TextReader<'a> {
    fn remaining(&self) -> usize {
        self.text.len() - self.pos
    }

    fn take(&mut self, len: usize) -> Result<&'a str> {
        let end = self.pos.checked_add(len).filter(|&end| end <= self.text.len()).ok_or(HhdError::Truncated)?;
        let part = &self.text[self.pos..end];
        self.pos = end;
        // The whole input was checked to be ASCII.
        std::str::from_utf8(part).map_err(|_| HhdError::InvalidCharacter)
    }

    fn decimal(&mut self, digits: usize) -> Result<usize> {
        let part = self.take(digits)?;
        if !is_digits(part) {
            return Err(HhdError::InvalidCharacter);
        }
        part.parse().map_err(|_| HhdError::InvalidCharacter)
    }

    fn hex_byte(&mut self) -> Result<u8> {
        let part = self.take(2)?.as_bytes();
        Ok(hex_digit(part[0])? << 4 | hex_digit(part[1])?)
    }
}

/// Reads a decoded payload.
struct ByteReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    fn is_empty(&self) -> bool {
        self.pos == self.bytes.len()
    }

    fn byte(&mut self) -> Result<u8> {
        let byte = *self.bytes.get(self.pos).ok_or(HhdError::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    fn slice(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).filter(|&end| end <= self.bytes.len()).ok_or(HhdError::Truncated)?;
        let part = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(part)
    }
}

#[cfg(test)]
mod tests;
