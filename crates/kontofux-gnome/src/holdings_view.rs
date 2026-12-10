/* holdings_view.rs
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

// The Holdings tab of a securities account (read only): a header with the
// depot's value, gains and the day of its prices, then its Positions or its
// Movements (purchases, sales, transfers, splits), each one virtualized
// `GtkListView` whose widgets are built per recycled list item and filled
// in on bind. Positions can be sorted and filtered by security type; the
// closed ones follow under a heading that expands them. Activating a
// position pushes its detail (an `AdwNavigationView` inside the tab): its
// figures with their source, a small value chart, the mismatch with the
// bank, what it realised and paid out, and its purchases and sales.
//
// What is shown is computed in `crate::depot_rows`; this module only puts
// it on screen. The view is built once per window and kept; the window
// updates it while it is shown (see `crate::window`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_core::depot::SecurityKind;
use kontofux_core::{AccountServices, BalancePoint, Database, Date, Settings};

use crate::depot_rows::{
    self, EntryTexts, HoldingsItem, MovementItem, MovementRow, PositionDetail, PositionRow, PositionSort,
};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::{dates, style};

/// Everything a position's detail shows, looked up when it is opened.
pub(crate) struct DetailData {
    pub(crate) name: String,
    pub(crate) detail: PositionDetail,
    /// All of its entries, newest first.
    pub(crate) entries: Vec<MovementRow>,
    /// Its value over time (weekly).
    pub(crate) history: Vec<BalancePoint>,
}

/// Looks up the detail of (account, security), `None` if it is gone.
pub(crate) type DetailSource = Box<dyn Fn(u64, u64) -> Option<DetailData>>;

/// What a list item asks the view to do.
#[derive(Debug, Clone, Copy)]
enum Request {
    OpenDetail(u64),
    ToggleClosed,
}

/// Carries out a [`Request`].
type RequestHandler = Box<dyn Fn(Request)>;

/// What the view shows of one depot, kept between updates.
struct State {
    account: Cell<Option<u64>>,
    rows: RefCell<Vec<PositionRow>>,
    sort: Cell<PositionSort>,
    /// The security type shown (`None`: all), and the types offered.
    kind: Cell<Option<SecurityKind>>,
    kinds: RefCell<Vec<SecurityKind>>,
    closed_expanded: Cell<bool>,
    /// The Movements list shows only this security's entries.
    movements_of: Cell<Option<u64>>,
    movements: RefCell<Vec<MovementRow>>,
    settings: Cell<Settings>,
    statement_date: Cell<Option<Date>>,
    /// The security whose detail is pushed.
    detail_of: Cell<Option<u64>>,
    /// Set while the view changes its own controls.
    updating: Cell<bool>,
    detail_source: DetailSource,
    /// Carries out what a list item asks for (set once the view exists).
    requests: RefCell<Option<RequestHandler>>,
}

/// The Holdings tab.
pub(crate) struct HoldingsView {
    navigation: adw::NavigationView,
    state: Rc<State>,
    name: gtk::Label,
    value: gtk::Label,
    unrealised: gtk::Label,
    left_out: gtk::Label,
    prices: gtk::Label,
    stale_icon: gtk::Image,
    note: gtk::Label,
    mode: adw::ToggleGroup,
    kind_filter: gtk::DropDown,
    sort_button: gtk::MenuButton,
    content: gtk::Stack,
    positions: gio::ListStore,
    movements: gio::ListStore,
    positions_view: gtk::ListView,
    movements_view: gtk::ListView,
    empty: adw::StatusPage,
    movements_banner: adw::Banner,
    sort_action: gio::SimpleAction,
    detail: Detail,
}

impl std::fmt::Debug for HoldingsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HoldingsView").field("account", &self.state.account.get()).finish_non_exhaustive()
    }
}

const POSITIONS: &str = "positions";
const MOVEMENTS: &str = "movements";

impl HoldingsView {
    pub(crate) fn new(detail_source: DetailSource) -> Rc<Self> {
        crate::style::ensure_loaded();
        let state = Rc::new(State {
            account: Cell::new(None),
            rows: RefCell::default(),
            sort: Cell::default(),
            kind: Cell::new(None),
            kinds: RefCell::default(),
            closed_expanded: Cell::new(false),
            movements_of: Cell::new(None),
            movements: RefCell::default(),
            settings: Cell::default(),
            statement_date: Cell::new(None),
            detail_of: Cell::new(None),
            updating: Cell::new(false),
            detail_source,
            requests: RefCell::new(None),
        });

        let name = heading_label("title-2");
        name.set_hexpand(true);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let value = heading_label("title-2");
        value.add_css_class("numeric");
        let title_line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        title_line.append(&name);
        title_line.append(&value);
        let unrealised = wrapping_label(&[]);
        let left_out = wrapping_label(&["caption", "dim-label"]);
        let stale_icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
        stale_icon.add_css_class("warning");
        stale_icon.set_accessible_role(gtk::AccessibleRole::Presentation);
        let prices = wrapping_label(&["dim-label"]);
        prices.set_hexpand(true);
        let prices_line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        prices_line.append(&stale_icon);
        prices_line.append(&prices);
        let note = wrapping_label(&["caption", "dim-label"]);
        let header = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .margin_start(16)
            .margin_end(16)
            .margin_top(16)
            .build();
        for widget in [title_line.upcast_ref::<gtk::Widget>(), unrealised.upcast_ref(), left_out.upcast_ref()] {
            header.append(widget);
        }
        header.append(&prices_line);
        header.append(&note);

        let mode = adw::ToggleGroup::builder().valign(gtk::Align::Center).build();
        mode.add(adw::Toggle::builder().name(POSITIONS).label(gettext("Positions")).build());
        mode.add(adw::Toggle::builder().name(MOVEMENTS).label(gettext("Movements")).build());
        mode.set_active_name(Some(POSITIONS));
        let kind_filter =
            gtk::DropDown::builder().valign(gtk::Align::Center).tooltip_text(gettext("Security Type")).build();
        kind_filter.update_property(&[gtk::accessible::Property::Label(&gettext("Security Type"))]);
        let sort_menu = gio::Menu::new();
        for (label, sort) in [
            (gettext("By _Value"), PositionSort::Value),
            (gettext("By _Name"), PositionSort::Name),
            (gettext("By _Gain"), PositionSort::Gain),
        ] {
            sort_menu.append(Some(&label), Some(&format!("holdings.sort::{}", sort.name())));
        }
        let sort_button = gtk::MenuButton::builder()
            .icon_name("view-sort-descending-symbolic")
            .menu_model(&sort_menu)
            .tooltip_text(gettext("Sort Positions"))
            .valign(gtk::Align::Center)
            .build();
        sort_button.update_property(&[gtk::accessible::Property::Label(&gettext("Sort Positions"))]);
        let spacer = gtk::Box::builder().hexpand(true).build();
        let toolbar =
            gtk::Box::builder().spacing(8).margin_start(16).margin_end(16).margin_top(12).margin_bottom(8).build();
        toolbar.append(&mode);
        toolbar.append(&spacer);
        toolbar.append(&kind_filter);
        toolbar.append(&sort_button);

        let positions = gio::ListStore::new::<glib::BoxedAnyObject>();
        let positions_view = list_view(&positions, &position_factory(&state));
        let movements = gio::ListStore::new::<glib::BoxedAnyObject>();
        let movements_view = list_view(&movements, &movement_factory(&state));
        let movements_banner = plain_text::banner("");
        movements_banner.set_button_label(Some(&gettext("Show _All")));
        let movements_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        movements_box.append(&movements_banner);
        movements_box.append(&scrolled(&movements_view));
        let empty = adw::StatusPage::builder().icon_name("view-list-bullet-symbolic").vexpand(true).build();
        let content = gtk::Stack::builder().vexpand(true).build();
        content.add_named(&scrolled(&positions_view), Some(POSITIONS));
        content.add_named(&movements_box, Some(MOVEMENTS));
        content.add_named(&empty, Some("empty"));

        let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
        main.append(&header);
        main.append(&toolbar);
        main.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        main.append(&content);
        let navigation = adw::NavigationView::new();
        navigation.add(&adw::NavigationPage::with_tag(&main, &gettext("Holdings"), "holdings"));

        let sort_action = gio::SimpleAction::new_stateful(
            "sort",
            Some(glib::VariantTy::STRING),
            &PositionSort::default().name().to_variant(),
        );
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&sort_action);
        navigation.insert_action_group("holdings", Some(&actions));

        let detail = Detail::new();
        let view = Rc::new(HoldingsView {
            navigation,
            state,
            name,
            value,
            unrealised,
            left_out,
            prices,
            stale_icon,
            note,
            mode,
            kind_filter,
            sort_button,
            content,
            positions,
            movements,
            positions_view,
            movements_view,
            empty,
            movements_banner,
            sort_action,
            detail,
        });
        view.connect();
        view
    }

    /// The widget to put on the Holdings tab.
    pub(crate) fn widget(&self) -> &adw::NavigationView {
        &self.navigation
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.sort_action.connect_activate(move |action, parameter| {
            let (Some(view), Some(sort)) =
                (weak.upgrade(), parameter.and_then(|p| p.str()).and_then(PositionSort::from_name))
            else {
                return;
            };
            action.set_state(&sort.name().to_variant());
            view.state.sort.set(sort);
            view.show_positions(true);
        });
        let weak = Rc::downgrade(self);
        self.kind_filter.connect_selected_notify(move |dropdown| {
            let Some(view) = weak.upgrade() else { return };
            if view.state.updating.get() {
                return;
            }
            let index = dropdown.selected() as usize;
            let kind = index.checked_sub(1).and_then(|index| view.state.kinds.borrow().get(index).copied());
            view.state.kind.set(kind);
            view.show_positions(true);
        });
        let weak = Rc::downgrade(self);
        self.mode.connect_active_name_notify(move |_| {
            if let Some(view) = weak.upgrade() {
                view.show_content();
            }
        });
        let weak = Rc::downgrade(self);
        self.movements_banner.connect_button_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.show_movements_of(None);
            }
        });
        let weak = Rc::downgrade(self);
        self.navigation.connect_popped(move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.state.detail_of.set(None);
            }
        });
        let weak = Rc::downgrade(self);
        self.detail.more.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                let security = view.state.detail_of.get();
                view.navigation.pop_to_tag("holdings");
                view.show_movements_of(security);
            }
        });
        let weak = Rc::downgrade(self);
        self.state.requests.replace(Some(Box::new(move |request| {
            let Some(view) = weak.upgrade() else { return };
            match request {
                Request::OpenDetail(security_id) => view.open_detail(security_id),
                Request::ToggleClosed => {
                    view.state.closed_expanded.set(!view.state.closed_expanded.get());
                    view.show_positions(false);
                }
            }
        })));
    }

    /// Shows the depot `account_id` of `database` (another one than before
    /// starts at its positions, unfiltered). `linked` and `services`: its
    /// bank link, if any, and what its bank offers.
    pub(crate) fn update(
        &self,
        database: &Database,
        account_id: u64,
        linked: bool,
        services: Option<&AccountServices>,
        settings: Settings,
        today: Date,
    ) {
        let state = &self.state;
        let another = state.account.replace(Some(account_id)) != Some(account_id);
        if another {
            self.navigation.pop_to_tag("holdings");
            state.detail_of.set(None);
            state.kind.set(None);
            state.closed_expanded.set(false);
            state.movements_of.set(None);
            self.mode.set_active_name(Some(POSITIONS));
        }
        let Some(account) = database.account(account_id) else {
            return;
        };
        state.settings.set(settings);
        state.statement_date.set(database.depot_snapshots(account_id).last().map(|snapshot| snapshot.as_of));
        let rows = depot_rows::position_rows(database, account_id, today.year());
        let summary = depot_rows::depot_summary(database, account_id, &rows);

        self.name.set_label(&account.name);
        self.value.set_label(
            &summary.value.map_or_else(|| depot_rows::UNKNOWN.to_string(), |v| depot_rows::money_text(v, settings)),
        );
        style::mark_negative(&self.value, summary.value.is_some_and(|value| value.is_negative()));
        self.unrealised.set_label(&depot_rows::gains_line(&summary, today.year(), account.currency(), settings));
        let (_, loss) = depot_rows::unrealised_text(&summary, settings);
        style::mark_negative(&self.unrealised, loss);
        set_optional(&self.left_out, depot_rows::left_out_text(&summary));
        let stale = depot_rows::stale_prices_text(&summary, today);
        self.stale_icon.set_visible(stale.is_some());
        let prices = depot_rows::prices_text(&summary);
        self.prices.set_label(&match &stale {
            Some(stale) => format!("{prices} · {stale}"),
            None => prices,
        });
        set_optional(&self.note, depot_rows::bank_note(linked, services));

        let kinds = depot_rows::kinds_present(&rows);
        if state.kind.get().is_some_and(|kind| !kinds.contains(&kind)) {
            state.kind.set(None);
        }
        self.fill_kind_filter(&kinds);
        state.kinds.replace(kinds);
        state.rows.replace(rows);
        self.show_positions(another);
        state.movements.replace(depot_rows::movement_rows(database, account_id, None));
        self.show_movements(another);
        if let Some(security) = state.detail_of.get() {
            self.fill_detail(security);
        }
    }

    /// Forgets everything shown (the database locked).
    pub(crate) fn clear(&self) {
        let state = &self.state;
        self.navigation.pop_to_tag("holdings");
        state.account.set(None);
        state.detail_of.set(None);
        state.rows.replace(Vec::new());
        state.movements.replace(Vec::new());
        self.positions.remove_all();
        self.movements.remove_all();
        self.detail.clear();
        for label in [&self.name, &self.value, &self.unrealised, &self.left_out, &self.prices, &self.note] {
            label.set_label("");
        }
    }

    fn fill_kind_filter(&self, kinds: &[SecurityKind]) {
        let mut labels = vec![gettext("All Types")];
        labels.extend(kinds.iter().map(|kind| depot_rows::kind_label(*kind)));
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let selected =
            self.state.kind.get().and_then(|kind| kinds.iter().position(|k| *k == kind)).map_or(0, |i| i + 1);
        self.state.updating.set(true);
        self.kind_filter.set_model(Some(&gtk::StringList::new(&labels)));
        self.kind_filter.set_selected(selected as u32);
        self.state.updating.set(false);
        self.kind_filter.set_visible(kinds.len() > 1);
    }

    /// Puts the positions in the list, from its top if `to_top`.
    fn show_positions(&self, to_top: bool) {
        let state = &self.state;
        let items = depot_rows::holdings_items(
            state.rows.borrow().clone(),
            state.sort.get(),
            state.kind.get(),
            state.closed_expanded.get(),
        );
        replace_items(&self.positions, items);
        if to_top && self.positions.n_items() > 0 {
            self.positions_view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
        self.show_content();
    }

    /// Puts the movements (of the security chosen, if any) in the list.
    fn show_movements(&self, to_top: bool) {
        let state = &self.state;
        let held = |id: u64| state.movements.borrow().iter().any(|row| row.entry.security_id == id);
        // A security without entries any more: all of them again.
        let only = state.movements_of.get().filter(|id| held(*id));
        state.movements_of.set(only);
        let rows: Vec<MovementRow> = state
            .movements
            .borrow()
            .iter()
            .filter(|row| only.is_none_or(|id| row.entry.security_id == id))
            .cloned()
            .collect();
        let name = only.and_then(|_| rows.first().map(|row| row.security_name.clone()));
        replace_items(&self.movements, depot_rows::movement_items(rows));
        match name {
            Some(name) => {
                // Translators: the Movements list shows one security's only.
                self.movements_banner.set_title(&gettext("Only “{name}”").replace("{name}", &name));
                self.movements_banner.set_revealed(true);
            }
            None => self.movements_banner.set_revealed(false),
        }
        if to_top && self.movements.n_items() > 0 {
            self.movements_view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
        self.show_content();
    }

    fn show_movements_of(&self, security: Option<u64>) {
        self.state.movements_of.set(security);
        self.mode.set_active_name(Some(MOVEMENTS));
        self.show_movements(true);
    }

    /// Shows the list the toggle chose, or why it is empty.
    fn show_content(&self) {
        let movements = self.mode.active_name().as_deref() == Some(MOVEMENTS);
        self.kind_filter.set_sensitive(!movements);
        self.sort_button.set_sensitive(!movements);
        let (store, name) = if movements { (&self.movements, MOVEMENTS) } else { (&self.positions, POSITIONS) };
        if store.n_items() > 0 {
            self.content.set_visible_child_name(name);
            return;
        }
        if movements {
            self.empty.set_title(&gettext("No Purchases or Sales"));
            self.empty.set_plain_description(&gettext(
                "Purchases, sales and transfers of this securities account show here. Their payments stay on the account that paid them.",
            ));
        } else {
            self.empty.set_title(&gettext("No Positions"));
            self.empty.set_plain_description(&gettext(
                "The securities this account holds show here, with their value and gain.",
            ));
        }
        self.content.set_visible_child_name("empty");
    }

    fn open_detail(&self, security_id: u64) {
        self.state.detail_of.set(Some(security_id));
        if !self.fill_detail(security_id) {
            self.state.detail_of.set(None);
            return;
        }
        if self.navigation.visible_page().as_ref() != Some(&self.detail.page) {
            self.navigation.push(&self.detail.page);
        }
    }

    /// Shows the detail of `security_id`; `false` (and back to the list) if
    /// it has none any more.
    fn fill_detail(&self, security_id: u64) -> bool {
        let data = self.state.account.get().and_then(|account| (self.state.detail_source)(account, security_id));
        match data {
            Some(data) => {
                self.detail.fill(&data, self.state.settings.get());
                true
            }
            None => {
                self.navigation.pop_to_tag("holdings");
                false
            }
        }
    }
}

impl State {
    fn request(&self, request: Request) {
        if let Some(handle) = self.requests.borrow().as_ref() {
            handle(request);
        }
    }
}

// ---------------------------------------------------------------------------
// Building blocks
// ---------------------------------------------------------------------------

fn heading_label(class: &str) -> gtk::Label {
    let label = gtk::Label::builder().xalign(0.0).build();
    label.add_css_class(class);
    label
}

fn wrapping_label(classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build();
    for class in classes {
        label.add_css_class(class);
    }
    label
}

/// Shows `text` on `label`, or hides it without one.
fn set_optional(label: &gtk::Label, text: Option<String>) {
    label.set_visible(text.is_some());
    label.set_label(text.as_deref().unwrap_or_default());
}

fn list_view(store: &gio::ListStore, factory: &gtk::SignalListItemFactory) -> gtk::ListView {
    gtk::ListView::builder()
        .model(&gtk::NoSelection::new(Some(store.clone())))
        .factory(factory)
        .single_click_activate(false)
        .margin_start(16)
        .margin_end(16)
        .margin_bottom(16)
        .css_classes(["boxed-list"])
        .build()
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(child).build()
}

/// Replaces the whole content of `store` by `items` in one change.
fn replace_items<T: 'static>(store: &gio::ListStore, items: Vec<T>) {
    let boxed: Vec<glib::BoxedAnyObject> = items.into_iter().map(glib::BoxedAnyObject::new).collect();
    store.splice(0, store.n_items(), &boxed);
}

/// Calls `f` with the item a list item shows, if it is a `T`.
fn with_item<T: 'static>(item: &gtk::ListItem, f: impl FnOnce(&T)) {
    if let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() {
        if let Ok(bound) = boxed.try_borrow::<T>() {
            f(&bound);
        }
    }
}

/// A list item factory that builds `W` once per list item and binds it to
/// each item it shows.
fn factory<W: 'static>(
    build: impl Fn() -> (W, gtk::Widget) + 'static,
    bind: impl Fn(&W, &gtk::ListItem) + 'static,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let widgets: Rc<RefCell<std::collections::HashMap<gtk::ListItem, Rc<W>>>> = Rc::default();
    let map = Rc::clone(&widgets);
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        // The row's own controls take the clicks and the focus.
        item.set_selectable(false);
        item.set_activatable(false);
        item.set_focusable(false);
        let (built, child) = build();
        item.set_child(Some(&child));
        map.borrow_mut().insert(item.clone(), Rc::new(built));
    });
    let map = Rc::clone(&widgets);
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let built = map.borrow().get(item).cloned();
        if let Some(built) = built {
            bind(&built, item);
        }
    });
    factory.connect_teardown(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            widgets.borrow_mut().remove(item);
        }
    });
    factory
}

// ---------------------------------------------------------------------------
// Positions
// ---------------------------------------------------------------------------

/// The widgets of one item of the positions list.
struct PositionWidgets {
    stack: gtk::Stack,
    row: adw::ActionRow,
    value: gtk::Label,
    gain: gtk::Label,
    warning: gtk::Image,
    heading: gtk::Button,
    heading_label: gtk::Label,
    chevron: gtk::Image,
    /// The security shown.
    bound: Rc<Cell<Option<u64>>>,
}

fn position_factory(state: &Rc<State>) -> gtk::SignalListItemFactory {
    let weak = Rc::downgrade(state);
    let build = move || {
        let row = plain_text::action_row("", "");
        row.set_activatable(true);
        let warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
        warning.add_css_class("warning");
        let value = gtk::Label::builder().xalign(1.0).build();
        value.add_css_class("numeric");
        let gain = gtk::Label::builder().xalign(1.0).build();
        gain.add_css_class("caption");
        gain.add_css_class("numeric");
        let figures = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        figures.append(&value);
        figures.append(&gain);
        row.add_suffix(&warning);
        row.add_suffix(&figures);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let bound = Rc::new(Cell::new(None));
        let (weak_state, row_bound) = (weak.clone(), Rc::clone(&bound));
        row.connect_activated(move |_| {
            if let (Some(state), Some(security)) = (weak_state.upgrade(), row_bound.get()) {
                state.request(Request::OpenDetail(security));
            }
        });

        let heading_label = heading_label("heading");
        heading_label.set_hexpand(true);
        let chevron = gtk::Image::from_icon_name("pan-end-symbolic");
        let inner = gtk::Box::builder().spacing(8).margin_start(8).margin_end(8).margin_top(6).margin_bottom(6).build();
        inner.append(&heading_label);
        inner.append(&chevron);
        let heading = gtk::Button::builder().child(&inner).margin_top(12).build();
        heading.add_css_class("flat");
        heading.add_css_class("kontofux-month-header");
        let weak_state = weak.clone();
        heading.connect_clicked(move |_| {
            if let Some(state) = weak_state.upgrade() {
                state.request(Request::ToggleClosed);
            }
        });

        let stack = gtk::Stack::new();
        stack.add_child(&row);
        stack.add_child(&heading);
        let widgets =
            PositionWidgets { stack: stack.clone(), row, value, gain, warning, heading, heading_label, chevron, bound };
        (widgets, stack.upcast())
    };
    let weak = Rc::downgrade(state);
    factory(build, move |widgets: &PositionWidgets, item| {
        let Some(state) = weak.upgrade() else { return };
        with_item(item, |bound: &HoldingsItem| widgets.bind(bound, &state));
    })
}

impl PositionWidgets {
    fn bind(&self, item: &HoldingsItem, state: &State) {
        match item {
            HoldingsItem::Position(row) => {
                let texts = depot_rows::position_texts(row, state.statement_date.get(), state.settings.get());
                self.bound.set(Some(row.security_id));
                self.row.set_title(&texts.title);
                self.row.set_subtitle(&texts.subtitle);
                self.value.set_label(&texts.value);
                self.gain.set_label(&texts.gain);
                self.gain.set_visible(!texts.gain.is_empty());
                style::mark_negative(&self.gain, texts.loss);
                self.warning.set_visible(texts.warning.is_some());
                self.warning.set_tooltip_text(texts.warning.as_deref());
                self.row.update_property(&[gtk::accessible::Property::Label(&texts.accessible)]);
                self.stack.set_visible_child(&self.row);
            }
            HoldingsItem::ClosedHeading { count, expanded } => {
                self.bound.set(None);
                self.heading_label.set_label(&depot_rows::closed_heading_text(*count));
                self.chevron.set_icon_name(Some(if *expanded { "pan-down-symbolic" } else { "pan-end-symbolic" }));
                self.heading.update_state(&[gtk::accessible::State::Expanded(Some(*expanded))]);
                self.stack.set_visible_child(&self.heading);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Movements
// ---------------------------------------------------------------------------

/// The widgets of one entry: the row and its suffixes.
struct EntryWidgets {
    row: adw::ActionRow,
    amount: gtk::Label,
    status: gtk::Label,
    linked: gtk::Image,
}

impl EntryWidgets {
    fn new() -> Self {
        let row = plain_text::action_row("", "");
        let status = gtk::Label::builder().valign(gtk::Align::Center).build();
        status.add_css_class("caption");
        status.add_css_class("dim-label");
        let linked = gtk::Image::from_icon_name("insert-link-symbolic");
        linked.set_tooltip_text(Some(&depot_rows::linked_text()));
        linked.set_accessible_role(gtk::AccessibleRole::Presentation);
        let amount = gtk::Label::builder().valign(gtk::Align::Center).xalign(1.0).build();
        amount.add_css_class("numeric");
        row.add_suffix(&status);
        row.add_suffix(&linked);
        row.add_suffix(&amount);
        EntryWidgets { row, amount, status, linked }
    }

    fn show(&self, texts: &EntryTexts, settings: Settings) {
        self.row.set_title(&texts.title);
        self.row.set_subtitle(&texts.subtitle);
        let amount = texts.amount.map(|amount| depot_rows::money_text(amount, settings)).unwrap_or_default();
        self.amount.set_label(&amount);
        style::mark_negative(&self.amount, texts.amount.is_some_and(|amount| amount.is_negative()));
        set_optional(&self.status, texts.status.clone());
        self.linked.set_visible(texts.linked);
        self.row.update_property(&[gtk::accessible::Property::Label(&texts.accessible)]);
    }
}

/// The widgets of one item of the movements list.
struct MovementWidgets {
    stack: gtk::Stack,
    month: gtk::Label,
    entry: EntryWidgets,
}

fn movement_factory(state: &Rc<State>) -> gtk::SignalListItemFactory {
    let build = || {
        let month = gtk::Label::builder().xalign(0.0).margin_start(8).margin_top(16).margin_bottom(6).build();
        month.add_css_class("title-4");
        let entry = EntryWidgets::new();
        let stack = gtk::Stack::new();
        stack.add_child(&month);
        stack.add_child(&entry.row);
        (MovementWidgets { stack: stack.clone(), month, entry }, stack.upcast())
    };
    let weak = Rc::downgrade(state);
    factory(build, move |widgets: &MovementWidgets, item| {
        let Some(state) = weak.upgrade() else { return };
        with_item(item, |bound: &MovementItem| match bound {
            MovementItem::Month(year, month) => {
                widgets.month.set_label(&dates::format_month(*year, *month));
                widgets.stack.set_visible_child(&widgets.month);
            }
            MovementItem::Entry(row) => {
                let settings = state.settings.get();
                widgets.entry.show(&depot_rows::entry_texts(row, true, settings), settings);
                widgets.stack.set_visible_child(&widgets.entry.row);
            }
        });
    })
}

// ---------------------------------------------------------------------------
// A position's detail
// ---------------------------------------------------------------------------

/// The detail page, built once and filled for each position shown.
struct Detail {
    page: adw::NavigationPage,
    identifiers: gtk::Label,
    value: gtk::Label,
    holding: gtk::Label,
    price_as_of: gtk::Label,
    gain: gtk::Label,
    cost: gtk::Label,
    cost_source: gtk::Label,
    chart_stack: gtk::Stack,
    axis: gtk::DrawingArea,
    plot: gtk::DrawingArea,
    scroller: gtk::ScrolledWindow,
    mismatch: gtk::Box,
    mismatch_label: gtk::Label,
    bank_unused: gtk::Label,
    realised: gtk::Label,
    after_taxes: gtk::Label,
    dividends: gtk::Label,
    entries: gtk::ListBox,
    entries_empty: gtk::Label,
    more: gtk::Button,
}

/// A card with a caption heading over `children`.
fn card(title: &str, children: &[&gtk::Widget]) -> gtk::Frame {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_start(16)
        .margin_end(16)
        .margin_top(16)
        .margin_bottom(16)
        .build();
    let heading = heading_label("caption-heading");
    heading.set_label(title);
    content.append(&heading);
    for child in children {
        content.append(*child);
    }
    let frame = gtk::Frame::builder().child(&content).hexpand(true).build();
    frame.add_css_class("card");
    frame
}

impl Detail {
    fn new() -> Self {
        let identifiers = wrapping_label(&["dim-label"]);
        identifiers.set_selectable(true);
        let value = heading_label("title-2");
        value.add_css_class("numeric");
        let holding = wrapping_label(&["numeric"]);
        let price_as_of = wrapping_label(&["caption", "dim-label"]);
        let gain = heading_label("title-2");
        gain.add_css_class("numeric");
        let cost = wrapping_label(&["numeric"]);
        let cost_source = wrapping_label(&["caption", "dim-label"]);
        let value_card = card(&gettext("Value"), &[value.upcast_ref(), holding.upcast_ref(), price_as_of.upcast_ref()]);
        let gain_card = card(&gettext("Gain"), &[gain.upcast_ref(), cost.upcast_ref(), cost_source.upcast_ref()]);
        let cards = gtk::Box::builder().spacing(12).homogeneous(true).build();
        cards.append(&value_card);
        cards.append(&gain_card);

        let axis = gtk::DrawingArea::builder().accessible_role(gtk::AccessibleRole::Presentation).build();
        let plot = gtk::DrawingArea::builder().accessible_role(gtk::AccessibleRole::Img).hexpand(true).build();
        plot.update_property(&[gtk::accessible::Property::Label(&gettext("Value chart"))]);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .child(&plot)
            .build();
        let chart = gtk::Box::builder().height_request(140).build();
        chart.append(&axis);
        chart.append(&scroller);
        let no_chart = wrapping_label(&["dim-label"]);
        no_chart
            .set_label(&gettext("The value’s development shows here once there are prices from at least two weeks."));
        no_chart.set_justify(gtk::Justification::Center);
        no_chart.set_xalign(0.5);
        let chart_stack = gtk::Stack::new();
        chart_stack.add_named(&chart, Some("chart"));
        chart_stack.add_named(&no_chart, Some("empty"));
        crate::chart::redraw_on_style_changes(&[&plot, &axis]);
        let (weak_axis, weak_plot) = (axis.downgrade(), plot.downgrade());
        scroller.hadjustment().connect_value_changed(move |_| {
            for area in [weak_axis.upgrade(), weak_plot.upgrade()].into_iter().flatten() {
                area.queue_draw();
            }
        });

        let mismatch_label = wrapping_label(&[]);
        mismatch_label.set_hexpand(true);
        let warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
        warning.add_css_class("warning");
        warning.set_valign(gtk::Align::Start);
        warning.set_accessible_role(gtk::AccessibleRole::Presentation);
        let mismatch = gtk::Box::builder().spacing(12).build();
        mismatch.add_css_class("card");
        let inner =
            gtk::Box::builder().spacing(12).margin_start(16).margin_end(16).margin_top(12).margin_bottom(12).build();
        inner.append(&warning);
        inner.append(&mismatch_label);
        mismatch.append(&inner);

        let bank_unused = wrapping_label(&["dim-label"]);
        let realised = wrapping_label(&["numeric"]);
        let after_taxes = wrapping_label(&["caption", "dim-label"]);
        let dividends = wrapping_label(&["numeric"]);
        let tax_note = wrapping_label(&["caption", "dim-label"]);
        tax_note.set_label(&depot_rows::tax_note());

        let entries_heading = heading_label("heading");
        entries_heading.set_label(&gettext("Purchases and Sales"));
        entries_heading.set_margin_top(12);
        let entries = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        entries.add_css_class("boxed-list");
        entries.update_property(&[gtk::accessible::Property::Label(&gettext("Purchases and Sales"))]);
        let entries_empty = wrapping_label(&["dim-label"]);
        entries_empty.set_label(&gettext("No purchases or sales yet."));
        let more = gtk::Button::builder().halign(gtk::Align::Center).build();
        more.add_css_class("pill");

        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(16)
            .margin_end(16)
            .build();
        for widget in [
            identifiers.upcast_ref::<gtk::Widget>(),
            cards.upcast_ref(),
            card(&gettext("Value Development"), &[chart_stack.upcast_ref()]).upcast_ref(),
            mismatch.upcast_ref(),
            bank_unused.upcast_ref(),
            realised.upcast_ref(),
            after_taxes.upcast_ref(),
            dividends.upcast_ref(),
            tax_note.upcast_ref(),
            entries_heading.upcast_ref(),
            entries.upcast_ref(),
            entries_empty.upcast_ref(),
            more.upcast_ref(),
        ] {
            body.append(widget);
        }
        let clamp = adw::Clamp::builder().maximum_size(900).child(&body).build();
        let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
        header.add_css_class("flat");
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&scrolled(&clamp)));
        let page = adw::NavigationPage::with_tag(&toolbar, "", "position");

        Detail {
            page,
            identifiers,
            value,
            holding,
            price_as_of,
            gain,
            cost,
            cost_source,
            chart_stack,
            axis,
            plot,
            scroller,
            mismatch,
            mismatch_label,
            bank_unused,
            realised,
            after_taxes,
            dividends,
            entries,
            entries_empty,
            more,
        }
    }

    fn fill(&self, data: &DetailData, settings: Settings) {
        let detail = &data.detail;
        self.page.set_title(&data.name);
        self.identifiers.set_label(&detail.identifiers);
        self.value.set_label(&detail.value);
        self.holding.set_label(&detail.holding);
        set_optional(&self.price_as_of, detail.price_as_of.clone());
        self.gain.set_label(&detail.gain);
        style::mark_negative(&self.gain, detail.loss);
        self.cost.set_label(&detail.cost);
        self.cost_source.set_label(&detail.cost_source);
        self.mismatch.set_visible(detail.mismatch.is_some());
        self.mismatch_label.set_label(detail.mismatch.as_deref().unwrap_or_default());
        set_optional(&self.bank_unused, detail.bank_unused.clone());
        set_optional(&self.realised, detail.realised.clone());
        style::mark_negative(&self.realised, detail.realised_loss);
        set_optional(&self.after_taxes, detail.after_taxes.clone());
        set_optional(&self.dividends, detail.dividends.clone());
        self.show_chart(data.history.clone(), settings);

        self.entries.remove_all();
        for row in data.entries.iter().take(depot_rows::DETAIL_ENTRIES) {
            let widgets = EntryWidgets::new();
            widgets.show(&depot_rows::entry_texts(row, false, settings), settings);
            self.entries.append(&widgets.row);
        }
        self.entries.set_visible(!data.entries.is_empty());
        self.entries_empty.set_visible(data.entries.is_empty());
        let more = depot_rows::more_entries_text(data.entries.len());
        self.more.set_visible(more.is_some());
        self.more.set_label(more.as_deref().unwrap_or_default());
    }

    fn show_chart(&self, history: Vec<BalancePoint>, settings: Settings) {
        let has = crate::chart::has_development(&history);
        self.chart_stack.set_visible_child_name(if has { "chart" } else { "empty" });
        let adjustment = self.scroller.hadjustment();
        let width = crate::chart::draw_balance_chart(
            &self.axis,
            &self.plot,
            &adjustment,
            history,
            kontofux_core::BalancePeriod::Week,
            settings,
        );
        // The newest values, once the layout knows the chart's width.
        let weak = adjustment.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(adjustment) = weak.upgrade() {
                crate::chart::scroll_to_end_of(&adjustment, width);
            }
        });
    }

    fn clear(&self) {
        self.entries.remove_all();
        self.show_chart(Vec::new(), Settings::default());
        for label in
            [&self.identifiers, &self.value, &self.holding, &self.gain, &self.cost, &self.realised, &self.dividends]
        {
            label.set_label("");
        }
    }
}
