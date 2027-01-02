//! The library as a table with a choice of columns.

use crate::art::{self, Cache};
use crate::game_page::day;
use crate::tag_page::after_layout;
use crate::tiles::{Step, steps};
use crate::window::{Window, profile_label, runner_label};
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::library::Overview;
use asterism_core::view::Column;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;
use std::rc::Weak;
use std::time::SystemTime;

/// Marks the cell that carries the game's ID as its widget name.
const NAME_CELL: &str = "asterism-name";
/// What GTK calls the part of the table with the rows.
const ROWS: &str = "GtkColumnListView";

#[derive(Clone, PartialEq)]
pub struct Entry {
    pub game: Overview,
    pub running: bool,
    stoppable: bool,
    /// `None` while nothing is being selected.
    selected: Option<bool>,
    /// Tells whether the cover was replaced.
    cover_date: Option<SystemTime>,
}

impl Entry {
    pub fn new(game: Overview, running: bool, stoppable: bool, selected: Option<bool>) -> Self {
        let cover = game.cover.as_ref().and_then(|c| c.metadata().ok());
        Self {
            cover_date: cover.and_then(|m| m.modified().ok()),
            game,
            running,
            stoppable,
            selected,
        }
    }
}

pub struct Table {
    pub view: gtk::ColumnView,
    store: gio::ListStore,
    columns: Vec<(Column, gtk::ColumnViewColumn)>,
    /// In the header above the boxes of the rows, to select all of them.
    all: gtk::CheckButton,
    shown: RefCell<Vec<Entry>>,
    /// The place of a game that had the focus and isn't shown any more.
    lost: Cell<Option<u32>>,
    keyboard: Rc<Cell<bool>>,
}

impl Table {
    /// `keyboard` tells whether it was used last, and not the mouse.
    pub fn new(images: &Cache, keyboard: &Rc<Cell<bool>>) -> Self {
        let view = gtk::ColumnView::builder()
            .single_click_activate(true)
            .show_row_separators(true)
            .reorderable(false)
            .build();
        leave_with_tab(&view);
        // Right-clicking a header offers the columns, too.
        let menu = columns_menu();

        // First, so that it is in view however many columns there are.
        let play = gtk::ColumnViewColumn::builder()
            .factory(&play_factory())
            .build();
        view.append_column(&play);
        let name = gtk::ColumnViewColumn::builder()
            .title("Name")
            .factory(&name_factory(images))
            .sorter(&sorter(|a, b| compare_names(&a.game, &b.game)))
            .header_menu(&menu)
            .expand(true)
            .resizable(true)
            .build();
        view.append_column(&name);
        let mut columns = Vec::new();
        for column in Column::ALL {
            let widget = gtk::ColumnViewColumn::builder()
                .title(column_label(column))
                .factory(&text_factory(column))
                .sorter(&sorter(move |a, b| compare(column, &a.game, &b.game)))
                .header_menu(&menu)
                .resizable(true)
                .build();
            view.append_column(&widget);
            columns.push((column, widget));
        }

        // The table sorts by the clicked header. Without one, games keep the
        // order in which they are filled in.
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let sorted = gtk::SortListModel::new(Some(store.clone()), view.sorter());
        if let Some(sorter) = view.sorter() {
            let view = view.downgrade();
            sorter.connect_changed(move |_, _| {
                // GTK would keep showing the same games, wherever they are now.
                let view = view.clone();
                glib::idle_add_local_once(move || {
                    if let Some(top) = view.upgrade().and_then(|v| v.vadjustment()) {
                        top.set_value(0.0);
                    }
                });
            });
        }
        view.set_model(Some(&gtk::NoSelection::new(Some(sorted))));
        view.connect_activate(|view, position| {
            let item = view.model().and_then(|m| m.item(position));
            if let Some(entry) = item.and_downcast_ref::<glib::BoxedAnyObject>() {
                let id = entry.borrow::<Entry>().game.id.to_variant();
                let _ = view.activate_action("win.click", Some(&id));
            }
        });
        let all = gtk::CheckButton::builder()
            .halign(gtk::Align::Center)
            .hexpand(true)
            // Exactly above the boxes of the rows.
            .margin_end(5)
            .visible(false)
            .tooltip_text("Select all")
            .action_name("win.select-shown")
            .build();
        // The header would take each click for itself before the box gets it.
        let click = gtk::GestureClick::new();
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        click.connect_pressed(|click, _, _, _| {
            click.set_state(gtk::EventSequenceState::Claimed);
        });
        all.add_controller(click);
        if let Some(header) = first_header(&view) {
            header.append(&all);
        }
        Self {
            view,
            store,
            columns,
            all,
            shown: RefCell::default(),
            lost: Cell::default(),
            keyboard: keyboard.clone(),
        }
    }

