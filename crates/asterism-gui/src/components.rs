//! Installing Windows components into a game's prefix. winetricks or
//! protontricks does the work, but none of its own windows are shown.

use crate::settings::Tabs;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::{Result, anyhow};
use asterism_core::library::Library;
use asterism_core::tricks::{self, Component, Kind};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};
use std::time::Duration;

/// Decides which tab a component is in; like a `Func<Component, bool>` in C#.
type Belongs = fn(&Component) -> bool;

struct Page {
    owner: Weak<Window>,
    id: String,
    all: Rc<Vec<Component>>,
    /// Every row, with the position of its component in `all`. A common
    /// component has two: one in "Common" and one in its own tab.
    rows: RefCell<Vec<(usize, adw::ActionRow, gtk::CheckButton)>>,
    /// The verbs that are ticked.
    chosen: RefCell<BTreeSet<String>>,
    installed: RefCell<BTreeSet<String>>,
    bar: gtk::Stack,
    summary: gtk::Label,
    install: gtk::Button,
    progress: gtk::ProgressBar,
    /// Whether it was installing at the last refresh.
    working: Cell<bool>,
    /// Set while `refresh` ticks boxes, which then isn't the user's choice.
    updating: Cell<bool>,
}

pub fn show(owner: &Rc<Window>, id: String) {
    show_with(owner, id, Vec::new());
}

/// With these already ticked.
pub fn show_with(owner: &Rc<Window>, id: String, verbs: Vec<String>) {
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        if let Err(e) = open(&owner, id, verbs).await {
            owner.show_error("Can't Show the Components", &format!("{e:#}"));
        }
    });
}

async fn open(owner: &Rc<Window>, id: String, verbs: Vec<String>) -> Result<()> {
    let host = owner.host().clone();
    let game = Library::new(&host).get(&id)?;
    let tabs = Tabs::new();
    tabs.header.set_title_widget(Some(&adw::WindowTitle::new(
        "Windows Components",
        &game.name,
    )));
    let page = tabs.page("Windows Components");

    // Asking winetricks takes a moment, so it is only done once.
    let known = owner.components().borrow().clone();
    let all = match known {
        Some(all) => {
            owner.show_page(&page);
            all
        }
        None => {
            let spinner = gtk::Spinner::builder()
                .spinning(true)
                .width_request(32)
                .height_request(32)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build();
            tabs.view.set_content(Some(&spinner));
            owner.show_page(&page);
            let listed = gio::spawn_blocking(move || tricks::components(&host)).await;
            let all = Rc::new(listed.map_err(|_| anyhow!("Asterism hit a bug"))??);
            owner.components().replace(Some(all.clone()));
            all
        }
    };
    // Most likely the game still needs what was deleted with its old prefix.
    let mut chosen = tricks::deleted(owner.host(), &game);
    chosen.extend(verbs);
    chosen.retain(|verb| all.iter().any(|c| c.verb == *verb));
    fill(owner, id, &tabs, all, chosen);
    Ok(())
}

