/* flicker.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The chipTAN flicker code: five bars that a TAN generator held against
// the screen reads optically, with two triangles to align its markers.
//
// The images come from `kontofux_banking::hhd` (sync identifier, payload,
// clock bar); this module only shows them at a steady rate. The rate and
// the graphic's width are adjustable, because TAN generators differ, and
// the caller persists the user's choice. Playback is driven by the frame
// clock (a tick callback), so it pauses while the dialog is hidden, and it
// never starts by itself when the desktop asks to reduce animations.
//
// The bars must be pure black and white whatever the theme: they are a
// signal for a device, not decoration.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{cairo, glib};
use kontofux_banking::hhd::{FlickerCode, FlickerFrame};
use kontofux_core::FlickerSettings;

/// How much one press of a size button changes the width, in pixels.
const WIDTH_STEP: u32 = 20;
/// How much one press of a speed button changes the rate, in images per
/// second.
const SPEED_STEP: u32 = 2;

/// A rectangle in widget coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// Where everything is drawn for a given width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Layout {
    pub(crate) height: f64,
    pub(crate) bars: [Rect; 5],
    /// Downward triangles above the outer bars: (tip x, top y, half width,
    /// height).
    pub(crate) markers: [(f64, f64, f64, f64); 2],
}

/// The geometry for a graphic `width` pixels wide: five equal slots with
/// bars filling three quarters of each, bars twice as tall as a slot is
/// wide, and the alignment triangles centred above the first and last bar.
pub(crate) fn layout(width: f64) -> Layout {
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
pub(crate) struct Shown {
    pub(crate) index: usize,
    pub(crate) since: i64,
}

/// What to show at frame time `now` (µs) of `count` images at `fps` images
/// per second, after `shown` (`None`: playback starts with image `start`).
///
/// Advances by at most one image per call (one call per displayed frame):
/// the flicker code is self-clocked, every half-byte is sent with the clock
/// bar on and then off, so a skipped image would lose a clock edge and
/// corrupt the transmission. A late frame only shows an image longer, and
/// a rate above the display's refresh rate plays at the refresh rate.
pub(crate) fn next_image(shown: Option<Shown>, start: usize, now: i64, fps: u32, count: usize) -> Shown {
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
pub(crate) fn step_width(settings: FlickerSettings, grow: bool) -> FlickerSettings {
    let width =
        if grow { settings.width.saturating_add(WIDTH_STEP) } else { settings.width.saturating_sub(WIDTH_STEP) };
    FlickerSettings { width, ..settings }.clamped()
}

/// The rate after pressing "faster" or "slower".
pub(crate) fn step_speed(settings: FlickerSettings, faster: bool) -> FlickerSettings {
    let fps = settings.frames_per_second;
    let frames_per_second = if faster { fps.saturating_add(SPEED_STEP) } else { fps.saturating_sub(SPEED_STEP) };
    FlickerSettings { frames_per_second, ..settings }.clamped()
}

/// Whether the desktop allows animations (GNOME's "Reduce Animation" turns
/// this off).
pub(crate) fn animations_enabled() -> bool {
    gtk::Settings::default().is_none_or(|settings| settings.is_gtk_enable_animations())
}

/// Playback state, shared by the drawing area's callbacks and the buttons.
/// Holds no widgets, so there are no reference cycles.
struct State {
    frames: Vec<FlickerFrame>,
    settings: Cell<FlickerSettings>,
    /// The image shown; `None` before the first start (all bars dark).
    current: Cell<Option<usize>>,
    /// The image shown while playing, and since when; `None` when playback
    /// (re)starts.
    shown: Cell<Option<Shown>>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
}

/// The flicker graphic with its controls, ready to put into a dialog.
pub(crate) struct FlickerView {
    root: gtk::Box,
    state: Rc<State>,
}

impl FlickerView {
    /// Shows `code` at `settings`; starts playing right away if `autostart`.
    pub(crate) fn new(code: &FlickerCode, settings: FlickerSettings, autostart: bool) -> Self {
        let state = Rc::new(State {
            frames: code.frames(),
            settings: Cell::new(settings.clamped()),
            current: Cell::new(None),
            shown: Cell::new(None),
            tick: RefCell::new(None),
        });

        let area =
            gtk::DrawingArea::builder().accessible_role(gtk::AccessibleRole::Img).halign(gtk::Align::Center).build();
        area.update_property(&[gtk::accessible::Property::Label(&gettext("Flicker code for your TAN generator"))]);
        resize(&area, state.settings.get());
        {
            let state = Rc::clone(&state);
            area.set_draw_func(move |_, cr, width, _| {
                let frame = state.current.get().and_then(|index| state.frames.get(index)).copied();
                if let Err(e) = draw(cr, f64::from(width), frame) {
                    log::warn!("Failed to draw the flicker code: {e}");
                }
            });
        }

        let play = gtk::Button::new();
        play.add_css_class("circular");
        play.set_valign(gtk::Align::Center);
        let show_play_state = {
            let play = play.downgrade();
            move |playing: bool| {
                if let Some(play) = play.upgrade() {
                    let (icon, label) = if playing {
                        ("media-playback-pause-symbolic", gettext("Pause"))
                    } else {
                        ("media-playback-start-symbolic", gettext("Start Flicker Code"))
                    };
                    play.set_icon_name(icon);
                    play.set_tooltip_text(Some(&label));
                    play.update_property(&[gtk::accessible::Property::Label(&label)]);
                }
            }
        };
        show_play_state(false);
        {
            let (state, area, show) = (Rc::clone(&state), area.downgrade(), show_play_state.clone());
            play.connect_clicked(move |_| {
                if let Some(area) = area.upgrade() {
                    let playing = !is_playing(&state);
                    set_playing(&state, &area, playing);
                    show(playing);
                }
            });
        }

        let size = stepper(&gettext("Size"), &gettext("Smaller"), &gettext("Larger"), {
            let (state, area) = (Rc::clone(&state), area.downgrade());
            move |grow| {
                let settings = step_width(state.settings.get(), grow);
                state.settings.set(settings);
                if let Some(area) = area.upgrade() {
                    resize(&area, settings);
                }
            }
        });
        let speed = stepper(&gettext("Speed"), &gettext("Slower"), &gettext("Faster"), {
            let state = Rc::clone(&state);
            move |faster| {
                // The next image comes at the new rate.
                state.settings.set(step_speed(state.settings.get(), faster));
            }
        });

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        controls.set_halign(gtk::Align::Center);
        controls.append(&play);
        controls.append(&size);
        controls.append(&speed);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.append(&area);
        root.append(&controls);

        if autostart {
            set_playing(&state, &area, true);
            show_play_state(true);
        }
        Self { root, state }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// The size and speed the user ended up with.
    pub(crate) fn settings(&self) -> FlickerSettings {
        self.state.settings.get()
    }
}

fn is_playing(state: &State) -> bool {
    state.tick.borrow().is_some()
}

fn set_playing(state: &Rc<State>, area: &gtk::DrawingArea, playing: bool) {
    if !playing {
        if let Some(tick) = state.tick.borrow_mut().take() {
            tick.remove();
        }
        return;
    }
    if is_playing(state) {
        return;
    }
    state.shown.set(None);
    let callback_state = Rc::clone(state);
    let tick = area.add_tick_callback(move |area, clock| {
        let state = &callback_state;
        // Resumes after the image shown when paused.
        let start = state.current.get().map_or(0, |index| index + 1);
        let fps = state.settings.get().frames_per_second;
        let shown = next_image(state.shown.get(), start, clock.frame_time(), fps, state.frames.len());
        state.shown.set(Some(shown));
        if state.current.get() != Some(shown.index) {
            state.current.set(Some(shown.index));
            area.queue_draw();
        }
        glib::ControlFlow::Continue
    });
    state.tick.replace(Some(tick));
}

fn resize(area: &gtk::DrawingArea, settings: FlickerSettings) {
    let width = settings.width as i32;
    area.set_content_width(width);
    area.set_content_height(layout(f64::from(width)).height.ceil() as i32);
}

/// "Label [−] [+]" with accessible names for both buttons.
fn stepper(title: &str, less: &str, more: &str, on_step: impl Fn(bool) + Clone + 'static) -> gtk::Box {
    let label = gtk::Label::new(Some(title));
    label.add_css_class("dim-label");
    let button = |icon: &str, name: &str, increase: bool| {
        let button = gtk::Button::from_icon_name(icon);
        button.set_tooltip_text(Some(name));
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        let on_step = on_step.clone();
        button.connect_clicked(move |_| on_step(increase));
        button
    };
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    buttons.add_css_class("linked");
    buttons.append(&button("list-remove-symbolic", less, false));
    buttons.append(&button("list-add-symbolic", more, true));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.append(&label);
    row.append(&buttons);
    row
}

/// Draws the graphic: black background, white triangles, and the bars of
/// `frame` (all dark without one).
fn draw(cr: &cairo::Context, width: f64, frame: Option<FlickerFrame>) -> Result<(), cairo::Error> {
    let layout = layout(width);
    cr.set_source_rgb(0.0, 0.0, 0.0);
    cr.rectangle(0.0, 0.0, width, layout.height);
    cr.fill()?;

    cr.set_source_rgb(1.0, 1.0, 1.0);
    for (tip_x, top, half_width, height) in layout.markers {
        cr.move_to(tip_x - half_width, top);
        cr.line_to(tip_x + half_width, top);
        cr.line_to(tip_x, top + height);
        cr.close_path();
        cr.fill()?;
    }
    let bars = frame.map_or([false; 5], FlickerFrame::bars);
    for (bar, light) in layout.bars.iter().zip(bars) {
        if light {
            cr.rectangle(bar.x, bar.y, bar.width, bar.height);
        }
    }
    cr.fill()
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