    /// Show whether all, some or none of the rows are selected. False if there
    /// is no place for that. Whether it is checked comes from its action.
    pub fn show_selected(&self, selecting: bool, some: bool) -> bool {
        self.all.set_visible(selecting);
        self.all.set_inconsistent(some);
        self.all.parent().is_some()
    }

    pub fn show_columns(&self, shown: &[Column]) {
        for (column, widget) in &self.columns {
            widget.set_visible(shown.contains(column));
        }
    }

    /// Go back to the order in which the games are filled in.
    pub fn reset_sort(&self) {
        self.view
            .sort_by_column(None::<&gtk::ColumnViewColumn>, gtk::SortType::Ascending);
    }

    /// Make all rows again when they are filled in next.
    pub fn clear(&self) {
        self.shown.take();
        self.store.remove_all();
    }

    /// Show these games. The focus stays on the same one, or near it.
    pub fn fill(&self, entries: Vec<Entry>) {
        let old = self.shown.replace(entries.clone());
        if old == entries {
            return;
        }
        let focus = self.focused().map(|id| (self.place(&id), id));
        let instead = self.scrolled_away().filter(|_| !self.keyboard.get());
        if focus.is_some()
            && let Some(root) = self.view.root()
        {
            root.set_focus(None::<&gtk::Widget>);
        }
        self.change(&old, &entries);
        let Some((place, id)) = focus else { return };
        let now = self.place(&id);
        if let Some(instead) = instead {
            self.focus(&instead);
        } else if now == place {
            self.focus(&id);
        } else if now.is_some() && self.keyboard.get() {
            self.reveal(&id);
        } else {
            // With the mouse, following a game that has moved would scroll away from
            // what the user is looking at.
            self.lost.set(place);
        }
    }

    /// Only touches rows that changed or moved, like with the covers. GTK then
    /// keeps the others where they are.
    fn change(&self, old: &[Entry], new: &[Entry]) {
        let boxed = |entry: &Entry| glib::BoxedAnyObject::new(entry.clone());
        let places: HashMap<&str, usize> = new
            .iter()
            .enumerate()
            .map(|(i, entry)| (entry.game.id.as_str(), i))
            .collect();
        let place = |entry: &Entry| places.get(entry.game.id.as_str()).copied();
        let steps = steps(old.iter().map(place).collect(), new.len());
        // Such as in a search. One by one could take a second with thousands of
        // games, and there is no place to keep.
        if steps.len() > 10 {
            let all: Vec<_> = new.iter().map(boxed).collect();
            self.store.splice(0, old.len() as u32, &all);
            return;
        }
        for step in steps {
            match step {
                Step::Remove(at) => self.store.remove(at as u32),
                Step::Insert(i) => self.store.insert(i as u32, &boxed(&new[i])),
            }
        }
        for entry in old {
            if let Some(i) = place(entry).filter(|i| new[*i] != *entry) {
                self.store.splice(i as u32, 1, &[boxed(&new[i])]);
            }
        }
    }

    /// If the user has scrolled away from the row with the focus, the game in the
    /// middle. Giving the focus back to the old one would scroll back to it.
    fn scrolled_away(&self) -> Option<String> {
        let (top, bottom) = row_at(&self.view, self.place(&self.focused()?)?)?;
        let scroll = self.view.vadjustment()?;
        if bottom > scroll.value() && top < scroll.value() + scroll.page_size() {
            return None;
        }
        let (width, height) = (self.view.width(), self.view.height());
        self.game_at(Some((f64::from(width) / 2.0, f64::from(height) / 2.0)))
    }

