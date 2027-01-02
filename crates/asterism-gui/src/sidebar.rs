//! Beside the games: what to show, and how many games that would be.

use crate::scorpion::Scorpion;
use crate::tag_icon::TagIcons;
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use asterism_core::config::Global;
use asterism_core::library::Overview;
use asterism_core::source::Store;
use asterism_core::tags;
use asterism_core::view::{self, Filter};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};

/// What clicking a row selects.
#[derive(Clone, PartialEq)]
enum Choice {
    Games,
    Programs,
    /// `None` is for games from no store.
    Store(Option<Store>),
    Tag(String),
}

/// What a row shows, apart from the count.
#[derive(Clone, PartialEq)]
struct Look {
    choice: Choice,
    icon: Option<String>,
    /// The same icon can look different then.
    system_icons: bool,
    /// The icon can come back, for example when its file does.
    missing: bool,
    /// The heading that is above it, for a tag in a category.
    category: Option<String>,
}

struct Row {
    look: Look,
    button: gtk::ToggleButton,
    count: gtk::Label,
}

pub struct Sidebar {
    pub widget: gtk::Box,
    pub scorpion: Rc<Scorpion>,
    kinds: gtk::Box,
    /// Hidden if there is nothing to choose.
    stores_title: gtk::Label,
    stores: gtk::Box,
    tags: gtk::Box,
    /// Shown as long as no game has a tag.
    hint: gtk::Label,
    rows: RefCell<Vec<Row>>,
}

impl Sidebar {
    pub fn new() -> Self {
        let list = || gtk::Box::new(gtk::Orientation::Vertical, 2);
        let (kinds, stores, tags) = (list(), list(), list());
        let stores_title = section_title("Stores");
        let manage = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Manage tags")
            .css_classes(["flat"])
            .action_name("app.preferences")
            .action_target(&"Tags".to_variant())
            .build();
        let heading = gtk::Box::builder().margin_top(12).margin_start(10).build();
        heading.append(&title("Tags"));
        heading.append(&manage);
        let hint = gtk::Label::builder()
            .label("Right-click a game to add tags.")
            .wrap(true)
            .xalign(0.0)
            .margin_start(10)
            .css_classes(["dim-label"])
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .build();
        content.append(&kinds);
        content.append(&stores_title);
        content.append(&stores);
        content.append(&heading);
        content.append(&hint);
        content.append(&tags);
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        let scorpion = Scorpion::new();
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&scrolled);
        widget.append(&scorpion.widget);
        Self {
            widget,
            scorpion,
            kinds,
            stores_title,
            stores,
            tags,
            hint,
            rows: RefCell::default(),
        }
    }

    /// Update everything. Rows are only replaced if there are different ones,
    /// which keeps the keyboard focus on the row that was just used.
    pub fn refresh(
        &self,
        owner: &Weak<Window>,
        games: &[Overview],
        chosen: &Filter,
        settings: &Global,
    ) {
        let mut wanted = vec![Choice::Games];
        if games.iter().any(|g| g.program) {
            wanted.push(Choice::Programs);
        }
        let stores = view::stores(games);
        self.stores_title.set_visible(!stores.is_empty());
        self.stores.set_visible(!stores.is_empty());
        wanted.extend(stores.into_iter().map(Choice::Store));
        let plain = |choice| Look {
            choice,
            icon: None,
            system_icons: settings.system_icons,
            missing: false,
            category: None,
        };
        let mut wanted: Vec<Look> = wanted.into_iter().map(plain).collect();
        let used: BTreeSet<String> = games.iter().flat_map(|g| g.tags.clone()).collect();
        self.hint.set_visible(used.is_empty());
        let icons = owner.upgrade().map(|w| TagIcons::new(&w, settings));
        for group in tags::groups(settings, used) {
            for tag in group.tags {
                let icon = tags::icon(settings, &tag);
                let problem = icons.as_ref().and_then(|icons| icons.problem(icon?));
                wanted.push(Look {
                    system_icons: settings.system_icons,
                    missing: problem.is_some(),
                    icon: icon.map(String::from),
                    category: group.category.clone(),
                    choice: Choice::Tag(tag),
                });
            }
        }

        let same = {
            let rows = self.rows.borrow();
            rows.iter().map(|row| &row.look).eq(&wanted)
        };
        if !same {
            for list in [&self.kinds, &self.stores, &self.tags] {
                while let Some(row) = list.first_child() {
                    list.remove(&row);
                }
            }
            // If some tags have an icon, the names of the others are moved in, too.
            let icons = icons.filter(|_| wanted.iter().any(|look| look.icon.is_some()));
            let rows = wanted
                .into_iter()
                .map(|look| row(owner, look, icons.as_ref()));
            let rows: Vec<Row> = rows.collect();
            let mut heading = None;
            for row in &rows {
                match row.look.choice {
                    Choice::Tag(_) => {
                        if let Some(category) = &row.look.category
                            && heading != Some(category)
                        {
                            self.tags.append(&category_title(category));
                            heading = Some(category);
                        }
                        self.tags.append(&row.button);
                    }
                    Choice::Store(_) => self.stores.append(&row.button),
                    Choice::Games | Choice::Programs => self.kinds.append(&row.button),
                }
            }
            self.rows.replace(rows);
        }

        for row in self.rows.borrow().iter() {
            let active = match &row.look.choice {
                Choice::Games => {
                    !chosen.programs && chosen.tags.is_empty() && chosen.store.is_none()
                }
                Choice::Programs => chosen.programs,
                Choice::Store(store) => chosen.store == Some(*store),
                Choice::Tag(tag) => chosen.tags.contains(tag),
            };
            row.button.set_active(active);
            // Count what clicking only this row would show.
            let mut alone = Filter {
                programs: chosen.programs,
                hidden: chosen.hidden.clone(),
                hidden_rivals: chosen.hidden_rivals.clone(),
                ..Filter::default()
            };
            match &row.look.choice {
                Choice::Games => alone.programs = false,
                Choice::Programs => alone.programs = true,
                Choice::Store(store) => alone.store = Some(*store),
                Choice::Tag(tag) => {
                    alone.tags.insert(tag.clone());
                    let hidden = chosen.hidden.contains(tag);
                    let hint = hidden.then_some("Hidden unless selected");
                    row.button.set_tooltip_text(hint);
                    if hidden {
                        row.button.add_css_class("dim-label");
                    } else {
                        row.button.remove_css_class("dim-label");
                    }
                }
            }
            let count = games.iter().filter(|game| alone.matches(game)).count();
            row.count.set_label(&count.to_string());
        }
    }
}

