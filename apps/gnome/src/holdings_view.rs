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

// The Holdings tab of every selection with a securities account: a header
// with the depot's value, gains and the day of its prices, then its
// Positions or its Movements (purchases, sales, transfers, splits), each one virtualized
// `GtkListView` whose widgets are built per recycled list item and filled
// in on bind. Positions can be sorted and filtered by security type; the
// closed ones follow under a heading that expands them. Activating a
// position pushes its detail (an `AdwNavigationView` inside the tab): its
// type, its figures with their source, a small value chart, the mismatch
// with the bank and what may explain it, what it realised and paid out,
// and its purchases and sales.
//
// A selection with several depots (a group, All Accounts) shows their sums
// in the header and each depot's positions under a heading with its value,
// gain and "+" menu; the closed positions of all of them follow at the end,
// the movements of all of them are one list. A security held in two depots
// is two rows: every row, detail and entry belongs to one depot.
//
// What the user can change (open an entry, add one, add a security, enter
// prices, fetch older movements, choose a security's type) is handed to
// the window as a `HoldingsAction`; the dialogs are in
// `crate::depot_dialogs`.
//
// What is shown is computed in `kontofux_app::depot_rows` and `kontofux_app::depot_edit`;
// this module only puts it on screen. The view is built once per window
// and kept; the window updates it while it is shown (see `crate::window`).

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_core::depot::SecurityKind;
use kontofux_core::{BalancePoint, Currency, Database, Date, Settings};

use crate::chart_pan::ChartPan;
use crate::detail_row::detail_row;
use crate::item_list::{factory, fill, leave_to_list_item, list_view};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::row_stack::RowStack;
use crate::side_by_side::in_whole_lines;
use crate::style;
use crate::widgets::{self, with_item};
use kontofux_app::dates;
use kontofux_app::depot_edit::{self, EntryChoice, HoldingsMenu, MismatchAction, ENTRY_CHOICES};
use kontofux_app::depot_rows::{
    self, DepotHeading, DepotPage, EntryTexts, HoldingsItem, MovementItem, MovementRow, PositionDetail, PositionSort,
};
use kontofux_app::detail_row::DetailTexts;

/// Everything a position's detail shows, looked up when it is opened.
pub(crate) struct DetailData {
    pub(crate) name: String,
    pub(crate) detail: PositionDetail,
    /// All of its entries, newest first.
    pub(crate) entries: Vec<MovementRow>,
    /// Its value over time (weekly).
    pub(crate) history: Vec<BalancePoint>,
    /// The choices of its Security Type row and the one chosen.
    pub(crate) kinds: Vec<String>,
    pub(crate) kind_selected: u32,
    /// What the mismatch banner offers.
    pub(crate) actions: Vec<MismatchAction>,
    /// The hint that an entry of the user's may duplicate one from the
    /// bank, and that entry.
    pub(crate) duplicate: Option<(String, u64)>,
}

/// Looks up the detail of (account, security), `None` if it is gone.
pub(crate) type DetailSource = Box<dyn Fn(u64, u64) -> Option<DetailData>>;

/// What the user asked to change in a depot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HoldingsAction {
    OpenEntry { account: u64, entry: u64 },
    AddEntry { account: u64, security: Option<u64>, choice: EntryChoice },
    Mismatch { account: u64, security: u64, action: MismatchAction },
    AddSecurity { account: u64 },
    UpdatePrices { account: u64 },
    OlderMovements { account: u64 },
    SetKind { security: u64, kind: Option<SecurityKind> },
    EditSecurity { account: u64, security: u64 },
}

/// Carries out a [`HoldingsAction`] (the window).
pub(crate) type ActionHandler = Box<dyn Fn(HoldingsAction)>;

/// Makes the action of a "+" menu item for the depot given.
type MakeAction = fn(u64) -> HoldingsAction;

/// A position: its depot and security.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PositionRef {
    account: u64,
    security: u64,
}

/// An entry: its depot and id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryRef {
    account: u64,
    id: u64,
}

/// What a list item asks the view to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    OpenDetail(PositionRef),
    ToggleClosed,
    OpenEntry(EntryRef),
}

/// What activating an item of the positions list asks for: a position
/// opens its detail; a depot's heading and the closed positions' heading
/// are no list activation (their own buttons act). `None`: the item isn't
/// activatable.
fn position_request(item: &HoldingsItem) -> Option<Request> {
    match item {
        HoldingsItem::Position(row) => {
            Some(Request::OpenDetail(PositionRef { account: row.account_id, security: row.security_id }))
        }
        HoldingsItem::Depot(_) | HoldingsItem::ClosedHeading { .. } => None,
    }
}

/// What activating an item of the movements list asks for: an entry
/// opens; a month heading isn't activatable.
fn movement_request(item: &MovementItem) -> Option<Request> {
    match item {
        MovementItem::Entry(row) => {
            Some(Request::OpenEntry(EntryRef { account: row.entry.account_id, id: row.entry.id }))
        }
        MovementItem::Month(..) => None,
    }
}

/// What activating the item at `position` of `model` asks for, by
/// `request` from the `T` it holds; `None` past the end or for an item of
/// another type.
fn request_at<T: 'static>(
    model: &impl IsA<gio::ListModel>,
    position: u32,
    request: fn(&T) -> Option<Request>,
) -> Option<Request> {
    let boxed = model.item(position).and_downcast::<glib::BoxedAnyObject>()?;
    let item = boxed.try_borrow::<T>().ok()?;
    request(&item)
}

/// An entry opened from the movements list, which gets the keyboard focus
/// back when its dialog closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenedEntry {
    entry: EntryRef,
    /// Its neighbours in the list, which get the focus if it was deleted:
    /// the next entry, then the previous one.
    next: Option<EntryRef>,
    previous: Option<EntryRef>,
    /// It was opened by a click, not from the keyboard.
    by_pointer: bool,
}

impl OpenedEntry {
    /// The entry at `position` of `movements`.
    fn at(movements: &impl IsA<gio::ListModel>, position: u32, by_pointer: bool) -> Option<Self> {
        let entry_at = |position| match request_at(movements, position, movement_request) {
            Some(Request::OpenEntry(entry)) => Some(entry),
            _ => None,
        };
        Some(OpenedEntry {
            entry: entry_at(position)?,
            next: (position + 1..movements.n_items()).find_map(entry_at),
            previous: (0..position).rev().find_map(entry_at),
            by_pointer,
        })
    }

    /// Where in `movements` the focus goes: wherever the entry is now, or to
    /// a neighbour.
    fn focus_position(&self, movements: &impl IsA<gio::ListModel>) -> Option<u32> {
        let position_of = |entry| {
            let request = Some(Request::OpenEntry(entry));
            (0..movements.n_items()).find(|position| request_at(movements, *position, movement_request) == request)
        };
        [Some(self.entry), self.next, self.previous].into_iter().flatten().find_map(position_of)
    }
}

/// Carries out a [`Request`].
type RequestHandler = Box<dyn Fn(Request)>;

/// What the view shows, kept between updates.
struct State {
    /// The depots shown, in the sidebar's order: one is shown as its own
    /// page, several each under a heading.
    pages: RefCell<Vec<DepotPage>>,
    sort: Cell<PositionSort>,
    /// The security type shown (`None`: all), and the types offered.
    kind: Cell<Option<SecurityKind>>,
    kinds: RefCell<Vec<SecurityKind>>,
    closed_expanded: Cell<bool>,
    /// The Movements list shows only this position's entries.
    movements_of: Cell<Option<PositionRef>>,
    movements: RefCell<Vec<MovementRow>>,
    settings: Cell<Settings>,
    /// The position whose detail is pushed.
    detail_of: Cell<Option<PositionRef>>,
    /// Whether the pointer, not the keyboard, was used last in the movements
    /// list.
    by_pointer: Cell<bool>,
    /// Set while the view changes its own controls.
    updating: Cell<bool>,
    detail_source: DetailSource,
    actions: ActionHandler,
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
    realised_heading: gtk::Label,
    realised: gtk::Label,
    left_out: gtk::Label,
    prices: gtk::Label,
    stale_icon: gtk::Image,
    prices_line: gtk::Box,
    note: gtk::Label,
    mode: adw::ToggleGroup,
    kind_filter: gtk::DropDown,
    sort_button: gtk::MenuButton,
    add_button: gtk::MenuButton,
    content: gtk::Stack,
    positions: gio::ListStore,
    movements: gio::ListStore,
    positions_view: gtk::ListView,
    movements_view: gtk::ListView,
    empty: adw::StatusPage,
    movements_banner: adw::Banner,
    sort_action: gio::SimpleAction,
    menu_actions: MenuActions,
    detail: Detail,
}

/// The actions of the "+" menu and of the detail's Add menu.
struct MenuActions {
    add_purchase: gio::SimpleAction,
    add_security: gio::SimpleAction,
    update_prices: gio::SimpleAction,
    older_movements: gio::SimpleAction,
    add_entry: gio::SimpleAction,
}

impl std::fmt::Debug for HoldingsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let depots: Vec<u64> = self.state.pages.borrow().iter().map(|page| page.account_id).collect();
        f.debug_struct("HoldingsView").field("depots", &depots).finish_non_exhaustive()
    }
}

/// The least width of the window (`window.ui`), and what it leaves inside the
/// tab's margins and inside those of a card there.
const LEAST_WINDOW: i32 = 360;
const LEAST_ROOM: i32 = LEAST_WINDOW - 2 * 16;
const LEAST_CARD_ROOM: i32 = LEAST_ROOM - 2 * CARD_MARGIN;
/// Beside a card's content.
const CARD_MARGIN: i32 = 12;

const POSITIONS: &str = "positions";
const MOVEMENTS: &str = "movements";

impl HoldingsView {
    pub(crate) fn new(detail_source: DetailSource, actions: ActionHandler) -> Rc<Self> {
        crate::style::ensure_loaded();
        let state = Rc::new(State {
            pages: RefCell::default(),
            sort: Cell::default(),
            kind: Cell::new(None),
            kinds: RefCell::default(),
            closed_expanded: Cell::new(false),
            movements_of: Cell::new(None),
            movements: RefCell::default(),
            settings: Cell::default(),
            detail_of: Cell::new(None),
            by_pointer: Cell::new(false),
            updating: Cell::new(false),
            detail_source,
            actions,
            requests: RefCell::new(None),
        });

        let name = heading_label("title-2");
        name.set_hexpand(true);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let value = figure_label(0.0, &["title-2", "numeric"]);
        let title_line = wrapping_line(12);
        title_line.append(&name);
        title_line.append(&value);
        // Each gain has its own colour: green a gain, red a loss.
        let unrealised = figure_label(0.0, &["numeric"]);
        let unrealised_heading = heading_label("dim-label");
        unrealised_heading.set_label(&gettext("Unrealised"));
        let unrealised_line = figure_line(&unrealised_heading, &unrealised);
        let realised = heading_label("numeric");
        let realised_heading = heading_label("dim-label");
        let realised_line = figure_line(&realised_heading, &realised);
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
        for widget in [
            title_line.upcast_ref::<gtk::Widget>(),
            unrealised_line.upcast_ref(),
            realised_line.upcast_ref(),
            left_out.upcast_ref(),
        ] {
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
        shorten_choice(&kind_filter);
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
        let add_button = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("Add"))
            .valign(gtk::Align::Center)
            .build();
        add_button.update_property(&[gtk::accessible::Property::Label(&gettext("Add"))]);
        let controls = gtk::Box::builder().spacing(8).hexpand(true).halign(gtk::Align::End).build();
        controls.append(&kind_filter);
        controls.append(&sort_button);
        controls.append(&add_button);
        // The toggle is shortened only where it doesn't fit on a line of
        // its own.
        let toolbar = wrapping_line(8);
        toolbar.set_wrap_policy(adw::WrapPolicy::Natural);
        toolbar.set_margin_start(16);
        toolbar.set_margin_end(16);
        toolbar.set_margin_top(12);
        toolbar.set_margin_bottom(8);
        toolbar.append(&mode);
        toolbar.append(&controls);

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
        // The "+" menus' actions name their depot.
        let depot = Some(glib::VariantTy::UINT64);
        let menu_actions = MenuActions {
            add_purchase: gio::SimpleAction::new("add-purchase", depot),
            add_security: gio::SimpleAction::new("add-security", depot),
            update_prices: gio::SimpleAction::new("update-prices", depot),
            older_movements: gio::SimpleAction::new("older-movements", depot),
            add_entry: gio::SimpleAction::new("add-entry", Some(glib::VariantTy::STRING)),
        };
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&sort_action);
        for action in [
            &menu_actions.add_purchase,
            &menu_actions.add_security,
            &menu_actions.update_prices,
            &menu_actions.older_movements,
            &menu_actions.add_entry,
        ] {
            actions.add_action(action);
        }
        navigation.insert_action_group("holdings", Some(&actions));