    /// The game whose row has the focus.
    fn focused(&self) -> Option<String> {
        let focus = self.view.root()?.focus()?;
        if !focus.is_ancestor(&self.view) {
            return None;
        }
        self.game_at(None)
    }

    /// The row of a game, as the table is sorted now.
    pub fn place(&self, id: &str) -> Option<u32> {
        let rows = self.view.model()?;
        (0..rows.n_items()).find(|place| {
            let entry = rows.item(*place).and_downcast::<glib::BoxedAnyObject>();
            entry.is_some_and(|entry| entry.borrow::<Entry>().game.id == id)
        })
    }

    /// Give the focus to the game at this place, or to the last one. False if
    /// there is none, or if it is far out of view and the mouse is used.
    pub fn focus_near(&self, place: u32) -> bool {
        let rows = self.view.model();
        let last = rows.as_ref().and_then(|r| r.n_items().checked_sub(1));
        let entry = last.and_then(|last| rows?.item(place.min(last)));
        let Some(entry) = entry.and_downcast::<glib::BoxedAnyObject>() else {
            return false;
        };
        let id = entry.borrow::<Entry>().game.id.clone();
        self.focus(&id);
        self.reveal(&id);
        self.focused().is_some()
    }

    /// If the game with the focus has just disappeared, go to one near it. False
    /// if there is none.
    pub fn refocus(&self) -> bool {
        self.lost.take().is_none_or(|place| self.focus_near(place))
    }

    /// Scroll to a game and give it the focus, if the keyboard is used. Rows far
    /// out of view only exist after scrolling there.
    pub fn reveal(&self, id: &str) {
        let Some(place) = self.place(id).filter(|_| self.keyboard.get()) else {
            return;
        };
        let (view, id) = (self.view.clone(), id.to_string());
        let go = move || {
            scroll_to(&view, place);
            focus_row(&view, &id);
        };
        go();
        // GTK scrolls to what gets the focus, but a new row has no place yet. So
        // do it again, unless the user has gone on to something else by then.
        let root = self.view.root();
        let focus = move || root.as_ref().and_then(|root| root.focus());
        let was = focus();
        after_layout(&self.view, move || {
            if focus() == was {
                go();
            }
        });
    }

    /// Go to the first game.
    pub fn focus_first(&self) {
        let first = self.view.model().and_then(|rows| rows.item(0));
        let Some(first) = first.and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        if let Some(scroll) = self.view.vadjustment() {
            scroll.set_value(0.0);
        }
        let id = first.borrow::<Entry>().game.id.clone();
        self.focus(&id);
    }

    /// Give a game the focus if it has a row. Those far out of view have none.
    pub fn focus(&self, id: &str) {
        focus_row(&self.view, id);
    }

    /// The game at a position, or with the keyboard focus.
    pub fn game_at(&self, position: Option<(f64, f64)>) -> Option<String> {
        let mut widget = match position {
            Some((x, y)) => self.view.pick(x, y, gtk::PickFlags::DEFAULT)?,
            None => self.view.root()?.focus()?,
        };
        // Up to the row, stopping at the table, then down to the name.
        while widget != self.view {
            if let Some(cell) = find(&widget, &|w| w.has_css_class(NAME_CELL)) {
                return Some(cell.widget_name().into());
            }
            widget = widget.parent()?;
            if widget.type_().name() == ROWS {
                return None;
            }
        }
        None
    }
}

fn focus_row(view: &gtk::ColumnView, id: &str) {
    let is_it = |w: &gtk::Widget| w.has_css_class(NAME_CELL) && w.widget_name() == id;
    let mut widget = find(view.upcast_ref(), &is_it);
    // Up from the name to the row.
    while let Some(found) = widget {
        if found.is_focusable() {
            found.grab_focus();
            return;
        }
        widget = found.parent();
    }
}

/// Where a row starts and ends. They all have the same height, and GTK only knows
/// the place of those in view.
fn row_at(view: &gtk::ColumnView, place: u32) -> Option<(f64, f64)> {
    let count = view.model()?.n_items();
    let height = view.vadjustment()?.upper() / f64::from(count);
    let top = height * f64::from(place);
    (place < count).then_some((top, top + height))
}

