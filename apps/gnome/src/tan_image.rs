/* tan_image.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The image of a photoTAN or chipTAN QR challenge, large and crisp enough
// to scan from the screen.
//
// The bank helper decoded the bank's image inside its sandbox and sent raw
// RGBA pixels of a checked size (`kontofux_banking::image::TanImage`): no
// image decoder runs in the app on the bank's data. The pixels only change
// layout here, for cairo. Enlarged images are scaled with nearest-neighbour
// filtering so code modules keep sharp edges; the user can zoom in and out.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::cairo;
use kontofux_banking::image::TanImage;

/// Displayed size (the image's longer side) before any zooming, at most.
const DEFAULT_SIDE: u32 = 320;
/// Range of the displayed size, and the step when shrinking.
const MIN_SIDE: u32 = 160;
const MAX_SIDE: u32 = 640;
const SIDE_STEP: u32 = 80;

/// The scale factors an image of `width` × `height` pixels can be shown
/// at, smallest first: shrunk in steps of [`SIDE_STEP`] pixels (exact
/// factors) down to [`MIN_SIDE`], and enlarged by whole factors (every
/// pixel an equal square, so code modules stay even) up to [`MAX_SIDE`].
/// Never empty; every step changes the size.
pub(crate) fn zoom_levels(width: u32, height: u32) -> Vec<f64> {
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
pub(crate) fn default_level(levels: &[f64], width: u32, height: u32) -> usize {
    let longer = f64::from(width.max(height).max(1));
    levels.iter().rposition(|scale| scale * longer <= f64::from(DEFAULT_SIDE) + 0.5).unwrap_or(0)
}

/// RGBA pixels (alpha not premultiplied) in cairo's ARGB32 layout: native-
/// endian 32-bit words, alpha premultiplied. Rows need no padding (an
/// ARGB32 row is a multiple of 4 bytes).
pub(crate) fn to_cairo_argb32(rgba: &[u8]) -> Vec<u8> {
    let premultiply = |channel: u8, alpha: u8| ((u32::from(channel) * u32::from(alpha) + 127) / 255) as u8;
    let mut argb = Vec::with_capacity(rgba.len());
    for pixel in rgba.chunks_exact(TanImage::BYTES_PER_PIXEL) {
        let [r, g, b, a] = [pixel[0], pixel[1], pixel[2], pixel[3]];
        let word = u32::from_be_bytes([a, premultiply(r, a), premultiply(g, a), premultiply(b, a)]);
        argb.extend(word.to_ne_bytes());
    }
    argb
}

/// The image with zoom buttons.
pub(crate) struct TanImageView {
    root: gtk::Box,
}

impl TanImageView {
    pub(crate) fn new(image: TanImage) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let area =
            gtk::DrawingArea::builder().accessible_role(gtk::AccessibleRole::Img).halign(gtk::Align::Center).build();
        area.update_property(&[gtk::accessible::Property::Label(&gettext("TAN challenge image"))]);
        let zoom = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        zoom.add_css_class("linked");
        zoom.set_halign(gtk::Align::Center);
        root.append(&area);
        root.append(&zoom);
        if let Err(e) = show(&area, &zoom, &image) {
            log::warn!("Failed to show a TAN image: {e}");
            area.set_visible(false);
            zoom.set_visible(false);
            let failed = gtk::Label::new(Some(&gettext("The image from your bank could not be shown.")));
            failed.set_wrap(true);
            failed.add_css_class("warning");
            root.append(&failed);
        }
        Self { root }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }
}

/// Puts the pixels into the drawing area and sets up zooming.
fn show(area: &gtk::DrawingArea, zoom: &gtk::Box, image: &TanImage) -> Result<(), String> {
    let (width, height) = (image.width(), image.height());
    let to_i32 = |value: u32| i32::try_from(value).map_err(|e| e.to_string());
    let surface = cairo::ImageSurface::create_for_data(
        to_cairo_argb32(image.rgba()),
        cairo::Format::ARgb32,
        to_i32(width)?,
        to_i32(height)?,
        to_i32(width * 4)?,
    )
    .map_err(|e| e.to_string())?;

    let levels: Rc<[f64]> = zoom_levels(width, height).into();
    let level = Rc::new(Cell::new(default_level(&levels, width, height)));
    let resize = {
        let area = area.downgrade();
        let levels = Rc::clone(&levels);
        move |level: usize| {
            if let (Some(area), Some(scale)) = (area.upgrade(), levels.get(level)) {
                area.set_content_width((f64::from(width) * scale).round() as i32);
                area.set_content_height((f64::from(height) * scale).round() as i32);
            }
        }
    };
    resize(level.get());
    area.set_draw_func(move |_, cr, area_width, _| {
        let scale = f64::from(area_width) / f64::from(width);
        let result = (|| {
            // A white backdrop, as on paper: transparent codes stay readable
            // in dark mode.
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint()?;
            cr.scale(scale, scale);
            cr.set_source_surface(&surface, 0.0, 0.0)?;
            let filter = if scale >= 1.0 { cairo::Filter::Nearest } else { cairo::Filter::Good };
            cr.source().set_filter(filter);
            cr.paint()
        })();
        if let Err(e) = result {
            log::warn!("Failed to draw a TAN image: {e}");
        }
    });

    let button = |icon: &str, name: &str| {
        let button = gtk::Button::from_icon_name(icon);
        button.set_tooltip_text(Some(name));
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        zoom.append(&button);
        button
    };
    let zoom_out = button("zoom-out-symbolic", &gettext("Zoom Out"));
    let zoom_in = button("zoom-in-symbolic", &gettext("Zoom In"));
    // A button that would change nothing is insensitive.
    let update = {
        let (zoom_out, zoom_in, levels) = (zoom_out.downgrade(), zoom_in.downgrade(), Rc::clone(&levels));
        move |level: usize| {
            if let (Some(zoom_out), Some(zoom_in)) = (zoom_out.upgrade(), zoom_in.upgrade()) {
                zoom_out.set_sensitive(level > 0);
                zoom_in.set_sensitive(level + 1 < levels.len());
            }
        }
    };
    update(level.get());
    for (button, larger) in [(&zoom_out, false), (&zoom_in, true)] {
        let (level, levels, resize, update) = (Rc::clone(&level), Rc::clone(&levels), resize.clone(), update.clone());
        button.connect_clicked(move |_| {
            let current = level.get();
            let next = if larger { (current + 1).min(levels.len() - 1) } else { current.saturating_sub(1) };
            level.set(next);
            resize(next);
            update(next);
        });
    }
    Ok(())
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

    #[test]
    fn pixels_are_premultiplied_into_cairos_layout() {
        let rgba = [255, 0, 0, 255, 0, 0, 255, 128, 10, 20, 30, 0];
        let argb = to_cairo_argb32(&rgba);
        let words: Vec<u32> = argb.chunks_exact(4).map(|w| u32::from_ne_bytes(w.try_into().unwrap())).collect();
        assert_eq!(words, [0xFFFF_0000, 0x8000_0080, 0x0000_0000]);
    }
}
