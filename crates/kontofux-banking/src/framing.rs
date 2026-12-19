/* framing.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Length-prefixed frames on a byte stream.
//!
//! A frame is a `u32` little-endian length followed by that many bytes of
//! payload: the raw handshake, or one message encoded with postcard.
//! Lengths of 0 or above [`MAX_FRAME_LEN`] are refused before anything is
//! allocated, decoding is limited to the frame (no trailing bytes), and
//! decoded messages are validated.
//!
//! A frame above [`MAX_MESSAGE_LEN`] is decoded only if it holds one of the
//! few messages whose size is a byte string ([`Message::LARGE_VARIANTS`]:
//! backend state, a document, a file to import), which decode into no more
//! memory than the frame, and if what it holds beside the byte string fits
//! into [`MAX_MESSAGE_LEN`] ([`Message::byte_string_len`]: what a bank says
//! about a document). Everything else is made of many small parts that
//! decode into several times their encoded size (a transaction of a few
//! dozen bytes becomes a struct of hundreds), so a large frame of those is
//! refused before decoding.
//!
//! Frames may carry secrets (PIN/TAN answers), so every buffer holding one
//! is a zeroizing buffer.
//!
//! A payload is collected in a [`PayloadBuffer`], which grows with the data
//! that actually arrives: a peer announcing 64 MiB and sending a few bytes
//! makes the reader allocate a few KiB, not the announced size.
//!
//! The encode/decode functions are I/O-free, so the GTK client can use them
//! with asynchronous streams; [`read_frame`] and [`write_frame`] do blocking
//! I/O for the service.

use std::fmt;
use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::validate::{Validate, ValidationError};
pub use crate::validate::{MAX_FRAME_LEN, MAX_MESSAGE_LEN};

/// A message type of the protocol.
pub trait Message: Serialize + DeserializeOwned + Validate {
    /// The variants (by their index in the encoding: declaration order)
    /// that may be larger than [`MAX_MESSAGE_LEN`]: those whose size is a
    /// byte string.
    const LARGE_VARIANTS: &'static [u32];

    /// How much of `payload`, a message of the large `variant`, is its byte
    /// string; `None` if that can't be read. The rest may be made of small
    /// parts too, which must fit into [`MAX_MESSAGE_LEN`]. All of it by
    /// default: a message of nothing else besides.
    fn byte_string_len(variant: u32, payload: &[u8]) -> Option<usize> {
        let _ = variant;
        Some(payload.len())
    }
}

/// Whether `payload` may be decoded as a `T`, given its size: small
/// payloads always, large ones only for [`Message::LARGE_VARIANTS`] (read
/// from the payload's first field, the variant index), and only if what
/// they hold beside their byte string is small.
fn size_fits<T: Message>(payload: &[u8]) -> bool {
    if payload.len() <= MAX_MESSAGE_LEN {
        return true;
    }
    let Ok((variant, _)) = postcard::take_from_bytes::<u32>(payload) else { return false };
    T::LARGE_VARIANTS.contains(&variant)
        && T::byte_string_len(variant, payload).is_some_and(|len| payload.len().saturating_sub(len) <= MAX_MESSAGE_LEN)
}

/// Size of the length prefix.
pub const HEADER_LEN: usize = 4;

/// Why a frame couldn't be read, decoded or encoded.
#[derive(Debug)]
pub enum FrameError {
    /// The stream ended at a frame boundary (the peer closed it).
    Closed,
    /// I/O failed, or the stream ended inside a frame.
    Io(io::Error),
    /// The length prefix is 0 or larger than [`MAX_FRAME_LEN`].
    BadLength(u32),
    /// The payload is not a valid encoding of the expected message, or too
    /// large for the message it holds.
    Decode,
    /// The message decodes but breaks a protocol rule.
    Invalid(ValidationError),
    /// The message couldn't be encoded, or is too large for a frame.
    Encode,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Closed => f.write_str("the peer closed the connection"),
            FrameError::Io(e) => write!(f, "I/O error: {e}"),
            FrameError::BadLength(len) => write!(f, "invalid frame length {len}"),
            FrameError::Decode => f.write_str("undecodable message"),
            FrameError::Invalid(e) => write!(f, "invalid message: {e}"),
            FrameError::Encode => f.write_str("message can't be encoded"),
        }
    }
}

impl std::error::Error for FrameError {}

/// The payload length announced by a frame header, if acceptable.
pub fn payload_len(header: [u8; HEADER_LEN]) -> Result<usize, FrameError> {
    let len = u32::from_le_bytes(header);
    match usize::try_from(len) {
        Ok(n) if n > 0 && n <= MAX_FRAME_LEN => Ok(n),
        _ => Err(FrameError::BadLength(len)),
    }
}

/// First allocation of a [`PayloadBuffer`].
const INITIAL_PAYLOAD_CAPACITY: usize = 64 << 10;

/// Collects one frame's payload of a known length as it arrives.
///
/// The buffer starts small and doubles as data comes in, so memory follows
/// the bytes received rather than the length the peer announced. Every
/// buffer is zeroizing, including the ones left behind when it grows
/// (growing copies into a new buffer instead of reallocating in place).
pub struct PayloadBuffer {
    expected: usize,
    filled: usize,
    buffer: Zeroizing<Vec<u8>>,
}

impl PayloadBuffer {
    /// A buffer for a payload of `expected` bytes (from [`payload_len`]).
    pub fn new(expected: usize) -> Self {
        Self { expected, filled: 0, buffer: Zeroizing::new(Vec::new()) }
    }

    /// Bytes still missing.
    pub fn remaining(&self) -> usize {
        self.expected - self.filled
    }

    /// Whether the whole payload has arrived.
    pub fn is_complete(&self) -> bool {
        self.filled == self.expected
    }

    /// Space for the next bytes, empty once complete. Fill a prefix of it,
    /// then call [`PayloadBuffer::advance`].
    pub fn spare(&mut self) -> &mut [u8] {
        if self.filled == self.buffer.len() && !self.is_complete() {
            let len = self.buffer.len().saturating_mul(2).max(INITIAL_PAYLOAD_CAPACITY).min(self.expected);
            let mut bigger = Zeroizing::new(vec![0u8; len]);
            bigger[..self.filled].copy_from_slice(&self.buffer[..self.filled]);
            self.buffer = bigger;
        }
        &mut self.buffer[self.filled..]
    }

    /// Marks `n` bytes of [`PayloadBuffer::spare`] as received.
    ///
    /// # Panics
    /// If `n` is larger than the spare space (a caller bug).
    pub fn advance(&mut self, n: usize) {
        assert!(n <= self.buffer.len() - self.filled, "advanced past the received data");
        self.filled += n;
    }

    /// Copies received bytes in; fails if they are more than
    /// [`PayloadBuffer::remaining`].
    pub fn extend(&mut self, mut data: &[u8]) -> Result<(), FrameError> {
        if data.len() > self.remaining() {
            return Err(FrameError::BadLength(u32::try_from(self.filled + data.len()).unwrap_or(u32::MAX)));
        }
        while !data.is_empty() {
            let spare = self.spare();
            let n = spare.len().min(data.len());
            spare[..n].copy_from_slice(&data[..n]);
            self.advance(n);
            data = &data[n..];
        }
        Ok(())
    }

    /// The complete payload, `None` if bytes are missing.
    pub fn finish(self) -> Option<Zeroizing<Vec<u8>>> {
        if !self.is_complete() {
            return None;
        }
        let mut buffer = self.buffer;
        // A no-op unless the payload is empty, which no frame is.
        buffer.truncate(self.filled);
        Some(buffer)
    }
}

/// A complete frame (header + payload) around raw bytes.
pub fn frame_bytes(payload: &[u8]) -> Result<Zeroizing<Vec<u8>>, FrameError> {
    if payload.is_empty() || payload.len() > MAX_FRAME_LEN {
        return Err(FrameError::Encode);
    }
    let len = u32::try_from(payload.len()).map_err(|_| FrameError::Encode)?;
    let mut frame = Zeroizing::new(Vec::with_capacity(HEADER_LEN + payload.len()));
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

/// Validates and encodes `message` into a complete frame; fails if it is
/// too large (see the module documentation).
///
/// The frame is one buffer of the exact size, measured first: a growing
/// buffer would leave unwiped copies of secrets (answers, the backend
/// state) behind each time it is reallocated.
pub fn encode_message<T: Message>(message: &T) -> Result<Zeroizing<Vec<u8>>, FrameError> {
    message.validate().map_err(FrameError::Invalid)?;
    let len = postcard::serialize_with_flavor(message, postcard::ser_flavors::Size::default())
        .map_err(|_| FrameError::Encode)?;
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(FrameError::Encode);
    }
    let header = u32::try_from(len).map_err(|_| FrameError::Encode)?.to_le_bytes();
    let mut frame = Zeroizing::new(vec![0u8; HEADER_LEN + len]);
    frame[..HEADER_LEN].copy_from_slice(&header);
    let written = postcard::to_slice(message, &mut frame[HEADER_LEN..]).map_err(|_| FrameError::Encode)?.len();
    if written != len || !size_fits::<T>(&frame[HEADER_LEN..]) {
        return Err(FrameError::Encode);
    }
    Ok(frame)
}

/// Decodes and validates one message spanning all of `payload`.
///
/// Memory stays bounded by the payload: postcard takes every string and
/// byte sequence from the payload itself and preallocates a sequence only
/// if the rest of the payload could hold its claimed length (serde caps
/// that preallocation further), so a huge claimed length fails without a
/// matching allocation; and a payload above [`MAX_MESSAGE_LEN`] is decoded
/// only for a message whose size is a byte string.
pub fn decode_message<T: Message>(payload: &[u8]) -> Result<T, FrameError> {
    if !size_fits::<T>(payload) {
        return Err(FrameError::Decode);
    }
    let message: T = match postcard::take_from_bytes(payload) {
        Ok((message, [])) => message,
        _ => return Err(FrameError::Decode),
    };
    message.validate().map_err(FrameError::Invalid)?;
    Ok(message)
}

/// Reads one frame's payload. [`FrameError::Closed`] if the stream ends
/// before the first header byte.
pub fn read_frame(reader: &mut impl Read) -> Result<Zeroizing<Vec<u8>>, FrameError> {
    let mut header = [0u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Err(FrameError::Closed),
            Ok(0) => return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    let mut payload = PayloadBuffer::new(payload_len(header)?);
    while !payload.is_complete() {
        match reader.read(payload.spare()) {
            Ok(0) => return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => payload.advance(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    Ok(payload.finish().expect("the payload is complete"))
}

/// Reads and decodes one message.
pub fn read_message<T: Message>(reader: &mut impl Read) -> Result<T, FrameError> {
    decode_message(&read_frame(reader)?)
}

/// Writes a complete frame and flushes.
pub fn write_frame(writer: &mut impl Write, frame: &[u8]) -> Result<(), FrameError> {
    writer.write_all(frame).and_then(|()| writer.flush()).map_err(FrameError::Io)
}

/// Encodes, writes and flushes one message.
pub fn write_message<T: Message>(writer: &mut impl Write, message: &T) -> Result<(), FrameError> {
    write_frame(writer, &encode_message(message)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Answer;
    use crate::protocol::{ClientMessage, PromptId, Request, RequestId};
    use crate::secret::Secret;
    use crate::validate;

    fn round_trip(message: &ClientMessage) -> ClientMessage {
        let frame = encode_message(message).unwrap();
        read_message(&mut &frame[..]).unwrap()
    }

    #[test]
    fn messages_round_trip() {
        let request = ClientMessage::Request {
            id: RequestId(1),
            state: None,
            settled: vec![],
            client: crate::types::ClientInfo::default(),
            request: Request::Capabilities,
        };
        assert_eq!(round_trip(&request), request);
        let answer = ClientMessage::Answer { prompt: PromptId(3), answer: Answer::Secret(Secret::new("1234".into())) };
        assert_eq!(round_trip(&answer), answer);
    }

    #[test]
    fn frames_are_encoded_into_one_exact_buffer() {
        let answer =
            ClientMessage::Answer { prompt: PromptId(3), answer: Answer::Secret(Secret::new("x".repeat(900))) };
        let frame = encode_message(&answer).unwrap();
        assert_eq!(frame.capacity(), frame.len(), "no spare capacity, so it was never grown");
        assert_eq!(payload_len(frame[..HEADER_LEN].try_into().unwrap()).unwrap(), frame.len() - HEADER_LEN);
    }

    #[test]
    fn an_empty_stream_is_closed_but_a_cut_frame_is_an_error() {
        assert!(matches!(read_frame(&mut &b""[..]), Err(FrameError::Closed)));
        assert!(matches!(read_frame(&mut &b"\x05\0"[..]), Err(FrameError::Io(_))));
        assert!(matches!(read_frame(&mut &b"\x05\0\0\0abc"[..]), Err(FrameError::Io(_))));
    }

    #[test]
    fn oversized_and_empty_lengths_are_refused_before_reading() {
        let huge = ((MAX_FRAME_LEN + 1) as u32).to_le_bytes();
        assert!(matches!(read_frame(&mut &huge[..]), Err(FrameError::BadLength(_))));
        assert!(matches!(read_frame(&mut &u32::MAX.to_le_bytes()[..]), Err(FrameError::BadLength(u32::MAX))));
        assert!(matches!(read_frame(&mut &[0u8; 4][..]), Err(FrameError::BadLength(0))));
        assert!(frame_bytes(b"").is_err());
    }

    #[test]
    fn garbage_payloads_are_rejected() {
        for garbage in [&b"\xff"[..], b"\x09\x09\x09\x09", b"\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\xff\xff"] {
            let frame = frame_bytes(garbage).unwrap();
            let result: Result<ClientMessage, _> = read_message(&mut &frame[..]);
            assert!(matches!(result, Err(FrameError::Decode)), "{garbage:?}: {result:?}");
        }
    }

    #[test]
    fn trailing_bytes_are_rejected() {
        let mut frame = encode_message(&ClientMessage::Shutdown).unwrap().to_vec();
        frame.push(0);
        let len = (frame.len() - HEADER_LEN) as u32;
        frame[..4].copy_from_slice(&len.to_le_bytes());
        let result: Result<ClientMessage, _> = read_message(&mut &frame[..]);
        assert!(matches!(result, Err(FrameError::Decode)));
    }

    #[test]
    fn invalid_messages_are_neither_sent_nor_accepted() {
        let invalid = ClientMessage::Cancel { request: RequestId(0) };
        assert!(matches!(encode_message(&invalid), Err(FrameError::Invalid(_))));

        let payload = postcard::to_stdvec(&invalid).unwrap();
        let frame = frame_bytes(&payload).unwrap();
        let result: Result<ClientMessage, _> = read_message(&mut &frame[..]);
        assert!(matches!(result, Err(FrameError::Invalid(_))));
    }

    #[test]
    fn payload_buffers_grow_with_the_data() {
        let mut buffer = PayloadBuffer::new(MAX_FRAME_LEN);
        assert_eq!(buffer.spare().len(), INITIAL_PAYLOAD_CAPACITY);
        buffer.extend(&[7u8; INITIAL_PAYLOAD_CAPACITY + 1]).unwrap();
        assert_eq!(buffer.spare().len(), INITIAL_PAYLOAD_CAPACITY - 1);
        assert_eq!(buffer.remaining(), MAX_FRAME_LEN - INITIAL_PAYLOAD_CAPACITY - 1);
        assert!(buffer.finish().is_none());

        let mut small = PayloadBuffer::new(3);
        assert_eq!(small.spare().len(), 3);
        small.extend(b"ab").unwrap();
        assert!(small.extend(b"cd").is_err());
        small.extend(b"c").unwrap();
        assert!(small.spare().is_empty());
        assert_eq!(&small.finish().unwrap()[..], b"abc");
    }

    #[test]
    fn a_large_announced_frame_is_read_in_pieces() {
        let payload: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let frame = frame_bytes(&payload).unwrap();
        // A reader returning a few bytes at a time.
        struct Trickle<'a>(&'a [u8]);
        impl Read for Trickle<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = buf.len().min(self.0.len()).min(1000);
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        assert_eq!(&read_frame(&mut Trickle(&frame)).unwrap()[..], &payload[..]);
    }

    /// Regression: any message could fill a 64 MiB frame, and one of
    /// small parts (transactions) decodes into many times that.
    #[test]
    fn only_byte_string_messages_may_exceed_the_message_limit() {
        use crate::protocol::ServiceMessage;
        let big = |len: usize| crate::types::Statement {
            backend_ref: None,
            media_type: "application/pdf".into(),
            data: vec![7; len],
            year: None,
            number: None,
            period_start: None,
            period_end: None,
            extras: kontofux_model::BankExtras::default(),
        };
        let document = ServiceMessage::Statement { request: RequestId(1), account: 0, statement: big(MAX_MESSAGE_LEN) };
        let frame = encode_message(&document).unwrap();
        assert!(frame.len() > MAX_MESSAGE_LEN);
        assert_eq!(read_message::<ServiceMessage>(&mut &frame[..]).unwrap(), document);

        // The same size as a message of another kind: refused both ways.
        let log = ServiceMessage::Event {
            request: RequestId(1),
            event: crate::prompt::Event::Log { severity: crate::prompt::Severity::Info, text: "x".into() },
        };
        let mut payload = postcard::to_stdvec(&log).unwrap();
        payload.resize(MAX_MESSAGE_LEN + 1, 0);
        let frame = frame_bytes(&payload).unwrap();
        assert!(matches!(read_message::<ServiceMessage>(&mut &frame[..]), Err(FrameError::Decode)));
        let error = crate::error::BankError::new(crate::error::BankErrorKind::Backend, "x");
        let results =
            vec![
                crate::types::AccountFetchResult { account: crate::types::AccountRef::default(), outcome: Err(error) };
                validate::MAX_CHOICES
            ];
        let response = ServiceMessage::Response {
            request: RequestId(1),
            outcome: Ok(crate::protocol::Response::AccountData(results.into())),
        };
        assert!(encode_message(&response).unwrap().len() < MAX_MESSAGE_LEN, "small ones still go");
    }

    /// Regression: what a bank says about a document is made of small parts
    /// too; beside a document of a few bytes it filled a frame that decoded
    /// into more than a gigabyte.
    #[test]
    fn what_a_large_message_holds_beside_its_byte_string_stays_within_the_message_limit() {
        use crate::protocol::ServiceMessage;
        use kontofux_model::extras::{keys, Record};
        let note = |n: usize| {
            let mut record = Record::builder();
            record.text(keys::PURPOSE, &*format!("{n}{}", "x".repeat(16_000)));
            record.build().unwrap()
        };
        let mut extras = kontofux_model::BankExtras::builder();
        extras.records(keys::INFORMATION_ENTRIES, (0..600).map(note).collect());
        let document = |data: Vec<u8>, extras: kontofux_model::BankExtras| ServiceMessage::Statement {
            request: RequestId(1),
            account: 0,
            statement: crate::types::Statement {
                backend_ref: Some("doc".into()),
                media_type: "application/pdf".into(),
                data,
                year: Some(2026),
                number: None,
                period_start: None,
                period_end: None,
                extras,
            },
        };
        // Not valid (validating would refuse it), so encoded by hand.
        let payload = postcard::to_stdvec(&document(vec![7], extras.build())).unwrap();
        assert!(payload.len() > MAX_MESSAGE_LEN);
        assert!(
            matches!(decode_message::<ServiceMessage>(&payload), Err(FrameError::Decode)),
            "refused before decoding"
        );

        let mut said = kontofux_model::BankExtras::builder();
        said.text(keys::CLOSING_INFORMATION, "Statement 12");
        let large = document(vec![7; MAX_MESSAGE_LEN + 1], said.build());
        let frame = encode_message(&large).unwrap();
        assert_eq!(read_message::<ServiceMessage>(&mut &frame[..]).unwrap(), large, "a large document still goes");
    }

    #[test]
    fn the_large_variants_are_the_byte_string_messages() {
        use crate::protocol::ServiceMessage;
        let variant = |payload: &[u8]| postcard::take_from_bytes::<u32>(payload).unwrap().0;
        let state = kontofux_model::BackendState {
            backend: kontofux_model::BackendId::new("fake").unwrap(),
            login: "1".into(),
            format: 1,
            data: vec![1],
            captured_at: kontofux_model::Timestamp(0),
        };
        let state = postcard::to_stdvec(&ServiceMessage::State { request: RequestId(1), state }).unwrap();
        let document = postcard::to_stdvec(&ServiceMessage::Statement {
            request: RequestId(1),
            account: 0,
            statement: crate::types::Statement {
                backend_ref: None,
                media_type: "application/pdf".into(),
                data: vec![1],
                year: None,
                number: None,
                period_start: None,
                period_end: None,
                extras: kontofux_model::BankExtras::default(),
            },
        })
        .unwrap();
        let mut large = vec![variant(&state), variant(&document)];
        large.sort_unstable();
        assert_eq!(large, ServiceMessage::LARGE_VARIANTS);
        let request = ClientMessage::Request {
            id: RequestId(1),
            state: None,
            settled: vec![],
            client: crate::types::ClientInfo::default(),
            request: Request::Capabilities,
        };
        let plugin = ClientMessage::LoadPlugin(crate::plugin::PluginCode {
            plugin: kontofux_model::PluginId::new("demo").unwrap(),
            signer: kontofux_model::SignerId::from_bytes([1; 32]),
            version: kontofux_model::PluginVersion { major: 1, minor: 0, patch: 0 },
            api: crate::plugin::PLUGIN_API,
            grant: crate::plugin::PluginGrant {
                kind: kontofux_model::PluginKind::Aggregator,
                hosts: vec![],
                credentials: kontofux_model::PluginCredentials::None,
                logins: vec![],
                links: vec![],
            },
            code: vec![1],
        });
        let variants = [&request, &plugin].map(|message| variant(&postcard::to_stdvec(message).unwrap()));
        assert_eq!(variants, ClientMessage::LARGE_VARIANTS);
    }

    #[test]
    fn huge_claimed_collection_lengths_dont_allocate() {
        // A Request whose state claims a multi-gigabyte data vector, in a
        // frame of a few bytes: decoding must fail instead of allocating.
        let mut payload = vec![0u8]; // ClientMessage::Request
        payload.push(1); // id
        payload.push(1); // Some(state)
        payload.extend_from_slice(&[1, b'a']); // backend id "a"
        payload.push(1); // format
        payload.push(0xfd); // u64 length follows
        payload.extend_from_slice(&u64::MAX.to_le_bytes());
        let frame = frame_bytes(&payload).unwrap();
        let result: Result<ClientMessage, _> = read_message(&mut &frame[..]);
        assert!(matches!(result, Err(FrameError::Decode)));
    }
}
