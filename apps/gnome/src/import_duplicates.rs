/* import_duplicates.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The review of possible duplicates before an import: each entry of the
// file beside the booking of another source it may be, with a switch that
// imports it (on) or leaves it out as that booking (off). A file may bring
// thousands, so the list is virtualized. What the switches mean and start
// as is `kontofux_app::import_dialog::DuplicateChoices`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::bank_setup::page;
use crate::item_list::{factory, fill, list_view};
use crate::side_by_side::in_whole_lines;
use crate::style;
use crate::widgets::with_item;
use kontofux_app::import_dialog::{
    duplicates_explanation, pair_description, DuplicateChoices, DuplicatePair, PairSide,
};

/// The choices the page changes, and what to do after each change.
pub(crate) struct Review {
    pub(crate) choices: Rc<RefCell<DuplicateChoices>>,
    pub(crate) changed: Rc<dyn Fn()>,
}

/// A navigation page reviewing `pairs`, titled by the account `account`.
/// Also the list's store, to show the pairs of a later preview in.
pub(crate) fn review_page(
    account: &str,
    pairs: Vec<DuplicatePair>,
    review: Review,
) -> (adw::NavigationPage, gio::ListStore) {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    fill(&store, pairs, true);
    let review = Rc::new(review);
    let list = list_view(&store, &pair_factory(&review));
    list.set_margin_top(12);
    let explanation = gtk::Label::builder()
        .label(duplicates_explanation())
        .wrap(true)
        .xalign(0.0)
        .margin_top(12)
        .margin_start(16)
        .margin_end(16)
        .build();
    explanation.add_css_class("dim-label");
    let scrolled =
        gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&list).build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&explanation);
    content.append(&scrolled);
    // Translators: {account} is the account the file's entries go into.
    let title = gettext("Possible Duplicates in “{account}”").replace("{account}", account);
    (page(&title, &content, None), store)
}

/// The two lines of a side of a pair: its title and amount, its day (and
/// where the stored one comes from).
struct SideWidgets {
    title: gtk::Label,
    subtitle: gtk::Label,
    amount: gtk::Label,
}

impl SideWidgets {
    fn new() -> (Self, gtk::Box) {
        let title = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .hexpand(true)
            .build();
        let subtitle = gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build();
        subtitle.add_css_class("dim-label");
        subtitle.add_css_class("caption");
        let amount = gtk::Label::builder().xalign(1.0).build();
        amount.add_css_class("numeric");
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        line.append(&title);
        line.append(&in_whole_lines(&amount));
        let side = gtk::Box::new(gtk::Orientation::Vertical, 2);
        side.append(&line);
        side.append(&subtitle);
        (SideWidgets { title, subtitle, amount }, side)
    }

    fn show(&self, side: &PairSide) {
        self.title.set_label(&side.title);
        self.subtitle.set_label(&side.subtitle);
        self.amount.set_label(&side.amount);
        style::mark_negative(&self.amount, side.negative);
    }
}

struct PairWidgets {
    /// Why the switch starts off, for a pair Kontofux is sure about.
    note: gtk::Label,
    entry: SideWidgets,
    existing: SideWidgets,
    switch: gtk::Switch,
    bound: RefCell<Option<DuplicatePair>>,
    /// The switch is being set to the bound pair's choice, not by the user.
    binding: Cell<bool>,
}

/// A pair's row: the file's entry, below it "Looks like" and the stored
/// booking, and the switch at the end. Its texts break before its amounts
/// do, so it fits the least window.
fn pair_widgets() -> (PairWidgets, gtk::Widget) {
    let (entry, entry_box) = SideWidgets::new();
    let (existing, existing_box) = SideWidgets::new();
    // Translators: above the stored booking an entry of a file may be.
    let looks_like = gtk::Label::builder().label(gettext("Looks like")).xalign(0.0).build();
    looks_like.add_css_class("caption-heading");
    looks_like.add_css_class("dim-label");
    let note =
        gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).visible(false).build();
    note.add_css_class("caption");
    note.add_css_class("accent");
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 4);
    texts.set_hexpand(true);
    texts.append(&entry_box);
    texts.append(&looks_like);
    texts.append(&existing_box);
    texts.append(&note);
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    let row = gtk::Box::builder().spacing(12).margin_top(8).margin_bottom(8).margin_start(12).margin_end(12).build();
    row.append(&texts);
    row.append(&switch);
    let widgets = PairWidgets { note, entry, existing, switch, bound: RefCell::default(), binding: Cell::new(false) };
    (widgets, row.upcast())
}

fn pair_factory(review: &Rc<Review>) -> gtk::SignalListItemFactory {
    let build_review = Rc::clone(review);
    let build = move |_: &gtk::ListItem| {
        let (widgets, row) = pair_widgets();
        let widgets = Rc::new(widgets);
        let (weak, review) = (Rc::downgrade(&widgets), Rc::clone(&build_review));
        widgets.switch.connect_active_notify(move |switch| {
            let Some(widgets) = weak.upgrade() else { return };
            if widgets.binding.get() {
                return;
            }
            if let Some(pair) = widgets.bound.borrow().as_ref() {
                review.choices.borrow_mut().set(&pair.candidate, switch.is_active());
            }
            (review.changed)();
        });
        (widgets, row)
    };
    let review = Rc::clone(review);
    factory(build, move |widgets: &Rc<PairWidgets>, item| {
        with_item(item, |pair: &DuplicatePair| {
            widgets.entry.show(&pair.entry);
            widgets.existing.show(&pair.existing);
            widgets.note.set_label(pair.note.as_deref().unwrap_or_default());
            widgets.note.set_visible(pair.note.is_some());
            widgets.binding.set(true);
            widgets.switch.set_active(review.choices.borrow().imports(&pair.candidate));
            widgets.binding.set(false);
            let description = pair_description(pair);
            widgets.switch.update_property(&[
                gtk::accessible::Property::Label(&gettext("Import")),
                gtk::accessible::Property::Description(&description),
            ]);
            widgets.bound.replace(Some(pair.clone()));
            // The switch takes the focus: the item itself has nothing to do.
            item.set_focusable(false);
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::{DuplicateConfidence, PossibleDuplicate};

    const LEAST_ROOM: i32 = 360 - 2 * 12;

    fn side(title: &str, subtitle: &str, amount: &str) -> PairSide {
        PairSide { title: title.into(), subtitle: subtitle.into(), amount: amount.into(), negative: true }
    }

    /// A pair's amounts stay in one line in the least window, its long
    /// names break first, and nothing breaks without need.
    #[test]
    fn a_pair_fits_the_least_window() {
        crate::display_test::with_gtk(|| {
            let pair = DuplicatePair {
                candidate: PossibleDuplicate {
                    statement: 0,
                    entry: 0,
                    existing: 1,
                    confidence: DuplicateConfidence::Weak,
                },
                entry: side("Stadtwerke Musterstadt GmbH Abschlag Strom und Gas", "01.12.2026", "-1.234,56 €"),
                existing: side("STADTWERKE MUSTERSTADT", "02.12.2026 · From the bank", "-1.234,56 €"),
                note: Some("Very likely the same booking: left out unless you switch it on.".into()),
            };
            let (widgets, row) = pair_widgets();
            widgets.entry.show(&pair.entry);
            widgets.existing.show(&pair.existing);
            widgets.note.set_label(pair.note.as_deref().unwrap_or_default());
            widgets.note.set_visible(true);
            let list = crate::widgets::boxed_list();
            list.append(&row);
            let least = list.measure(gtk::Orientation::Horizontal, -1).0;
            assert!(least <= LEAST_ROOM, "{least} of {LEAST_ROOM}");
            for room in [LEAST_ROOM, 560] {
                assert_eq!(crate::display_test::lines_of(&list, "-1.234,56 €", room), 1);
                let needless = crate::display_test::needless_breaks(&list, room);
                assert!(needless.is_empty(), "{room}: {needless:#?}");
            }
        });
    }
}
