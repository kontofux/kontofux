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
// the texts and they don't fit beside each other.

use gtk::pango;
use gtk::prelude::*;

use crate::iban_text::{self, IbanText};
use crate::side_by_side::side_by_side;
use crate::{style, widgets};

/// What a detail row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DetailTexts {
    /// Its name, e.g. "Booking Date".
    pub(crate) title: String,
    pub(crate) value: IbanText,
    /// Something about the value, e.g. where it comes from.
    pub(crate) note: Option<String>,
    /// The value is a negative amount.
    pub(crate) negative: bool,
}

impl DetailTexts {
    /// `value` by the name `title`, in blocks if it is an IBAN.
    pub(crate) fn new(title: impl Into<String>, value: &str) -> Self {
        DetailTexts { title: title.into(), value: IbanText::detect(value), note: None, negative: false }
    }

    pub(crate) fn with_note(self, note: Option<String>) -> Self {
        DetailTexts { note, ..self }
    }

    pub(crate) fn marked_negative(self, negative: bool) -> Self {
        DetailTexts { negative, ..self }
    }
}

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
    let value = text_label("subtitle");
    iban_text::set_label(&value, &texts.value);
    value.set_selectable(true);
    value.set_visible(!texts.value.text.is_empty());
    style::mark_negative(&value, texts.negative);
    box_of_texts.append(&title);
    box_of_texts.append(&value);
    if let Some(note) = &texts.note {
        let label = text_label("caption");
        label.add_css_class("dim-label");
        label.set_text(note);
        box_of_texts.append(&label);
    }
    let mut children: Vec<&gtk::Widget> = vec![box_of_texts.upcast_ref()];
    for button in buttons {
        button.set_valign(gtk::Align::Center);
        widgets::set_button_wraps(button, true);
        children.push(button.upcast_ref());
    }
    let header = side_by_side(&children);
    header.add_css_class("header");
    let row = gtk::ListBoxRow::builder().child(&header).activatable(false).selectable(false).build();
    row.update_relation(&[
        gtk::accessible::Relation::LabelledBy(&[title.upcast_ref()]),
        gtk::accessible::Relation::DescribedBy(&[value.upcast_ref()]),
    ]);
    row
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