        let detail = Detail::new();
        let view = Rc::new(HoldingsView {
            navigation,
            state,
            name,
            value,
            unrealised,
            realised_heading,
            realised,
            left_out,
            prices,
            stale_icon,
            prices_line,
            note,
            mode,
            kind_filter,
            sort_button,
            add_button,
            content,
            positions,
            movements,
            positions_view,
            movements_view,
            empty,
            movements_banner,
            sort_action,
            menu_actions,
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
            view.show_positions(true, false);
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
            view.show_positions(true, false);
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
                let position = view.state.detail_of.get();
                view.navigation.pop_to_tag("holdings");
                view.show_movements_of(position);
            }
        });
        let weak = Rc::downgrade(self);
        self.positions_view.connect_activate(move |list, position| {
            let (Some(view), Some(model)) = (weak.upgrade(), list.model()) else { return };
            if let Some(request) = request_at(&model, position, position_request) {
                view.state.request(request);
            }
        });
        let weak = Rc::downgrade(self);
        self.movements_view.connect_activate(move |list, position| {
            let (Some(view), Some(model)) = (weak.upgrade(), list.model()) else { return };
            if let Some(request) = request_at(&model, position, movement_request) {
                let opened = OpenedEntry::at(&model, position, view.state.by_pointer.get());
                view.state.request(request);
                if let Some(opened) = opened {
                    view.return_focus_after_dialog(opened);
                }
            }
        });
        self.watch_pointer();
        let weak = Rc::downgrade(self);
        self.state.requests.replace(Some(Box::new(move |request| {
            let Some(view) = weak.upgrade() else { return };
            match request {
                Request::OpenDetail(position) => view.open_detail(position),
                Request::ToggleClosed => {
                    view.state.closed_expanded.set(!view.state.closed_expanded.get());
                    view.show_positions(false, false);
                    view.focus_closed_heading();
                }
                Request::OpenEntry(EntryRef { account, id }) => {
                    (view.state.actions)(HoldingsAction::OpenEntry { account, entry: id });
                }
            }
        })));
        self.connect_menu_actions();
        self.connect_detail();
    }

    /// Notes in the state whether the movements list is used with the
    /// pointer or the keyboard.
    fn watch_pointer(&self) {
        let click = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = Rc::downgrade(&self.state);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(state) = weak.upgrade() {
                state.by_pointer.set(true);
            }
        });
        let key = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = Rc::downgrade(&self.state);
        key.connect_key_pressed(move |_, _, _, _| {
            if let Some(state) = weak.upgrade() {
                state.by_pointer.set(false);
            }
            glib::Propagation::Proceed
        });
        self.movements_view.add_controller(click);
        self.movements_view.add_controller(key);
    }

    /// The dialog on top of the view's window.
    fn visible_dialog(&self) -> Option<adw::Dialog> {
        self.navigation.root().and_downcast::<adw::ApplicationWindow>()?.visible_dialog()
    }

    /// Has the dialog `opened` was just opened in give the keyboard focus
    /// back to it. libadwaita does that itself, but to the list item, which
    /// is gone if the entry was changed or deleted.
    fn return_focus_after_dialog(self: &Rc<Self>, opened: OpenedEntry) {
        let Some(dialog) = self.visible_dialog() else { return };
        let weak = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            let Some(view) = weak.upgrade().filter(|view| !view.movements_have_focus()) else { return };
            // The list must have laid out the change, and a question on top
            // of the dialog must have closed: in the next frame.
            let weak = Rc::downgrade(&view);
            let next_frame = Cell::new(false);
            view.movements_view.add_tick_callback(move |_, _| {
                if !next_frame.replace(true) {
                    return glib::ControlFlow::Continue;
                }
                if let Some(view) = weak.upgrade().filter(|view| view.visible_dialog().is_none()) {
                    view.return_focus(opened);
                }
                glib::ControlFlow::Break
            });
        });
    }

    fn movements_have_focus(&self) -> bool {
        let focus = self.movements_view.root().and_then(|root| root.focus());
        focus.is_some_and(|focus| focus.is_ancestor(&self.movements_view))
    }

    /// Gives the keyboard focus to `opened` or, if it is gone, to its
    /// neighbour. The list scrolls there unless it was used with the
    /// pointer.
    fn return_focus(&self, opened: OpenedEntry) {
        let list = &self.movements_view;
        let Some(position) = opened.focus_position(&self.movements) else { return };
        // This only chooses the row: a list takes the focus itself only if it
        // had it before.
        list.scroll_to(position, gtk::ListScrollFlags::FOCUS, None);
        list.grab_focus();
        if let Some(scrolled) = list.vadjustment().filter(|_| opened.by_pointer) {
            // Makes the list keep to where it is instead of to the row.
            scrolled.emit_by_name::<()>("value-changed", &[]);
        }
    }

    /// Hands the action `make` builds for the position whose detail is
    /// shown to the window.
    fn act_on_detail(&self, make: impl FnOnce(PositionRef) -> HoldingsAction) {
        if let Some(position) = self.state.detail_of.get() {
            (self.state.actions)(make(position));
        }
    }

    fn connect_menu_actions(self: &Rc<Self>) {
        let menu = &self.menu_actions;
        let simple: [(&gio::SimpleAction, MakeAction); 4] = [
            (&menu.add_purchase, |account| HoldingsAction::AddEntry {
                account,
                security: None,
                choice: EntryChoice::Buy,
            }),
            (&menu.add_security, |account| HoldingsAction::AddSecurity { account }),
            (&menu.update_prices, |account| HoldingsAction::UpdatePrices { account }),
            (&menu.older_movements, |account| HoldingsAction::OlderMovements { account }),
        ];
        for (action, make) in simple {
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, parameter| {
                let (Some(view), Some(account)) = (weak.upgrade(), parameter.and_then(u64::from_variant)) else {
                    return;
                };
                (view.state.actions)(make(account));
            });
        }
        let weak = Rc::downgrade(self);
        menu.add_entry.connect_activate(move |_, parameter| {
            let (Some(view), Some(choice)) =
                (weak.upgrade(), parameter.and_then(|p| p.str()).and_then(EntryChoice::from_name))
            else {
                return;
            };
            view.act_on_detail(|position| HoldingsAction::AddEntry {
                account: position.account,
                security: Some(position.security),
                choice,
            });
        });
    }

    fn connect_detail(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.detail.kind.connect_selected_notify(move |row| {
            let Some(view) = weak.upgrade() else { return };
            if view.state.updating.get() {
                return;
            }
            if let Some(PositionRef { security, .. }) = view.state.detail_of.get() {
                let kind = depot_edit::kind_of_selection(row.selected());
                // After the row's own handling: the change refills it.
                let weak = Rc::downgrade(&view);
                glib::idle_add_local_once(move || {
                    if let Some(view) = weak.upgrade() {
                        (view.state.actions)(HoldingsAction::SetKind { security, kind });
                    }
                });
            }
        });
        let weak = Rc::downgrade(self);
        self.detail.edit_security.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.act_on_detail(|PositionRef { account, security }| HoldingsAction::EditSecurity {
                    account,
                    security,
                });
            }
        });
        let weak = Rc::downgrade(self);
        self.detail.duplicate_button.connect_clicked(move |_| {
            let Some(view) = weak.upgrade() else { return };
            if let Some(entry) = view.detail.duplicate_entry.get() {
                view.act_on_detail(|position| HoldingsAction::OpenEntry { account: position.account, entry });
            }
        });
        let weak = Rc::downgrade(self);
        self.detail.connect_mismatch(Box::new(move |action| {
            if let Some(view) = weak.upgrade() {
                view.act_on_detail(|PositionRef { account, security }| HoldingsAction::Mismatch {
                    account,
                    security,
                    action,
                });
            }
        }));
        let weak = Rc::downgrade(self);
        self.detail.connect_entry(Box::new(move |entry| {
            if let Some(view) = weak.upgrade() {
                view.act_on_detail(|position| HoldingsAction::OpenEntry { account: position.account, entry });
            }
        }));
    }

    /// Shows the depots `depots` of `database`, in this order: one as its
    /// own page, several each under a heading below their sums, `name` (the
    /// selection's) above them. Other depots than before start at their
    /// positions, unfiltered.
    pub(crate) fn update(&self, database: &Database, depots: &[u64], name: &str, settings: Settings, today: Date) {
        let state = &self.state;
        let pages: Vec<DepotPage> =
            depots.iter().filter_map(|account_id| depot_rows::depot_page(database, *account_id, today)).collect();
        // As a set: a new order alone keeps the filter, the open detail and
        // the scroll position.
        let ids = |pages: &[DepotPage]| pages.iter().map(|page| page.account_id).collect::<BTreeSet<_>>();
        // The rows show their depot's name and compare their prices' days
        // with its newest statement's.
        let marks =
            |pages: &[DepotPage]| pages.iter().map(|page| (page.name.clone(), page.statement_date)).collect::<Vec<_>>();
        let (another, marks_changed) = {
            let shown = state.pages.borrow();
            (ids(&shown) != ids(&pages), marks(&shown) != marks(&pages))
        };
        if another {
            self.navigation.pop_to_tag("holdings");
            state.detail_of.set(None);
            state.kind.set(None);
            state.closed_expanded.set(false);
            state.movements_of.set(None);
            self.mode.set_active_name(Some(POSITIONS));
        }
        // Rows show amounts in the number format: another one makes every
        // row show anew.
        let rebind = another | (state.settings.replace(settings) != settings) | marks_changed;
        self.show_header(&pages, name, settings, today);

        let kinds = depot_rows::kinds_present(pages.iter().flat_map(|page| &page.rows));
        if state.kind.get().is_some_and(|kind| !kinds.contains(&kind)) {
            state.kind.set(None);
        }
        self.fill_kind_filter(&kinds);
        state.kinds.replace(kinds);
        let movements = match pages.as_slice() {
            [page] => depot_rows::movement_rows(database, page.account_id, None),
            _ => depot_rows::depots_movement_rows(
                database,
                &pages.iter().map(|page| page.account_id).collect::<Vec<_>>(),
            ),
        };
        state.pages.replace(pages);
        self.show_positions(another, rebind);
        state.movements.replace(movements);
        self.show_movements(another, rebind);
        if let Some(position) = state.detail_of.get() {
            self.fill_detail(position);
        }
    }

    /// The header: the one depot's figures, name and "+" menu, or the sums of
    /// several (each has its own "+" menu on its heading).
    fn show_header(&self, pages: &[DepotPage], name: &str, settings: Settings, today: Date) {
        let one = match pages {
            [page] => Some(page),
            _ => None,
        };
        let combined;
        let (name, summary, currency) = match one {
            Some(page) => (page.name.as_str(), &page.summary, page.currency),
            None => {
                combined = depot_rows::combined_summary(pages);
                (name, &combined, pages.first().map_or(Currency::EUR, |page| page.currency))
            }
        };
        self.name.set_label(name);
        let value = summary.value.map(|value| depot_rows::money_text(value, settings));
        show_figure(&self.value, value.as_deref().unwrap_or(depot_rows::UNKNOWN), LEAST_ROOM);
        style::mark_negative(&self.value, summary.value.is_some_and(|value| value.is_negative()));
        let unrealised = depot_rows::unrealised_text(summary, settings);
        self.unrealised.set_label(&breaking_between_parts(&unrealised.text));
        style::mark_development(&self.unrealised, unrealised.development);
        self.unrealised.update_property(&[gtk::accessible::Property::Label(&unrealised.spoken)]);
        self.realised_heading.set_label(&depot_rows::realised_heading(today.year()));
        let realised = depot_rows::realised_text(summary, currency, settings);
        self.realised.set_label(&realised.text);
        style::mark_development(&self.realised, realised.development);
        self.realised.update_property(&[gtk::accessible::Property::Label(&realised.spoken)]);
        set_optional(&self.left_out, depot_rows::left_out_text(summary));
        // Several depots: each heading names its old prices.
        self.prices_line.set_visible(one.is_some());
        let stale = depot_rows::stale_prices_text(summary, today);
        self.stale_icon.set_visible(stale.is_some());
        let prices = depot_rows::prices_text(summary);
        self.prices.set_label(&match &stale {
            Some(stale) => format!("{prices} · {stale}"),
            None => prices,
        });
        set_optional(&self.note, one.map_or_else(|| depot_rows::depots_note(pages), |page| page.note.clone()));
        self.add_button.set_visible(one.is_some());
        if let Some(page) = one {
            self.add_button.set_menu_model(Some(&depot_menu(page.menu, page.account_id)));
        }
        // What a menu doesn't offer is disabled; several menus share the
        // actions.
        let offered = |offers: fn(&HoldingsMenu) -> bool| pages.iter().any(|page| offers(&page.menu));
        let actions = &self.menu_actions;
        actions.add_purchase.set_enabled(offered(|menu| menu.add_purchase));
        actions.add_security.set_enabled(offered(|menu| menu.add_security));
        actions.update_prices.set_enabled(offered(|menu| menu.update_prices));
        actions.older_movements.set_enabled(offered(|menu| menu.older_movements));
    }

    /// Forgets everything shown (the database locked).
    pub(crate) fn clear(&self) {
        let state = &self.state;
        self.navigation.pop_to_tag("holdings");
        state.pages.replace(Vec::new());
        state.detail_of.set(None);
        state.movements.replace(Vec::new());
        self.positions.remove_all();
        self.movements.remove_all();
        self.detail.clear();
        for label in
            [&self.name, &self.value, &self.unrealised, &self.realised, &self.left_out, &self.prices, &self.note]
        {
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

    /// Puts the positions in the list, from its top if `to_top`; changes
    /// only the rows that differ unless `rebind` (every row shows anew).
    fn show_positions(&self, to_top: bool, rebind: bool) {
        let state = &self.state;
        let (sort, kind, closed_expanded) = (state.sort.get(), state.kind.get(), state.closed_expanded.get());
        let items = match state.pages.borrow().as_slice() {
            [page] => depot_rows::holdings_items(page.rows.clone(), sort, kind, closed_expanded),
            pages => depot_rows::holdings_items_by_depot(pages, sort, kind, closed_expanded),
        };
        fill(&self.positions, items, rebind);
        if to_top && self.positions.n_items() > 0 {
            self.positions_view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
        self.show_content();
    }

    /// Gives the closed positions' heading the keyboard focus again, which
    /// its button lost with the list item replaced when it was pressed.
    fn focus_closed_heading(&self) {
        let is_heading = |item: &HoldingsItem| matches!(item, HoldingsItem::ClosedHeading { .. });
        let heading = (0..self.positions.n_items()).find(|position| {
            let item = self.positions.item(*position).and_downcast::<glib::BoxedAnyObject>();
            item.is_some_and(|item| is_heading(&item.borrow()))
        });
        if let Some(heading) = heading {
            self.positions_view.scroll_to(heading, gtk::ListScrollFlags::FOCUS, None);
        }
    }

    /// Puts the movements (of the position chosen, if any) in the list,
    /// like [`Self::show_positions`].
    fn show_movements(&self, to_top: bool, rebind: bool) {
        let state = &self.state;
        let of = |row: &MovementRow, position: PositionRef| {
            row.entry.account_id == position.account && row.entry.security_id == position.security
        };
        // A position without entries any more: all of them again.
        let only =
            state.movements_of.get().filter(|position| state.movements.borrow().iter().any(|row| of(row, *position)));
        state.movements_of.set(only);
        let rows: Vec<MovementRow> = state
            .movements
            .borrow()
            .iter()
            .filter(|row| only.is_none_or(|position| of(row, position)))
            .cloned()
            .collect();
        let banner = only.and_then(|position| {
            let name = rows.first()?.security_name.clone();
            Some(depot_rows::only_security_text(&name, state.depot_name(position.account).as_deref()))
        });
        fill(&self.movements, depot_rows::movement_items(rows), rebind);
        self.movements_banner.set_title(banner.as_deref().unwrap_or_default());
        self.movements_banner.set_revealed(banner.is_some());
        if to_top && self.movements.n_items() > 0 {
            self.movements_view.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
        self.show_content();
    }

    fn show_movements_of(&self, position: Option<PositionRef>) {
        self.state.movements_of.set(position);
        self.mode.set_active_name(Some(MOVEMENTS));
        self.show_movements(true, false);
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
            self.empty.set_plain_description(&if self.state.pages.borrow().len() > 1 {
                gettext(
                    "Purchases, sales and transfers of these securities accounts show here. Their payments stay on the accounts that paid them.",
                )
            } else {
                gettext(
                    "Purchases, sales and transfers of this securities account show here. Their payments stay on the account that paid them.",
                )
            });
        } else {
            self.empty.set_title(&gettext("No Positions"));
            self.empty.set_plain_description(&gettext(
                "The securities this account holds show here, with their value and gain.",
            ));
        }
        self.content.set_visible_child_name("empty");
    }

    fn open_detail(&self, position: PositionRef) {
        self.state.detail_of.set(Some(position));
        if !self.fill_detail(position) {
            self.state.detail_of.set(None);
            return;
        }
        if self.navigation.visible_page().as_ref() != Some(&self.detail.page) {
            self.navigation.push(&self.detail.page);
        }
    }

    /// Shows the detail of `position`; `false` (and back to the list) if it
    /// has none any more.
    fn fill_detail(&self, position: PositionRef) -> bool {
        match (self.state.detail_source)(position.account, position.security) {
            Some(data) => {
                let depot = self.state.depot_name(position.account);
                self.state.updating.set(true);
                self.detail.fill(&data, depot.as_deref(), self.state.settings.get());
                self.state.updating.set(false);
                true
            }
            None => {
                self.navigation.pop_to_tag("holdings");
                false
            }
        }
    }
}

/// The "+" menu of the depot `account`, with what it can use.
fn depot_menu(menu: HoldingsMenu, account: u64) -> gio::Menu {
    let item = |label: String, action: &str| {
        let item = gio::MenuItem::new(Some(&label), None);
        item.set_action_and_target_value(Some(action), Some(&account.to_variant()));
        item
    };
    let model = gio::Menu::new();
    let section = gio::Menu::new();
    if menu.add_purchase {
        section.append_item(&item(gettext("Add _Purchase…"), "holdings.add-purchase"));
    }
    if menu.add_security {
        section.append_item(&item(gettext("Add _Security…"), "holdings.add-security"));
    }
    model.append_section(None, &section);
    let section = gio::Menu::new();
    if menu.update_prices {
        section.append_item(&item(gettext("_Update Prices…"), "holdings.update-prices"));
    }
    if menu.older_movements {
        section.append_item(&item(gettext("Get _Older Movements From Bank…"), "holdings.older-movements"));
    }
    if section.n_items() > 0 {
        model.append_section(None, &section);
    }
    model
}

impl State {
    /// The newest statement day of the depot `account`.
    fn statement_date(&self, account: u64) -> Option<Date> {
        self.pages.borrow().iter().find(|page| page.account_id == account).and_then(|page| page.statement_date)
    }

    /// The name of the depot `account` where several are shown, for what has
    /// to say which one it belongs to.
    fn depot_name(&self, account: u64) -> Option<String> {
        let pages = self.pages.borrow();
        if pages.len() < 2 {
            return None;
        }
        pages.iter().find(|page| page.account_id == account).map(|page| page.name.clone())
    }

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

/// A label of figures, its text set with [`breaking_between_parts`] or
/// [`show_figure`].
fn figure_label(xalign: f32, classes: &[&str]) -> gtk::Label {
    let justify = if xalign > 0.5 { gtk::Justification::Right } else { gtk::Justification::Left };
    let label = gtk::Label::builder().xalign(xalign).justify(justify).wrap(true).build();
    for class in classes {
        label.add_css_class(class);
    }
    label
}

/// `text` ("+123,45 € · +11,1 %") as a [`figure_label`] shows it: where
/// there is no room for one line, each of its parts gets its own; an amount
/// is never torn apart.
fn breaking_between_parts(text: &str) -> String {
    let parts: Vec<String> = text.split(" · ").map(|part| part.replace(' ', "\u{a0}")).collect();
    parts.join("\u{a0}· ")
}

/// Shows `text`, an amount or a gain, on `label` (a [`figure_label`]), with
/// the currency below the amount only if the least window, which leaves the
/// label `room`, has none for both: with large text.
fn show_figure(label: &gtk::Label, text: &str, room: i32) {
    let whole = breaking_between_parts(text);
    label.set_label(&whole);
    if label.measure(gtk::Orientation::Horizontal, -1).0 > room {
        label.set_label(&whole.replacen('\u{a0}', " ", 1));
    }
}

/// A line of widgets `spacing` apart which go below each other only where
/// not even their least widths fit beside each other: what is wider than
/// the window is cut off without a sign, with all rows of the list below.
fn wrapping_line(spacing: i32) -> adw::WrapBox {
    adw::WrapBox::builder().child_spacing(spacing).line_spacing(spacing).wrap_policy(adw::WrapPolicy::Minimum).build()
}

/// A button whose label goes on on further lines where there is no room for
/// it, in the middle of a word if need be: German ones are long.
fn wrapping_button() -> gtk::Button {
    let button = gtk::Button::with_label("");
    widgets::set_button_wraps(&button, true);
    if let Some(label) = button.child().and_downcast::<gtk::Label>() {
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    }
    button
}

/// Has `dropdown`, whose choices are texts, shorten the one it shows where
/// there is no room for it; its list shows them in full.
fn shorten_choice(dropdown: &gtk::DropDown) {
    dropdown.set_list_factory(dropdown.factory().as_ref());
    let build = |_: &gtk::ListItem| {
        let label = gtk::Label::builder().xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).build();
        (label.clone(), label.upcast())
    };
    dropdown.set_factory(Some(&widgets::list_item_factory(build, |label: &gtk::Label, item| {
        let choice = item.item().and_downcast::<gtk::StringObject>();
        label.set_label(&choice.map(|choice| choice.string()).unwrap_or_default());
    })));
}

/// `heading` and `figure` beside each other or, where there is no room for
/// that, below each other.
fn figure_line(heading: &gtk::Label, figure: &gtk::Label) -> adw::WrapBox {
    let line = adw::WrapBox::builder().child_spacing(6).build();
    line.append(heading);
    line.append(figure);
    line
}

/// Shows `text` on `label`, or hides it without one.
fn set_optional(label: &gtk::Label, text: Option<String>) {
    label.set_visible(text.is_some());
    label.set_label(text.as_deref().unwrap_or_default());
}

/// Scrolls `child`, which fits any window; only huge amounts in large text
/// in the least one don't. Then it can be scrolled sideways: the window
/// would cut the amounts off without a sign.
fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().vexpand(true).child(child).build()
}

// ---------------------------------------------------------------------------
// Positions
// ---------------------------------------------------------------------------

/// The widgets of one item of the positions list.
struct PositionWidgets {
    stack: RowStack,
    row: adw::ActionRow,
    value: gtk::Label,
    gain: gtk::Label,
    warning: gtk::Image,
    heading: gtk::Button,
    heading_label: gtk::Label,
    chevron: gtk::Image,
    depot: DepotHeadingWidgets,
}

/// A depot's heading among several: its name, the day of old prices, its
/// value and gain and its "+" menu. Plain widgets, not a row: a
/// `GtkListBoxRow` outside a list box gives its button no keyboard focus.
struct DepotHeadingWidgets {
    line: gtk::Box,
    title: gtk::Label,
    subtitle: gtk::Label,
    value: gtk::Label,
    gain: gtk::Label,
    add: gtk::MenuButton,
}

impl DepotHeadingWidgets {
    fn new() -> Self {
        let title = wrapping_label(&["heading"]);
        let subtitle = wrapping_label(&["caption", "dim-label"]);
        let names = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .build();
        names.append(&title);
        names.append(&subtitle);
        let value = figure_label(1.0, &["numeric"]);
        let gain = figure_label(1.0, &["caption", "numeric"]);
        let figures = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        figures.append(&value);
        figures.append(&gain);
        let add = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("Add"))
            .valign(gtk::Align::Center)
            .build();
        add.add_css_class("flat");
        add.update_property(&[gtk::accessible::Property::Label(&gettext("Add"))]);
        let line =
            gtk::Box::builder().spacing(12).margin_start(12).margin_end(6).margin_top(8).margin_bottom(8).build();
        line.append(&names);
        line.append(&in_whole_lines(&figures));
        line.append(&add);
        DepotHeadingWidgets { line, title, subtitle, value, gain, add }
    }

    /// Shows `heading`. Its "+" button has the keyboard focus for it, and
    /// says what the heading shows.
    fn bind(&self, heading: &DepotHeading, settings: Settings) {
        let texts = depot_rows::heading_texts(heading, settings);
        self.title.set_label(&texts.title);
        set_optional(&self.subtitle, texts.subtitle.clone());
        self.value.set_label(&texts.value);
        self.gain.set_label(&breaking_between_parts(&texts.gain));
        self.gain.set_visible(!texts.gain.is_empty());
        style::mark_development(&self.gain, texts.development);
        self.add.set_menu_model(Some(&depot_menu(heading.menu, heading.account_id)));
        self.add.update_property(&[gtk::accessible::Property::Description(&texts.accessible)]);
    }
}

