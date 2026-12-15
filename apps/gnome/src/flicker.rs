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
// signal for a device, not decoration. The geometry, the timing and the
// size and speed steps are `kontofux_app::flicker`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{cairo, glib};
use kontofux_app::flicker::{layout, next_image, step_speed, step_width, Shown};
use kontofux_banking::hhd::{FlickerCode, FlickerFrame};
use kontofux_core::FlickerSettings;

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
