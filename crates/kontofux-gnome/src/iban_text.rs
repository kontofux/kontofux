/* iban_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// IBANs as Kontofux shows and takes them: always the plain IBAN, letters
// and digits only, so that selecting and copying one (or a middle click,
// or dragging it) gives exactly what a bank's form accepts. The blocks of
// four people read it in are shown with Pango attributes only, never with
// characters in the text: every second block is dimmed.
//
// Why not gaps: Pango has no attribute for space on one side of a
// character. Letter spacing puts half of it before and half after each
// character it applies to (measured with Pango 1.56: a single character
// with 8 px gets 4 px on either side), so a gap after every fourth
// character can't be made from it: one on that character also opens one
// before it, and cancelling that with negative spacing on its neighbours
// grows by a block's worth with every block (groups of four are even, so
// the corrections never cancel out). A shape attribute would add space,
// but GTK then draws nothing for the character it replaces. Dimming every
// second block marks the blocks exactly, in labels and while typing, and
// leaves the text alone.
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

use crate::widgets;

/// How visible the dimmed blocks are (Pango's alpha, 0–65535): about 60%,
/// near libadwaita's dimmed labels, and still readable.
const DIMMED_ALPHA: u16 = 39_000;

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

/// The byte ranges of the blocks of four characters of `text[iban]` that
/// are shown dimmed: the second, fourth and so on. Empty if `iban` isn't a
/// range of `text` on character boundaries.
pub(crate) fn dimmed_blocks(text: &str, iban: Range<usize>) -> Vec<Range<usize>> {
    let Some(part) = text.get(iban.clone()) else { return Vec::new() };
    let mut blocks = Vec::new();
    let mut start = None;
    let mut chars = part.char_indices().enumerate().peekable();
    while let Some((index, (offset, _))) = chars.next() {
        let block = index / 4;
        if block % 2 == 1 && index % 4 == 0 {
            start = Some(iban.start + offset);
        }
        let ends_block = index % 4 == 3 || chars.peek().is_none();
        if let (true, Some(from)) = (ends_block, start) {
            let end = chars.peek().map_or(iban.end, |(_, (next, _))| iban.start + next);
            blocks.push(from..end);
            start = None;
        }
    }
    blocks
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

    /// The byte ranges shown dimmed (see [`dimmed_blocks`]).
    pub(crate) fn dimmed(&self) -> Vec<Range<usize>> {
        self.iban.clone().map(|iban| dimmed_blocks(&self.text, iban)).unwrap_or_default()
    }
}

/// The attributes that show `ranges` dimmed; `None` for none.
fn attributes(ranges: &[Range<usize>]) -> Option<pango::AttrList> {
    if ranges.is_empty() {
        return None;
    }
    let list = pango::AttrList::new();
    for range in ranges {
        let mut dimmed = pango::AttrInt::new_foreground_alpha(DIMMED_ALPHA);
        dimmed.set_start_index(u32::try_from(range.start).unwrap_or(u32::MAX));
        dimmed.set_end_index(u32::try_from(range.end).unwrap_or(u32::MAX));
        list.insert(dimmed);
    }
    Some(list)
}

/// Gives `label` (showing `text.text`) the IBAN's blocks and, for screen
/// readers, its printed form.
fn show_blocks(label: &gtk::Label, text: &IbanText) {
    label.set_attributes(attributes(&text.dimmed()).as_ref());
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
/// IBAN's blocks.
fn show_in_row(row: &gtk::Widget, class: &str, text: &IbanText) {
    if text.iban.is_none() {
        return;
    }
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
        let ranges = if blocks(&text) { dimmed_blocks(&text, 0..text.len()) } else { Vec::new() };
        row.set_attributes(attributes(&ranges).as_ref());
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
    fn every_second_block_of_four_is_dimmed() {
        for (text, iban, dimmed) in [
            (IBAN, 0..22, vec![(4, 8), (12, 16), (20, 22)]),
            ("DE02", 0..4, vec![]),
            ("DE021", 0..5, vec![(4, 5)]),
            ("DE0212030000", 0..12, vec![(4, 8)]),
            ("", 0..0, vec![]),
            // In a longer text, by bytes: "Grüße" has two 2-byte letters,
            // " · " a 2-byte dot.
            ("Grüße · DE02120300000000202051", 11..33, vec![(15, 19), (23, 27), (31, 33)]),
            ("DE02120300000000202051 · Note", 0..22, vec![(4, 8), (12, 16), (20, 22)]),
            // Not a range of the text: nothing.
            ("DE02", 0..9, vec![]),
            ("Grüße", 3..5, vec![]),
        ] {
            let dimmed: Vec<Range<usize>> = dimmed.into_iter().map(|(start, end)| start..end).collect();
            assert_eq!(dimmed_blocks(text, iban.clone()), dimmed, "{text:?} {iban:?}");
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
        assert_eq!(joined.dimmed(), [15..19, 23..27, 31..33]);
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
}