fn fill(
    owner: &Rc<Window>,
    id: String,
    tabs: &Tabs,
    all: Rc<Vec<Component>>,
    chosen: BTreeSet<String>,
) {
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search components")
        .hexpand(true)
        .build();
    let clamp = adw::Clamp::builder()
        .maximum_size(520)
        .child(&search)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(6)
        .build();
    tabs.view.add_top_bar(&clamp);

    // The bar below shows either what is ticked or how far it is.
    let summary = gtk::Label::builder()
        .hexpand(true)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let install = gtk::Button::builder()
        .label("Install")
        .css_classes(["suggested-action"])
        .build();
    let choosing = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    choosing.append(&summary);
    choosing.append(&install);
    let progress = gtk::ProgressBar::builder()
        .hexpand(true)
        .valign(gtk::Align::Center)
        .show_text(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let stop = gtk::Button::builder()
        .label("Stop")
        .action_name("app.stop")
        .action_target(&id.to_variant())
        .build();
    let working = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    working.append(&progress);
    working.append(&stop);
    let bar = gtk::Stack::new();
    bar.add_named(&choosing, Some("choosing"));
    bar.add_named(&working, Some("working"));
    let bar_clamp = adw::Clamp::builder()
        .maximum_size(600)
        .child(&bar)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .build();
    tabs.view.add_bottom_bar(&bar_clamp);

    let this = Rc::new(Page {
        owner: Rc::downgrade(owner),
        id,
        all: all.clone(),
        rows: RefCell::default(),
        chosen: RefCell::new(chosen),
        installed: RefCell::default(),
        bar,
        summary,
        install,
        progress,
        working: Cell::new(false),
        updating: Cell::new(false),
    });

    let sections: [(&str, &str, Belongs); 4] = [
        ("Common", "user-bookmarks-symbolic", |c| c.is_common()),
        ("Libraries", "applications-system-symbolic", |c| {
            c.kind == Kind::Library
        }),
        ("Fonts", "font-x-generic-symbolic", |c| c.kind == Kind::Font),
        ("Settings", "preferences-system-symbolic", |c| {
            c.kind == Kind::Setting
        }),
    ];
    for (title, icon, belongs) in sections {
        let group = adw::PreferencesGroup::builder()
            .title(match title {
                "Common" => "Often Needed",
                "Settings" => "Windows Settings",
                _ => title,
            })
            .build();
        for (i, component) in all.iter().enumerate().filter(|(_, c)| belongs(c)) {
            let (row, check) = this.row(component);
            group.add(&row);
            this.rows.borrow_mut().push((i, row, check));
        }
        tabs.add(title, icon).add(&group);
    }
    // Nothing in "Common" may hide a match, so searching looks at libraries,
    // fonts and settings together.
    let results = adw::PreferencesGroup::builder().title("Results").build();
    for (i, component) in all.iter().enumerate() {
        let (row, check) = this.row(component);
        results.add(&row);
        this.rows.borrow_mut().push((i, row, check));
    }
    let nothing = adw::StatusPage::builder()
        .icon_name("system-search-symbolic")
        .title("Nothing Found")
        .build();
    let results_page = adw::PreferencesPage::new();
    results_page.add(&results);
    let found = gtk::Stack::new();
    found.add_named(&results_page, Some("results"));
    found.add_named(&nothing, Some("nothing"));
    let first_result = this.rows.borrow().len() - all.len();

    // A widget can only be in one place, so take the tabs out of the view first.
    tabs.view.set_content(gtk::Widget::NONE);
    let content = gtk::Stack::new();
    content.add_named(&tabs.stack, Some("tabs"));
    content.add_named(&found, Some("search"));
    tabs.view.set_content(Some(&content));

    search.connect_search_changed({
        let (this, content) = (this.clone(), content.clone());
        let switcher = tabs.switcher.clone();
        move |entry| {
            let text = entry.text().trim().to_lowercase();
            let mut any = false;
            for (i, row, _) in &this.rows.borrow()[first_result..] {
                let c = &this.all[*i];
                let matches =
                    c.verb.to_lowercase().contains(&text) || c.title.to_lowercase().contains(&text);
                row.set_visible(matches);
                any |= matches;
            }
            found.set_visible_child_name(if any { "results" } else { "nothing" });
            // Results come from all tabs.
            switcher.set_sensitive(text.is_empty());
            content.set_visible_child_name(if text.is_empty() { "tabs" } else { "search" });
        }
    });
    this.install.connect_clicked({
        let this = Rc::downgrade(&this);
        move |_| {
            if let Some(this) = this.upgrade() {
                this.start();
            }
        }
    });
    this.refresh();

    // Follow the installation, also one that was started before this page was
    // opened. Ends together with the page.
    let weak = Rc::downgrade(&this);
    glib::timeout_add_local(Duration::from_millis(400), move || match weak.upgrade() {
        Some(this) => {
            this.refresh();
            glib::ControlFlow::Continue
        }
        None => glib::ControlFlow::Break,
    });
}

impl Page {
    fn row(self: &Rc<Self>, component: &Component) -> (adw::ActionRow, gtk::CheckButton) {
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        let subtitle = match &component.origin {
            Some(origin) => format!("{} · {origin}", component.verb),
            None => component.verb.clone(),
        };
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(&component.title)
            .subtitle(subtitle)
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        check.connect_toggled({
            let (this, verb) = (Rc::downgrade(self), component.verb.clone());
            move |check| {
                let Some(this) = this.upgrade() else { return };
                if this.updating.get() {
                    return;
                }
                match check.is_active() {
                    true => this.chosen.borrow_mut().insert(verb.clone()),
                    false => this.chosen.borrow_mut().remove(&verb),
                };
                // The same component may have other rows.
                this.refresh();
            }
        });
        (row, check)
    }

    /// Bring everything in line with what is ticked, installed and running.
    fn refresh(&self) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if let Ok(game) = Library::new(owner.host()).get(&self.id) {
            self.installed
                .replace(tricks::installed(owner.host(), &game));
        }
        let busy = owner.is_busy(&self.id);
        let installed = self.installed.borrow().clone();
        // Settings can be changed again and again, so they are never "done".
        let done = |c: &Component| c.kind != Kind::Setting && installed.contains(&c.verb);
        // What has been installed is no longer chosen. The rest stays, so that
        // one can try again after a failure.
        let installing = owner.installing(&self.id);
        let ended = self.working.replace(installing.is_some()) && installing.is_none();
        for c in self.all.iter() {
            if done(c) || ended && installed.contains(&c.verb) {
                self.chosen.borrow_mut().remove(&c.verb);
            }
        }
        let chosen = self.chosen.borrow().clone();
        self.updating.set(true);
        for (i, row, check) in self.rows.borrow().iter() {
            let component = &self.all[*i];
            let done = done(component);
            row.set_sensitive(!busy && !done);
            check.set_active(done || chosen.contains(&component.verb));
        }
        self.updating.set(false);

        let titles: Vec<&str> = self
            .all
            .iter()
            .filter(|c| chosen.contains(&c.verb))
            .map(|c| c.title.as_str())
            .collect();
        self.install.set_sensitive(!busy && !titles.is_empty());
        self.summary.set_label(&match titles.len() {
            _ if busy => "Not possible while the game is running".into(),
            0 => "Choose what to install".into(),
            1 => titles[0].to_string(),
            n => format!("{n} selected"),
        });
        match installing {
            Some(verbs) => {
                let log = tricks::log_path(owner.host(), &self.id);
                let log = std::fs::read(log).unwrap_or_default();
                self.show_progress(&verbs, &String::from_utf8_lossy(&log));
                self.bar.set_visible_child_name("working");
            }
            None => self.bar.set_visible_child_name("choosing"),
        }
    }

    fn show_progress(&self, verbs: &[String], log: &str) {
        let done = tricks::started(log, verbs).saturating_sub(1);
        let title = self
            .all
            .iter()
            .find(|c| c.verb == verbs[done])
            .map_or(verbs[done].as_str(), |c| &c.title);
        let text = match verbs.len() {
            1 => format!("Installing {title}"),
            n => format!("Installing {title} ({} of {n})", done + 1),
        };
        self.progress.set_text(Some(&text));
        // How long a single one takes is unknown, so just show some movement.
        self.progress.pulse();
    }

    fn start(&self) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        // In the order of the list, which has settings last. That matters:
        // some components change the Windows version while they install.
        let chosen = self.chosen.borrow().clone();
        let verbs = self.all.iter().map(|c| &c.verb);
        let verbs: Vec<String> = verbs.filter(|v| chosen.contains(*v)).cloned().collect();
        owner.install_components(self.id.clone(), verbs);
        self.refresh();
    }
}

/// Tell why it failed, with the full output for those who want it.
pub fn show_failure(owner: &Rc<Window>, id: &str) {
    let path = tricks::log_path(owner.host(), id);
    let log = std::fs::read(&path).unwrap_or_default();
    let reason = tricks::failure(&String::from_utf8_lossy(&log))
        .unwrap_or_else(|| "The full output may tell why.".into());
    let dialog = adw::AlertDialog::new(Some("Couldn't Install Everything"), Some(&reason));
    dialog.add_responses(&[("close", "Close"), ("log", "Show Output")]);
    let window = owner.gtk_window().clone();
    dialog.connect_response(Some("log"), move |_, _| {
        let file = gio::File::for_path(&path);
        gtk::FileLauncher::new(Some(&file)).launch(Some(&window), gio::Cancellable::NONE, |_| {});
    });
    dialog.present(Some(owner.gtk_window()));
}