/// Scroll just as far as needed to show a row.
fn scroll_to(view: &gtk::ColumnView, place: u32) {
    if let (Some((top, bottom)), Some(scroll)) = (row_at(view, place), view.vadjustment()) {
        scroll.clamp_page(top, bottom);
    }
}

/// Let Tab leave a list or table instead of stopping at everything in it, which
/// the arrow keys are for. Needs GTK 4.12, and changes nothing with an older one.
pub fn leave_with_tab(view: &impl IsA<gtk::Widget>) {
    const NAME: &str = "tab-behavior";
    let kind = view.find_property(NAME).map(|p| p.value_type());
    let choices = kind.and_then(glib::EnumClass::with_type);
    if let Some(item) = choices.and_then(|c| c.to_value_by_nick("item")) {
        view.set_property_from_value(NAME, &item);
    }
}

/// What the header of the first column consists of. GTK only offers a text for
/// it, so this looks inside, and finds nothing if GTK ever changes that.
fn first_header(view: &gtk::ColumnView) -> Option<gtk::Box> {
    let title = view.first_child()?.first_child()?;
    title.first_child()?.downcast().ok()
}

/// The first widget that matches, in this one and everything inside.
fn find(widget: &gtk::Widget, matches: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
    if matches(widget) {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(found) = find(&widget, matches) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// Entries that show or hide a column; the window has the actions.
pub fn columns_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    for column in Column::ALL {
        let action = format!("win.{}", action_name(column));
        menu.append(Some(column_label(column)), Some(&action));
    }
    menu
}

pub fn action_name(column: Column) -> String {
    format!("column-{}", column.key())
}

pub fn column_label(column: Column) -> &'static str {
    match column {
        Column::Runner => "Runs With",
        Column::Sandbox => "Sandbox",
        Column::PlayTime => "Play Time",
        Column::LastPlayed => "Last Played",
        Column::Added => "Added",
        Column::Tags => "Tags",
        Column::Location => "Location",
    }
}

fn text(column: Column, game: &Overview) -> String {
    let detail = game.detail.as_ref().ok();
    match column {
        Column::Runner => detail.map(|d| runner_label(d.0).to_string()),
        Column::Sandbox => detail.map(|d| profile_label(d.1).to_string()),
        Column::PlayTime => game.play.total(),
        Column::LastPlayed => Some(game.play.last_played)
            .filter(|time| *time > 0)
            .map(day),
        Column::Added => Some(game.play.added).filter(|time| *time > 0).map(day),
        Column::Tags => Some(game.tags.join(", ")),
        Column::Location => game.location.as_ref().map(|l| l.display().to_string()),
    }
    .unwrap_or_default()
}

fn compare_names(a: &Overview, b: &Overview) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}

fn compare(column: Column, a: &Overview, b: &Overview) -> Ordering {
    let order = match column {
        Column::PlayTime => a.play.seconds.cmp(&b.play.seconds),
        Column::LastPlayed => a.play.last_played.cmp(&b.play.last_played),
        Column::Added => a.play.added.cmp(&b.play.added),
        _ => text(column, a)
            .to_lowercase()
            .cmp(&text(column, b).to_lowercase()),
    };
    order.then_with(|| compare_names(a, b))
}

fn sorter(compare: impl Fn(&Entry, &Entry) -> Ordering + 'static) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| {
        let boxed = |o: &glib::Object| o.clone().downcast::<glib::BoxedAnyObject>();
        match (boxed(a), boxed(b)) {
            (Ok(a), Ok(b)) => compare(&a.borrow::<Entry>(), &b.borrow::<Entry>()).into(),
            _ => gtk::Ordering::Equal,
        }
    })
}

/// Makes the cells of one column. GTK reuses cells while scrolling: `setup`
/// creates one, and `bind` fills it for a game, possibly many times.
fn factory<W: IsA<gtk::Widget>>(
    setup: impl Fn() -> W + 'static,
    bind: impl Fn(&W, &Entry) + 'static,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&setup()));
        }
    });
    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let Some(widget) = item.child().and_downcast::<W>()
            && let Some(entry) = item.item().and_downcast::<glib::BoxedAnyObject>()
        {
            bind(&widget, &entry.borrow::<Entry>());
        }
    });
    factory
}

