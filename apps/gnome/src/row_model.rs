/* row_model.rs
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

// The Transactions tab's `GListModel`: the rows a `kontofux_app::row_list::RowList`
// shows. It holds no items: one is made (a `glib::BoxedAnyObject` with the
// `Row`) when the list view asks for a position, which it does only for the
// rows on screen and around them. So a long history costs no object per
// row, and a change of the account selection, the search or a collapsed
// month costs one pass over the rows in Rust and one `items-changed`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use kontofux_app::row_list::{RowList, Splice};
use kontofux_app::transaction_rows::Row;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct RowModel {
        pub(super) list: RefCell<Rc<RefCell<RowList>>>,
        /// The list view is being told of a change.
        pub(super) announcing: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowModel {
        const NAME: &'static str = "KontofuxRowModel";
        type Type = super::RowModel;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for RowModel {}

    impl ListModelImpl for RowModel {
        fn item_type(&self) -> glib::Type {
            glib::BoxedAnyObject::static_type()
        }

        fn n_items(&self) -> u32 {
            to_u32(self.list.borrow().borrow().len())
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            let row = self.list.borrow().borrow().shown(usize::try_from(position).ok()?)?.clone();
            Some(glib::BoxedAnyObject::new(row).upcast())
        }
    }
}

glib::wrapper! {
    /// See the module documentation.
    pub struct RowModel(ObjectSubclass<imp::RowModel>) @implements gio::ListModel;
}

impl RowModel {
    /// A model of what `list` shows. Change `list` only through
    /// [`Self::change`], which tells the list view.
    pub(crate) fn new(list: Rc<RefCell<RowList>>) -> Self {
        let model: RowModel = glib::Object::new();
        model.imp().list.replace(list);
        model
    }

    /// Changes the list with `change` and tells the list view what changed
    /// (after the list is borrowed no longer: the view reads it then).
    pub(crate) fn change<R>(&self, change: impl FnOnce(&mut RowList) -> (Vec<Splice>, R)) -> R {
        let list = Rc::clone(&self.imp().list.borrow());
        let (splices, result) = change(&mut list.borrow_mut());
        self.announce(|| {
            for Splice { position, removed, added } in splices {
                self.items_changed(to_u32(position), to_u32(removed), to_u32(added));
            }
        });
        result
    }

    /// Runs `tell`, which tells the list view of other rows: of a change,
    /// or by giving it this model.
    pub(crate) fn announce(&self, tell: impl FnOnce()) {
        self.imp().announcing.set(true);
        tell();
        self.imp().announcing.set(false);
    }

    /// Whether the list view is being told of a change: it asks for all the
    /// rows around its position then, and only for rows it needs at once
    /// (to show or focus them) at any other time.
    pub(crate) fn is_announcing(&self) -> bool {
        self.imp().announcing.get()
    }

    /// The row an item of this model shows.
    pub(crate) fn row_of(item: &glib::Object) -> Option<Row> {
        item.downcast_ref::<glib::BoxedAnyObject>().map(|boxed| boxed.borrow::<Row>().clone())
    }
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::{Currency, Date, Money, Transaction};
    use std::sync::Arc;

    use kontofux_app::transaction_rows::{RowFilter, RowNames};

    fn ids(model: &RowModel) -> Vec<String> {
        (0..model.n_items())
            .map(|position| match model.item(position).as_ref().and_then(RowModel::row_of) {
                Some(Row::Month((year, month))) => format!("M{year}-{month}"),
                Some(Row::Day(date)) => format!("D{}", date.day()),
                Some(Row::Transaction(row)) => format!("T{}", row.id),
                None => "?".into(),
            })
            .collect()
    }

    #[test]
    fn the_model_announces_every_change_so_a_copy_of_it_stays_the_same() {
        let transactions: Vec<Arc<Transaction>> = [(1, 3, "rent"), (2, 3, "food"), (3, 1, "rent")]
            .into_iter()
            .map(|(id, day, counterparty)| {
                Arc::new(Transaction {
                    id,
                    counterparty: counterparty.into(),
                    booking_date: Date::new(2026, 5, day).unwrap(),
                    amount: Money::from_minor(-100, Currency::EUR),
                    ..Transaction::default()
                })
            })
            .collect();
        let shared: Vec<&Arc<Transaction>> = transactions.iter().collect();
        let model = RowModel::new(Rc::default());
        let copy = Rc::new(RefCell::new(Vec::<String>::new()));
        let mirror = Rc::clone(&copy);
        model.connect_items_changed(move |model, position, removed, added| {
            let (position, removed, added) = (position as usize, removed as usize, added as usize);
            let new = ids(model);
            mirror.borrow_mut().splice(position..position + removed, new[position..position + added].iter().cloned());
        });

        model.change(|list| (list.reload(&shared, RowNames::default(), None), ()));
        assert_eq!(*copy.borrow(), ["M2026-5", "D3", "T1", "T2", "D1", "T3"]);
        let mut filter = RowFilter::default();
        filter.set_search("food");
        model.change(|list| (list.set_filter(filter), ()));
        assert_eq!(*copy.borrow(), ["M2026-5", "D3", "T2"]);
        model.change(|list| (list.set_filter(RowFilter::default()), ()));
        model.change(|list| (list.set_collapsed((2026, 5), true), ()));

        assert_eq!(*copy.borrow(), ["M2026-5"]);
        assert_eq!(*copy.borrow(), ids(&model));
    }
}
