/* tan_image.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The sizes a TAN image (a photoTAN or QR code) is shown at (the GNOME
// app's `tan_image` draws it): shrunk in exact steps, enlarged only by
// whole factors so that code modules stay even.

/// Displayed size (the image's longer side) before any zooming, at most.
pub const DEFAULT_SIDE: u32 = 320;

/// Range of the displayed size, and the step when shrinking.
pub const MIN_SIDE: u32 = 160;

pub const MAX_SIDE: u32 = 640;

pub const SIDE_STEP: u32 = 80;

/// The scale factors an image of `width` × `height` pixels can be shown
/// at, smallest first: shrunk in steps of [`SIDE_STEP`] pixels (exact
/// factors) down to [`MIN_SIDE`], and enlarged by whole factors (every
/// pixel an equal square, so code modules stay even) up to [`MAX_SIDE`].
/// Never empty; every step changes the size.
pub fn zoom_levels(width: u32, height: u32) -> Vec<f64> {
    let longer = width.max(height).max(1);
    let shrunk = (MIN_SIDE..longer.min(MAX_SIDE + 1))
        .step_by(SIDE_STEP as usize)
        .map(|side| f64::from(side) / f64::from(longer));
    let enlarged = (1..=MAX_SIDE / longer).filter(|factor| factor * longer >= MIN_SIDE).map(f64::from);
    let mut levels: Vec<f64> = shrunk.chain(enlarged).collect();
    if levels.is_empty() {
        // Too large to show whole within the range, or too small to
        // reach it: the nearest fitting size.
        levels.push(if longer > MAX_SIDE { f64::from(MAX_SIDE) / f64::from(longer) } else { 1.0 });
    }
    levels
}

/// The level shown first: the largest whose size is at most
/// [`DEFAULT_SIDE`], else the smallest.
pub fn default_level(levels: &[f64], width: u32, height: u32) -> usize {
    let longer = f64::from(width.max(height).max(1));
    levels.iter().rposition(|scale| scale * longer <= f64::from(DEFAULT_SIDE) + 0.5).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sides(width: u32, height: u32) -> Vec<u32> {
        let longer = f64::from(width.max(height));
        zoom_levels(width, height).iter().map(|scale| (scale * longer).round() as u32).collect()
    }

    #[test]
    fn small_images_are_enlarged_by_whole_factors() {
        // A 25×25 QR code: every whole factor from 160 to 640 pixels.
        let levels = zoom_levels(25, 25);
        assert_eq!(levels.first(), Some(&7.0));
        assert_eq!(levels.last(), Some(&25.0));
        assert!(levels.iter().all(|scale| scale.fract() == 0.0));
        // Shown at 12× (300 pixels) first.
        assert_eq!(levels[default_level(&levels, 25, 25)], 12.0);
    }

    #[test]
    fn every_zoom_step_changes_the_size() {
        // Images between half the largest and the default size could not
        // be enlarged before.
        for side in [25, 100, 200, 281, 300, 320, 400, 560, 641, 1000, 4000] {
            let shown = sides(side, side / 2 + 1);
            assert!(shown.windows(2).all(|pair| pair[0] < pair[1]), "{side}: {shown:?}");
            assert!(shown.iter().all(|s| (MIN_SIDE..=MAX_SIDE).contains(s)), "{side}: {shown:?}");
        }
        assert_eq!(sides(300, 300), [160, 240, 300, 600]);
        assert_eq!(sides(200, 100), [160, 200, 400, 600]);
    }

    #[test]
    fn large_images_are_shrunk_to_fit() {
        let levels = zoom_levels(640, 320);
        assert_eq!(levels[default_level(&levels, 640, 320)], 0.5);
        assert_eq!(sides(1000, 500), [160, 240, 320, 400, 480, 560, 640]);
        assert_eq!(sides(320, 320), [160, 240, 320, 640]);
        let levels = zoom_levels(320, 320);
        assert_eq!(levels[default_level(&levels, 320, 320)], 1.0);
    }

    #[test]
    fn degenerate_sizes_do_not_divide_by_zero() {
        let levels = zoom_levels(0, 0);
        assert_eq!(levels[default_level(&levels, 0, 0)], f64::from(DEFAULT_SIDE));
        // Larger than the largest side, between two steps.
        assert_eq!(sides(5000, 5000).last(), Some(&640));
    }
}
