/* flicker.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The chipTAN flicker code's geometry and timing (the GNOME app's
// `flicker` draws it): five bars that a TAN generator held against the
// screen reads optically, with two triangles to align its markers; which
// image to show at a frame's time, advancing by at most one image per
// frame (the code is self-clocked: a skipped image would corrupt the
// transmission); and the size and speed steps.

use kontofux_core::FlickerSettings;

/// How much one press of a size button changes the width, in pixels.
const WIDTH_STEP: u32 = 20;

/// How much one press of a speed button changes the rate, in images per
/// second.
const SPEED_STEP: u32 = 2;

/// A rectangle in widget coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Where everything is drawn for a given width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub height: f64,
    pub bars: [Rect; 5],
    /// Downward triangles above the outer bars: (tip x, top y, half width,
    /// height).
    pub markers: [(f64, f64, f64, f64); 2],
}

/// The geometry for a graphic `width` pixels wide: five equal slots with
/// bars filling three quarters of each, bars twice as tall as a slot is
/// wide, and the alignment triangles centred above the first and last bar.
pub fn layout(width: f64) -> Layout {
    let padding = (width * 0.04).round();
    let slot = (width - 2.0 * padding) / 5.0;
    let bar_width = slot * 0.75;
    let marker_height = (slot * 0.35).round();
    let bar_top = padding * 2.0 + marker_height;
    let bar_height = (slot * 2.0).round();
    let bars = std::array::from_fn(|index| Rect {
        x: padding + slot * index as f64 + (slot - bar_width) / 2.0,
        y: bar_top,
        width: bar_width,
        height: bar_height,
    });
    let marker = |index: usize| (padding + slot * (index as f64 + 0.5), padding, slot * 0.3, marker_height);
    Layout { height: bar_top + bar_height + padding, bars, markers: [marker(0), marker(4)] }
}

/// The image shown and since when (frame-clock time in microseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub index: usize,
    pub since: i64,
}

/// What to show at frame time `now` (µs) of `count` images at `fps` images
/// per second, after `shown` (`None`: playback starts with image `start`).
///
/// Advances by at most one image per call (one call per displayed frame):
/// the flicker code is self-clocked, every half-byte is sent with the clock
/// bar on and then off, so a skipped image would lose a clock edge and
/// corrupt the transmission. A late frame only shows an image longer, and
/// a rate above the display's refresh rate plays at the refresh rate.
pub fn next_image(shown: Option<Shown>, start: usize, now: i64, fps: u32, count: usize) -> Shown {
    let Some(shown) = shown else {
        return Shown { index: if count == 0 { 0 } else { start % count }, since: now };
    };
    if count == 0 || fps == 0 {
        return shown;
    }
    let period = 1_000_000 / i64::from(fps);
    let due = shown.since.saturating_add(period);
    if now < due {
        return shown;
    }
    // Keep the rhythm after a slightly late frame; after a long stall,
    // start the new image's period now instead of catching up.
    let since = if now.saturating_sub(due) < period { due } else { now };
    Shown { index: (shown.index + 1) % count, since }
}

/// The width after pressing "larger" (`grow`) or "smaller".
pub fn step_width(settings: FlickerSettings, grow: bool) -> FlickerSettings {
    let width =
        if grow { settings.width.saturating_add(WIDTH_STEP) } else { settings.width.saturating_sub(WIDTH_STEP) };
    FlickerSettings { width, ..settings }.clamped()
}

/// The rate after pressing "faster" or "slower".
pub fn step_speed(settings: FlickerSettings, faster: bool) -> FlickerSettings {
    let fps = settings.frames_per_second;
    let frames_per_second = if faster { fps.saturating_add(SPEED_STEP) } else { fps.saturating_sub(SPEED_STEP) };
    FlickerSettings { frames_per_second, ..settings }.clamped()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_are_evenly_spaced_and_inside_the_graphic() {
        let width = 260.0;
        let layout = layout(width);
        let gaps: Vec<f64> = layout.bars.windows(2).map(|pair| pair[1].x - pair[0].x).collect();
        assert!(gaps.iter().all(|gap| (gap - gaps[0]).abs() < 1e-9), "{gaps:?}");
        for bar in layout.bars {
            assert!(bar.x > 0.0 && bar.x + bar.width < width);
            assert!(bar.y > 0.0 && bar.y + bar.height < layout.height);
            assert!(bar.height > bar.width);
        }
    }

    #[test]
    fn markers_point_at_the_outer_bars_from_above() {
        let layout = layout(300.0);
        for ((tip_x, top, _, height), bar) in layout.markers.iter().zip([layout.bars[0], layout.bars[4]]) {
            assert!((tip_x - (bar.x + bar.width / 2.0)).abs() < 1e-9);
            assert!(top + height < bar.y);
        }
    }

    #[test]
    fn the_graphic_scales_with_its_width() {
        let (small, large) = (layout(160.0), layout(520.0));
        assert!(large.height > small.height * 2.0);
    }

    /// The images shown by frames at `times` (µs), starting at image 0.
    fn play(times: impl IntoIterator<Item = i64>, fps: u32, count: usize) -> Vec<usize> {
        let mut shown = None;
        times
            .into_iter()
            .map(|now| {
                let next = next_image(shown, 0, now, fps, count);
                shown = Some(next);
                next.index
            })
            .collect()
    }

    #[test]
    fn images_advance_at_the_chosen_rate_and_wrap() {
        // 10 images per second on a 50 Hz display: five frames each.
        let frames = play((0..=20).map(|frame| frame * 20_000), 10, 3);
        assert_eq!(frames, [0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 0, 0, 0, 0, 0, 1]);
        assert_eq!(next_image(None, 5, 0, 10, 3).index, 2, "starts where asked, within range");
    }

    #[test]
    fn a_late_frame_never_skips_an_image() {
        // A stall of half a second at 12 images per second shows the next
        // image, not the one six images on.
        assert_eq!(play([0, 500_000, 500_000 + 83_333, 500_000 + 2 * 83_333], 12, 10), [0, 1, 2, 3]);
        // 40 images per second on a 30 Hz display: one image per frame.
        let frames = play((0..10).map(|frame| frame * 33_333), 40, 100);
        assert_eq!(frames, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn slightly_late_frames_keep_the_rate() {
        // 12 images per second on a 60 Hz display with jitter: on average
        // still 12 images in a second.
        let times = (0..=60).map(|frame| frame * 16_667 + if frame % 3 == 0 { 2_000 } else { 0 });
        let frames = play(times, 12, 1_000);
        assert!((11..=13).contains(frames.last().unwrap()), "{frames:?}");
    }

    #[test]
    fn clock_glitches_never_go_backwards_or_panic() {
        let shown = Shown { index: 4, since: 1_000 };
        assert_eq!(next_image(Some(shown), 0, 0, 12, 10), shown, "time going back");
        assert_eq!(next_image(Some(shown), 0, i64::MAX, u32::MAX, 10).index, 5);
        assert_eq!(next_image(Some(Shown { index: 0, since: i64::MAX }), 0, i64::MAX, 1, 3).index, 1);
        assert_eq!(next_image(Some(Shown { index: 0, since: i64::MIN }), 0, i64::MAX, 1, 3).index, 1);
        assert_eq!(next_image(Some(shown), 0, 1_000_000, 0, 10), shown, "no rate");
        assert_eq!(next_image(None, 3, 0, 12, 0).index, 0);
        assert_eq!(next_image(Some(shown), 0, 9_000_000, 12, 0), shown, "no images");
    }

    #[test]
    fn size_and_speed_steps_stay_in_range() {
        let default = FlickerSettings::default();
        assert_eq!(step_width(default, true).width, default.width + WIDTH_STEP);
        assert_eq!(step_speed(default, false).frames_per_second, default.frames_per_second - SPEED_STEP);

        let mut settings = default;
        for _ in 0..100 {
            settings = step_speed(step_width(settings, true), true);
        }
        assert_eq!(settings.width, FlickerSettings::MAX_WIDTH);
        assert_eq!(settings.frames_per_second, FlickerSettings::MAX_FRAMES_PER_SECOND);
        for _ in 0..100 {
            settings = step_speed(step_width(settings, false), false);
        }
        assert_eq!(settings.width, FlickerSettings::MIN_WIDTH);
        assert_eq!(settings.frames_per_second, FlickerSettings::MIN_FRAMES_PER_SECOND);
    }
}