/// A heading above some of the rows.
fn section_title(text: &str) -> gtk::Label {
    let title = title(text);
    title.set_margin_top(12);
    title.set_margin_bottom(4);
    title.set_margin_start(10);
    title
}

/// A heading within the tags. Smaller than "Tags" and with a line next to it, so
/// that it doesn't look like the next section.
fn category_title(name: &str) -> gtk::Box {
    let label = gtk::Label::builder()
        .label(name)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["caption", "dim-label"])
        .build();
    let line = gtk::Separator::builder()
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    let title = gtk::Box::builder()
        .spacing(8)
        .margin_top(10)
        .margin_bottom(2)
        .margin_start(10)
        .margin_end(10)
        .build();
    title.append(&label);
    title.append(&line);
    title
}

fn title(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["heading", "dim-label", "asterism-side-title"])
        .build()
}

/// With `icons`, a tag without an icon gets an empty space for it.
fn row(owner: &Weak<Window>, look: Look, icons: Option<&TagIcons>) -> Row {
    let choice = look.choice.clone();
    let text = match &choice {
        Choice::Games => "All Games",
        Choice::Programs => "Programs",
        Choice::Store(Some(store)) => store.source().name(),
        Choice::Store(None) => "Other",
        Choice::Tag(tag) => tag,
    };
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let count = gtk::Label::builder()
        .css_classes(["dim-label", "numeric"])
        .build();
    let content = gtk::Box::builder().spacing(8).build();
    if let Some(icons) = icons
        && matches!(choice, Choice::Tag(_))
    {
        content.append(&icons.image(look.icon.as_deref()));
    }
    content.append(&label);
    content.append(&count);
    let button = gtk::ToggleButton::builder()
        .child(&content)
        .css_classes(["flat", "asterism-side"])
        .build();
    let (owner, clicked) = (owner.clone(), choice);
    // Not `toggled`: that also happens when `refresh` sets the state.
    button.connect_clicked(move |_| {
        if let Some(owner) = owner.upgrade() {
            owner.choose(|chosen, settings| match &clicked {
                Choice::Games | Choice::Programs => {
                    chosen.programs = clicked == Choice::Programs;
                    chosen.tags.clear();
                    chosen.store = None;
                }
                Choice::Store(store) => {
                    // Only one at a time; clicking it again shows all.
                    let again = chosen.store == Some(*store);
                    chosen.store = (!again).then_some(*store);
                }
                Choice::Tag(tag) => {
                    if !chosen.tags.remove(tag) {
                        chosen.tags.insert(tag.clone());
                        tags::leave_one(settings, &mut chosen.tags, Some(tag));
                    }
                }
            });
        }
    });
    Row {
        look,
        button,
        count,
    }
}

/// The games with the sidebar next to them; on top of them in a narrow window.
pub fn split(
    sidebar: &Sidebar,
    content: &adw::Bin,
    button: &gtk::ToggleButton,
) -> adw::OverlaySplitView {
    let split = adw::OverlaySplitView::builder()
        .sidebar(&sidebar.widget)
        .content(content)
        .min_sidebar_width(180.0)
        .max_sidebar_width(220.0)
        .sidebar_width_fraction(0.2)
        .show_sidebar(button.is_active())
        .css_classes(["asterism-split"])
        .build();
    split
        .bind_property("show-sidebar", button, "active")
        .flags(glib::BindingFlags::BIDIRECTIONAL)
        .build();
    split
}
