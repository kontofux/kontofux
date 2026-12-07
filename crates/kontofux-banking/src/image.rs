/* image.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Images of TAN challenges (photoTAN, chipTAN QR).
//!
//! The bank's encoded image is decoded in the bank helper, inside its
//! sandbox: the app only ever gets raw pixels ([`TanImage`]), checked for
//! size, and runs no image decoder on data from the bank.
//!
//! In the helper, the encoded data is checked before a decoder sees it
//! ([`ImageInfo::read`]): banks don't reliably declare the type of their
//! images, so the format is determined from the data itself, only PNG and
//! JPEG are accepted, and the dimensions declared in the header are limited,
//! so a small file can't make the decoder allocate a huge picture. The
//! helper's backend then decodes it with [`decode`] (feature `decode`, pure
//! Rust), which the app never links.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::validate::{self, ensure, Validate, MAX_IMAGE_LEN};

#[cfg(feature = "decode")]
mod decode;
#[cfg(feature = "decode")]
pub use decode::decode;

/// Widest or tallest TAN image accepted, in pixels. Real challenges are a
/// few hundred pixels at most.
pub const MAX_IMAGE_SIDE: u32 = 2048;
/// Most pixels a TAN image may have (decoded, 4 bytes each: 4 MiB).
pub const MAX_IMAGE_PIXELS: u64 = 1024 * 1024;

/// An encoded image format the helper decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageFormat {
    Png,
    Jpeg,
}

impl ImageFormat {
    /// Determines the format from the data's signature, ignoring any
    /// declared MIME type. `None` if it is none of the supported formats.
    pub fn sniff(data: &[u8]) -> Option<Self> {
        if data.starts_with(PNG_SIGNATURE) {
            Some(Self::Png)
        } else if data.starts_with(b"\xff\xd8\xff") {
            Some(Self::Jpeg)
        } else {
            None
        }
    }

    /// The MIME type, e.g. `image/png`.
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Why image data is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageError {
    /// Not one of the supported formats.
    UnsupportedFormat,
    /// More than [`MAX_IMAGE_LEN`] bytes.
    TooLarge,
    /// The header is truncated or malformed, so the size is unknown.
    Malformed,
    /// Zero width or height, or beyond [`MAX_IMAGE_SIDE`] /
    /// [`MAX_IMAGE_PIXELS`].
    BadDimensions,
    /// The header is fine, but the image can't be decoded (or decodes to
    /// another size than its header says).
    Undecodable,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedFormat => "unsupported image format",
            Self::TooLarge => "image data too large",
            Self::Malformed => "malformed image header",
            Self::BadDimensions => "image dimensions out of range",
            Self::Undecodable => "image data can't be decoded",
        })
    }
}

impl std::error::Error for ImageError {}

/// Format and size of an acceptable TAN image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
}

impl ImageInfo {
    /// Checks image data before it is passed on or decoded: at most
    /// [`MAX_IMAGE_LEN`] bytes, a supported format (by signature), and a
    /// header declaring a size within [`MAX_IMAGE_SIDE`] and
    /// [`MAX_IMAGE_PIXELS`]. Doesn't decode the image itself.
    pub fn read(data: &[u8]) -> Result<Self, ImageError> {
        if data.len() > MAX_IMAGE_LEN {
            return Err(ImageError::TooLarge);
        }
        let format = ImageFormat::sniff(data).ok_or(ImageError::UnsupportedFormat)?;
        let (width, height) = match format {
            ImageFormat::Png => png_size(data),
            ImageFormat::Jpeg => jpeg_size(data),
        }
        .ok_or(ImageError::Malformed)?;
        if !dimensions_fit(width, height) {
            return Err(ImageError::BadDimensions);
        }
        Ok(Self { format, width, height })
    }
}

/// Whether an image of `width` × `height` pixels is acceptable.
fn dimensions_fit(width: u32, height: u32) -> bool {
    let pixels = u64::from(width) * u64::from(height);
    width > 0 && height > 0 && width <= MAX_IMAGE_SIDE && height <= MAX_IMAGE_SIDE && pixels <= MAX_IMAGE_PIXELS
}

/// A decoded TAN image: 8-bit RGBA pixels (alpha not premultiplied), row by
/// row from the top, without padding. Its size is within
/// [`MAX_IMAGE_SIDE`] and [`MAX_IMAGE_PIXELS`], and the pixel data has
/// exactly that size ([`TanImage::new`]).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TanImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl TanImage {
    /// Bytes per pixel.
    pub const BYTES_PER_PIXEL: usize = 4;

    /// An image of `width` × `height` pixels with the RGBA data `rgba`;
    /// refused if the size is out of range or doesn't match the data.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, ImageError> {
        let image = Self { width, height, rgba };
        image.validate().map_err(|_| ImageError::BadDimensions)?;
        Ok(image)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, see [`TanImage`].
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

impl fmt::Debug for TanImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TanImage").field("width", &self.width).field("height", &self.height).finish()
    }
}

impl Validate for TanImage {
    fn validate(&self) -> validate::Result {
        ensure(dimensions_fit(self.width, self.height), "tan.image", "size out of range")?;
        // Can't overflow: at most MAX_IMAGE_PIXELS pixels.
        let expected = self.width as usize * self.height as usize * Self::BYTES_PER_PIXEL;
        ensure(self.rgba.len() == expected, "tan.image", "pixel data doesn't match the size")
    }
}

fn be16(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?)))
}

/// The IHDR chunk must come first, right after the signature.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    let ihdr = data.get(PNG_SIGNATURE.len()..PNG_SIGNATURE.len() + 16)?;
    if &ihdr[0..8] != b"\0\0\0\x0dIHDR" {
        return None;
    }
    let width = u32::from_be_bytes(ihdr[8..12].try_into().ok()?);
    let height = u32::from_be_bytes(ihdr[12..16].try_into().ok()?);
    Some((width, height))
}

/// The size from the first start-of-frame segment, walking the segments
/// after SOI. Anything a decoder would read differently is malformed: a
/// stuffed byte (`FF 00`) or a reserved marker where a marker must be (a
/// decoder skips those and might find another frame header after them), or
/// a second SOI.
fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    let mut pos = 2;
    loop {
        if *data.get(pos)? != 0xFF {
            return None;
        }
        // Fill bytes may precede a marker.
        while *data.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = *data.get(pos)?;
        pos += 1;
        match marker {
            // Markers without a segment.
            0x01 | 0xD0..=0xD7 => continue,
            // Stuffing, reserved markers, a second start of image; end of
            // image or start of scan before any frame header.
            0x00 | 0x02..=0xBF | 0xD8 | 0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = be16(data, pos)? as usize;
        if len < 2 {
            return None;
        }
        // SOF0..SOF15, except DHT (C4), JPG (C8) and DAC (CC).
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            // Length, precision, height, width.
            let height = be16(data, pos + 3)?;
            let width = be16(data, pos + 5)?;
            return Some((width, height));
        }
        pos = pos.checked_add(len)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = PNG_SIGNATURE.to_vec();
        data.extend(b"\0\0\0\x0dIHDR");
        data.extend(width.to_be_bytes());
        data.extend(height.to_be_bytes());
        data.extend(b"\x08\x06\0\0\0rest");
        data
    }

    /// SOI, an APP0 segment, then a baseline frame header (SOF0).
    fn jpeg(width: u16, height: u16, sof: u8) -> Vec<u8> {
        let mut data = b"\xff\xd8\xff\xe0\0\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0".to_vec();
        data.extend([0xFF, 0xFF, sof, 0, 17, 8]);
        data.extend(height.to_be_bytes());
        data.extend(width.to_be_bytes());
        data.extend([3; 10]);
        data
    }

    #[test]
    fn formats_are_recognised_by_their_signature() {
        assert_eq!(ImageFormat::sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some(ImageFormat::Png));
        assert_eq!(ImageFormat::sniff(b"\xff\xd8\xff\xe0\0\x10JFIF"), Some(ImageFormat::Jpeg));
    }

    #[test]
    fn everything_else_is_rejected() {
        for data in [
            &b""[..],
            b"\x89PN",
            b"<svg xmlns=",
            b"GIF89a\x01\0",
            b"GIF87a",
            b"BM\0\0",
            b"RIFF\0\0\0\0WEBP",
            b"%PDF-1.7",
        ] {
            assert_eq!(ImageFormat::sniff(data), None, "{data:?}");
            assert_eq!(ImageInfo::read(data), Err(ImageError::UnsupportedFormat));
        }
    }

    #[test]
    fn mime_types() {
        assert_eq!(ImageFormat::Png.mime_type(), "image/png");
        assert_eq!(ImageFormat::Jpeg.mime_type(), "image/jpeg");
    }

    #[test]
    fn sizes_are_read_from_the_headers() {
        let info = |data: &[u8]| ImageInfo::read(data).map(|i| (i.format, i.width, i.height));
        assert_eq!(info(&png(300, 200)), Ok((ImageFormat::Png, 300, 200)));
        assert_eq!(info(&jpeg(640, 480, 0xC0)), Ok((ImageFormat::Jpeg, 640, 480)));
        // Progressive JPEG (SOF2).
        assert_eq!(info(&jpeg(16, 9, 0xC2)), Ok((ImageFormat::Jpeg, 16, 9)));
    }

    #[test]
    fn jpeg_segments_before_the_frame_are_skipped() {
        // A DHT segment (C4) is not a frame header even though it is in
        // the SOF range.
        let mut data = b"\xff\xd8\xff\xc4\0\x04\x01\x02".to_vec();
        data.extend(&jpeg(33, 44, 0xC1)[2..]);
        assert_eq!(ImageInfo::read(&data).map(|i| (i.width, i.height)), Ok((33, 44)));
    }

    #[test]
    fn huge_or_empty_images_are_refused() {
        assert_eq!(ImageInfo::read(&png(MAX_IMAGE_SIDE, 512)).map(|i| i.width), Ok(MAX_IMAGE_SIDE));
        assert_eq!(ImageInfo::read(&png(1024, 1024)).map(|i| i.width), Ok(1024));
        assert_eq!(ImageInfo::read(&png(1024, 1025)), Err(ImageError::BadDimensions), "too many pixels");
        assert_eq!(ImageInfo::read(&png(MAX_IMAGE_SIDE + 1, 1)), Err(ImageError::BadDimensions));
        assert_eq!(ImageInfo::read(&png(1, u32::MAX)), Err(ImageError::BadDimensions));
        assert_eq!(ImageInfo::read(&png(0, 10)), Err(ImageError::BadDimensions));
        assert_eq!(ImageInfo::read(&jpeg(10, 0, 0xC0)), Err(ImageError::BadDimensions));
        let mut big = png(10, 10);
        big.resize(MAX_IMAGE_LEN + 1, 0);
        assert_eq!(ImageInfo::read(&big), Err(ImageError::TooLarge));
    }

    #[test]
    fn malformed_headers_are_refused() {
        // Cut off within the size fields.
        for (data, cut) in [(png(10, 10), 22), (jpeg(10, 10, 0xC0), 28)] {
            for len in 8..cut {
                assert_eq!(ImageInfo::read(&data[..len]), Err(ImageError::Malformed), "{len}");
            }
            assert!(ImageInfo::read(&data[..cut + 2]).is_ok());
        }
        // PNG whose first chunk isn't IHDR.
        let mut data = png(10, 10);
        data[12..16].copy_from_slice(b"tEXt");
        assert_eq!(ImageInfo::read(&data), Err(ImageError::Malformed));
        // JPEG: scan before any frame header, bad segment length, garbage.
        assert_eq!(ImageInfo::read(b"\xff\xd8\xff\xda\0\x08abcdef"), Err(ImageError::Malformed));
        assert_eq!(ImageInfo::read(b"\xff\xd8\xff\xe0\0\x01"), Err(ImageError::Malformed));
        assert_eq!(ImageInfo::read(b"\xff\xd8\xff\xe0\0\x04ab\x00"), Err(ImageError::Malformed));
        assert_eq!(ImageInfo::read(b"\xff\xd8\xff\xe0\xff\xff"), Err(ImageError::Malformed));
    }

    /// Regression: a stuffed byte (`FF 00`) or a reserved marker where a
    /// marker belongs was taken for a segment with a length, so the walk
    /// could see a small frame header that a decoder (which skips such
    /// bytes) never reads, while the decoder reads a huge one.
    #[test]
    fn jpeg_walks_refuse_what_a_decoder_would_read_differently() {
        let small_and_huge = |marker: u8| {
            // A pseudo-segment hiding what a decoder sees: a frame header
            // of 65535 × 65535.
            let mut data = vec![0xFF, 0xD8, 0xFF, marker, 0x00, 15];
            data.extend([0xFF, 0xC0, 0, 11, 8, 0xFF, 0xFF, 0xFF, 0xFF, 1, 1, 0x11, 0]);
            data.extend(&jpeg(16, 16, 0xC0)[2..]);
            data
        };
        for marker in [0x00, 0x02, 0x4F, 0xBF] {
            assert_eq!(ImageInfo::read(&small_and_huge(marker)), Err(ImageError::Malformed), "{marker:#04x}");
        }
        // A second start of image.
        let mut twice = b"\xff\xd8\xff\xd8".to_vec();
        twice.extend(&jpeg(16, 16, 0xC0)[2..]);
        assert_eq!(ImageInfo::read(&twice), Err(ImageError::Malformed));
    }

    #[test]
    fn decoded_images_must_have_the_size_they_claim() {
        assert!(TanImage::new(2, 3, vec![0; 24]).is_ok());
        assert_eq!(TanImage::new(2, 3, vec![0; 23]), Err(ImageError::BadDimensions));
        assert_eq!(TanImage::new(2, 3, vec![0; 25]), Err(ImageError::BadDimensions));
        assert_eq!(TanImage::new(0, 0, Vec::new()), Err(ImageError::BadDimensions));
        assert_eq!(TanImage::new(1024, 1025, vec![0; 1024 * 1025 * 4]), Err(ImageError::BadDimensions));
        let wide = vec![0; (MAX_IMAGE_SIDE as usize + 1) * 4];
        assert_eq!(TanImage::new(MAX_IMAGE_SIDE + 1, 1, wide), Err(ImageError::BadDimensions));
        let image = TanImage::new(1, 1, vec![1, 2, 3, 4]).unwrap();
        assert_eq!((image.width(), image.height(), image.rgba()), (1, 1, &[1, 2, 3, 4][..]));
        assert_eq!(format!("{image:?}"), "TanImage { width: 1, height: 1 }");
    }
}
