/* detail_row.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// A row that shows something by name ("Booking Date", "11.12.2026") and may
// have buttons about it: in a transaction's details and in Payment Orders.
//
// It looks like an `AdwActionRow` (same nodes and style classes, so the
// theme's rules apply; with the style class "property" like the app's other
// detail rows). It is none, because that lets a wide button take the room
// its texts need, word by word and letter by letter, and can't put it below
// them (see `crate::side_by_side`). Name, value and note are below each
// other, each with the whole width of the row, and so are the buttons where
// the texts and they don't fit beside each other. What a row says is
// `kontofux_app::detail_row::DetailTexts`.

use std::cell::RefCell;

use gettextrs::gettext;
use gtk::pango;
use gtk::prelude::*;

use crate::iban_text;
use crate::side_by_side::side_by_side;
use crate::{style, widgets};
use kontofux_app::detail_row::{DetailTexts, StatusMark};
use kontofux_app::iban_text::IbanText;

/// A row showing `texts`, with `buttons` at its end. The value can be
/// selected, so the user can copy e.g. an IBAN out of it.
///
/// It needs only as much width as the longest word of a button: the texts
/// and, at larger text sizes, the buttons go on on further lines.
pub(crate) fn detail_row(texts: &DetailTexts, buttons: &[&gtk::Button]) -> gtk::ListBoxRow {
    let box_of_texts = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Center)
        .css_classes(["title"])
        .build();
    let title = text_label("title");
    title.set_text(&texts.title);
    title.set_visible(!texts.title.is_empty());
    box_of_texts.append(&title);
    let amount = texts.amount.as_ref().map(|amount| {
        let label = text_label("subtitle");
        label.set_text(&amount.text);
        label.set_selectable(true);
        style::mark_negative(&label, amount.negative);
        box_of_texts.append(&label);
        label
    });
    let value = text_label("subtitle");
    let (first, rest) = first_page(&texts.value);
    iban_text::set_label(&value, &first);
    value.set_selectable(true);
    value.set_visible(!texts.value.text.is_empty());
    style::mark_negative(&value, texts.negative);
    match texts.mark {
        Some(mark) => box_of_texts.append(&marked_value(&value, mark)),
        None => box_of_texts.append(&value),
    }
    if let Some(rest) = rest {
        box_of_texts.append(&show_more_button(&box_of_texts, &value, rest, texts.negative));
    }
    let note = texts.note.as_ref().map(|note| {
        let label = text_label("caption");
        label.add_css_class("dim-label");
        label.set_text(note);
        box_of_texts.append(&label);
        label
    });
    let mut children: Vec<&gtk::Widget> = vec![box_of_texts.upcast_ref()];
    for button in buttons {
        button.set_valign(gtk::Align::Center);
        widgets::set_button_wraps(button, true);
        children.push(button.upcast_ref());
    }
    let header = side_by_side(&children);
    header.add_css_class("header");
    let row = gtk::ListBoxRow::builder().child(&header).activatable(false).selectable(false).build();
    let label_of = |part: Part| -> Option<gtk::Accessible> {
        match part {
            Part::Title => Some(title.clone().upcast()),
            Part::Amount => amount.clone().map(Cast::upcast),
            Part::Value => Some(value.clone().upcast()),
            Part::Note => note.clone().map(Cast::upcast),
        }
    };
    let (name, description) = reading_order(texts);
    let description: Vec<gtk::Accessible> = description.into_iter().filter_map(label_of).collect();
    let description: Vec<&gtk::Accessible> = description.iter().collect();
    row.update_relation(&[
        gtk::accessible::Relation::LabelledBy(&[&label_of(name).unwrap_or_else(|| title.clone().upcast())]),
        gtk::accessible::Relation::DescribedBy(&description),
    ]);
    row
}

/// The `value` of a status, in bold after the icon of its `mark`; a failure
/// in the error colour.
fn marked_value(value: &gtk::Label, mark: StatusMark) -> gtk::Box {
    // The words say it to a screen reader.
    let icon =
        gtk::Image::builder().icon_name(mark.icon_name()).accessible_role(gtk::AccessibleRole::Presentation).build();
    icon.set_valign(gtk::Align::Start);
    value.add_css_class("heading");
    if mark == StatusMark::Failed {
        icon.add_css_class("error");
        value.add_css_class("error");
    }
    let marked = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    marked.append(&icon);
    marked.append(value);
    marked
}

/// A text of a detail row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Title,
    Amount,
    Value,
    Note,
}

/// What names a row for a screen reader, and what is read after it, in this
/// order: all it shows. A row without a title, e.g. "10 more payments aren't
/// stored.", is named by what it says.
fn reading_order(texts: &DetailTexts) -> (Part, Vec<Part>) {
    let shown = [
        (Part::Title, !texts.title.is_empty()),
        (Part::Amount, texts.amount.is_some()),
        (Part::Value, !texts.value.text.is_empty()),
        (Part::Note, texts.note.is_some()),
    ];
    let mut shown = shown.into_iter().filter(|(_, shown)| *shown).map(|(part, _)| part);
    let name = shown.next().unwrap_or(Part::Title);
    (name, shown.collect())
}

/// How much of a long value a row shows at first, and at each "Show More":
/// a label lays out a long text with every new width, on the main thread
/// (128 KiB of statement text took 1 to 2.5 seconds in one label).
const PAGE_LEN: usize = 4 * 1024;

/// How many pages one "Show More" adds.
const PAGES_PER_STEP: usize = 4;

/// The first page of `value`, and the rest if there is more.
fn first_page(value: &IbanText) -> (IbanText, Option<String>) {
    let text = &value.text;
    let end = page_end(text, PAGE_LEN);
    if end == text.len() {
        return (value.clone(), None);
    }
    let iban = value.iban.clone().filter(|iban| iban.end <= end);
    let rest = text[end..].strip_prefix('\n').unwrap_or(&text[end..]).to_owned();
    (IbanText { text: text[..end].to_owned(), iban }, Some(rest))
}

/// Where the page of `text` that is at most `len` bytes long ends: at the
/// end of its last line, else after its last space, else within a word.
/// Never before the middle of a page, never inside a character.
fn page_end(text: &str, len: usize) -> usize {
    if text.len() <= len {
        return text.len();
    }
    let mut end = len;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let page = &text[..end];
    let at = |found: Option<usize>| found.filter(|at| *at >= len / 2);
    at(page.rfind('\n')).or_else(|| at(page.rfind(' ').map(|space| space + 1))).unwrap_or(end)
}

/// The pages of `text` one "Show More" adds, and what is left after them.
fn next_pages(text: &str) -> (Vec<String>, String) {
    let mut pages = Vec::new();
    let mut rest = text;
    while !rest.is_empty() && pages.len() < PAGES_PER_STEP {
        let end = page_end(rest, PAGE_LEN);
        pages.push(rest[..end].to_owned());
        rest = rest[end..].strip_prefix('\n').unwrap_or(&rest[end..]);
    }
    (pages, rest.to_owned())
}

/// "Show More" below the `shown` part of a long value in `texts`, which adds
/// the next pages of `rest` and goes once all is shown.
fn show_more_button(texts: &gtk::Box, shown: &gtk::Label, rest: String, negative: bool) -> gtk::Button {
    // Translators: shows more of a long text the bank sent.
    let button = gtk::Button::builder().label(gettext("Show More")).halign(gtk::Align::Start).build();
    button.add_css_class("flat");
    let (texts, last, rest) = (texts.downgrade(), RefCell::new(shown.downgrade()), RefCell::new(rest));
    button.connect_clicked(move |button| {
        let (Some(texts), Some(mut after)) = (texts.upgrade(), last.borrow().upgrade()) else { return };
        let (pages, left) = next_pages(&rest.take());
        let mut first = None;
        for page in pages {
            let label = text_label("subtitle");
            iban_text::set_label(&label, &IbanText::plain(page));
            label.set_selectable(true);
            style::mark_negative(&label, negative);
            texts.insert_child_after(&label, Some(&after));
            first.get_or_insert_with(|| label.clone());
            after = label;
        }
        last.replace(after.downgrade());
        if left.is_empty() {
            // The focus was on the button, which goes: the text added gets it.
            if let Some(first) = first {
                first.grab_focus();
            }
            texts.remove(button);
        } else {
            rest.replace(left);
        }
    });
    button
}

/// A label that goes on on further lines between words, within a word only
/// if that is wider than the row.
fn text_label(class: &str) -> gtk::Label {
    gtk::Label::builder()
        .use_markup(false)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .xalign(0.0)
        .css_classes([class])
        .build()
}

#[cfg(test)]
mod tests {
    use kontofux_app::detail_row::AmountText;

    use super::*;

    #[test]
    fn a_row_is_read_with_everything_it_shows() {
        let texts = DetailTexts::new("Recipient IBAN", "DE02120300000000202051");
        assert_eq!(reading_order(&texts), (Part::Title, vec![Part::Value]));
        let noted = texts.with_note(Some("From your transfer".into()));
        assert_eq!(reading_order(&noted), (Part::Title, vec![Part::Value, Part::Note]));
        let part = DetailTexts {
            amount: Some(AmountText { text: "-20,00 €".into(), negative: true }),
            ..DetailTexts::new("Erika", "Geschenk")
        };
        assert_eq!(reading_order(&part), (Part::Title, vec![Part::Amount, Part::Value]));
    }

    /// A status is noticed by its icon and bold text; a failed one is red.
    #[test]
    fn a_status_has_its_icon_and_only_a_failure_is_red() {
        crate::display_test::with_gtk(|| {
            for mark in [StatusMark::Done, StatusMark::Waiting, StatusMark::Failed, StatusMark::Unknown] {
                let row = detail_row(&DetailTexts::new("Instant Transfer Status", "Text").marked(mark), &[]);
                let labels = crate::display_test::labels(row.upcast_ref());
                let value = labels.iter().find(|label| label.text() == "Text").expect("the value is shown");
                let icon = value.prev_sibling().and_downcast::<gtk::Image>().expect("the icon is before it");
                assert_eq!(icon.icon_name().as_deref(), Some(mark.icon_name()));
                let failed = mark == StatusMark::Failed;
                assert!(value.has_css_class("heading"));
                assert_eq!((value.has_css_class("error"), icon.has_css_class("error")), (failed, failed), "{mark:?}");
            }
        });
    }

    #[test]
    fn every_instant_transfer_status_fits_the_least_window_and_wraps_only_where_needed() {
        use kontofux_app::instant_status::InstantTransferStatus as Status;
        let statuses = [Status::Received, Status::NotConfirmed, Status::Failed, Status::NotReported];
        crate::display_test::assert_rows_fit(
            [
                statuses.map(Status::result_row),
                statuses.map(|status| status.recorded_row(Some(kontofux_core::Timestamp(1_798_000_000)))),
            ]
            .concat(),
        );
    }

    /// A long text is laid out a page at a time, cut where a line ends if
    /// it can be; all of it is there.
    #[test]
    fn a_long_value_is_shown_in_pages() {
        let paragraph = format!("{}\n", "Wort ".repeat(100));
        let text = paragraph.repeat(200);
        let (first, rest) = first_page(&IbanText::plain(text.clone()));
        assert!(first.text.len() <= PAGE_LEN && first.text.ends_with(' '), "cut after a line: {:?}", &first.text[..20]);
        let mut pages = vec![first.text];
        let mut rest = rest.expect("more than one page");
        while !rest.is_empty() {
            let (more, left) = next_pages(&rest);
            assert!(more.len() <= PAGES_PER_STEP && more.iter().all(|page| page.len() <= PAGE_LEN));
            pages.extend(more);
            rest = left;
        }
        assert!(pages.join("\n") == text, "all of it, in order");
    }

    #[test]
    fn a_page_without_lines_or_spaces_ends_within_a_character_never() {
        let text = "ä".repeat(PAGE_LEN);
        let end = page_end(&text, PAGE_LEN);
        assert!(end <= PAGE_LEN && text.is_char_boundary(end) && end > PAGE_LEN / 2);
        let words = format!("{} {}", "a".repeat(PAGE_LEN - 10), "b".repeat(100));
        assert_eq!(page_end(&words, PAGE_LEN), PAGE_LEN - 9, "after the space");
        let short = "Konto aufgelöst";
        assert_eq!(first_page(&IbanText::plain(short)), (IbanText::plain(short), None));
    }

    #[test]
    fn show_more_adds_the_rest_and_goes() {
        crate::display_test::with_gtk(|| {
            let text = "x".repeat(PAGE_LEN * (PAGES_PER_STEP + 2));
            let row = detail_row(&DetailTexts::new("Further Text", &text), &[]);
            let shown = || -> String {
                let labels = crate::display_test::labels(row.upcast_ref());
                let pages = labels.iter().filter(|label| label.has_css_class("subtitle") && label.is_selectable());
                pages.map(|label| label.text().to_string()).collect()
            };
            let button = || find_button(row.upcast_ref());
            assert_eq!(shown().len(), PAGE_LEN);
            button().expect("more to show").emit_clicked();
            assert_eq!(shown().len(), PAGE_LEN * (PAGES_PER_STEP + 1));
            button().expect("still more").emit_clicked();
            assert_eq!(shown(), text);
            assert!(button().is_none());
        });
    }

    fn find_button(widget: &gtk::Widget) -> Option<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            return Some(button.clone());
        }
        std::iter::successors(widget.first_child(), gtk::Widget::next_sibling).find_map(|child| find_button(&child))
    }

    #[test]
    fn a_row_without_a_title_is_named_by_what_it_says() {
        let texts = DetailTexts::new("", "10 more payments aren't stored.");
        assert_eq!(reading_order(&texts), (Part::Value, vec![]));
        let only_a_note = DetailTexts::new("", "").with_note(Some("Dismissed".into()));
        assert_eq!(reading_order(&only_a_note), (Part::Note, vec![]));
    }

    /// Every row of a booking's bank details, as long as banks usually make
    /// them, with their notes; and the other forms of the batch, fees,
    /// interest and invoices.
    #[test]
    fn every_bank_detail_row_fits_the_least_window_and_wraps_only_where_needed() {
        let (ours, named): (Vec<DetailTexts>, Vec<DetailTexts>) = kontofux_app::bank_details::samples::every_row()
            .into_iter()
            .partition(|row| row.title.is_empty() || crate::display_test::german(&row.title).is_some());
        assert!(named.len() < 10, "{named:?}");
        crate::display_test::assert_rows_fit(ours);
        crate::display_test::assert_named_rows_fit(named);
    }

    #[test]
    fn every_securities_detail_row_fits_the_least_window_and_wraps_only_where_needed() {
        crate::display_test::assert_rows_fit(kontofux_app::depot_bank_details::samples::everything(&|title| {
            title.to_owned()
        }));
    }
}
