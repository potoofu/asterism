//! The main window: the games as covers or as a list, and launching them.

use crate::art::{self, Cache};
use crate::game_page::GamePage;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::{Result, bail};
use asterism_core::config::Runner;
use asterism_core::host::Host;
use asterism_core::launch;
use asterism_core::library::{Library, Overview};
use asterism_core::sandbox::{Mode, Profile, SandboxLayer};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitStatus;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Many games return an error code even after a normal session. Only a quick
/// exit suggests that something blocked the game.
const QUICK_EXIT: Duration = Duration::from_secs(20);

/// Shared by all callbacks through `Rc`, much like a reference to an object in
/// C#. `RefCell` allows changing a field through such a shared reference.
/// Never hold a borrow while calling GTK: GTK may call right back into here.
pub struct Window {
    host: Host,
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    navigation: adw::NavigationView,
    /// The open details page, if any.
    page: RefCell<Option<Rc<GamePage>>>,
    stack: gtk::Stack,
    status: adw::StatusPage,
    grid: gtk::FlowBox,
    list: gtk::ListBox,
    search: gtk::SearchEntry,
    /// Pressed while the list is shown instead of covers.
    as_list: gtk::ToggleButton,
    images: Cache,
    games: RefCell<Vec<Overview>>,
    running: RefCell<BTreeSet<String>>,
    /// Set one of these to true to stop that game.
    stops: RefCell<BTreeMap<String, Arc<AtomicBool>>>,
}

/// How a finished game went.
struct Outcome {
    name: String,
    mode: Mode,
    status: ExitStatus,
    duration: Duration,
}

impl Window {
    pub fn new(app: &adw::Application, host: Host) -> Rc<Self> {
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search games")
            .width_chars(28)
            .build();
        let header = adw::HeaderBar::builder().title_widget(&search).build();
        let menu = gio::Menu::new();
        menu.append(Some("Add Game…"), Some("app.add-game"));
        menu.append(Some("Install from Setup File…"), Some("app.install-game"));
        menu.append(Some("Import from Steam…"), Some("app.import-steam"));
        let add = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add games")
            .menu_model(&menu)
            .build();
        header.pack_start(&add);
        let as_list = gtk::ToggleButton::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Show as a list")
            .active(Library::new(&host).global().is_ok_and(|g| g.list_view))
            .build();
        let preferences = gtk::Button::builder()
            .icon_name("preferences-system-symbolic")
            .tooltip_text("Preferences")
            .action_name("app.preferences")
            .action_target(&"General".to_variant())
            .build();
        header.pack_end(&preferences);
        header.pack_end(&as_list);

        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .valign(gtk::Align::Start)
            .max_children_per_line(12)
            .column_spacing(6)
            .row_spacing(12)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(12)
            .margin_end(12)
            .build();
        // Each tile names its game's action, which is run from here because
        // a FlowBoxChild can't do that itself.
        grid.connect_child_activated(|_, tile| {
            let _ = tile.activate_action("app.details", Some(&tile.widget_name().to_variant()));
        });

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .valign(gtk::Align::Start)
            .build();
        let clamp = adw::Clamp::builder()
            .maximum_size(720)
            .child(&list)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(12)
            .margin_end(12)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        let grid_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&grid)
            .build();
        let no_match = adw::StatusPage::builder()
            .icon_name("system-search-symbolic")
            .title("No Matching Games")
            .build();
        let status = adw::StatusPage::new();
        let stack = gtk::Stack::new();
        stack.add_named(&grid_scroller, Some("grid"));
        stack.add_named(&scroller, Some("list"));
        stack.add_named(&no_match, Some("no-match"));
        stack.add_named(&status, Some("status"));