fn text_factory(column: Column) -> gtk::SignalListItemFactory {
    let setup = move || {
        let ellipsize = match column {
            Column::Location => gtk::pango::EllipsizeMode::Middle,
            _ => gtk::pango::EllipsizeMode::End,
        };
        gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(ellipsize)
            .width_chars(match column {
                Column::Location => 28,
                Column::Tags => 18,
                _ => 10,
            })
            .build()
    };
    factory(setup, move |label: &gtk::Label, entry| {
        let text = text(column, &entry.game);
        label.set_label(&text);
        // For when it doesn't fit.
        label.set_tooltip_text(Some(&text).filter(|t| !t.is_empty()).map(|t| t.as_str()));
    })
}

fn name_factory(images: &Cache) -> gtk::SignalListItemFactory {
    let images = images.clone();
    let setup = || {
        let label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .width_chars(20)
            .build();
        let content = gtk::Box::builder()
            .spacing(12)
            .css_classes([NAME_CELL])
            .build();
        content.append(&adw::Bin::new());
        content.append(&label);
        content
    };
    factory(setup, move |content: &gtk::Box, entry| {
        let game = &entry.game;
        content.set_widget_name(&game.id);
        if let Some(bin) = content.first_child().and_downcast::<adw::Bin>() {
            let frame = art::frame(32, 48);
            match &game.cover {
                Some(cover) => images.show_cover(&frame, cover),
                None => {
                    let icon = gtk::Image::from_icon_name("applications-games-symbolic");
                    icon.add_css_class("dim-label");
                    frame.add_overlay(&icon);
                }
            }
            bin.set_child(Some(&frame));
        }
        if let Some(label) = content.last_child().and_downcast::<gtk::Label>() {
            label.set_label(&game.name);
            let error = game.detail.as_ref().err();
            label.set_css_classes(if error.is_some() { &["error"] } else { &[] });
            label.set_tooltip_text(Some(error.unwrap_or(&game.name)));
        }
    })
}

/// The button to play, or whether the game is selected.
fn play_factory() -> gtk::SignalListItemFactory {
    let setup = || {
        let button = gtk::Button::builder()
            .valign(gtk::Align::Center)
            // With the keyboard, Tab would stop at each one on the way out of the
            // table. The menu and the game's page have this as well.
            .focusable(false)
            .css_classes(["flat", "circular"])
            .build();
        // A click goes to the row instead, which selects the game.
        let check = gtk::CheckButton::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .can_target(false)
            .can_focus(false)
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&button, Some("play"));
        stack.add_named(&check, Some("select"));
        stack
    };
    factory(setup, |stack: &gtk::Stack, entry| {
        let child = |name: &str| stack.child_by_name(name);
        let (Some(button), Some(check)) = (
            child("play").and_downcast::<gtk::Button>(),
            child("select").and_downcast::<gtk::CheckButton>(),
        ) else {
            return;
        };
        check.set_active(entry.selected == Some(true));
        check.set_visible(entry.game.detail.is_ok());
        stack.set_visible_child_name(match entry.selected {
            Some(_) => "select",
            None => "play",
        });
        let (icon, tooltip, action) = match entry.running {
            true => ("media-playback-stop-symbolic", "Stop", "app.stop"),
            false => ("media-playback-start-symbolic", "Play", "app.launch"),
        };
        button.set_icon_name(icon);
        button.set_tooltip_text(Some(tooltip));
        button.set_action_target_value(Some(&entry.game.id.to_variant()));
        // Such as while files are moved, which can't be stopped.
        button.set_action_name(Some(action));
        button.set_sensitive(!entry.running || entry.stoppable);
        button.set_visible(entry.game.detail.is_ok());
    })
}