fn position_factory(state: &Rc<State>) -> gtk::SignalListItemFactory {
    let weak = Rc::downgrade(state);
    let build = move |_: &gtk::ListItem| {
        let widgets = PositionWidgets::new(&weak);
        let child = widgets.stack.clone().upcast();
        (widgets, child)
    };
    let weak = Rc::downgrade(state);
    factory(build, move |widgets: &PositionWidgets, item| {
        let Some(state) = weak.upgrade() else { return };
        item.set_activatable(false);
        with_item(item, |bound: &HoldingsItem| {
            let activatable = position_request(bound).is_some();
            item.set_activatable(activatable);
            // The headings' buttons take the focus: a focusable list item
            // would keep Tab from its button.
            item.set_focusable(activatable);
            item.set_accessible_label(&widgets.bind(bound, &state));
        });
    })
}

impl PositionWidgets {
    fn new(state: &Weak<State>) -> Self {
        let row = plain_text::action_row("", "");
        leave_to_list_item(&row);
        let warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
        warning.add_css_class("warning");
        let value = figure_label(1.0, &["numeric"]);
        let gain = figure_label(1.0, &["caption", "numeric"]);
        let figures = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        figures.append(&value);
        figures.append(&gain);
        row.add_suffix(&warning);
        row.add_suffix(&in_whole_lines(&figures));
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));

        let heading_label = wrapping_label(&["heading"]);
        heading_label.set_hexpand(true);
        let chevron = gtk::Image::from_icon_name("pan-end-symbolic");
        let inner = gtk::Box::builder().spacing(8).margin_start(8).margin_end(8).margin_top(6).margin_bottom(6).build();
        inner.append(&heading_label);
        inner.append(&chevron);
        let heading = gtk::Button::builder().child(&inner).margin_top(12).build();
        heading.add_css_class("flat");
        heading.add_css_class("kontofux-month-header");
        let weak_state = Weak::clone(state);
        heading.connect_clicked(move |_| {
            if let Some(state) = weak_state.upgrade() {
                state.request(Request::ToggleClosed);
            }
        });

        let depot = DepotHeadingWidgets::new();
        let stack = RowStack::new(&[row.upcast_ref(), heading.upcast_ref(), depot.line.upcast_ref()]);
        stack.set_focus_target(&depot.line, &depot.add);
        PositionWidgets { stack, row, value, gain, warning, heading, heading_label, chevron, depot }
    }

    /// Shows `item`; returns what a screen reader reads when its list item
    /// has the focus (nothing for the headings, whose buttons have it).
    fn bind(&self, item: &HoldingsItem, state: &State) -> String {
        match item {
            HoldingsItem::Depot(heading) => {
                self.depot.bind(heading, state.settings.get());
                self.stack.show(&self.depot.line);
                String::new()
            }
            HoldingsItem::Position(row) => {
                // Closed positions follow those of all depots: they say whose.
                // Open ones say it to screen readers.
                let depot = state.depot_name(row.account_id);
                let statement_date = state.statement_date(row.account_id);
                let texts =
                    depot_rows::position_texts_among(row, statement_date, depot.as_deref(), state.settings.get());
                self.row.set_title(&texts.title);
                self.row.set_subtitle(&texts.subtitle);
                self.value.set_label(&texts.value);
                self.gain.set_label(&breaking_between_parts(&texts.gain));
                self.gain.set_visible(!texts.gain.is_empty());
                style::mark_development(&self.gain, texts.development);
                self.warning.set_visible(texts.warning.is_some());
                self.warning.set_tooltip_text(texts.warning.as_deref());
                self.stack.show(&self.row);
                texts.accessible
            }
            HoldingsItem::ClosedHeading { count, expanded } => {
                self.heading_label.set_label(&depot_rows::closed_heading_text(*count));
                self.chevron.set_icon_name(Some(if *expanded { "pan-down-symbolic" } else { "pan-end-symbolic" }));
                self.heading.update_state(&[gtk::accessible::State::Expanded(Some(*expanded))]);
                self.stack.show(&self.heading);
                String::new()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Movements
// ---------------------------------------------------------------------------

/// The widgets of one entry: the row and its suffixes. Whoever shows the
/// row makes activating it open the entry.
struct EntryWidgets {
    row: adw::ActionRow,
    amount: gtk::Label,
    status: gtk::Label,
    linked: gtk::Image,
}

impl EntryWidgets {
    fn new() -> Self {
        let row = plain_text::action_row("", "");
        // Under the amount, and wraps: beside it, it would widen the row
        // (and with it the whole list) past a narrow window's edge.
        let status = wrapping_label(&["caption"]);
        // Its words stay whole: the title has more lines to give.
        status.set_wrap_mode(gtk::pango::WrapMode::Word);
        status.set_xalign(1.0);
        status.set_justify(gtk::Justification::Right);
        status.add_css_class("dim-label");
        let linked = gtk::Image::from_icon_name("insert-link-symbolic");
        linked.set_tooltip_text(Some(&depot_rows::linked_text()));
        linked.set_accessible_role(gtk::AccessibleRole::Presentation);
        let amount = gtk::Label::builder().xalign(1.0).build();
        amount.add_css_class("numeric");
        let figures = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        figures.append(&amount);
        figures.append(&status);
        row.add_suffix(&linked);
        row.add_suffix(&figures);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        EntryWidgets { row, amount, status, linked }
    }

    fn show(&self, texts: &EntryTexts, settings: Settings) {
        self.row.set_title(&texts.title);
        self.row.set_subtitle(&texts.subtitle);
        let amount = texts.amount.map(|amount| depot_rows::money_text(amount, settings)).unwrap_or_default();
        self.amount.set_label(&amount);
        self.amount.set_visible(!amount.is_empty());
        style::mark_negative(&self.amount, texts.amount.is_some_and(|amount| amount.is_negative()));
        set_optional(&self.status, texts.status.clone());
        self.linked.set_visible(texts.linked);
        self.row.update_property(&[gtk::accessible::Property::Label(&texts.accessible)]);
    }
}

/// The widgets of one item of the movements list.
struct MovementWidgets {
    stack: RowStack,
    month: gtk::Label,
    entry: EntryWidgets,
}

fn movement_factory(state: &Rc<State>) -> gtk::SignalListItemFactory {
    let build = |_: &gtk::ListItem| {
        let month = gtk::Label::builder().xalign(0.0).margin_start(8).margin_top(16).margin_bottom(6).build();
        month.add_css_class("title-4");
        let entry = EntryWidgets::new();
        leave_to_list_item(&entry.row);
        let stack = RowStack::new(&[month.upcast_ref(), entry.row.upcast_ref()]);
        (MovementWidgets { stack: stack.clone(), month, entry }, stack.upcast())
    };
    let weak = Rc::downgrade(state);
    factory(build, move |widgets: &MovementWidgets, item| {
        let Some(state) = weak.upgrade() else { return };
        item.set_activatable(false);
        with_item(item, |bound: &MovementItem| {
            item.set_activatable(movement_request(bound).is_some());
            let label = match bound {
                MovementItem::Month(year, month) => {
                    let month = dates::format_month(*year, *month);
                    widgets.month.set_label(&month);
                    widgets.stack.show(&widgets.month);
                    month
                }
                MovementItem::Entry(row) => {
                    let settings = state.settings.get();
                    let depot = state.depot_name(row.entry.account_id);
                    let texts = depot_rows::entry_texts(row, true, depot.as_deref(), settings);
                    widgets.entry.show(&texts, settings);
                    widgets.stack.show(&widgets.entry.row);
                    texts.accessible
                }
            };
            item.set_accessible_label(&label);
        });
    })
}

// ---------------------------------------------------------------------------
// A position's detail
// ---------------------------------------------------------------------------

/// Opens an entry of the detail's list.
type EntryOpener = Rc<RefCell<Option<Box<dyn Fn(u64)>>>>;

/// Carries out an action of the mismatch banner.
type MismatchHandler = Rc<RefCell<Option<Box<dyn Fn(MismatchAction)>>>>;

/// The detail page, built once and filled for each position shown.
struct Detail {
    page: adw::NavigationPage,
    identifiers: gtk::Label,
    /// The security's type (Automatic: the guess from its name).
    kind: adw::ComboRow,
    value: gtk::Label,
    holding: gtk::Label,
    price_as_of: gtk::Label,
    gain: gtk::Label,
    cost: gtk::Label,
    cost_source: gtk::Label,
    chart_stack: gtk::Stack,
    axis: gtk::DrawingArea,
    plot: gtk::DrawingArea,
    pan: ChartPan,
    mismatch: gtk::Box,
    /// The mismatch banner's warning sign.
    mismatch_warning: gtk::Image,
    mismatch_label: gtk::Label,
    /// The mismatch banner's buttons, one per action.
    mismatch_buttons: adw::WrapBox,
    on_mismatch: MismatchHandler,
    duplicate: gtk::Box,
    duplicate_label: gtk::Label,
    duplicate_button: gtk::Button,
    /// The user's entry the duplicate hint is about.
    duplicate_entry: Cell<Option<u64>>,
    bank_unused: gtk::Label,
    realised: gtk::Label,
    realised_note: gtk::Label,
    dividends: gtk::Label,
    /// What else the bank says, with its heading.
    bank: gtk::Box,
    bank_rows: gtk::ListBox,
    entries: gtk::ListBox,
    entries_empty: gtk::Label,
    more: gtk::Button,
    open_entry: EntryOpener,
    /// "Edit Security" in the header bar.
    edit_security: gtk::Button,
}

/// A card with a caption heading over `children`.
fn card(title: &str, children: &[&gtk::Widget]) -> gtk::Frame {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_start(CARD_MARGIN)
        .margin_end(CARD_MARGIN)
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
        let kind = plain_text::combo_row(&gettext("Security Type"));
        let kind_list = widgets::boxed_list();
        kind_list.append(&kind);
        let value = figure_label(0.0, &["title-2", "numeric"]);
        let holding = wrapping_label(&["numeric"]);
        let price_as_of = wrapping_label(&["caption", "dim-label"]);
        let gain = figure_label(0.0, &["title-2", "numeric"]);
        let cost = wrapping_label(&["numeric"]);
        let cost_source = wrapping_label(&["caption", "dim-label"]);
        let value_card = card(&gettext("Value"), &[value.upcast_ref(), holding.upcast_ref(), price_as_of.upcast_ref()]);
        let gain_card = card(&gettext("Gain"), &[gain.upcast_ref(), cost.upcast_ref(), cost_source.upcast_ref()]);
        // Equally wide, also where they are below each other.
        let cards = wrapping_line(12);
        cards.set_justify(adw::JustifyMode::Fill);
        cards.set_justify_last_line(true);
        let width = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        for card in [&value_card, &gain_card] {
            width.add_widget(card);
            cards.append(card);
        }

        let axis = gtk::DrawingArea::builder().accessible_role(gtk::AccessibleRole::Presentation).build();
        let plot = gtk::DrawingArea::builder().accessible_role(gtk::AccessibleRole::Img).hexpand(true).build();
        plot.update_property(&[gtk::accessible::Property::Label(&gettext("Value chart"))]);
        let scrollbar = gtk::Scrollbar::new(gtk::Orientation::Horizontal, None::<&gtk::Adjustment>);
        // The axis beside the plot, the scrollbar below the plot.
        let chart = gtk::Grid::builder().height_request(140).build();
        axis.set_vexpand(true);
        plot.set_vexpand(true);
        chart.attach(&axis, 0, 0, 1, 1);
        chart.attach(&plot, 1, 0, 1, 1);
        chart.attach(&scrollbar, 1, 1, 1, 1);
        let pan = ChartPan::new(&plot, &axis, &scrollbar);
        let no_chart = wrapping_label(&["dim-label"]);
        no_chart
            .set_label(&gettext("The value’s development shows here once there are prices from at least two weeks."));
        no_chart.set_justify(gtk::Justification::Center);
        no_chart.set_xalign(0.5);
        let chart_stack = gtk::Stack::new();
        chart_stack.add_named(&chart, Some("chart"));
        chart_stack.add_named(&no_chart, Some("empty"));
        crate::chart::redraw_on_style_changes(&[&plot, &axis]);

        let mismatch_label = wrapping_label(&[]);
        mismatch_label.set_hexpand(true);
        let mismatch_warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
        mismatch_warning.add_css_class("warning");
        mismatch_warning.set_valign(gtk::Align::Start);
        mismatch_warning.set_accessible_role(gtk::AccessibleRole::Presentation);
        let mismatch = gtk::Box::builder().spacing(12).build();
        mismatch.add_css_class("card");
        let inner =
            gtk::Box::builder().spacing(12).margin_start(16).margin_end(16).margin_top(12).margin_bottom(12).build();
        // Below each other where they don't fit beside each other.
        let mismatch_buttons = adw::WrapBox::builder().child_spacing(8).line_spacing(8).build();
        let mismatch_text =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).hexpand(true).build();
        mismatch_text.append(&mismatch_label);
        mismatch_text.append(&mismatch_buttons);
        inner.append(&mismatch_warning);
        inner.append(&mismatch_text);
        mismatch.append(&inner);

        let duplicate_label = wrapping_label(&[]);
        duplicate_label.set_hexpand(true);
        let duplicate_icon = gtk::Image::from_icon_name("dialog-information-symbolic");
        duplicate_icon.set_valign(gtk::Align::Start);
        duplicate_icon.set_accessible_role(gtk::AccessibleRole::Presentation);
        let duplicate_button = wrapping_button();
        duplicate_button.set_use_underline(true);
        duplicate_button.set_label(&gettext("_Review Entry"));
        duplicate_button.set_halign(gtk::Align::Start);
        let duplicate_text =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).hexpand(true).build();
        duplicate_text.append(&duplicate_label);
        duplicate_text.append(&duplicate_button);
        let duplicate_inner =
            gtk::Box::builder().spacing(12).margin_start(16).margin_end(16).margin_top(12).margin_bottom(12).build();
        duplicate_inner.append(&duplicate_icon);
        duplicate_inner.append(&duplicate_text);
        let duplicate = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        duplicate.add_css_class("card");
        duplicate.append(&duplicate_inner);

        let bank_unused = wrapping_label(&["dim-label"]);
        let realised = wrapping_label(&["numeric"]);
        let realised_note = wrapping_label(&["caption", "dim-label"]);
        let dividends = wrapping_label(&["numeric"]);
        let tax_note = wrapping_label(&["caption", "dim-label"]);
        tax_note.set_label(&depot_rows::tax_note());

        let bank_heading = wrapping_label(&["heading"]);
        bank_heading.set_label(&gettext("From the Bank"));
        let bank_rows = widgets::boxed_list();
        bank_rows.update_property(&[gtk::accessible::Property::Label(&gettext("From the Bank"))]);
        let bank = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).build();
        bank.append(&bank_heading);
        bank.append(&bank_rows);

        let entries_heading = wrapping_label(&["heading"]);
        entries_heading.set_label(&gettext("Purchases and Sales"));
        entries_heading.set_hexpand(true);
        let add_menu = gio::Menu::new();
        for choice in ENTRY_CHOICES {
            add_menu.append(Some(&choice.add_label()), Some(&format!("holdings.add-entry::{}", choice.name())));
        }
        let add_entry = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .menu_model(&add_menu)
            .tooltip_text(gettext("Add Entry"))
            .valign(gtk::Align::Center)
            .build();
        add_entry.add_css_class("flat");
        add_entry.update_property(&[gtk::accessible::Property::Label(&gettext("Add Entry"))]);
        let entries_header = gtk::Box::builder().spacing(8).margin_top(12).build();
        entries_header.append(&entries_heading);
        entries_header.append(&add_entry);
        let entries = widgets::boxed_list();
        entries.update_property(&[gtk::accessible::Property::Label(&gettext("Purchases and Sales"))]);
        let entries_empty = wrapping_label(&["dim-label"]);
        entries_empty.set_label(&gettext(
            "No purchases or sales yet. Add them to have Kontofux compute the cost and gains of this position itself.",
        ));
        let more = wrapping_button();
        more.set_halign(gtk::Align::Center);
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
            kind_list.upcast_ref(),
            cards.upcast_ref(),
            card(&gettext("Value Development"), &[chart_stack.upcast_ref()]).upcast_ref(),
            mismatch.upcast_ref(),
            duplicate.upcast_ref(),
            bank_unused.upcast_ref(),
            realised.upcast_ref(),
            realised_note.upcast_ref(),
            dividends.upcast_ref(),
            tax_note.upcast_ref(),
            bank.upcast_ref(),
            entries_header.upcast_ref(),
            entries.upcast_ref(),
            entries_empty.upcast_ref(),
            more.upcast_ref(),
        ] {
            body.append(widget);
        }
        let clamp = adw::Clamp::builder().maximum_size(900).child(&body).build();
        let edit_security =
            gtk::Button::builder().icon_name("document-edit-symbolic").tooltip_text(gettext("Edit Security")).build();
        edit_security.update_property(&[gtk::accessible::Property::Label(&gettext("Edit Security"))]);
        let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
        header.add_css_class("flat");
        header.pack_end(&edit_security);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&scrolled(&clamp)));
        let page = adw::NavigationPage::with_tag(&toolbar, "", "position");

        Detail {
            page,
            identifiers,
            kind,
            value,
            holding,
            price_as_of,
            gain,
            cost,
            cost_source,
            chart_stack,
            axis,
            plot,
            pan,
            mismatch,
            mismatch_warning,
            mismatch_label,
            mismatch_buttons,
            on_mismatch: Rc::default(),
            duplicate,
            duplicate_label,
            duplicate_button,
            duplicate_entry: Cell::new(None),
            bank_unused,
            realised,
            realised_note,
            dividends,
            bank,
            bank_rows,
            entries,
            entries_empty,
            more,
            open_entry: Rc::default(),
            edit_security,
        }
    }

    fn connect_mismatch(&self, handler: Box<dyn Fn(MismatchAction)>) {
        self.on_mismatch.replace(Some(handler));
    }

    fn connect_entry(&self, handler: Box<dyn Fn(u64)>) {
        self.open_entry.replace(Some(handler));
    }

    /// Puts a button per action into the mismatch banner.
    fn show_mismatch_actions(&self, actions: &[MismatchAction]) {
        crate::widgets::release_focus_within(&self.mismatch_buttons);
        while let Some(button) = self.mismatch_buttons.first_child() {
            self.mismatch_buttons.remove(&button);
        }
        for action in actions {
            let button = wrapping_button();
            button.set_label(&action.label());
            let handler = Rc::downgrade(&self.on_mismatch);
            let action = *action;
            button.connect_clicked(move |_| {
                if let Some(handler) = handler.upgrade() {
                    if let Some(handle) = handler.borrow().as_ref() {
                        handle(action);
                    }
                }
            });
            self.mismatch_buttons.append(&button);
        }
        self.mismatch_buttons.set_visible(!actions.is_empty());
    }

    /// Shows `data`; `depot` names the position's depot where the tab shows
    /// several.
    fn fill(&self, data: &DetailData, depot: Option<&str>, settings: Settings) {
        let detail = &data.detail;
        self.page.set_title(&data.name);
        let identifiers = match depot {
            Some(depot) => format!("{depot} · {}", detail.identifiers),
            None => detail.identifiers.clone(),
        };
        self.identifiers.set_label(&identifiers);
        let kinds: Vec<&str> = data.kinds.iter().map(String::as_str).collect();
        self.kind.set_model(Some(&gtk::StringList::new(&kinds)));
        self.kind.set_selected(data.kind_selected);
        show_figure(&self.value, &detail.value, LEAST_CARD_ROOM);
        self.holding.set_label(&detail.holding);
        set_optional(&self.price_as_of, detail.price_as_of.clone());
        show_figure(&self.gain, &detail.gain, LEAST_CARD_ROOM);
        style::mark_development(&self.gain, detail.development);
        self.cost.set_label(&detail.cost);
        self.cost_source.set_label(&detail.cost_source);
        self.mismatch.set_visible(detail.mismatch.is_some());
        self.mismatch_warning.set_visible(detail.mismatch_warning);
        self.mismatch_label.set_label(detail.mismatch.as_deref().unwrap_or_default());
        self.show_mismatch_actions(if detail.mismatch.is_some() { &data.actions } else { &[] });
        self.duplicate.set_visible(data.duplicate.is_some());
        self.duplicate_label.set_label(data.duplicate.as_ref().map(|(text, _)| text.as_str()).unwrap_or_default());
        self.duplicate_entry.set(data.duplicate.as_ref().map(|(_, entry)| *entry));
        set_optional(&self.bank_unused, detail.bank_unused.clone());
        set_optional(&self.realised, detail.realised.clone());
        style::mark_development(&self.realised, detail.realised_development);
        set_optional(&self.realised_note, detail.realised_note.clone());
        set_optional(&self.dividends, detail.dividends.clone());
        self.show_bank_rows(&detail.bank);
        self.show_chart(data.history.clone(), settings);

        crate::widgets::release_focus_within(&self.entries);
        self.entries.remove_all();
        for row in data.entries.iter().take(depot_rows::DETAIL_ENTRIES) {
            // In a `GtkListBox`: the row itself is activated.
            let widgets = EntryWidgets::new();
            widgets.row.set_activatable(true);
            let (opener, entry) = (Rc::downgrade(&self.open_entry), row.entry.id);
            widgets.row.connect_activated(move |_| {
                if let Some(opener) = opener.upgrade() {
                    if let Some(open) = opener.borrow().as_ref() {
                        open(entry);
                    }
                }
            });
            widgets.show(&depot_rows::entry_texts(row, false, None, settings), settings);
            self.entries.append(&widgets.row);
        }
        self.entries.set_visible(!data.entries.is_empty());
        self.entries_empty.set_visible(data.entries.is_empty());
        let more = depot_rows::more_entries_text(data.entries.len());
        self.more.set_visible(more.is_some());
        self.more.set_label(more.as_deref().unwrap_or_default());
    }

    fn show_bank_rows(&self, rows: &[DetailTexts]) {
        widgets::release_focus_within(&self.bank_rows);
        self.bank_rows.remove_all();
        rows.iter().for_each(|texts| self.bank_rows.append(&detail_row(texts, &[])));
        self.bank.set_visible(!rows.is_empty());
    }

    fn show_chart(&self, history: Vec<BalancePoint>, settings: Settings) {
        let has = kontofux_app::chart::has_development(&history);
        self.chart_stack.set_visible_child_name(if has { "chart" } else { "empty" });
        crate::chart::draw_balance_chart(
            &self.axis,
            &self.plot,
            &self.pan,
            history,
            kontofux_core::BalancePeriod::Week,
            settings,
        );
        // The newest values.
        self.pan.follow_end();
    }

    fn clear(&self) {
        self.entries.remove_all();
        self.show_bank_rows(&[]);
        self.show_mismatch_actions(&[]);
        self.duplicate_entry.set(None);
        self.show_chart(Vec::new(), Settings::default());
        for label in
            [&self.identifiers, &self.value, &self.holding, &self.gain, &self.cost, &self.realised, &self.dividends]
        {
            label.set_label("");
        }
    }
}

