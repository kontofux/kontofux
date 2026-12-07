/* exact_bytes.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Serde helpers for byte fields that may hold sensitive data, for use
//! with `#[serde(with = "kontofux_model::exact_bytes")]` on a `Vec<u8>`.
//!
//! The field is written as one byte string (in postcard the same bytes as a
//! sequence of `u8`: a varint length and the raw bytes) and read into a
//! buffer of exactly the right size. Decoded as a plain sequence instead,
//! a large field grows by doubling and leaves its earlier, unwiped buffers
//! behind in freed memory.

use std::fmt;

use serde::de::{Error, Visitor};
use serde::{Deserializer, Serializer};

/// Serializes `bytes` as a byte string.
pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(bytes)
}

/// Deserializes a byte string into a buffer of exactly its size.
pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    deserializer.deserialize_byte_buf(ExactBytes)
}

struct ExactBytes;

impl<'de> Visitor<'de> for ExactBytes {
    type Value = Vec<u8>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a byte string")
    }

    fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<Vec<u8>, E> {
        Ok(bytes.to_vec())
    }

    fn visit_byte_buf<E: Error>(self, bytes: Vec<u8>) -> Result<Vec<u8>, E> {
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Exact(#[serde(with = "super")] Vec<u8>);

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Plain(Vec<u8>);

    #[test]
    fn round_trips_with_the_same_encoding_as_a_plain_sequence() {
        let data: Vec<u8> = (0..=255).cycle().take(3000).collect();
        let exact = postcard::to_stdvec(&Exact(data.clone())).unwrap();
        assert_eq!(exact, postcard::to_stdvec(&Plain(data.clone())).unwrap());
        let decoded: Exact = postcard::from_bytes(&exact).unwrap();
        assert_eq!(decoded.0, data);
        assert_eq!(decoded.0.capacity(), data.len());
    }

    #[test]
    fn a_length_beyond_the_input_is_refused() {
        let mut encoded = postcard::to_stdvec(&Exact(vec![1, 2, 3])).unwrap();
        encoded[0] = 4;
        assert!(postcard::from_bytes::<Exact>(&encoded).is_err());
    }
}
