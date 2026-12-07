/* decode.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Decoding TAN images (feature `decode`): PNG with `png`, JPEG with
//! `zune-jpeg`, both pure Rust. Only the bank helper's backend runs it, in
//! the helper's sandbox, on data [`ImageInfo::read`] has checked: a
//! supported format whose header declares an acceptable size. The decoders
//! are held to that size, so a forged header can't make them allocate more.

use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};

use png::{BitDepth, ColorType, Transformations};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use super::{ImageError, ImageFormat, ImageInfo, TanImage, MAX_IMAGE_PIXELS};

/// The most bytes a decoder may allocate for the decoded image: 16-bit RGBA
/// of the largest image accepted, with room for its rows' filter bytes.
const MAX_DECODED: usize = MAX_IMAGE_PIXELS as usize * 8 + (1 << 16);

/// Decodes a bank's TAN image into RGBA pixels.
///
/// # Errors
///
/// What [`ImageInfo::read`] refuses, and [`ImageError::Undecodable`] for
/// data a decoder rejects, or that decodes to another size than its header
/// declares. A decoder that panics on hostile data counts as rejecting it.
pub fn decode(data: &[u8]) -> Result<TanImage, ImageError> {
    let info = ImageInfo::read(data)?;
    let decoded = catch_unwind(AssertUnwindSafe(|| match info.format {
        ImageFormat::Png => decode_png(data),
        ImageFormat::Jpeg => decode_jpeg(data),
    }))
    .unwrap_or(Err(ImageError::Undecodable))?;
    if (decoded.width(), decoded.height()) != (info.width, info.height) {
        return Err(ImageError::Undecodable);
    }
    Ok(decoded)
}

fn decode_png(data: &[u8]) -> Result<TanImage, ImageError> {
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: MAX_DECODED });
    // Palettes and low bit depths expanded, 16 bits cut to 8.
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| ImageError::Undecodable)?;
    let size = reader.output_buffer_size().filter(|&size| size <= MAX_DECODED).ok_or(ImageError::Undecodable)?;
    let mut buffer = vec![0; size];
    let frame = reader.next_frame(&mut buffer).map_err(|_| ImageError::Undecodable)?;
    if frame.bit_depth != BitDepth::Eight {
        return Err(ImageError::Undecodable);
    }
    let channels = match frame.color_type {
        ColorType::Grayscale => Channels::Gray,
        ColorType::GrayscaleAlpha => Channels::GrayAlpha,
        ColorType::Rgb => Channels::Rgb,
        ColorType::Rgba => Channels::Rgba,
        ColorType::Indexed => return Err(ImageError::Undecodable),
    };
    let rows = buffer.chunks_exact(frame.line_size).take(frame.height as usize);
    let pixels = rows.flat_map(|row| row.get(..frame.width as usize * channels.len()).unwrap_or_default());
    to_image(frame.width, frame.height, channels, pixels.copied())
}

fn decode_jpeg(data: &[u8]) -> Result<TanImage, ImageError> {
    let side = super::MAX_IMAGE_SIDE as usize;
    let options =
        DecoderOptions::default().set_max_width(side).set_max_height(side).jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    let rgba = decoder.decode().map_err(|_| ImageError::Undecodable)?;
    let (width, height) = decoder.dimensions().ok_or(ImageError::Undecodable)?;
    let width = u32::try_from(width).map_err(|_| ImageError::Undecodable)?;
    let height = u32::try_from(height).map_err(|_| ImageError::Undecodable)?;
    TanImage::new(width, height, rgba).map_err(|_| ImageError::Undecodable)
}

/// The channels of a decoded PNG row, 8 bits each.
#[derive(Debug, Clone, Copy)]
enum Channels {
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
}

impl Channels {
    fn len(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::GrayAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    fn to_rgba(self, pixel: &[u8]) -> [u8; 4] {
        match (self, pixel) {
            (Self::Gray, [gray]) => [*gray, *gray, *gray, u8::MAX],
            (Self::GrayAlpha, [gray, alpha]) => [*gray, *gray, *gray, *alpha],
            (Self::Rgb, [red, green, blue]) => [*red, *green, *blue, u8::MAX],
            (Self::Rgba, [red, green, blue, alpha]) => [*red, *green, *blue, *alpha],
            _ => [0; 4],
        }
    }
}

/// The image of `width` × `height` pixels given as `channels` samples.
fn to_image(
    width: u32,
    height: u32,
    channels: Channels,
    samples: impl Iterator<Item = u8>,
) -> Result<TanImage, ImageError> {
    let samples: Vec<u8> = samples.collect();
    let rgba = samples.chunks_exact(channels.len()).flat_map(|pixel| channels.to_rgba(pixel)).collect();
    TanImage::new(width, height, rgba).map_err(|_| ImageError::Undecodable)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3 × 2 JPEG of one colour (0x3080C0), as an encoder writes it.
    const JPEG: &[u8] = include_bytes!("../../tests/fixtures/tan-3x2.jpg");

    fn png(width: u32, height: u32, color: png::ColorType, depth: png::BitDepth, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        bytes
    }

    #[test]
    fn png_images_become_rgba_whatever_their_colour_type() {
        let rgb = png(2, 1, ColorType::Rgb, BitDepth::Eight, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(decode(&rgb).unwrap().rgba(), [1, 2, 3, 255, 4, 5, 6, 255]);
        let gray_alpha = png(1, 2, ColorType::GrayscaleAlpha, BitDepth::Eight, &[9, 100, 7, 0]);
        assert_eq!(decode(&gray_alpha).unwrap().rgba(), [9, 9, 9, 100, 7, 7, 7, 0]);
        // One bit per pixel: black and white, expanded.
        let bits = png(2, 1, ColorType::Grayscale, BitDepth::One, &[0b0100_0000]);
        assert_eq!(decode(&bits).unwrap().rgba(), [0, 0, 0, 255, 255, 255, 255, 255]);
        // Sixteen bits per sample are cut to eight.
        let deep = png(1, 1, ColorType::Rgba, BitDepth::Sixteen, &[1, 0, 2, 0, 3, 0, 4, 0]);
        assert_eq!(decode(&deep).unwrap().rgba(), [1, 2, 3, 4]);
    }

    #[test]
    fn jpeg_images_become_rgba_of_their_declared_size() {
        let image = decode(JPEG).unwrap();
        assert_eq!((image.width(), image.height()), (3, 2));
        let first = &image.rgba()[..4];
        // Lossy: close to the colour encoded.
        for (got, want) in first.iter().zip([0x30u8, 0x80, 0xC0, 0xFF]) {
            assert!(got.abs_diff(want) <= 4, "{first:?}");
        }
    }

    #[test]
    fn truncated_or_damaged_data_is_refused() {
        let image = png(4, 4, ColorType::Rgb, BitDepth::Eight, &[7; 48]);
        for broken in [&image[..image.len() - 20], &JPEG[..JPEG.len() / 2]] {
            assert!(decode(broken).is_err());
        }
        let mut garbled = image.clone();
        let middle = garbled.len() / 2;
        garbled[middle..middle + 8].fill(0xA5);
        assert_eq!(decode(&garbled).unwrap_err(), ImageError::Undecodable, "the checksum no longer fits");
    }

    #[test]
    fn a_header_that_lies_about_the_size_is_refused() {
        // The IHDR says 4 × 4; the checker reads that, the decoder must agree.
        let mut image = png(4, 4, ColorType::Rgb, BitDepth::Eight, &[7; 48]);
        image[16..24].copy_from_slice(&[0, 0, 0, 5, 0, 0, 0, 4]);
        assert!(decode(&image).is_err());
        // A JPEG whose frame header claims more lines than it has data for:
        // refused, or the missing lines filled in, never another size.
        let mut jpeg = JPEG.to_vec();
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        jpeg[sof + 5..sof + 7].copy_from_slice(&2048u16.to_be_bytes());
        if let Ok(image) = decode(&jpeg) {
            assert_eq!((image.width(), image.height()), (3, 2048));
        }
    }

    #[test]
    fn what_the_header_check_refuses_never_reaches_a_decoder() {
        assert_eq!(decode(b"GIF89a").unwrap_err(), ImageError::UnsupportedFormat);
        let huge = png(1, 1, ColorType::Rgb, BitDepth::Eight, &[0; 3]);
        let mut huge = huge.clone();
        huge[16..24].copy_from_slice(&[0, 0, 0x10, 0, 0, 0, 0x10, 0]);
        assert_eq!(decode(&huge).unwrap_err(), ImageError::BadDimensions);
    }
}
