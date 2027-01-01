//! The library as a table with a choice of columns.

use crate::art::{self, Cache};
use crate::game_page::day;
use crate::window::{Window, profile_label, runner_label};
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::library::Overview;
use asterism_core::view::Column;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Weak;
use std::time::SystemTime;

/// Marks the cell that carries the game's ID as its widget name.
const NAME_CELL: &str = "asterism-name";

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
}

impl Table {
    pub fn new(images: &Cache) -> Self {
        let view = gtk::ColumnView::builder()
            .single_click_activate(true)
            .show_row_separators(true)
            .reorderable(false)
            .build();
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

    /// Only touches rows that changed, which keeps the scroll position.
    pub fn fill(&self, entries: Vec<Entry>) {
        let old = self.shown.replace(entries.clone());
        let boxed = |entry: &Entry| glib::BoxedAnyObject::new(entry.clone());
        if old.len() == entries.len() {
            for (i, (old, new)) in old.iter().zip(&entries).enumerate() {
                if old != new {
                    self.store.splice(i as u32, 1, &[boxed(new)]);
                }
            }
        } else {
            let all: Vec<_> = entries.iter().map(boxed).collect();
            self.store.splice(0, old.len() as u32, &all);
        }
    }

    /// The game at a position, or with the keyboard focus.
    pub fn game_at(&self, position: Option<(f64, f64)>) -> Option<String> {
        let mut widget = match position {
            Some((x, y)) => self.view.pick(x, y, gtk::PickFlags::DEFAULT)?,
            None => self.view.root()?.focus()?,
        };
        // Up to the row, stopping at the table, then down to the name.
        while widget != self.view {
            if let Some(cell) = find_name(&widget) {
                return Some(cell.widget_name().into());
            }
            widget = widget.parent()?;
            if widget.type_().name() == "GtkColumnListView" {
                return None;
            }
        }
        None
    }
}

/// What the header of the first column consists of. GTK only offers a text for
/// it, so this looks inside, and finds nothing if GTK ever changes that.
fn first_header(view: &gtk::ColumnView) -> Option<gtk::Box> {
    let title = view.first_child()?.first_child()?;
    title.first_child()?.downcast().ok()
}

fn find_name(widget: &gtk::Widget) -> Option<gtk::Widget> {
    if widget.has_css_class(NAME_CELL) {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(found) = find_name(&widget) {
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