        let toasts = adw::ToastOverlay::new();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&stack));
        // Typing anywhere on this page starts a search.
        search.set_key_capture_widget(Some(&view));
        let navigation = adw::NavigationView::new();
        navigation.add(&adw::NavigationPage::with_tag(&view, "Games", "games"));
        toasts.set_child(Some(&navigation));
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Asterism")
            .default_width(860)
            .default_height(680)
            .content(&toasts)
            .build();

        let this = Rc::new(Self {
            host,
            window,
            toasts,
            navigation,
            page: RefCell::default(),
            stack,
            status,
            grid,
            list,
            search,
            as_list,
            images: Cache::default(),
            games: RefCell::default(),
            running: RefCell::default(),
            stops: RefCell::default(),
        });
        this.reload();
        this.rebuild();

        let weak = Rc::downgrade(&this);
        this.search.connect_search_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.filter();
            }
        });
        let weak = Rc::downgrade(&this);
        this.as_list.connect_toggled(move |button| {
            if let Some(this) = weak.upgrade() {
                this.filter();
                if let Err(e) = Library::new(&this.host).set_list_view(button.is_active()) {
                    this.toast(&format!("Couldn't save this choice: {e:#}"));
                }
            }
        });
        // Pick up changes made in an editor or with the CLI. `Weak` keeps the
        // window and its own callback from holding each other alive forever.
        let weak = Rc::downgrade(&this);
        this.window.connect_is_active_notify(move |window| {
            if let Some(this) = weak.upgrade()
                && window.is_active()
            {
                this.changed();
            }
        });
        let weak = Rc::downgrade(&this);
        this.navigation.connect_popped(move |_, popped| {
            if let Some(this) = weak.upgrade() {
                // Preferences can be on top of the details page.
                let page = this.page.borrow().clone();
                if page.is_some_and(|page| page.widget() == popped) {
                    this.page.replace(None);
                }
            }
        });
        let weak = Rc::downgrade(&this);
        this.window.connect_close_request(move |window| {
            // The sandbox ends together with Asterism, so while a game runs,
            // hide the window instead of quitting.
            let busy = weak
                .upgrade()
                .is_some_and(|this| !this.running.borrow().is_empty());
            if busy {
                window.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        this
    }

    pub fn present(&self) {
        self.window.present();
    }

    /// Something on disk may be different: update whatever is showing.
    pub fn changed(&self) {
        if self.reload() {
            self.rebuild();
        }
        self.refresh_page();
    }

    fn refresh_page(&self) {
        let page = self.page.borrow().clone();
        if let Some(page) = page {
            let running = self.running.borrow().contains(page.id());
            let stoppable = self.stops.borrow().contains_key(page.id());
            if !page.refresh(running, stoppable) {
                // The file is gone or broken; the list says which.
                self.show_games();
            }
        }
    }

    /// Close all other pages.
    fn show_games(&self) {
        self.page.replace(None);
        self.navigation.pop_to_tag("games");
    }

    /// Open a page on top. If it is already open, it is replaced.
    pub fn show_page(&self, page: &adw::NavigationPage) {
        let open: Vec<adw::NavigationPage> = self
            .navigation
            .navigation_stack()
            .iter()
            .flatten()
            .collect();
        if let Some(position) = open.iter().position(|p| p.title() == page.title()) {
            let mut pages = open[..position].to_vec();
            pages.push(page.clone());
            self.navigation.replace(&pages);
            return;
        }
        self.navigation.push(page);
    }

    /// Leave the details page of a game that was removed.
    pub fn removed(&self, name: &str) {
        self.show_games();
        self.changed();
        self.toast(&format!("Removed {name}"));
    }

    pub fn show_details(self: &Rc<Self>, id: String) {
        self.show_games();
        match GamePage::new(self, self.host.clone(), id) {
            Ok(page) => {
                self.page.replace(Some(page.clone()));
                self.refresh_page();
                self.navigation.push(page.widget());
            }
            Err(e) => self.show_error("Can't Open the Game", &format!("{e:#}")),
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn toast(&self, text: &str) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        self.toasts.add_toast(toast);
    }

    pub fn gtk_window(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    /// Read the library again; true if anything changed.
    fn reload(&self) -> bool {
        match Library::new(&self.host).overview() {
            Ok(games) => {
                if games.is_empty() {
                    self.status
                        .set_icon_name(Some("applications-games-symbolic"));
                    self.status.set_title("No Games Yet");
                    self.status.set_description(None);
                    self.status.set_child(Some(&first_steps()));
                }
                let changed = *self.games.borrow() != games;
                self.games.replace(games);
                self.filter();
                changed
            }
            Err(e) => {
                self.status.set_icon_name(Some("dialog-error-symbolic"));
                self.status.set_title("Can't Read the Library");
                let text = glib::markup_escape_text(&format!("{e:#}"));
                self.status.set_description(Some(&text));
                self.status.set_child(gtk::Widget::NONE);
                self.stack.set_visible_child_name("status");
                false
            }
        }
    }

    /// Fill the covers and the list again.
    fn rebuild(&self) {
        let games = self.games.borrow().clone();
        while let Some(tile) = self.grid.child_at_index(0) {
            self.grid.remove(&tile);
        }
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        for game in &games {
            let running = self.running.borrow().contains(&game.id);
            self.grid.append(&tile(game, running, &self.images));
            self.list.append(&row(game, running, &self.images));
        }
        self.filter();
        self.refresh_page();
    }

    /// Show the games that match the search, in the chosen view.
    fn filter(&self) {
        let query = self.search.text().to_lowercase();
        let games = self.games.borrow().clone();
        let mut matches = 0;
        for (i, game) in games.iter().enumerate() {
            let matching = game.name.to_lowercase().contains(&query);
            matches += usize::from(matching);
            if let Some(tile) = self.grid.child_at_index(i as i32) {
                tile.set_visible(matching);
            }
            if let Some(row) = self.list.row_at_index(i as i32) {
                row.set_visible(matching);
            }
        }
        let page = match (games.is_empty(), matches, self.as_list.is_active()) {
            (true, ..) => "status",
            (_, 0, _) => "no-match",
            (_, _, true) => "list",
            (_, _, false) => "grid",
        };
        self.stack.set_visible_child_name(page);
    }

    pub fn images(&self) -> &Cache {
        &self.images
    }

    pub fn artwork_changed(&self) {
        self.reload();
        self.rebuild();
    }

    /// Start a game without blocking the window.
    pub fn launch(self: &Rc<Self>, id: String, one_off: SandboxLayer) {
        if self.running.borrow().contains(&id) {
            return;
        }
        let (host, game) = (self.host.clone(), id.clone());
        let stop = Arc::new(AtomicBool::new(false));
        self.stops.borrow_mut().insert(id.clone(), stop.clone());
        let done = self.work(&id, {
            let stop = stop.clone();
            move || play(&host, &game, &one_off, &stop)
        });
        let this = self.clone();
        // Like an async method in C#: everything after `.await` is back on the
        // UI thread, once the game has ended.
        glib::spawn_future_local(async move {
            let result = done.await;
            this.stops.borrow_mut().remove(&id);
            match result {
                // Being stopped is not a crash.
                Ok(_) if stop.load(Ordering::Relaxed) => {}
                Ok(outcome) => this.finished(id, outcome),
                Err(e) => this.show_error("Couldn't Start the Game", &format!("{e:#}")),
            }
            // Hidden earlier, nothing left to wait for: now really quit.
            if !this.window.is_visible() && this.running.borrow().is_empty() {
                this.window.close();
            }
        });
    }

    /// Ask, then end everything the game started. Play turns into Stop under
    /// the mouse, so without asking a double click would end the game at once.
    pub fn stop(&self, id: &str) {
        let Some(stop) = self.stops.borrow().get(id).cloned() else {
            return;
        };
        let dialog = adw::AlertDialog::new(
            Some("Stop This Game?"),
            Some("It is ended immediately. Anything not saved is lost."),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("stop", "Stop")]);
        dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
        dialog.connect_response(Some("stop"), move |_, _| {
            stop.store(true, Ordering::Relaxed);
        });
        dialog.present(Some(self.gtk_window()));
    }

    /// Do something for a game on a worker thread. Until it is done the game
    /// counts as running, which also keeps Asterism from quitting.
    pub fn work<T: Send + 'static, F: FnOnce() -> Result<T> + Send + 'static>(
        self: &Rc<Self>,
        id: &str,
        job: F,
    ) -> impl Future<Output = Result<T>> + use<T, F> {
        self.running.borrow_mut().insert(id.to_string());
        self.rebuild();
        let (this, id) = (self.clone(), id.to_string());
        let handle = gio::spawn_blocking(job);
        async move {
            let result = handle.await;
            this.running.borrow_mut().remove(&id);
            this.rebuild();
            result.unwrap_or_else(|_| bail!("Asterism hit a bug"))
        }
    }

    fn finished(self: &Rc<Self>, id: String, outcome: Outcome) {
        if outcome.status.success() {
            return;
        }
        let Outcome {
            name,
            mode,
            status,
            duration,
        } = outcome;
        if mode == Mode::Off || duration > QUICK_EXIT {
            self.toast(&format!("{name} ended with an error ({status})"));
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(&format!("{name} Closed Right Away")),
            Some(&format!(
                "It ended with an error ({status}). The sandbox may be blocking something it \
                 needs. You can try once with fewer restrictions; this isn't saved."
            )),
        );
        dialog.add_response("close", "Close");
        dialog.set_close_response("close");
        if mode == Mode::Strict {
            dialog.add_response("relaxed", "Try Relaxed");
        }
        dialog.add_response("off", "Try Without Sandbox");
        dialog.set_response_appearance("off", adw::ResponseAppearance::Destructive);
        let this = self.clone();
        dialog.connect_response(None, move |_, response| {
            let mode = match response {
                "relaxed" => Mode::Relaxed,
                "off" => Mode::Off,
                _ => return,
            };
            let one_off = SandboxLayer {
                mode: Some(mode),
                ..Default::default()
            };
            this.launch(id.clone(), one_off);
        });
        self.window.present();
        dialog.present(Some(&self.window));
    }

    pub fn show_error(&self, heading: &str, body: &str) {
        let dialog = adw::AlertDialog::new(Some(heading), Some(body));
        dialog.add_response("close", "Close");
        self.window.present();
        dialog.present(Some(&self.window));
    }
}

/// Buttons for an empty library.
fn first_steps() -> gtk::Box {
    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .halign(gtk::Align::Center)
        .build();
    let actions = [
        ("Add Game…", "app.add-game", "suggested-action"),
        ("Install from Setup File…", "app.install-game", "flat"),
        ("Import from Steam…", "app.import-steam", "flat"),
    ];
    for (label, action, style) in actions {
        let button = gtk::Button::builder()
            .label(label)
            .action_name(action)
            .css_classes(["pill", style])
            .build();
        buttons.append(&button);
    }
    buttons
}

/// Runs on a worker thread and returns once the game has ended.
fn play(host: &Host, id: &str, one_off: &SandboxLayer, stop: &AtomicBool) -> Result<Outcome> {
    let library = Library::new(host);
    let game = library.get(id)?;
    let plan = launch::plan(host, &library.global()?, &game, one_off)?;
    let start = Instant::now();
    let status = plan.run_until(stop)?;
    Ok(Outcome {
        name: game.name,
        mode: plan.policy.mode,
        status,
        duration: start.elapsed(),
    })
}

/// A cover with the name below it.
fn tile(game: &Overview, running: bool, images: &Cache) -> gtk::FlowBoxChild {
    const WIDTH: i32 = 160;
    let frame = art::frame(WIDTH, WIDTH * 3 / 2);
    match &game.cover {
        Some(cover) => images.show(&frame, cover),
        None => {
            let name = gtk::Label::builder()
                .label(&game.name)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .justify(gtk::Justification::Center)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .lines(5)
                .margin_start(12)
                .margin_end(12)
                .css_classes(["title-4", "dim-label"])
                .build();
            frame.add_overlay(&name);
        }
    }
    let name = gtk::Label::builder()
        .label(&game.name)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        // Without this a long name would widen every tile.
        .max_width_chars(1)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .halign(gtk::Align::Center)
        .build();
    content.append(&frame);
    content.append(&name);
    let tile = gtk::FlowBoxChild::builder()
        .child(&content)
        .tooltip_text(&game.name)
        .build();
    tile.set_widget_name(&game.id);
    if let Err(e) = &game.detail {
        name.add_css_class("error");
        tile.set_tooltip_text(Some(e));
        return tile;
    }
    let corner = |widget: &gtk::Widget| {
        widget.set_halign(gtk::Align::End);
        widget.set_valign(gtk::Align::End);
        widget.set_margin_end(8);
        widget.set_margin_bottom(8);
    };
    if running {
        let label = gtk::Label::builder()
            .label("Running")
            .css_classes(["osd", "asterism-badge"])
            .build();
        corner(label.upcast_ref());
        frame.add_overlay(&label);
        return tile;
    }
    let play = gtk::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .tooltip_text("Play")
        .css_classes(["osd", "circular"])
        .action_name("app.launch")
        .action_target(&game.id.to_variant())
        .build();
    corner(play.upcast_ref());
    frame.add_overlay(&play);
    tile
}

fn row(game: &Overview, running: bool, images: &Cache) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    let frame = art::frame(32, 48);
    frame.set_valign(gtk::Align::Center);
    frame.set_margin_top(6);
    frame.set_margin_bottom(6);
    match &game.cover {
        Some(cover) => images.show(&frame, cover),
        None => {
            let icon = gtk::Image::from_icon_name("applications-games-symbolic");
            icon.add_css_class("dim-label");
            frame.add_overlay(&icon);
        }
    }
    row.add_prefix(&frame);
    // Names come from files and stores, so never treat them as markup.
    row.set_use_markup(false);
    row.set_title(&game.name);
    match &game.detail {
        Ok((runner, profile)) => {
            row.set_subtitle(&format!(
                "{} · {}",
                runner_label(*runner),
                profile_label(*profile)
            ));
        }
        Err(e) => {
            row.set_subtitle(e);
            row.add_css_class("error");
            return row;
        }
    }
    row.set_activatable(true);
    row.set_action_name(Some("app.details"));
    row.set_action_target_value(Some(&game.id.to_variant()));
    if running {
        let label = gtk::Label::new(Some("Running"));
        label.add_css_class("accent");
        row.add_suffix(&label);
        return row;
    }
    let play = gtk::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .tooltip_text("Play")
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .action_name("app.launch")
        .action_target(&game.id.to_variant())
        .build();
    row.add_suffix(&play);
    row
}

pub fn runner_label(runner: Runner) -> &'static str {
    match runner {
        Runner::Native => "Native",
        Runner::Wine => "Wine",
        Runner::Proton => "Proton",
        Runner::Steam => "Steam",
    }
}

fn profile_label(profile: Profile) -> &'static str {
    match profile {
        Profile::Strict => "Strict sandbox",
        Profile::Relaxed => "Relaxed sandbox",
        Profile::Custom => "Custom sandbox",
        Profile::Off => "No sandbox",
    }
}