/// Save which columns are shown, whenever one of their menu entries is used.
pub fn add_actions(owner: &Weak<Window>, window: &adw::ApplicationWindow, shown: &[Column]) {
    for column in Column::ALL {
        let on = shown.contains(&column);
        let action = gio::SimpleAction::new_stateful(&action_name(column), None, &on.to_variant());
        let owner = owner.clone();
        action.connect_activate(move |action, _| {
            let on = !action.state().and_then(|s| s.get()).unwrap_or(false);
            action.set_state(&on.to_variant());
            if let Some(owner) = owner.upgrade() {
                owner.set_column(column, on);
            }
        });
        window.add_action(&action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait::wait_for;
    use asterism_core::host::Host;
    use asterism_core::library::Library;

    #[test]
    #[ignore = "needs a display"]
    fn the_focus_stays_near_a_game_that_disappears() {
        adw::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let folder = host.config_dir.join("games");
        std::fs::create_dir_all(&folder).unwrap();
        // More than GTK makes rows for.
        for i in 100..600 {
            let text = format!("name='{i}'\nrunner='native'\nexe='/g'");
            std::fs::write(folder.join(format!("{i}.toml")), text).unwrap();
        }
        let games = Library::new(&host).overview().unwrap();
        let keyboard = Rc::new(Cell::new(true));
        let table = Table::new(&Cache::default(), &keyboard);
        let scroller = gtk::ScrolledWindow::builder().child(&table.view).build();
        let window = gtk::Window::builder()
            .child(&scroller)
            .default_width(600)
            .default_height(400)
            .build();
        window.present();
        // Show all games except these.
        let show = |without: &[&str]| {
            let games = games.iter().filter(|g| !without.contains(&g.id.as_str()));
            let entries = games.map(|g| Entry::new(g.clone(), false, false, None));
            table.fill(entries.collect());
        };
        let wait_focus = |id: &str| {
            wait_for(&table.view, Some(id.to_string()), || table.focused());
        };
        // Start at a game.
        let start = |id: &str| {
            keyboard.set(true);
            show(&[]);
            table.reveal(id);
            wait_focus(id);
        };
        // A game with the focus, the games that disappear, and who gets it then.
        for (id, gone, next) in [
            ("352", &["352"][..], "353"),
            ("352", &["352", "353"][..], "354"),
            ("599", &["599"][..], "598"),
            ("100", &["100"][..], "101"),
        ] {
            start(id);
            show(gone);
            assert!(table.refocus());
            wait_focus(next);
        }

        let first_row = || {
            let name = table.game_at(Some((60.0, 60.0)));
            name.and_then(|name| table.place(&name)).unwrap_or(0)
        };
        let to_top = |id: &str| {
            let mut entries = table.shown.borrow().clone();
            let place = entries.iter().position(|e| e.game.id == id).unwrap();
            entries[..=place].rotate_right(1);
            table.fill(entries);
            assert!(table.refocus());
        };
        // When a game moves to the top, the table follows it with the keyboard.
        start("352");
        assert!(first_row() > 200, "{}", first_row());
        to_top("352");
        wait_focus("352");
        assert_eq!(first_row(), 0);
        // With the mouse, it stays. One more row is above those in view then, and
        // they close the gap.
        start("352");
        keyboard.set(false);
        let first = first_row();
        to_top("352");
        wait_for(&table.view, (true, true), || {
            let stays = first_row().abs_diff(first) <= 2;
            (stays, table.focused().is_some())
        });
        // Also when all rows change, such as when all games are selected.
        start("352");
        let first = first_row();
        let mut entries = table.shown.borrow().clone();
        entries.iter_mut().for_each(|e| e.selected = Some(true));
        table.fill(entries);
        wait_for(&table.view, (first, Some("352".to_string())), || {
            (first_row(), table.focused())
        });
        // Also if the user has scrolled away from the game.
        start("101");
        keyboard.set(false);
        table.view.vadjustment().unwrap().set_value(10000.0);
        wait_for(&table.view, true, || first_row() > 100);
        let first = first_row();
        to_top("101");
        wait_for(&table.view, (first, true), || {
            (first_row(), table.focused().is_some())
        });

        table.fill(Vec::new());
        assert!(!table.refocus());
        // Nothing is lost any more.
        assert!(table.refocus());
    }
}
