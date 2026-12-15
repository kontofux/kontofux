/* chart_style.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// How charts and category colours are drawn in the current style: text
// and lines in the widget's foreground colour (so dark and high-contrast
// styles apply), series in the accent colour or a palette colour, labels
// in the desktop's font at a size that follows its text scaling.
//
// Colours that carry meaning (negative, positive, approaching, over) and
// category colours come from the palette the user chose (`palette.rs`,
// `style::palette`), in the variant for a light or dark background, like
// the widgets' (`style.rs`). In high contrast every category colour is
// the text colour: colour never carries meaning on its own anyway (see
// the Reports tab).

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use kontofux_core::reports::{AlertLevel, CategoryColor};
use kontofux_core::{ColorPalette, Money};

use kontofux_app::palette::{self, Variant};

/// Label size relative to the desktop's font: like a caption.
const LABEL_SCALE: f64 = 0.75;

/// A colour as red, green, blue and alpha, 0 to 1.
pub(crate) type Rgba = [f64; 4];

/// How a chart is drawn in the current style.
pub(crate) struct ChartStyle {
    /// The widget's foreground colour.
    pub(crate) text: Rgba,
    pub(crate) accent: Rgba,
    /// Negative amounts and spending (red, or vermillion).
    pub(crate) negative: Rgba,
    /// Positive amounts and income (green, or blue).
    pub(crate) positive: Rgba,
    /// Fills of what is approaching a limit (amber).
    pub(crate) approaching_fill: Rgba,
    /// Fills of what is over a limit (red, or vermillion).
    pub(crate) over_fill: Rgba,
    pub(crate) palette: ColorPalette,
    pub(crate) dark: bool,
    pub(crate) high_contrast: bool,
    pub(crate) font_family: String,
    pub(crate) font_px: f64,
}

fn rgba(color: gtk::gdk::RGBA) -> Rgba {
    [f64::from(color.red()), f64::from(color.green()), f64::from(color.blue()), f64::from(color.alpha())]
}

fn opaque([r, g, b]: palette::Rgb) -> Rgba {
    [r, g, b, 1.0]
}

impl ChartStyle {
    pub(crate) fn of(widget: &impl IsA<gtk::Widget>) -> Self {
        let widget = widget.as_ref();
        let font = widget.pango_context().font_description();
        let font_family = font.as_ref().and_then(|font| font.family()).map_or_else(|| "Sans".into(), |f| f.to_string());
        // Points (or pixels, if absolute) at the desktop's resolution, which
        // GNOME's text scaling changes.
        let size = font.as_ref().map_or(0, |font| font.size());
        let absolute = font.as_ref().is_some_and(|font| font.is_size_absolute());
        let dpi = gtk::Settings::default()
            .map(|settings| f64::from(settings.gtk_xft_dpi()) / 1024.0)
            .filter(|dpi| *dpi > 0.0)
            .unwrap_or(96.0);
        let base_px = if size <= 0 {
            14.0
        } else if absolute {
            f64::from(size) / f64::from(gtk::pango::SCALE)
        } else {
            f64::from(size) / f64::from(gtk::pango::SCALE) * dpi / 72.0
        };
        let manager = adw::StyleManager::default();
        let variant = Variant { dark: manager.is_dark(), high_contrast: manager.is_high_contrast() };
        let palette = crate::style::palette();
        let colors = palette::colors(palette, variant);
        Self {
            text: rgba(widget.color()),
            accent: rgba(manager.accent_color_rgba()),
            negative: opaque(colors.error.text),
            positive: opaque(colors.success.text),
            approaching_fill: opaque(colors.warning.bg),
            over_fill: opaque(colors.error.bg),
            palette,
            dark: variant.dark,
            high_contrast: variant.high_contrast,
            font_family,
            font_px: (base_px * LABEL_SCALE).clamp(6.0, 48.0),
        }
    }

    pub(crate) fn apply_font(&self, cr: &gtk::cairo::Context) {
        cr.select_font_face(&self.font_family, gtk::cairo::FontSlant::Normal, gtk::cairo::FontWeight::Normal);
        cr.set_font_size(self.font_px);
    }

    pub(crate) fn text(&self, cr: &gtk::cairo::Context, opacity: f64) {
        set(cr, self.text, opacity);
    }

    pub(crate) fn accent(&self, cr: &gtk::cairo::Context, opacity: f64) {
        set(cr, self.accent, opacity);
    }

    /// The colour of negative amounts and spending.
    pub(crate) fn negative(&self, cr: &gtk::cairo::Context, opacity: f64) {
        set(cr, self.negative, opacity);
    }

    /// The colour of positive amounts and income.
    pub(crate) fn positive(&self, cr: &gtk::cairo::Context, opacity: f64) {
        set(cr, self.positive, opacity);
    }

    /// The colour of a value label on an axis: negative values like
    /// negative amounts (their minus sign says it too), the others in the
    /// text colour at `opacity`.
    pub(crate) fn value_label(&self, cr: &gtk::cairo::Context, value: f64, opacity: f64) {
        if value < 0.0 {
            self.negative(cr, 1.0);
        } else {
            self.text(cr, opacity);
        }
    }

    /// A category colour in this style.
    pub(crate) fn category(&self, color: CategoryColor) -> Rgba {
        if self.high_contrast {
            self.text
        } else {
            opaque(palette::category(self.palette, color, self.dark))
        }
    }
}

/// Sets `color` with its alpha scaled by `opacity` as the source.
pub(crate) fn set(cr: &gtk::cairo::Context, [r, g, b, a]: Rgba, opacity: f64) {
    cr.set_source_rgba(r, g, b, a * opacity);
}

/// A small round colour dot for a category, hidden from screen readers
/// (the category's name says what it is).
pub(crate) fn color_dot(color: CategoryColor) -> gtk::DrawingArea {
    variable_color_dot(Rc::new(Cell::new(color)))
}

/// A [`color_dot`] showing whatever colour `color` holds when drawn (the
/// owner queues a redraw after changing it).
pub(crate) fn variable_color_dot(color: Rc<Cell<CategoryColor>>) -> gtk::DrawingArea {
    let dot = gtk::DrawingArea::builder()
        .content_width(12)
        .content_height(12)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    dot.set_draw_func(move |area, cr, width, height| {
        let style = ChartStyle::of(area);
        let radius = f64::from(width.min(height)) / 2.0;
        cr.arc(f64::from(width) / 2.0, f64::from(height) / 2.0, radius, 0.0, std::f64::consts::TAU);
        set(cr, style.category(color.get()), 1.0);
        let _ = cr.fill();
    });
    crate::style::redraw_on_palette_change(&dot);
    dot
}

/// A thin bar filled to `permille` of its width in a category's colour,
/// hidden from screen readers (the share is written next to it).
pub(crate) fn share_bar(color: CategoryColor, permille: i32) -> gtk::DrawingArea {
    let bar = gtk::DrawingArea::builder()
        .content_width(64)
        .content_height(6)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    let fraction = f64::from(permille.clamp(0, 1000)) / 1000.0;
    bar.set_draw_func(move |area, cr, width, height| {
        let style = ChartStyle::of(area);
        let (width, height) = (f64::from(width), f64::from(height));
        fill_from_the_start(area, cr, width);
        let radius = height / 2.0;
        rounded(cr, 0.0, width, height, radius);
        style.text(cr, 0.12);
        let _ = cr.fill();
        let filled = (width * fraction).max(if fraction > 0.0 { height } else { 0.0 });
        if filled > 0.0 {
            rounded(cr, 0.0, filled, height, radius);
            set(cr, style.category(color), 1.0);
            let _ = cr.fill();
        }
    });
    crate::style::redraw_on_palette_change(&bar);
    bar
}

/// How a budget's bar is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BudgetBarShape {
    /// How much of the bar is filled, 0 to 1 (all of it when over).
    pub(crate) filled: f64,
    /// Over the limit: where the limit lies on the full bar, 0 to 1 (the
    /// rest is the overspending); `None` without anything available.
    pub(crate) limit: Option<f64>,
    /// The fill's colour: neutral without a warning.
    pub(crate) level: Option<AlertLevel>,
}

/// The shape of a budget's bar with `spent` of `available` at `level`.
pub(crate) fn budget_bar_shape(spent: Money, available: Money, level: Option<AlertLevel>) -> BudgetBarShape {
    let (spent, available) = (spent.minor() as f64, available.minor() as f64);
    if spent > available || level == Some(AlertLevel::Over) {
        let limit = (available > 0.0 && spent > 0.0).then(|| (available / spent).clamp(0.0, 1.0));
        return BudgetBarShape { filled: 1.0, limit, level: Some(AlertLevel::Over) };
    }
    let filled = if available > 0.0 { (spent / available).clamp(0.0, 1.0) } else { 0.0 };
    BudgetBarShape { filled, limit: None, level }
}

/// A budget's bar (a meter for screen readers, named `label`, saying
/// `value` in words): filled in a neutral colour up to the limit, amber
/// when approaching it, all red when over with a mark where the limit
/// lies (the badge next to it says it in words).
pub(crate) fn budget_bar(shape: BudgetBarShape, label: &str, value: &str) -> gtk::DrawingArea {
    let bar = gtk::DrawingArea::builder()
        .content_width(96)
        .content_height(14)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Meter)
        .build();
    bar.update_property(&[
        gtk::accessible::Property::Label(label),
        gtk::accessible::Property::ValueMin(0.0),
        gtk::accessible::Property::ValueMax(1.0),
        gtk::accessible::Property::ValueNow(shape.filled),
        gtk::accessible::Property::ValueText(value),
    ]);
    bar.set_draw_func(move |area, cr, width, height| {
        let style = ChartStyle::of(area);
        let (width, height) = (f64::from(width), f64::from(height));
        fill_from_the_start(area, cr, width);
        let thickness = 8.0_f64.min(height);
        let top = (height - thickness) / 2.0;
        pill(cr, 0.0, top, width, thickness);
        style.text(cr, 0.12);
        let _ = cr.fill();
        if style.high_contrast {
            pill(cr, 0.5, top + 0.5, width - 1.0, thickness - 1.0);
            cr.set_line_width(1.0);
            style.text(cr, 0.5);
            let _ = cr.stroke();
        }
        let filled = (width * shape.filled).max(if shape.filled > 0.0 { thickness } else { 0.0 });
        if filled > 0.0 {
            pill(cr, 0.0, top, filled, thickness);
            match shape.level {
                None => style.text(cr, 0.55),
                Some(AlertLevel::Approaching) => set(cr, style.approaching_fill, 1.0),
                Some(AlertLevel::Over) => set(cr, style.over_fill, 1.0),
            }
            let _ = cr.fill();
        }
        if let Some(limit) = shape.limit {
            // The limit: a mark across the bar, taller than it.
            let x = (width * limit).clamp(1.0, width - 1.0);
            cr.rectangle(x - 1.0, 0.0, 2.0, height);
            style.text(cr, 1.0);
            let _ = cr.fill();
        }
    });
    crate::style::redraw_on_palette_change(&bar);
    bar
}

/// Mirrors `cr` in right-to-left languages, so a bar `width` wide fills
/// from the start of the line (from the right there), like a level bar.
fn fill_from_the_start(area: &gtk::DrawingArea, cr: &gtk::cairo::Context, width: f64) {
    if area.direction() == gtk::TextDirection::Rtl {
        cr.translate(width, 0.0);
        cr.scale(-1.0, 1.0);
    }
}

/// A horizontal pill from (`x`, `y`) over `width` and `height`.
fn pill(cr: &gtk::cairo::Context, x: f64, y: f64, width: f64, height: f64) {
    let radius = (height / 2.0).min(width / 2.0);
    cr.new_sub_path();
    cr.arc(x + width - radius, y + radius, radius, -std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2);
    cr.arc(x + radius, y + height - radius, radius, std::f64::consts::FRAC_PI_2, 3.0 * std::f64::consts::FRAC_PI_2);
    cr.close_path();
}

/// A horizontal pill from `x` over `width`.
fn rounded(cr: &gtk::cairo::Context, x: f64, width: f64, height: f64, radius: f64) {
    let radius = radius.min(width / 2.0);
    cr.new_sub_path();
    cr.arc(x + width - radius, radius, radius, -std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2);
    cr.arc(x + radius, height - radius, radius, std::f64::consts::FRAC_PI_2, 3.0 * std::f64::consts::FRAC_PI_2);
    cr.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::Currency;

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    #[test]
    fn a_budget_bar_fills_up_to_the_limit_and_marks_it_when_over() {
        let shape = budget_bar_shape(eur(300), eur(400), None);
        assert_eq!(shape, BudgetBarShape { filled: 0.75, limit: None, level: None });
        let near = budget_bar_shape(eur(380), eur(400), Some(AlertLevel::Approaching));
        assert_eq!((near.filled, near.level), (0.95, Some(AlertLevel::Approaching)));
        assert_eq!(
            budget_bar_shape(eur(400), eur(400), Some(AlertLevel::Approaching)).limit,
            None,
            "used up, not over"
        );

        let over = budget_bar_shape(eur(500), eur(400), Some(AlertLevel::Over));
        assert_eq!(over, BudgetBarShape { filled: 1.0, limit: Some(0.8), level: Some(AlertLevel::Over) });
        let nothing_available = budget_bar_shape(eur(10), eur(0), Some(AlertLevel::Over));
        assert_eq!((nothing_available.filled, nothing_available.limit), (1.0, None));
        assert_eq!(budget_bar_shape(eur(-20), eur(400), None).filled, 0.0, "refunds fill nothing");
    }
}
