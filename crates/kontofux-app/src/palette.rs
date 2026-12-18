/* palette.rs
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

// The colours that carry meaning, in each palette and style, without GTK:
// the GNOME app's `style.rs` turns them into its CSS and `chart_style.rs`
// draws with them, so widgets and charts always agree.
//
// - Standard: libadwaita's own error (negative, over), warning
//   (approaching) and success (positive) colours, mirrored here for the
//   charts; the CSS leaves libadwaita's in place.
// - Red-green safe (Okabe and Ito's colour-blind-safe set): vermillion for
//   negative and over, amber for approaching, blue for positive. The CSS
//   replaces libadwaita's error, destructive, warning and success colours,
//   so every widget that uses them follows. Text colours are derived like
//   libadwaita's standalone colours (an OKLab lightness limit), stricter
//   in high contrast.
//
// Background colours (badges, bars) carry their foreground colour; text
// colours are read on the window's backgrounds. The tests check the WCAG
// contrast of both against libadwaita 1.7's backgrounds, and that negative
// and positive (and approaching and over) stay apart for simulated
// protanopia and deuteranopia.

use kontofux_core::reports::CategoryColor;
use kontofux_core::ColorPalette;

/// An sRGB colour, each channel 0 to 1.
pub type Rgb = [f64; 3];

/// Which style colours are shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Variant {
    pub dark: bool,
    pub high_contrast: bool,
}

/// One meaning's colours, as libadwaita names them: `bg` fills (badges,
/// bars), `fg` is text on `bg` (with its opacity), `text` is text and
/// lines on the window's backgrounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Semantic {
    pub bg: Rgb,
    pub(crate) fg: (Rgb, f64),
    pub text: Rgb,
}

/// The colours that carry meaning in one palette and style.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colors {
    /// Negative amounts, spending, and what is over a limit.
    pub error: Semantic,
    /// What is approaching a limit.
    pub warning: Semantic,
    /// Positive amounts and income.
    pub success: Semantic,
}

const WHITE: (Rgb, f64) = ([1.0, 1.0, 1.0], 1.0);
/// libadwaita's dark text on warning colours: black at 80 %.
const DIM_BLACK: (Rgb, f64) = ([0.0, 0.0, 0.0], 0.8);

/// Okabe and Ito's vermillion, amber (their "orange") and blue.
const VERMILLION: u32 = 0xd55e00;
const AMBER: u32 = 0xe69f00;
const BLUE: u32 = 0x0072b2;

/// The colours carrying meaning in `palette` and `variant`.
pub fn colors(palette: ColorPalette, variant: Variant) -> Colors {
    let Variant { dark, high_contrast } = variant;
    match palette {
        // libadwaita 1.7's (the same in high contrast).
        ColorPalette::Standard => {
            let semantic = |bg: u32, fg| Semantic { bg: hex(bg), fg, text: standalone(bg, dark, false) };
            Colors {
                error: semantic(if dark { 0xc01c28 } else { 0xe01b24 }, WHITE),
                warning: semantic(if dark { 0xcd9309 } else { 0xe5a50a }, DIM_BLACK),
                success: semantic(if dark { 0x26a269 } else { 0x2ec27e }, WHITE),
            }
        }
        ColorPalette::RedGreenSafe => {
            let semantic =
                |bg: u32, fg, hue: u32| Semantic { bg: hex(bg), fg, text: standalone(hue, dark, high_contrast) };
            Colors {
                // Darker than the vermillion itself, so white text on it
                // is readable.
                error: semantic(if high_contrast { 0xa94300 } else { 0xb84a00 }, WHITE, VERMILLION),
                warning: semantic(AMBER, DIM_BLACK, AMBER),
                success: semantic(BLUE, WHITE, BLUE),
            }
        }
    }
}

/// The CSS making `palette`'s colours libadwaita's in `variant`: nothing
/// for the standard palette.
pub fn css(palette: ColorPalette, variant: Variant) -> String {
    if palette == ColorPalette::Standard {
        return String::new();
    }
    let Colors { error, warning, success } = colors(palette, variant);
    let mut css = String::from(":root {");
    for (names, semantic) in
        [(&["error", "destructive"][..], error), (&["warning"][..], warning), (&["success"][..], success)]
    {
        for name in names {
            css.push_str(&format!(
                " --{name}-bg-color: {}; --{name}-fg-color: {}; --{name}-color: {};",
                css_color(semantic.bg, 1.0),
                css_color(semantic.fg.0, semantic.fg.1),
                css_color(semantic.text, 1.0),
            ));
        }
    }
    css.push_str(" }");
    css
}

/// A category colour in `palette` for a light or a dark background (high
/// contrast shows every category in the text colour, see `ChartStyle`).
pub fn category(palette: ColorPalette, color: CategoryColor, dark: bool) -> Rgb {
    match palette {
        // libadwaita's accent colours (GNOME's brown for brown), made
        // readable on the background like libadwaita's standalone accent
        // colour.
        ColorPalette::Standard => standalone(
            match color {
                CategoryColor::Blue => 0x3584e4,
                CategoryColor::Teal => 0x2190a4,
                CategoryColor::Green => 0x3a944a,
                CategoryColor::Yellow => 0xc88800,
                CategoryColor::Orange => 0xed5b00,
                CategoryColor::Red => 0xe62d42,
                CategoryColor::Pink => 0xd56199,
                CategoryColor::Purple => 0x9141ac,
                CategoryColor::Brown => 0x986a44,
                CategoryColor::Slate => 0x6f8396,
            },
            dark,
            false,
        ),
        // Okabe and Ito's hues (green: their bluish green, red: their
        // vermillion) at lightnesses spread apart, since lightness is what
        // stays for red-green colour blindness: a limit on lightness alone
        // would make them alike.
        ColorPalette::RedGreenSafe => hex(match (color, dark) {
            (CategoryColor::Blue, false) => 0x005f9e,
            (CategoryColor::Teal, false) => 0x248abd,
            (CategoryColor::Green, false) => 0x008b62,
            (CategoryColor::Yellow, false) => 0x918300,
            (CategoryColor::Orange, false) => 0xa05d00,
            (CategoryColor::Red, false) => 0x972100,
            (CategoryColor::Pink, false) => 0xab5b89,
            (CategoryColor::Purple, false) => 0x582d86,
            (CategoryColor::Brown, false) => 0x7b5d36,
            (CategoryColor::Slate, false) => 0x5f6e7a,
            (CategoryColor::Blue, true) => 0x45a0e3,
            (CategoryColor::Teal, true) => 0x80ddff,
            (CategoryColor::Green, true) => 0x5dd8aa,
            (CategoryColor::Yellow, true) => 0xf9ee4e,
            (CategoryColor::Orange, true) => 0xffbb3c,
            (CategoryColor::Red, true) => 0xe36a1c,
            (CategoryColor::Pink, true) => 0xf59ecd,
            (CategoryColor::Purple, true) => 0xa37ada,
            (CategoryColor::Brown, true) => 0xbf9e76,
            (CategoryColor::Slate, true) => 0xa3b4c1,
        }),
    }
}

/// `rgb` at `alpha` as CSS.
fn css_color([r, g, b]: Rgb, alpha: f64) -> String {
    let [r, g, b] = [r, g, b].map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
    if alpha >= 1.0 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("rgb({r} {g} {b} / {}%)", (alpha.clamp(0.0, 1.0) * 100.0).round())
    }
}

/// A background colour made readable as a foreground colour on a light or
/// dark background, the way libadwaita derives its standalone colours (an
/// OKLab lightness of at most 0.5 on light, at least 0.85 on dark
/// backgrounds); `high_contrast` limits it further (0.42 and 0.9).
fn standalone(background: u32, dark: bool, high_contrast: bool) -> Rgb {
    let [l, a, b] = oklab(hex(background));
    let l = match (dark, high_contrast) {
        (false, false) => l.min(0.5),
        (false, true) => l.min(0.42),
        (true, false) => l.max(0.85),
        (true, true) => l.max(0.9),
    };
    srgb([l, a, b])
}

fn hex(rgb: u32) -> Rgb {
    [rgb >> 16, (rgb >> 8) & 0xff, rgb & 0xff].map(|c| f64::from(c) / 255.0)
}

fn linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// sRGB (0 to 1) to OKLab.
fn oklab(rgb: Rgb) -> [f64; 3] {
    let [r, g, b] = rgb.map(linear);
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785_0 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205_0 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766_0 * s,
    ]
}

/// OKLab to sRGB (0 to 1, clamped).
fn srgb([lightness, a, b]: [f64; 3]) -> Rgb {
    let l = (lightness + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m = (lightness - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s = (lightness - 0.089_484_177_5 * a - 1.291_485_548_0 * b).powi(3);
    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s,
    ]
    .map(|c| {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.003_130_8 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VARIANTS: [Variant; 4] = [
        Variant { dark: false, high_contrast: false },
        Variant { dark: true, high_contrast: false },
        Variant { dark: false, high_contrast: true },
        Variant { dark: true, high_contrast: true },
    ];
    const PALETTES: [ColorPalette; 2] = [ColorPalette::Standard, ColorPalette::RedGreenSafe];

    /// libadwaita 1.7's backgrounds text is read on: window, view, card,
    /// sidebar (the lowest contrast in light), dialog and popover (dark);
    /// a dark card is white at 8 % on the window.
    fn backgrounds(dark: bool) -> Vec<Rgb> {
        if dark {
            let window = hex(0x222226);
            let card = window.map(|c| c * 0.92 + 0.08);
            vec![window, hex(0x1d1d20), hex(0x2e2e32), hex(0x36363a), card]
        } else {
            vec![hex(0xfafafb), hex(0xffffff), hex(0xebebed), hex(0xf3f3f5)]
        }
    }

    /// WCAG 2's relative luminance.
    fn luminance(rgb: Rgb) -> f64 {
        let [r, g, b] = rgb.map(linear);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// WCAG 2's contrast ratio.
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `fg` at `alpha` over `bg`.
    fn over((fg, alpha): (Rgb, f64), bg: Rgb) -> Rgb {
        [0, 1, 2].map(|i| fg[i] * alpha + bg[i] * (1.0 - alpha))
    }

    /// Machado, Oliveira and Fernandes (2009), severity 1, on linear RGB.
    const PROTANOPIA: [[f64; 3]; 3] =
        [[0.152_286, 1.052_583, -0.204_868], [0.114_503, 0.786_281, 0.099_216], [-0.003_882, -0.048_116, 1.051_998]];
    const DEUTERANOPIA: [[f64; 3]; 3] =
        [[0.367_322, 0.860_646, -0.227_968], [0.280_085, 0.672_501, 0.047_413], [-0.011_820, 0.042_940, 0.968_881]];

    /// How `rgb` looks with the colour vision deficiency `matrix`.
    fn simulate(rgb: Rgb, matrix: [[f64; 3]; 3]) -> Rgb {
        let linear = rgb.map(linear);
        matrix.map(|row| {
            let c = (row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2]).clamp(0.0, 1.0);
            if c <= 0.003_130_8 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            }
        })
    }

    /// The OKLab distance of `a` and `b` as seen with `matrix`.
    fn apart(a: Rgb, b: Rgb, matrix: [[f64; 3]; 3]) -> f64 {
        let (a, b) = (oklab(simulate(a, matrix)), oklab(simulate(b, matrix)));
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    #[test]
    fn oklab_round_trips() {
        for color in [[0.2, 0.5, 0.9], [1.0, 1.0, 1.0], [0.0, 0.0, 0.0], [0.8, 0.4, 0.1]] {
            let back = srgb(oklab(color));
            for (a, b) in color.iter().zip(back) {
                assert!((a - b).abs() < 1e-6, "{color:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn text_colours_reach_4_5_to_1_on_every_background() {
        for palette in PALETTES {
            for variant in VARIANTS {
                let colors = colors(palette, variant);
                let mut texts = vec![("error", colors.error.text), ("warning", colors.warning.text)];
                // Positive amounts are text only in the colour-blind
                // palette; libadwaita's own success colour is a little
                // lighter on the light sidebar.
                if palette == ColorPalette::RedGreenSafe {
                    texts.push(("success", colors.success.text));
                }
                for (name, text) in texts {
                    for background in backgrounds(variant.dark) {
                        let ratio = contrast(text, background);
                        assert!(ratio >= 4.5, "{palette:?} {variant:?} {name}: {ratio:.2} on {background:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_standard_green_of_a_better_development_reaches_4_5_to_1_where_developments_show() {
        // Developments (`development.rs`) show on the window, views and
        // cards, never on the sidebar, where light green is a little lighter.
        for variant in VARIANTS {
            let green = colors(ColorPalette::Standard, variant).success.text;
            let backgrounds = backgrounds(variant.dark);
            let shown_on = if variant.dark { &backgrounds[..] } else { &backgrounds[..2] };
            for background in shown_on {
                let ratio = contrast(green, *background);
                assert!(ratio >= 4.5, "{variant:?}: {ratio:.2} on {background:?}");
            }
        }
    }

    #[test]
    fn badge_text_reaches_4_5_to_1_on_its_background() {
        for palette in PALETTES {
            for variant in VARIANTS {
                let colors = colors(palette, variant);
                for (name, semantic) in [("over", colors.error), ("approaching", colors.warning)] {
                    let ratio = contrast(over(semantic.fg, semantic.bg), semantic.bg);
                    assert!(ratio >= 4.5, "{palette:?} {variant:?} {name} badge: {ratio:.2}");
                }
            }
        }
        let safe = colors(ColorPalette::RedGreenSafe, VARIANTS[0]);
        assert!(contrast(over(safe.success.fg, safe.success.bg), safe.success.bg) >= 4.5);
    }

    #[test]
    fn high_contrast_has_at_least_the_contrast_of_the_normal_style() {
        for dark in [false, true] {
            let normal = colors(ColorPalette::RedGreenSafe, Variant { dark, high_contrast: false });
            let high = colors(ColorPalette::RedGreenSafe, Variant { dark, high_contrast: true });
            for background in backgrounds(dark) {
                assert!(contrast(high.error.text, background) >= contrast(normal.error.text, background));
                assert!(contrast(high.success.text, background) >= contrast(normal.success.text, background));
                assert!(contrast(high.error.text, background) >= 6.5, "dark: {dark}");
            }
        }
    }

    #[test]
    fn the_safe_palette_keeps_negative_and_positive_apart_with_red_green_colour_blindness() {
        for variant in VARIANTS {
            let safe = colors(ColorPalette::RedGreenSafe, variant);
            let standard = colors(ColorPalette::Standard, variant);
            for matrix in [PROTANOPIA, DEUTERANOPIA] {
                let distance = apart(safe.error.text, safe.success.text, matrix);
                assert!(distance >= 0.15, "{variant:?}: {distance:.3}");
                assert!(apart(safe.error.bg, safe.warning.bg, matrix) >= 0.15, "over and approaching, {variant:?}");
            }
            // What the option is for: libadwaita's red and green come
            // close for deuteranopia.
            let distance = apart(standard.error.text, standard.success.text, DEUTERANOPIA);
            assert!(distance < 0.1, "{variant:?}: {distance:.3}");
        }
    }

    #[test]
    fn the_standard_colours_are_libadwaitas() {
        let light = colors(ColorPalette::Standard, VARIANTS[0]);
        let to_hex = |rgb: Rgb| rgb.map(|c| (c * 255.0).round() as u8);
        assert_eq!(to_hex(light.error.bg), [0xe0, 0x1b, 0x24]);
        assert_eq!(to_hex(light.error.text), [0xc3, 0x00, 0x00], "--error-color, OKLab lightness 0.5");
        // Saturated colours leave the sRGB gamut at the limit and come out
        // a little off it.
        let red = oklab(colors(ColorPalette::Standard, VARIANTS[1]).error.text);
        assert!(red[0] >= 0.75, "light enough for a dark background: {red:?}");
        // libadwaita's own standalone blue.
        assert_eq!(to_hex(category(ColorPalette::Standard, CategoryColor::Blue, false)), [0x04, 0x61, 0xbe]);
        assert!(css(ColorPalette::Standard, VARIANTS[1]).is_empty(), "libadwaita's stay in place");
    }

    #[test]
    fn the_css_replaces_every_semantic_colour_of_libadwaita() {
        let css = css(ColorPalette::RedGreenSafe, VARIANTS[0]);
        for name in ["error", "destructive", "warning", "success"] {
            for part in ["bg-color", "fg-color", "color"] {
                assert!(css.contains(&format!("--{name}-{part}: ")), "{name}-{part}: {css}");
            }
        }
        assert!(css.contains("--warning-bg-color: #e69f00;"), "{css}");
        assert!(css.contains("--warning-fg-color: rgb(0 0 0 / 80%);"), "{css}");
        assert!(css.contains("--error-fg-color: #ffffff;"), "{css}");
        assert_ne!(css, super::css(ColorPalette::RedGreenSafe, VARIANTS[3]), "high contrast differs");
    }

    #[test]
    fn category_colours_are_distinct_and_visible_on_every_background() {
        for palette in PALETTES {
            for dark in [false, true] {
                let colors: Vec<Rgb> = CategoryColor::ALL.iter().map(|&color| category(palette, color, dark)).collect();
                let distinct: std::collections::HashSet<String> =
                    colors.iter().map(|rgb| format!("{:?}", rgb.map(|c| (c * 255.0).round() as u8))).collect();
                assert_eq!(distinct.len(), CategoryColor::ALL.len(), "{palette:?} dark: {dark}");
                for (color, rgb) in CategoryColor::ALL.iter().zip(&colors) {
                    for background in backgrounds(dark) {
                        // Graphics need 3:1 (WCAG 1.4.11).
                        let ratio = contrast(*rgb, background);
                        assert!(ratio >= 3.0, "{palette:?} {color:?} dark: {dark}: {ratio:.2}");
                    }
                }
            }
        }
    }

    #[test]
    fn safe_category_colours_keep_red_and_green_apart_with_red_green_colour_blindness() {
        for dark in [false, true] {
            let pair =
                |palette| (category(palette, CategoryColor::Red, dark), category(palette, CategoryColor::Green, dark));
            let (red, green) = pair(ColorPalette::RedGreenSafe);
            let (standard_red, standard_green) = pair(ColorPalette::Standard);
            for matrix in [PROTANOPIA, DEUTERANOPIA] {
                assert!(apart(red, green, matrix) >= 0.12, "dark: {dark}");
                assert!(apart(red, green, matrix) > apart(standard_red, standard_green, matrix), "dark: {dark}");
            }
        }
    }
}