#[cfg(test)]
mod tests {
    use gtk::gdk;
    use kontofux_core::depot::{EntryDraft, EntryKind, PaymentLink, SecurityDraft, SecurityEntry, Trade};
    use kontofux_core::{AccountType, Currency, Decimal, Money, Quantity, QuantityKind};

    use super::*;

    const DEPOT: u64 = 1;

    #[test]
    fn a_movement_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let widgets = EntryWidgets::new();
                let long = "A security whose name goes on and on ".repeat(5);
                let texts = EntryTexts {
                    title: long.clone(),
                    subtitle: long,
                    amount: Some(Money::from_minor(-12_345_678, Currency::EUR)),
                    // "Reversed by the bank" in German.
                    status: Some("Von der Bank storniert".into()),
                    linked: true,
                    accessible: String::new(),
                };
                widgets.show(&texts, Settings::default());
                let least = widgets.row.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= 360 - 2 * 16, "{scale}: {least}");
            }
        });
    }

    fn draft(security_id: u64, month: u32, kind: EntryKind) -> EntryDraft {
        let date = Date::new(2026, month, 1).unwrap();
        EntryDraft { security_id, date, settlement_date: None, kind, payment: PaymentLink::Open, note: None }
    }

    fn trade(units: i64) -> Trade {
        Trade {
            quantity: Quantity { kind: QuantityKind::Units, value: Decimal::from_integer(units).unwrap() },
            price: None,
            settlement: Some(Money::from_minor(10_000, Currency::EUR)),
            fees: None,
            taxes: None,
        }
    }

    /// A depot with an open position (bought in May) and a closed one
    /// (bought in April, sold in May).
    fn depot() -> Database {
        let mut database = Database::empty();
        let zero = Money::zero(Currency::EUR);
        assert_eq!(database.add_account("Investments", "Broker".into(), AccountType::Depot, zero), DEPOT);
        for (name, sold) in [("Held", false), ("Sold", true)] {
            let security = database
                .add_security(SecurityDraft {
                    isin: None,
                    wkn: None,
                    name: name.into(),
                    currency: None,
                    quantity_kind: QuantityKind::Units,
                    kind: None,
                })
                .unwrap();
            database.add_security_entry(DEPOT, draft(security, 4, EntryKind::Buy(trade(1)))).unwrap();
            if sold {
                database.add_security_entry(DEPOT, draft(security, 5, EntryKind::Sell(trade(1)))).unwrap();
            }
        }
        database
    }

    /// [`depot`] with 60 more purchases, 10 in each month from January to June
    /// of the year before.
    fn many_movements() -> Database {
        let mut database = depot();
        for month in 1..=6 {
            for day in 11..=20 {
                let mut bought = draft(1, month, EntryKind::Buy(trade(1)));
                bought.date = Date::new(2025, month, day).unwrap();
                database.add_security_entry(DEPOT, bought).unwrap();
            }
        }
        database
    }

    fn store_of<T: PartialEq + 'static>(items: Vec<T>) -> gio::ListStore {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        fill(&store, items, true);
        store
    }

    #[test]
    fn activating_a_position_opens_its_detail_and_the_closed_heading_is_no_activation() {
        let database = depot();
        let rows = depot_rows::position_rows(&database, DEPOT, 2026);
        let items = depot_rows::holdings_items(rows, PositionSort::Name, None, true);
        let expected: Vec<Option<Request>> = items
            .iter()
            .map(|item| match item {
                HoldingsItem::Position(row) => {
                    Some(Request::OpenDetail(PositionRef { account: DEPOT, security: row.security_id }))
                }
                HoldingsItem::Depot(_) | HoldingsItem::ClosedHeading { .. } => None,
            })
            .collect();
        assert_eq!(expected.iter().filter(|request| request.is_some()).count(), 2, "{items:?}");
        assert!(expected.contains(&None), "the heading: {items:?}");

        let store = store_of(items.clone());
        for (position, (item, request)) in items.iter().zip(&expected).enumerate() {
            assert_eq!(position_request(item), *request, "{item:?}");
            assert_eq!(request_at(&store, position as u32, position_request), *request, "at {position}");
        }
        assert_eq!(request_at(&store, items.len() as u32, position_request), None, "past the end");
        assert_eq!(request_at(&store, gtk::INVALID_LIST_POSITION, position_request), None);
        assert_eq!(request_at(&store, 0, movement_request), None, "an item of another list");
    }

    #[test]
    fn activating_a_movement_opens_its_entry_and_a_month_is_no_activation() {
        let database = depot();
        let rows = depot_rows::movement_rows(&database, DEPOT, None);
        let entries: Vec<u64> = rows.iter().map(|row| row.entry.id).collect();
        let items = depot_rows::movement_items(rows);
        let store = store_of(items.clone());
        let mut opened = Vec::new();
        for (position, item) in items.iter().enumerate() {
            let request = request_at(&store, position as u32, movement_request);
            assert_eq!(request, movement_request(item), "{item:?}");
            match (item, request) {
                (MovementItem::Entry(row), Some(Request::OpenEntry(entry))) => {
                    assert_eq!(entry, EntryRef { account: DEPOT, id: row.entry.id });
                    opened.push(entry.id);
                }
                (MovementItem::Month(..), None) => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(opened, entries, "every entry, in the list's order");
        assert_eq!(request_at(&store, items.len() as u32, movement_request), None);
    }

    /// What a view was asked to do.
    #[derive(Default)]
    struct Asked {
        actions: RefCell<Vec<HoldingsAction>>,
        /// The positions whose detail it looked up.
        details: RefCell<Vec<PositionRef>>,
    }

    /// A view of `database`'s depot with its closed positions shown, as the
    /// content of a window, which is never shown itself and to be
    /// destroyed.
    fn unshown_view(database: &Database) -> (Rc<HoldingsView>, adw::ApplicationWindow, Rc<Asked>) {
        let asked = Rc::new(Asked::default());
        let (details, actions) = (Rc::clone(&asked), Rc::clone(&asked));
        let source = move |account, security| {
            details.details.borrow_mut().push(PositionRef { account, security });
            None
        };
        let view =
            HoldingsView::new(Box::new(source), Box::new(move |action| actions.actions.borrow_mut().push(action)));
        let today = Date::new(2026, 6, 1).unwrap();
        view.update(database, &[DEPOT], "Investments", Settings::default(), today);
        view.state.request(Request::ToggleClosed);
        // A list view has rows only in a window.
        let window = adw::ApplicationWindow::builder().content(view.widget()).build();
        (view, window, asked)
    }

    /// A depot that has never held anything.
    fn without_entries() -> Database {
        let mut database = Database::empty();
        let zero = Money::zero(Currency::EUR);
        database.add_account("Investments", "Broker".into(), AccountType::Depot, zero);
        database
    }

    fn lay_out(view: &HoldingsView) {
        let widget = view.widget();
        widget.measure(gtk::Orientation::Horizontal, -1);
        widget.measure(gtk::Orientation::Vertical, 900);
        widget.allocate(900, 800, -1, None);
    }

    /// The list items of `list`, all of which have widgets, in order.
    fn items(list: &gtk::ListView) -> Vec<gtk::Widget> {
        let items: Vec<gtk::Widget> = std::iter::successors(list.first_child(), gtk::Widget::next_sibling).collect();
        assert_eq!(items.len(), list.model().unwrap().n_items() as usize);
        items
    }

    /// The position in `list` of the row with the keyboard focus.
    fn focused(list: &gtk::ListView) -> Option<usize> {
        let focus = list.root().and_then(|root| root.focus())?;
        items(list).iter().position(|item| focus == *item || focus.is_ancestor(item))
    }

    #[test]
    fn the_keyboard_focus_moves_through_every_row_in_both_directions() {
        crate::display_test::with_gtk(|| {
            let (view, window, _) = unshown_view(&depot());
            for (name, list, rows) in [(POSITIONS, &view.positions_view, 3), (MOVEMENTS, &view.movements_view, 5)] {
                view.mode.set_active_name(Some(name));
                lay_out(&view);
                assert_eq!(items(list).len(), rows, "{name}");
                let down: Vec<usize> = (0..rows).collect();
                let up: Vec<usize> = (0..rows).rev().collect();
                for (direction, order, leaves) in [
                    (gtk::DirectionType::TabForward, &down, true),
                    (gtk::DirectionType::TabBackward, &up, true),
                    // As in every `GtkListView`, the arrow keys stay in it.
                    (gtk::DirectionType::Down, &down, false),
                    (gtk::DirectionType::Up, &up, false),
                ] {
                    let case = format!("{name}, {direction:?}");
                    assert!(items(list)[order[0]].grab_focus(), "{case}");
                    let mut passed = vec![focused(list)];
                    while passed.len() < rows && list.child_focus(direction) {
                        passed.push(focused(list));
                    }
                    let order: Vec<Option<usize>> = order.iter().copied().map(Some).collect();
                    assert_eq!(passed, order, "{case}");
                    assert_eq!(!list.child_focus(direction), leaves, "{case}: past the last row");
                }
            }
            window.destroy();
        });
    }

    /// Runs what `widget` itself binds to `key`, as for that key pressed in
    /// it; whether it handled it.
    fn press(widget: &gtk::Widget, key: gdk::Key) -> bool {
        crate::display_test::shortcuts(widget)
            .into_iter()
            .filter(|shortcut| {
                let trigger = shortcut.trigger().and_downcast::<gtk::KeyvalTrigger>();
                trigger.is_some_and(|trigger| trigger.keyval() == key && trigger.modifiers().is_empty())
            })
            .any(|shortcut| {
                let action = shortcut.action().unwrap();
                action.activate(gtk::ShortcutActionFlags::empty(), widget, shortcut.arguments().as_ref())
            })
    }

    #[test]
    fn home_end_and_the_page_keys_give_a_row_the_focus() {
        crate::display_test::with_gtk(|| {
            let (view, window, _) = unshown_view(&depot());
            for (name, list, last) in [(POSITIONS, &view.positions_view, 2), (MOVEMENTS, &view.movements_view, 4)] {
                view.mode.set_active_name(Some(name));
                lay_out(&view);
                for (key, row) in
                    [(gdk::Key::End, last), (gdk::Key::Home, 0), (gdk::Key::Page_Down, last), (gdk::Key::Page_Up, 0)]
                {
                    assert!(press(list.upcast_ref(), key), "{name}: {key:?}");
                    lay_out(&view);
                    assert_eq!(focused(list), Some(row), "{name}: {key:?}");
                }
            }
            window.destroy();
        });
    }

    /// Enter and Space on a row open it, as a click does.
    #[test]
    fn enter_and_space_open_the_focused_row() {
        crate::display_test::with_gtk(|| {
            let (view, window, asked) = unshown_view(&depot());
            let model = |list: &gtk::ListView| list.model().unwrap();
            for (name, list) in [(POSITIONS, &view.positions_view), (MOVEMENTS, &view.movements_view)] {
                view.mode.set_active_name(Some(name));
                lay_out(&view);
                for (position, item) in (0..).zip(items(list)) {
                    let request = if name == POSITIONS {
                        request_at(&model(list), position, position_request)
                    } else {
                        request_at(&model(list), position, movement_request)
                    };
                    for key in [gdk::Key::Return, gdk::Key::space] {
                        assert!(item.grab_focus());
                        let focus = list.root().unwrap().focus().unwrap();
                        // The list's own keys come first, then the item's.
                        let _ = press(list.upcast_ref(), key) || press(&focus, key);
                        let details = asked.details.take().into_iter().map(Request::OpenDetail);
                        let entries = asked.actions.take().into_iter().filter_map(|action| match action {
                            HoldingsAction::OpenEntry { account, entry } => {
                                Some(Request::OpenEntry(EntryRef { account, id: entry }))
                            }
                            _ => None,
                        });
                        let opened: Vec<Request> = details.chain(entries).collect();
                        assert_eq!(opened, Vec::from_iter(request), "{name}: {key:?} at {position}");
                    }
                }
            }
            window.destroy();
        });
    }

    /// Changes the entry `id` of a depot.
    type ChangeEntry = fn(&mut Database, u64);

    /// An entry saved in its place (with a note), moved to another one (by
    /// its date) and deleted.
    const CHANGES: [ChangeEntry; 3] = [
        |database, id| redate(database, id, database.security_entry(id).unwrap().date),
        |database, id| redate(database, id, Date::new(2020, 1, 5).unwrap()),
        |database, id| database.remove_security_entry(id).unwrap(),
    ];

    fn redate(database: &mut Database, id: u64, date: Date) {
        let SecurityEntry { security_id, settlement_date, kind, payment, .. } =
            database.security_entry(id).unwrap().clone();
        let note = Some("Changed".into());
        let changed = EntryDraft { security_id, date, settlement_date, kind, payment, note };
        database.update_security_entry(id, changed).unwrap();
    }

    #[test]
    fn the_focus_returns_to_the_entry_or_if_it_is_gone_to_its_neighbour() {
        let database = many_movements();
        let list_of = |database: &Database| {
            store_of(depot_rows::movement_items(depot_rows::movement_rows(database, DEPOT, None)))
        };
        let before = list_of(&database);
        let opened: Vec<OpenedEntry> =
            (0..before.n_items()).filter_map(|position| OpenedEntry::at(&before, position, false)).collect();
        assert_eq!(opened.len(), 63, "every entry, no month");
        for (index, entry) in opened.iter().enumerate() {
            for (change, gone) in CHANGES.iter().zip([false, false, true]) {
                let mut database = database.clone();
                change(&mut database, entry.entry.id);
                let after = list_of(&database);
                let position = entry.focus_position(&after).unwrap();
                let neighbour = opened.get(index + 1).unwrap_or(&opened[opened.len() - 2]).entry;
                let expected = if gone { neighbour } else { entry.entry };
                assert_eq!(request_at(&after, position, movement_request), Some(Request::OpenEntry(expected)));
            }
        }
        assert_eq!(opened[0].focus_position(&list_of(&without_entries())), None);
    }

    #[test]
    fn an_entry_changed_or_deleted_returns_the_focus_to_the_list_which_scrolls_only_for_the_keyboard() {
        crate::display_test::with_gtk(|| {
            for (change, moves) in CHANGES.iter().zip([false, true, false]) {
                for by_pointer in [false, true] {
                    let mut database = many_movements();
                    let (view, window, asked) = unshown_view(&database);
                    let list = &view.movements_view;
                    view.mode.set_active_name(Some(MOVEMENTS));
                    lay_out(&view);
                    let position = 24;
                    list.scroll_to(position, gtk::ListScrollFlags::NONE, None);
                    lay_out(&view);
                    let opened = OpenedEntry::at(&view.movements, position, by_pointer).unwrap();
                    let scrolled = || list.vadjustment().unwrap().value();
                    let before = scrolled();
                    assert!(before > 0.0);

                    change(&mut database, opened.entry.id);
                    let today = Date::new(2026, 6, 1).unwrap();
                    view.update(&database, &[DEPOT], "Investments", Settings::default(), today);
                    lay_out(&view);
                    gtk::prelude::GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
                    view.return_focus(opened);
                    lay_out(&view);

                    assert!(view.movements_have_focus());
                    assert_eq!(scrolled() != before, moves && !by_pointer, "{before} → {}", scrolled());
                    assert!(press(&list.root().unwrap().focus().unwrap(), gdk::Key::Return));
                    let expected = opened.focus_position(&view.movements).unwrap();
                    let expected = request_at(&view.movements, expected, movement_request);
                    let entries = asked.actions.take().into_iter().filter_map(|action| match action {
                        HoldingsAction::OpenEntry { account, entry } => {
                            Some(Request::OpenEntry(EntryRef { account, id: entry }))
                        }
                        _ => None,
                    });
                    assert_eq!(entries.collect::<Vec<_>>(), Vec::from_iter(expected));
                    window.destroy();
                }
            }
        });
    }

    #[test]
    fn expanding_the_closed_positions_keeps_the_focus_on_their_heading() {
        crate::display_test::with_gtk(|| {
            let (view, window, _) = unshown_view(&depot());
            let list = &view.positions_view;
            lay_out(&view);
            for rows in [2, 3, 2] {
                assert!(items(list)[1].grab_focus());
                let heading = list.root().unwrap().focus().and_downcast::<gtk::Button>().unwrap();
                heading.emit_clicked();
                lay_out(&view);
                assert_eq!((items(list).len(), focused(list)), (rows, Some(1)));
            }
            window.destroy();
        });
    }

    // -----------------------------------------------------------------------
    // Several depots
    // -----------------------------------------------------------------------

    const SECOND: u64 = 2;

    fn security_named(database: &Database, name: &str) -> u64 {
        database.securities().iter().find(|security| security.name == name).unwrap().id
    }

    /// [`depot`] and a second depot holding the same security ("Held"),
    /// bought in March.
    fn two_depots() -> Database {
        let mut database = depot();
        let zero = Money::zero(Currency::EUR);
        assert_eq!(database.add_account("Investments", "Retirement".into(), AccountType::Depot, zero), SECOND);
        let held = security_named(&database, "Held");
        database.add_security_entry(SECOND, draft(held, 3, EntryKind::Buy(trade(2)))).unwrap();
        database
    }

    fn today() -> Date {
        Date::new(2026, 6, 1).unwrap()
    }

    fn items_of<T: Clone + 'static>(store: &gio::ListStore) -> Vec<T> {
        (0..store.n_items())
            .map(|position| store.item(position).and_downcast::<glib::BoxedAnyObject>().unwrap().borrow::<T>().clone())
            .collect()
    }

    #[test]
    fn one_depot_in_a_group_shows_exactly_its_own_page() {
        crate::display_test::with_gtk(|| {
            let mut database = depot();
            // The group holds a savings account too; its depots are taken as
            // the window takes them.
            database.add_account("Investments", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
            let group = database.group_of(DEPOT).unwrap().id;
            let (view, window, _) = unshown_view(&database);
            let filter = kontofux_app::accounts::AccountFilter::Group(group);
            let depots = depot_rows::ScopeContent::of_filter(&database, filter).depots;
            assert_eq!(depots, [DEPOT]);
            view.update(&database, &depots, "Investments", Settings::default(), Date::new(2026, 6, 1).unwrap());

            let rows = depot_rows::position_rows(&database, DEPOT, 2026);
            let expected = depot_rows::holdings_items(rows, PositionSort::Value, None, true);
            assert_eq!(items_of::<HoldingsItem>(&view.positions), expected);
            assert_eq!(view.name.label(), "Broker", "the depot's name, not the group's");
            assert!(view.add_button.get_visible(), "add");
            assert!(view.prices_line.get_visible(), "prices");
            let menu = view.add_button.menu_model().unwrap();
            let section = menu.item_link(0, gio::MENU_LINK_SECTION).unwrap();
            let target = section.item_attribute_value(0, gio::MENU_ATTRIBUTE_TARGET, None).unwrap();
            assert_eq!(target.get::<u64>(), Some(DEPOT), "its menu acts on it");
            window.destroy();
        });
    }

    #[test]
    fn several_depots_show_their_sums_and_each_its_positions_under_its_heading() {
        crate::display_test::with_gtk(|| {
            let database = two_depots();
            let (view, window, asked) = unshown_view(&database);
            view.update(&database, &[DEPOT, SECOND], "Investments", Settings::default(), today());

            let pages: Vec<DepotPage> =
                [DEPOT, SECOND].map(|id| depot_rows::depot_page(&database, id, today()).unwrap()).to_vec();
            let items: Vec<HoldingsItem> = items_of(&view.positions);
            // Other depots than before: the closed positions are collapsed again.
            assert_eq!(items, depot_rows::holdings_items_by_depot(&pages, PositionSort::Value, None, false));
            assert_eq!(view.name.label(), "Investments");
            assert!(!view.add_button.get_visible(), "each heading has its own");
            assert!(!view.prices_line.get_visible());

            // The same security in both depots: each row opens its own.
            let held = security_named(&database, "Held");
            let opened: Vec<Option<Request>> = items.iter().map(position_request).collect();
            for account in [DEPOT, SECOND] {
                let position = PositionRef { account, security: held };
                assert!(opened.contains(&Some(Request::OpenDetail(position))), "{opened:?}");
                view.state.request(Request::OpenDetail(position));
            }
            let looked_up = asked.details.take();
            assert_eq!(looked_up, [DEPOT, SECOND].map(|account| PositionRef { account, security: held }));

            // Each heading's "+" menu acts on its depot.
            view.navigation.activate_action("holdings.add-security", Some(&SECOND.to_variant())).unwrap();
            assert_eq!(asked.actions.take(), [HoldingsAction::AddSecurity { account: SECOND }]);

            // One list of all movements, each opening the entry of its depot.
            let movements: Vec<MovementItem> = items_of(&view.movements);
            let expected = depot_rows::movement_items(depot_rows::depots_movement_rows(&database, &[DEPOT, SECOND]));
            assert_eq!(movements, expected);
            let accounts: Vec<u64> = movements
                .iter()
                .filter_map(|item| match movement_request(item) {
                    Some(Request::OpenEntry(entry)) => Some(entry.account),
                    _ => None,
                })
                .collect();
            assert_eq!(accounts, [DEPOT, DEPOT, DEPOT, SECOND], "newest first, from both depots");

            // "Show all purchases and sales" of one position: of its depot only.
            view.show_movements_of(Some(PositionRef { account: SECOND, security: held }));
            let only: Vec<MovementItem> = items_of(&view.movements);
            assert!(
                matches!(only.as_slice(), [MovementItem::Month(..), MovementItem::Entry(row)] if row.entry.account_id == SECOND)
            );
            assert_eq!(view.movements_banner.title(), "Only “Held” in “Retirement”");
            window.destroy();
        });
    }

    #[test]
    fn a_refresh_without_changes_keeps_every_row_of_several_depots() {
        crate::display_test::with_gtk(|| {
            let database = two_depots();
            let (view, window, _) = unshown_view(&database);
            view.update(&database, &[DEPOT, SECOND], "Investments", Settings::default(), today());
            let changes = Rc::new(Cell::new(0));
            for store in [&view.positions, &view.movements] {
                let changes = Rc::clone(&changes);
                store.connect_items_changed(move |_, _, _, _| changes.set(changes.get() + 1));
            }

            view.update(&database, &[DEPOT, SECOND], "Investments", Settings::default(), today());
            assert_eq!(changes.get(), 0);

            // Renamed: every row that names it shows anew.
            let mut renamed = database.clone();
            renamed.account_mut(SECOND).unwrap().name = "Pension".into();
            view.update(&renamed, &[DEPOT, SECOND], "Investments", Settings::default(), today());
            assert_eq!(changes.get(), 2);
            window.destroy();
        });
    }

    #[test]
    fn the_keyboard_focus_reaches_every_row_and_heading_button_of_several_depots() {
        crate::display_test::with_gtk(|| {
            let database = two_depots();
            let (view, window, _) = unshown_view(&database);
            view.update(&database, &[DEPOT, SECOND], "Investments", Settings::default(), today());
            view.state.request(Request::ToggleClosed);
            let list = &view.positions_view;
            lay_out(&view);
            // Broker, Held; Retirement, Held; Closed Positions, Sold.
            let rows = items(list);
            assert_eq!(rows.len(), 6);
            // Each heading by its button, which says what the heading shows.
            let down: Vec<(Option<usize>, bool)> =
                [(0, true), (1, false), (2, true), (3, false), (4, true), (5, false)]
                    .map(|(row, button)| (Some(row), button))
                    .to_vec();
            let up: Vec<(Option<usize>, bool)> = down.iter().rev().copied().collect();
            let on_button =
                || gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| focus.is::<gtk::Button>());
            for (direction, expected) in [
                (gtk::DirectionType::TabForward, &down),
                (gtk::DirectionType::Down, &down),
                (gtk::DirectionType::TabBackward, &up),
                (gtk::DirectionType::Up, &up),
            ] {
                let first = expected[0].0.unwrap();
                assert!(rows[first].grab_focus(), "{direction:?}");
                let mut passed = vec![(focused(list), on_button())];
                while passed.len() < rows.len() && list.child_focus(direction) {
                    passed.push((focused(list), on_button()));
                }
                assert_eq!(passed, *expected, "{direction:?}");
            }
            window.destroy();
        });
    }

    #[test]
    fn a_depot_s_heading_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let heading = DepotHeadingWidgets::new();
                heading.title.set_label(&LONG_NAME.repeat(3));
                heading.subtitle.set_label("prices from 30 Sep");
                heading.value.set_label("1.234.567,89 €");
                heading.gain.set_label(&breaking_between_parts("+123.456,78 € · +11,1 %"));
                let least = heading.line.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= LEAST_ROOM, "{scale}: {least}");
            }
        });
    }

    const LONG_NAME: &str = "A security whose name goes on and on, Inhaber-Teilschuldverschreibungen, and on ";

    /// Runs `test` for every text size, in English and German, with the
    /// case's name and what translates a message of the source.
    fn for_each_size_and_language(test: impl Fn(&str, &dyn Fn(&str) -> String)) {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let _scaled = crate::display_test::text_scale(scale);
            test(&format!("English, {scale}"), &|text| text.to_string());
            test(&format!("German, {scale}"), &|text| {
                crate::display_test::german(text).unwrap_or_else(|| panic!("no translation: {text}")).to_string()
            });
        }
    }

    /// Fails if `widget`, whose labels `translate` translates first, needs
    /// more than `room`: a window cuts off what is wider without a sign.
    fn assert_fits(widget: &impl IsA<gtk::Widget>, room: i32, translate: &dyn Fn(&str) -> String, case: &str) {
        if translate("Holdings") != "Holdings" {
            crate::display_test::show_german(widget.as_ref());
        }
        let least = widget.measure(gtk::Orientation::Horizontal, -1).0;
        assert!(least <= room, "{case}: {least} of {room}");
    }

    /// A position with amounts up to a million and everything a detail can
    /// show, all at once.
    fn full_detail(t: &dyn Fn(&str) -> String) -> DetailData {
        let figure = |text: &str, figures: &[(&str, &str)]| {
            figures.iter().fold(t(text), |text, (name, figure)| text.replace(name, figure))
        };
        let detail = PositionDetail {
            identifiers: format!("ISIN IE00B0000007 · WKN A0DEMO · {}", t("Other Securities")),
            value: "1.234.567,89 €".into(),
            holding: "12.345.678,123456 × 119,501234 €".into(),
            price_as_of: Some(figure("Price as of {day}", &[("{day}", "30. September 2026")])),
            gain: "+123.456,78 € · +11,1 %".into(),
            development: kontofux_app::development::Development::Better,
            cost: figure(
                "Cost {cost} · average {average}",
                &[("{cost}", "1.111.111,11 €"), ("{average}", "107,009412 €")],
            ),
            cost_source: t("Cost basis from your bank’s average purchase price"),
            mismatch: Some(format!(
                "{} {}",
                figure(
                    "Your entries explain {entries} of the {bank} your bank reports. Older purchases, a transfer or a split may be missing.",
                    &[("{entries}", "12.345.678,123456"), ("{bank}", "1.234.567.890,123456")],
                ),
                figure("A {old}:{new} split would explain the difference.", &[("{old}", "1"), ("{new}", "100")]),
            )),
            mismatch_warning: true,
            bank_unused: Some(figure(
                "Your bank’s average purchase price: {price} (not used: your entries explain the whole position)",
                &[("{price}", "1.234.567,89 €")],
            )),
            realised: Some(format!(
                "{} · {}",
                figure(
                    "Realised {total} ({year}: {this_year})",
                    &[("{total}", "+123.456,78 €"), ("{year}", "2026"), ("{this_year}", "-123.456,78 €")],
                ),
                figure("Taxes withheld {amount}", &[("{amount}", "123.456,78 €")]),
            )),
            realised_development: kontofux_app::development::Development::Worse,
            realised_note: Some(t("Sales without known taxes count with what was paid out after taxes.")),
            dividends: Some(figure("Dividends received {amount}", &[("{amount}", "123.456,78 €")])),
            bank: kontofux_app::depot_bank_details::samples::everything(t),
        };
        let database = depot();
        let entry = depot_rows::movement_rows(&database, DEPOT, None).remove(0);
        let point = |day| BalancePoint {
            period_start: Date::new(2026, 6, day).unwrap(),
            balance: Money::from_minor(123_456_789, Currency::EUR),
            missing: 0,
        };
        DetailData {
            name: LONG_NAME.repeat(3),
            detail,
            entries: vec![entry; depot_rows::DETAIL_ENTRIES + 1],
            history: vec![point(1), point(8)],
            kinds: vec![figure("Automatic ({kind})", &[("{kind}", &t("ETC or ETN"))])],
            kind_selected: 0,
            actions: Vec::new(),
            duplicate: Some((
                figure(
                    "An entry of yours may describe the same movement as one from your bank on {day}. If so, delete yours: the bank’s stays.",
                    &[("{day}", "30. September 2026")],
                ),
                1,
            )),
        }
    }

    /// [`assert_fits`] for the page and what it can scroll.
    fn assert_detail_fits(detail: &Detail, translate: &dyn Fn(&str) -> String, case: &str) {
        assert_fits(&detail.page, LEAST_WINDOW, translate, case);
        let content = detail.page.child().and_downcast::<adw::ToolbarView>().unwrap().content();
        let body = content.and_downcast::<gtk::ScrolledWindow>().unwrap().child().unwrap();
        assert_fits(&body, LEAST_WINDOW, translate, &format!("{case}, scrolled"));
    }

    #[test]
    fn a_position_s_detail_fits_the_least_window_with_large_text() {
        use MismatchAction::{AddPurchase, AddSale, AddSplit, UseBankAverage};
        crate::display_test::with_gtk(|| {
            for_each_size_and_language(|case, t| {
                let detail = Detail::new();
                let mut data = full_detail(t);
                for actions in [
                    vec![],
                    vec![AddSale],
                    vec![AddPurchase],
                    vec![AddPurchase, AddSplit],
                    vec![AddPurchase, UseBankAverage],
                    vec![AddPurchase, AddSplit, UseBankAverage],
                ] {
                    let case = format!("{case}, {actions:?}");
                    data.actions = actions;
                    detail.fill(&data, None, Settings::default());
                    assert_detail_fits(&detail, t, &case);
                }
                // A position without any figures or entries.
                let nothing = PositionDetail {
                    value: depot_rows::UNKNOWN.into(),
                    holding: String::new(),
                    gain: depot_rows::UNKNOWN.into(),
                    cost: String::new(),
                    cost_source: t("The figures of this position can’t be computed."),
                    price_as_of: None,
                    mismatch: None,
                    bank_unused: None,
                    realised: None,
                    realised_note: None,
                    dividends: None,
                    bank: Vec::new(),
                    ..data.detail
                };
                data = DetailData { detail: nothing, entries: vec![], history: vec![], duplicate: None, ..data };
                detail.fill(&data, None, Settings::default());
                assert_detail_fits(&detail, t, &format!("{case}, without figures"));
            });
        });
    }

    #[test]
    fn only_a_real_difference_has_a_warning_sign_in_the_detail() {
        crate::display_test::with_gtk(|| {
            let detail = Detail::new();
            for warning in [true, false] {
                let mut data = full_detail(&|text| text.to_string());
                data.detail.mismatch_warning = warning;
                detail.fill(&data, None, Settings::default());
                assert!(detail.mismatch.get_visible(), "what is missing can be added either way");
                assert_eq!(detail.mismatch_warning.get_visible(), warning);
            }
        });
    }

    #[test]
    fn the_tab_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for_each_size_and_language(|case, t| {
                for database in [depot(), without_entries()] {
                    let (view, window, _) = unshown_view(&database);
                    view.name.set_label(&LONG_NAME.repeat(3));
                    show_figure(&view.value, "1.234.567,89 €", LEAST_ROOM);
                    view.unrealised.set_label(&breaking_between_parts("+123.456,78 € · +11,1 %"));
                    view.realised_heading.set_label(&t("Realised in {year}").replace("{year}", "2026"));
                    view.realised.set_label("+123.456,78 €");
                    let left_out = "Without {n} positions whose gain isn’t known.";
                    set_optional(&view.left_out, Some(t(left_out).replace("{n}", "12")));
                    let prices =
                        t("Prices as of {when} · from your bank").replace("{when}", "30. September 2026, 23:59");
                    let stale = t("The prices are {n} days old.").replace("{n}", "123");
                    view.prices.set_label(&format!("{prices} · {stale}"));
                    view.stale_icon.set_visible(true);
                    let note = "Your bank asks for a TAN each time for this account’s holdings, so Synchronize All Accounts leaves it out. Synchronize it on its own from its menu.";
                    set_optional(&view.note, Some(t(note)));
                    view.kind_filter.set_visible(true);
                    view.movements_banner.set_title(&t("Only “{name}”").replace("{name}", &LONG_NAME.repeat(3)));
                    view.movements_banner.set_revealed(true);
                    let tab = view.navigation.visible_page().unwrap().child().unwrap();
                    // Their rows: `a_position_s_row_fits…`, `a_movement_fits…`.
                    for list in [&view.positions_view, &view.movements_view] {
                        list.parent().unwrap().set_visible(false);
                    }
                    for kind in ["All Types", "Other Securities", "Certificates", "Warrants"] {
                        view.kind_filter.set_model(Some(&gtk::StringList::new(&[&t(kind)])));
                        for list in [POSITIONS, MOVEMENTS] {
                            view.mode.set_active_name(Some(list));
                            assert_fits(&tab, LEAST_WINDOW, t, &format!("{case}, {kind}, {list}"));
                        }
                    }
                    window.destroy();
                }
            });
        });
    }

    /// "Positions" and "Movements" are shortened only where they don't fit on
    /// a line of their own.
    #[test]
    fn the_toggle_of_the_lists_is_shortened_only_on_a_line_of_its_own() {
        crate::display_test::with_gtk(|| {
            for_each_size_and_language(|case, t| {
                let (view, window, _) = unshown_view(&depot());
                view.kind_filter.set_model(Some(&gtk::StringList::new(&[&t("Other Securities")])));
                view.kind_filter.set_visible(true);
                let toolbar = view.mode.parent().unwrap();
                if t("Holdings") != "Holdings" {
                    crate::display_test::show_german(&toolbar);
                }
                let natural = view.mode.measure(gtk::Orientation::Horizontal, -1).1;
                for room in [LEAST_ROOM, 400, 500, 900] {
                    let height = toolbar.measure(gtk::Orientation::Vertical, room).0;
                    toolbar.allocate(room + 2 * 16, height, -1, None);
                    let width = view.mode.compute_bounds(&toolbar).unwrap().width() as i32;
                    assert_eq!(width, natural.min(room), "{case}, with room for {room}");
                }
                window.destroy();
            });
        });
    }

    #[test]
    fn a_position_s_row_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for_each_size_and_language(|case, t| {
                let position = PositionWidgets::new(&Weak::new());
                position.row.set_title(&LONG_NAME.repeat(3));
                position.row.set_subtitle("12.345.678,123456 × 119,501234 €");
                position.warning.set_visible(true);
                position.value.set_label("1.234.567,89 €");
                position.gain.set_label(&breaking_between_parts("+123.456,78 € · +11,1 %"));
                position.heading_label.set_label(&t("Closed Positions ({n})").replace("{n}", "1234"));
                for widget in [position.row.upcast_ref(), position.heading.upcast_ref::<gtk::Widget>()] {
                    assert_fits(widget, LEAST_ROOM, t, &format!("{case}, row"));
                }
            });
        });
    }

    /// Fails if a text in `widget` is broken without need in a list or page of
    /// any width from the least window's on.
    fn assert_breaks_only_where_needed(widget: &impl IsA<gtk::Widget>, case: &str) {
        for room in [LEAST_ROOM, 420, 600, 900, 1600] {
            let needless = crate::display_test::needless_breaks(widget, room);
            assert!(needless.is_empty(), "{case}, {room}: {needless:#?}");
        }
    }

    #[test]
    fn a_row_wraps_only_where_it_has_no_room() {
        crate::display_test::with_gtk(|| {
            for_each_size_and_language(|case, t| {
                for (status, amount) in [
                    ("Not counted", None),
                    ("Reversed by the bank", None),
                    ("Not counted", Some(-1_234)),
                    ("Reversed by the bank", Some(-12_345_678)),
                ] {
                    let widgets = EntryWidgets::new();
                    let texts = EntryTexts {
                        title: "Demo World ETF".into(),
                        subtitle: "11.12.2026 · 12,5 × 119,50 €".into(),
                        amount: amount.map(|amount| Money::from_minor(amount, Currency::EUR)),
                        status: Some(
                            crate::display_test::german(status)
                                .filter(|_| case.starts_with("German"))
                                .unwrap_or(status)
                                .into(),
                        ),
                        linked: true,
                        accessible: String::new(),
                    };
                    widgets.show(&texts, Settings::default());
                    assert_breaks_only_where_needed(&widgets.row, &format!("{case}, {status}"));
                }
                for (value, gain) in
                    [("1.234,56 €", "+123,45 € · +11,1 %"), ("1.234.567,89 €", "+123.456,78 € · +11,1 %")]
                {
                    let position = PositionWidgets::new(&Weak::new());
                    position.row.set_title("Demo World ETF");
                    position.row.set_subtitle("12,5 × 119,501234 €");
                    position.value.set_label(value);
                    position.gain.set_label(&breaking_between_parts(gain));
                    position.heading_label.set_label(&t("Closed Positions ({n})").replace("{n}", "12"));
                    for widget in [position.row.upcast_ref(), position.heading.upcast_ref::<gtk::Widget>()] {
                        assert_breaks_only_where_needed(widget, &format!("{case}, {value}"));
                    }
                }
            });
        });
    }

    /// A long name beside a position's or a depot's figures gives way: they
    /// stay in their lines wherever the row has room for them.
    #[test]
    fn a_long_name_leaves_the_figures_their_lines() {
        crate::display_test::with_gtk(|| {
            for_each_size_and_language(|case, _| {
                let (value, gain) = ("12.345,67 €", breaking_between_parts("+123,45 € · +11,1 %"));
                let position = PositionWidgets::new(&Weak::new());
                position.row.set_title(&LONG_NAME.repeat(2));
                position.row.set_subtitle("12,5 × 119,501234 €");
                let depot = DepotHeadingWidgets::new();
                depot.title.set_label(&LONG_NAME.repeat(2));
                depot.subtitle.set_label("28 Nov");
                let rows = [
                    (&position.value, &position.gain, position.row.upcast_ref::<gtk::Widget>()),
                    (&depot.value, &depot.gain, depot.line.upcast_ref()),
                ];
                for (value_label, gain_label, row) in rows {
                    for gain in ["", gain.as_str()] {
                        value_label.set_label(value);
                        gain_label.set_label(gain);
                        gain_label.set_visible(!gain.is_empty());
                        let figures = value_label.parent().expect("in the figures");
                        if !crate::side_by_side::always_whole(&figures) {
                            assert!(!case.ends_with(" 1"), "{case}: the figures are kept whole at the usual size");
                            continue;
                        }
                        for room in [LEAST_ROOM, 420, 600, 900] {
                            let lines = crate::display_test::lines_of(row, value, room);
                            assert_eq!(lines, 1, "{case}, {gain:?}, {room}: the value");
                            if !gain.is_empty() {
                                assert_eq!(
                                    crate::display_test::lines_of(row, gain, room),
                                    1,
                                    "{case}, {room}: the gain"
                                );
                            }
                        }
                    }
                }
            });
        });
    }

    #[test]
    fn a_detail_wraps_only_where_it_has_no_room() {
        use MismatchAction::{AddPurchase, AddSplit, UseBankAverage};
        crate::display_test::with_gtk(|| {
            for_each_size_and_language(|case, t| {
                let detail = Detail::new();
                let mut data = full_detail(t);
                data.actions = vec![AddPurchase, AddSplit, UseBankAverage];
                detail.fill(&data, None, Settings::default());
                let content = detail.page.child().and_downcast::<adw::ToolbarView>().unwrap().content();
                let viewport = content.and_downcast::<gtk::ScrolledWindow>().unwrap().child().unwrap();
                let body = viewport.first_child().unwrap();
                if t("Holdings") != "Holdings" {
                    crate::display_test::show_german(&body);
                }
                assert_breaks_only_where_needed(&body, case);
            });
        });
    }

    #[test]
    fn a_gain_breaks_only_between_its_parts() {
        for (text, shown) in
            [("+1.234,56 € · +11,1 %", "+1.234,56\u{a0}€\u{a0}· +11,1\u{a0}%"), ("-12,00 €", "-12,00\u{a0}€"), ("", "")]
        {
            assert_eq!(breaking_between_parts(text), shown);
        }
    }
}
