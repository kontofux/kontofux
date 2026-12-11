/* iban_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// IBANs as Kontofux shows and takes them: always the plain IBAN, letters
// and digits only, so that selecting and copying one (or a middle click,
// or dragging it) gives exactly what a bank's form accepts. The gaps
// between the blocks of four people read it in are in the font, never in
// the text: Pango attributes give the IBAN Kontofux's own font
// (`crate::iban_font`) and every fourth character the font's wide form of
// it, which has the gap on its right.
//
// Why a font: Pango has no attribute for space on one side of a character.
// Letter spacing puts half of it before and half after each character it
// applies to, and a shape attribute makes GTK draw nothing for the
// character it replaces. A glyph's own width is the one thing everything
// follows: cursor, selection, ellipsis and right-to-left text.
//
// Screen readers get the IBAN in its printed form (blocks separated by
// spaces, `sepa::format_iban`): read as one word, 22 characters are hard
// to follow, and accessible texts are never copied.
//
// Entries take the plain IBAN too: typed or pasted text loses spaces and
// other separators and is upper-cased as it is inserted (see
// `connect_entry`), so the text never holds anything else and GTK keeps
// the cursor and the undo history right by itself.

use std::ops::Range;

use adw::prelude::*;
use gtk::{gio, glib, pango};
use kontofux_core::sepa;

use crate::{iban_font, widgets};

/// The shortest IBAN there is (Norway's), so that a short code that
/// happens to have matching check digits isn't taken for one.
const SHORTEST_IBAN: usize = 15;

/// Whether `c` separates the blocks of an IBAN as people write or copy it
/// (spaces of any kind, line breaks, dashes, dots, invisible joiners): never
/// part of the IBAN itself.
fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(c, '-' | '.' | '\u{2010}'..='\u{2015}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}')
}

/// What typing or pasting `text` into an IBAN field inserts instead: the
/// text without separators, upper case; `None` if it goes in as it is.
/// (Only ASCII letters change case: nothing else belongs in an IBAN, and
/// the field's check says so.)
pub(crate) fn cleaned_insertion(text: &str) -> Option<String> {
    let cleaned: String = text.chars().filter(|&c| !is_separator(c)).map(|c| c.to_ascii_uppercase()).collect();
    (cleaned != text).then_some(cleaned)
}

/// The byte ranges of the characters of `text[iban]` a gap follows: every
/// fourth one, but never the last. Empty if `iban` isn't a range of `text`
/// on character boundaries.
fn block_ends(text: &str, iban: Range<usize>) -> Vec<Range<usize>> {
    let Some(part) = text.get(iban.clone()) else { return Vec::new() };
    let starts: Vec<usize> = part.char_indices().map(|(offset, _)| iban.start + offset).collect();
    // A character ends where the next one starts; the last has no next one.
    starts.windows(2).skip(3).step_by(4).map(|pair| pair[0]..pair[1]).collect()
}

/// One piece of a text that shows an IBAN (see [`IbanText::join`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Piece {
    Text(String),
    /// An IBAN, shown plain (see `sepa::normalize_iban`).
    Iban(String),
}

/// A text that may show an IBAN, and where (its byte range).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IbanText {
    pub(crate) text: String,
    pub(crate) iban: Option<Range<usize>>,
}

impl IbanText {
    /// `text`, showing no IBAN.
    pub(crate) fn plain(text: impl Into<String>) -> Self {
        IbanText { text: text.into(), iban: None }
    }

    /// `text`, as an IBAN if it is exactly one (plain, with valid check
    /// digits): for rows that show any kind of value.
    pub(crate) fn detect(text: &str) -> Self {
        let is_iban = text.len() >= SHORTEST_IBAN && sepa::validate_any_iban(text).is_ok_and(|iban| iban == text);
        IbanText { text: text.to_owned(), iban: is_iban.then_some(0..text.len()) }
    }

    /// `template` (e.g. a translation) with its first `placeholder`
    /// replaced by `iban`, plain.
    pub(crate) fn fill(template: &str, placeholder: &str, iban: &str) -> Self {
        let Some(at) = template.find(placeholder) else { return IbanText::plain(template) };
        let iban = sepa::normalize_iban(iban);
        let text = format!("{}{iban}{}", &template[..at], &template[at + placeholder.len()..]);
        IbanText { text, iban: Some(at..at + iban.len()) }
    }

    /// `pieces` joined by `separator`; the last IBAN among them is the one
    /// shown in blocks.
    pub(crate) fn join(pieces: impl IntoIterator<Item = Piece>, separator: &str) -> Self {
        let mut joined = IbanText::plain(String::new());
        for (index, piece) in pieces.into_iter().enumerate() {
            if index > 0 {
                joined.text.push_str(separator);
            }
            match piece {
                Piece::Text(text) => joined.text.push_str(&text),
                Piece::Iban(iban) => {
                    let iban = sepa::normalize_iban(&iban);
                    let start = joined.text.len();
                    joined.text.push_str(&iban);
                    joined.iban = Some(start..joined.text.len());
                }
            }
        }
        joined
    }

    /// The text for screen readers: the IBAN in blocks separated by
    /// spaces.
    pub(crate) fn spoken(&self) -> String {
        match self.iban.clone().and_then(|range| Some((self.text.get(range.clone())?, range))) {
            Some((iban, range)) => {
                format!("{}{}{}", &self.text[..range.start], sepa::format_iban(iban), &self.text[range.end..])
            }
            None => self.text.clone(),
        }
    }
}

/// The attributes that show the IBAN at `iban` in `text` in blocks; `None`
/// if there is none, or without the font: it then shows like other text.
fn attributes(text: &str, iban: Range<usize>) -> Option<pango::AttrList> {
    if !iban_font::is_loaded() || text.get(iban.clone()).is_none_or(str::is_empty) {
        return None;
    }
    let list = pango::AttrList::new();
    list.insert(over(pango::AttrString::new_family(iban_font::FAMILY), &iban));
    for end in block_ends(text, iban) {
        list.insert(over(pango::AttrFontFeatures::new(iban_font::WIDE_FORMS), &end));
    }
    Some(list)
}

/// `attribute`, applying to the byte range `range`.
fn over(attribute: impl Into<pango::Attribute>, range: &Range<usize>) -> pango::Attribute {
    let mut attribute = attribute.into();
    attribute.set_start_index(u32::try_from(range.start).unwrap_or(u32::MAX));
    attribute.set_end_index(u32::try_from(range.end).unwrap_or(u32::MAX));
    attribute
}

/// Gives `label` (showing `text.text`) the IBAN's blocks and, for screen
/// readers, its printed form. Where the label has to break a word, it adds
/// no hyphen: in an IBAN or a reference that reads like a part of it.
fn show_blocks(label: &gtk::Label, text: &IbanText) {
    let attributes = text.iban.clone().and_then(|iban| attributes(&text.text, iban)).unwrap_or_default();
    attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    label.set_attributes(Some(&attributes));
    if text.iban.is_some() {
        label.update_property(&[gtk::accessible::Property::Label(&text.spoken())]);
    } else {
        label.reset_property(gtk::AccessibleProperty::Label);
    }
}

/// Shows `text` on `label` (plain text), its IBAN in blocks.
pub(crate) fn set_label(label: &gtk::Label, text: &IbanText) {
    label.set_use_markup(false);
    label.set_text(&text.text);
    show_blocks(label, text);
}

/// Shows `text` as `row`'s subtitle, its IBAN in blocks.
///
/// Rows have no API for their labels' attributes, so they go to the row's
/// subtitle label, found by its style class and text; should a later
/// libadwaita build rows differently, the IBAN just shows without blocks.
pub(crate) fn set_subtitle(row: &(impl IsA<adw::ActionRow> + IsA<gtk::Widget>), text: &IbanText) {
    row.set_subtitle(&text.text);
    show_in_row(row.upcast_ref::<gtk::Widget>(), "subtitle", text);
}

/// Shows `text` as `row`'s title, its IBAN in blocks (as
/// [`set_subtitle`]).
pub(crate) fn set_title(row: &(impl IsA<adw::PreferencesRow> + IsA<gtk::Widget>), text: &IbanText) {
    row.set_title(&text.text);
    show_in_row(row.upcast_ref::<gtk::Widget>(), "title", text);
}

/// Gives the label of `row` with style class `class` showing `text` the
/// IBAN's blocks ([`show_blocks`]).
fn show_in_row(row: &gtk::Widget, class: &str, text: &IbanText) {
    if let Some(label) = find_label(row, class, &text.text) {
        show_blocks(&label, text);
    }
}

/// The label below `widget` with style class `class` that shows `text`.
fn find_label(widget: &gtk::Widget, class: &str, text: &str) -> Option<gtk::Label> {
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(label) = current.downcast_ref::<gtk::Label>() {
            if label.has_css_class(class) && label.label() == text {
                return Some(label.clone());
            }
        }
        if let Some(found) = find_label(&current, class, text) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

/// Makes `row` an IBAN field: what is typed or pasted loses separators and
/// is upper-cased (see [`cleaned_insertion`]), also text the app sets, and
/// the text shows in blocks. `blocks` says whether a text is shown in
/// blocks (a field that also takes other codes groups only IBANs).
pub(crate) fn connect_entry(row: &adw::EntryRow, blocks: fn(&str) -> bool) {
    // Insertions reach the row's text widget only: the row doesn't pass
    // its delegate's `insert-text` on (see `GtkEditable`).
    if let Some(delegate) = row.delegate() {
        let inserting = std::cell::Cell::new(false);
        delegate.connect_insert_text(move |editable, text, position| {
            if inserting.get() {
                return;
            }
            let Some(cleaned) = cleaned_insertion(text) else { return };
            inserting.set(true);
            editable.insert_text(&cleaned, position);
            inserting.set(false);
            editable.stop_signal_emission_by_name("insert-text");
        });
    }
    let show = move |row: &adw::EntryRow| {
        let text = row.text();
        let attributes = if blocks(&text) { attributes(&text, 0..text.len()) } else { None };
        row.set_attributes(attributes.as_ref());
    };
    show(row);
    row.connect_changed(show);
}

/// Whether a field's text is shown in blocks: an IBAN starts with its
/// country's letters (a bank code doesn't).
pub(crate) fn starts_like_iban(text: &str) -> bool {
    text.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

/// Lists `texts` in `row`, their IBANs in blocks.
///
/// The factory takes each text from its item, never from the list item's
/// position: `row` also uses it for the selected item it shows itself,
/// which is the first of a list of its own whatever is selected.
pub(crate) fn fill_combo(row: &adw::ComboRow, texts: Vec<IbanText>) {
    let factory = widgets::list_item_factory(
        |_| {
            let label = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
            (label.clone(), label.upcast())
        },
        |label, item| widgets::with_item(item, |text: &IbanText| set_label(label, text)),
    );
    // The factory first: the row's own can't show these items.
    row.set_factory(Some(&factory));
    row.set_model(Some(&combo_items(texts)));
}

/// The items of [`fill_combo`]: each is its text.
fn combo_items(texts: Vec<IbanText>) -> gio::ListStore {
    texts.into_iter().map(glib::BoxedAnyObject::new).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBAN: &str = "DE02120300000000202051";

    #[test]
    fn typed_and_pasted_text_loses_separators_and_is_upper_cased() {
        for (typed, inserted) in [
            ("D", None),
            ("DE02", None),
            ("de02", Some("DE02")),
            ("e", Some("E")),
            (" ", Some("")),
            ("DE02 1203 0000 0000 2020 51", Some(IBAN)),
            ("de02\u{a0}1203\u{202f}0000-0000.2020\u{2009}51\n", Some(IBAN)),
            ("\u{feff}DE02\u{200b}1203\u{2011}0000\u{2013}000020205\u{2060}1", Some(IBAN)),
            ("IBAN: DE02", Some("IBAN:DE02")),
            ("ß", None),
            ("", None),
        ] {
            assert_eq!(cleaned_insertion(typed).as_deref(), inserted, "{typed:?}");
        }
    }

    #[test]
    fn every_fourth_character_but_the_last_ends_a_block() {
        for (text, iban, ends) in [
            (IBAN, 0..22, vec![(3, 4), (7, 8), (11, 12), (15, 16), (19, 20)]),
            ("", 0..0, vec![]),
            ("D", 0..1, vec![]),
            ("DE0", 0..3, vec![]),
            // Nothing follows the last character, so neither does a gap.
            ("DE02", 0..4, vec![]),
            ("DE021", 0..5, vec![(3, 4)]),
            ("DE021203", 0..8, vec![(3, 4)]),
            ("DE0212030", 0..9, vec![(3, 4), (7, 8)]),
            // In a longer text, by bytes: "Grüße" has two 2-byte letters,
            // " · " a 2-byte dot.
            ("Grüße · DE02120300000000202051", 11..33, vec![(14, 15), (18, 19), (22, 23), (26, 27), (30, 31)]),
            ("DE0212 · Note", 0..6, vec![(3, 4)]),
            // Whatever is typed into a field, by characters.
            ("DEÄÖÜ", 0..8, vec![(4, 6)]),
            // Not a range of the text: nothing.
            ("DE02", 0..9, vec![]),
            ("Grüße", 3..5, vec![]),
        ] {
            let ends: Vec<Range<usize>> = ends.into_iter().map(|(start, end)| start..end).collect();
            assert_eq!(block_ends(text, iban.clone()), ends, "{text:?} {iban:?}");
        }
    }

    #[test]
    fn a_text_knows_where_its_iban_is_and_shows_it_plain() {
        let own = IbanText::fill("Your account · {iban}", "{iban}", "de02 1203 0000 0000 2020 51");
        assert_eq!(own.text, format!("Your account · {IBAN}"));
        assert_eq!(&own.text[own.iban.clone().unwrap()], IBAN);
        assert_eq!(IbanText::fill("{iban} first", "{iban}", IBAN).iban, Some(0..22));
        assert_eq!(IbanText::fill("No placeholder", "{iban}", IBAN), IbanText::plain("No placeholder"));

        let joined = IbanText::join(
            [Piece::Text("Grüße".into()), Piece::Iban("DE02 1203 0000 0000 2020 51".into()), Piece::Text("3".into())],
            " · ",
        );
        assert_eq!(joined.text, format!("Grüße · {IBAN} · 3"));
        assert_eq!(joined.iban, Some(11..33));
        assert_eq!(IbanText::join([Piece::Text("a".into())], " · "), IbanText::plain("a"));

        let only = IbanText::join([Piece::Iban("de02 1203 0000 0000 2020 51".into())], " · ");
        assert_eq!(only, IbanText { text: IBAN.into(), iban: Some(0..22) });
    }

    #[test]
    fn only_a_whole_plain_iban_is_detected() {
        assert_eq!(IbanText::detect(IBAN).iban, Some(0..22));
        // Norway's IBANs are the shortest; a non-SEPA IBAN counts too.
        assert_eq!(IbanText::detect("NO9386011117947").iban, Some(0..15));
        assert_eq!(IbanText::detect("BR1800360305000010009795493C1").iban, Some(0..29));
        for text in [
            "DE02 1203 0000 0000 2020 51",
            "de02120300000000202051",
            "DE02120300000000202052",
            "DE98ZZZ09999999999",
            "Hausverwaltung",
            "",
            "GB82",
        ] {
            assert_eq!(IbanText::detect(text).iban, None, "{text:?}");
        }
    }

    #[test]
    fn screen_readers_get_the_iban_in_blocks() {
        let joined = IbanText::join([Piece::Text("Grüße".into()), Piece::Iban(IBAN.into())], " · ");
        assert_eq!(joined.spoken(), "Grüße · DE02 1203 0000 0000 2020 51");
        assert_eq!(IbanText::plain("Rent").spoken(), "Rent");
    }

    #[test]
    fn a_field_groups_what_starts_like_an_iban() {
        assert!(starts_like_iban("DE02"));
        assert!(starts_like_iban("d"));
        assert!(!starts_like_iban("12030000"));
        assert!(!starts_like_iban(""));
    }

    fn accounts() -> Vec<IbanText> {
        // Two accounts of the same name without an IBAN read the same, so
        // items can't be told apart by their text.
        vec![
            IbanText::join([Piece::Text("Giro".into()), Piece::Iban(IBAN.into())], " · "),
            IbanText::plain("Cash"),
            IbanText::plain("Cash"),
            IbanText::join([Piece::Text("Savings".into()), Piece::Iban("NO9386011117947".into())], " · "),
        ]
    }

    #[test]
    fn every_combo_item_carries_its_own_text() {
        let items = combo_items(accounts());

        let carried: Vec<IbanText> = (0..items.n_items())
            .filter_map(|index| items.item(index).and_downcast::<glib::BoxedAnyObject>())
            .map(|item| item.borrow::<IbanText>().clone())
            .collect();

        assert_eq!(carried, accounts());
    }

    /// The texts of the labels below `widget` (not those of popovers).
    fn label_texts(widget: &gtk::Widget) -> Vec<String> {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            return vec![label.text().into()];
        }
        let mut texts = Vec::new();
        let mut child = widget.first_child().filter(|_| !widget.is::<gtk::Popover>());
        while let Some(current) = child {
            texts.extend(label_texts(&current));
            child = current.next_sibling();
        }
        texts
    }

    /// Regression: the row showed the first account whichever was
    /// selected, because the factory looked the text up by position. Needs
    /// a display (nothing is shown on it); without one only
    /// `every_combo_item_carries_its_own_text` guards it.
    #[test]
    fn a_combo_row_shows_the_selected_items_text() {
        crate::display_test::with_gtk(|| {
            let row = crate::plain_text::combo_row("From Account");
            fill_combo(&row, accounts());
            // Rows build their items' widgets only inside a window (it is
            // never shown).
            let window = gtk::Window::builder().child(&row).build();

            for (selected, text) in accounts().into_iter().enumerate().rev() {
                row.set_selected(u32::try_from(selected).unwrap());

                let shown = label_texts(row.upcast_ref());

                assert!(shown.contains(&text.text), "{selected} selected, shown: {shown:?}");
                let others = accounts().into_iter().filter(|other| other.text != text.text);
                assert!(others.into_iter().all(|other| !shown.contains(&other.text)), "{selected}: {shown:?}");
            }
            window.destroy();
        });
    }

    /// How wide each character of `text[iban]` is as `layout` has it, in
    /// pixels.
    fn advances(layout: &pango::Layout, iban: &Range<usize>) -> Vec<i32> {
        let mut advances = Vec::new();
        let mut iter = layout.iter();
        loop {
            if usize::try_from(iter.index()).is_ok_and(|index| iban.contains(&index)) {
                advances.push(iter.cluster_extents().1.width() / pango::SCALE);
            }
            if !iter.next_cluster() {
                return advances;
            }
        }
    }

    /// Checks that of `advances` (the widths of an IBAN's characters) only
    /// every fourth one is wider, and not the last. Rounding may move a
    /// character by a pixel.
    fn assert_gaps_after_blocks(advances: &[i32], context: &str) {
        let normal = advances[0];
        for (index, &advance) in advances.iter().enumerate() {
            let has_gap = index % 4 == 3 && index + 1 < advances.len();
            let wider = advance - normal;
            // The gap is 0.57 of a character.
            let right = if has_gap { wider > normal / 3 && wider < normal } else { wider.abs() <= 1 };
            assert!(right, "{context}: character {index} in {advances:?}");
        }
    }

    #[test]
    fn the_gaps_are_after_every_fourth_character_of_the_iban_only() {
        crate::display_test::with_fonts(|| {
            for (text, iban) in [
                (IBAN, 0..22),
                ("DE021203", 0..8),
                ("Grüße · DE02120300000000202051 · Note", 11..33),
                // Right-to-left text around it: the IBAN itself isn't.
                ("\u{5e9}\u{5dc}\u{5d5}\u{5dd} · NO9386011117947", 12..27),
            ] {
                let layout = pango::Layout::new(&pangocairo::FontMap::default().create_context());
                for font in ["Sans 11", "Sans Bold 11", "Sans 22"] {
                    layout.set_font_description(Some(&pango::FontDescription::from_string(font)));
                    layout.set_attributes(attributes(text, iban.clone()).as_ref());
                    layout.set_text(text);

                    let advances = advances(&layout, &iban);
                    assert_eq!(advances.len(), iban.len(), "{text}");
                    assert_gaps_after_blocks(&advances, &format!("{text}, {font}"));
                }
            }
        });
    }

    #[test]
    fn characters_the_font_lacks_come_from_another_one() {
        crate::display_test::with_fonts(|| {
            let text = "DE0ä?1/de02";
            let layout = pango::Layout::new(&pangocairo::FontMap::default().create_context());
            layout.set_attributes(attributes(text, 0..text.len()).as_ref());
            layout.set_text(text);

            assert_eq!(layout.unknown_glyphs_count(), 0);
        });
    }

    #[test]
    fn without_an_iban_or_the_font_a_text_has_no_attributes() {
        crate::display_test::with_fonts(|| {
            assert!(attributes(IBAN, 0..22).is_some());
            assert!(attributes("", 0..0).is_none());
            assert!(attributes("DE02", 0..9).is_none());
            assert!(iban_font::tests::without_font(|| attributes(IBAN, 0..22)).is_none());
        });
    }

    /// Needs a display (nothing is shown on it); without one the tests above
    /// check the same attributes.
    #[test]
    fn labels_and_fields_hold_the_plain_iban_and_show_gaps() {
        crate::display_test::with_gtk(|| {
            let text = IbanText::join([Piece::Text("Grüße".into()), Piece::Iban(IBAN.into())], " · ");
            let label = gtk::Label::new(None);
            set_label(&label, &text);
            assert_eq!(label.text(), format!("Grüße · {IBAN}"));
            assert_gaps_after_blocks(&advances(&label.layout(), &text.iban.unwrap()), "label");

            let row = crate::plain_text::action_row("Account", "");
            set_subtitle(&row, &IbanText::detect(IBAN));
            let subtitle = find_label(row.upcast_ref(), "subtitle", IBAN).expect("the subtitle's label");
            assert_gaps_after_blocks(&advances(&subtitle.layout(), &(0..22)), "subtitle");

            let field = crate::plain_text::entry_row("IBAN");
            connect_entry(&field, |_| true);
            let window = gtk::Window::builder().child(&field).build();
            field.set_text("de02 1203 0000 0000 2020 51");
            assert_eq!(field.text(), IBAN);
            let entry = field.delegate().and_downcast::<gtk::Text>().expect("the row's text widget");
            entry.measure(gtk::Orientation::Horizontal, -1);
            let cursor: Vec<f32> = (0..=22).map(|position| entry.compute_cursor_extents(position).0.x()).collect();
            let steps: Vec<i32> = cursor.windows(2).map(|pair| (pair[1] - pair[0]).round() as i32).collect();
            assert_gaps_after_blocks(&steps, "field");
            window.destroy();
        });
    }

    /// Needs a display, like the one above.
    #[test]
    fn without_the_font_labels_and_fields_show_the_plain_iban() {
        crate::display_test::with_gtk(|| {
            iban_font::tests::without_font(|| {
                let label = gtk::Label::new(None);
                set_label(&label, &IbanText::detect(IBAN));
                assert_eq!(label.text(), IBAN);
                let types: Vec<_> = label.attributes().unwrap().attributes().iter().map(|a| a.type_()).collect();
                assert_eq!(types, [pango::AttrType::InsertHyphens], "no font, no blocks");

                let field = crate::plain_text::entry_row("IBAN");
                connect_entry(&field, |_| true);
                field.set_text(IBAN);
                assert_eq!(field.text(), IBAN);
                assert!(field.attributes().is_none());
            });
        });
    }
}
