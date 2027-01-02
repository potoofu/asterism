//! The main window: the games as covers or as a list, and launching them.

use crate::add;
use crate::art::Cache;
use crate::backups::ask_without;
use crate::components;
use crate::downloads::{self, Downloads};
use crate::game_page::GamePage;
use crate::look::{self, Look};
use crate::menu;
use crate::preferences;
use crate::running::{Running, Session};
use crate::scale::scaled;
use crate::selection::{self, Selection};
use crate::sidebar::{self, Sidebar};
use crate::sky;
use crate::table::{self, Entry, Table};
use crate::tiles::Tiles;
use crate::tray::Tray;
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};
use anyhow::{Result, bail};
use asterism_core::app_icon::AppIcon;
use asterism_core::backup::{self, NoBackup, Reason};
use asterism_core::config::{Game, Global, Runner};
use asterism_core::host::Host;
use asterism_core::library::{Library, Overview};
use asterism_core::play::Play;
use asterism_core::sandbox::{Mode, Permission, Profile, SandboxLayer};
use asterism_core::tags;
use asterism_core::tricks::{self, Component};
use asterism_core::view::{self, Column, Filter, Sort};
use asterism_core::{
    app_icon, doctor, exe, launch, log, prefix, proton, proton_builds, steam_error, steam_process,
    without_steam,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitStatus;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Many games return an error code even after a normal session. Only a quick
/// exit suggests that something blocked the game.
const QUICK_EXIT: Duration = Duration::from_secs(20);

/// How long to wait for a tray when starting without a window.
const TRAY_TIMEOUT: Duration = Duration::from_secs(15);

/// How often to look for games that Steam has started or ended.
const STEAM_INTERVAL: Duration = Duration::from_secs(2);

/// Shared by all callbacks through `Rc`, much like a reference to an object in
/// C#. `RefCell` allows changing a field through such a shared reference.
/// Never hold a borrow while calling GTK: GTK may call right back into here.
pub struct Window {
    /// Itself, for callbacks created outside of `new`.
    this: Weak<Window>,
    host: Host,
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    navigation: adw::NavigationView,
    /// The open details page, if any.
    page: RefCell<Option<Rc<GamePage>>>,
    /// Where its game was in the library when it was opened.
    opened_at: Cell<usize>,
    content: adw::Bin,
    stack: gtk::Stack,
    status: adw::StatusPage,
    tiles: Tiles,
    table: Table,
    columns_button: gtk::MenuButton,
    /// Several games to change at once.
    selection: Selection,
    /// The last click on the games was with Ctrl.
    with_ctrl: Cell<bool>,
    /// Whether the keyboard was used last, and not the mouse.
    keyboard: Rc<Cell<bool>>,
    /// The last one that offers to undo something.
    undo: RefCell<Option<adw::Toast>>,
    search: gtk::SearchEntry,
    /// Pressed while the table is shown instead of covers.
    as_list: gtk::ToggleButton,
    images: Cache,
    look: Look,
    /// The ways to add games, which depend on the stores that are on.
    add_menu: gio::Menu,
    sidebar: Sidebar,
    /// Shows or hides the sidebar.
    sidebar_button: gtk::ToggleButton,
    /// Selected in the sidebar; the search text is added later.
    chosen: RefCell<Filter>,
    games: RefCell<Vec<Overview>>,
    /// As of the last time the games were shown, for how tags are arranged.
    settings: RefCell<Global>,
    running: RefCell<BTreeSet<String>>,
    /// Set one of these to true to stop that game.
    stops: RefCell<BTreeMap<String, Arc<AtomicBool>>>,
    /// What `stops` has, for the card that shows it.
    sessions: RefCell<BTreeMap<String, Session>>,
    /// Games that Steam is running. They go on without Asterism, so unlike
    /// `running`, they don't keep it from quitting.
    in_steam: RefCell<BTreeMap<String, Session>>,
    running_now: Running,
    downloads: Downloads,
    /// The components being installed right now, by game.
    installs: RefCell<BTreeMap<String, Vec<String>>>,
    /// Everything winetricks offers, once it was asked.
    components: RefCell<Option<Rc<Vec<Component>>>>,
    /// The "Proton" tab of the preferences, if they are open.
    proton_tab: RefCell<Weak<crate::proton::Tab>>,
    tray: Tray,
    /// The window is hidden, and Asterism keeps running without it.
    in_tray: Cell<bool>,
}

/// How a finished game went.
struct Outcome {
    name: String,
    mode: Mode,
    status: ExitStatus,
    duration: Duration,
    /// From Steam, but started without it.
    without_steam: bool,
    /// By Steam, so it can't run without it.
    protected: bool,
    /// Libraries that kept it from starting.
    missing: Vec<String>,
    /// Why its saves got no backup.
    no_backup: Option<String>,
    /// Why another Proton may be used the next time.
    proton_not_kept: Option<String>,
    /// It tried to go online, which the sandbox doesn't allow.
    offline: bool,
}

impl Window {
    pub fn new(app: &adw::Application, host: Host) -> Rc<Self> {
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search games")
            .hexpand(true)
            .build();
        let saved = Library::new(&host).global().unwrap_or_default();
        let look = Look::new(&host, &saved);
        let add_menu = gio::Menu::new();
        fill_add_menu(&add_menu, &saved);
        let add = gtk::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add games")
            .menu_model(&add_menu)
            .build();
        // Centered below the button, it would stick out of the window.
        if let Some(popover) = add.popover() {
            popover.set_halign(gtk::Align::Start);
            popover.add_css_class("asterism-add");
        }
        let sidebar_button = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text("Sidebar")
            .active(!saved.hide_sidebar)
            .build();
        let as_list = gtk::ToggleButton::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Show as a table")
            .active(saved.list_view)
            .build();
        let preferences = gtk::Button::builder()
            .icon_name("preferences-system-symbolic")
            .tooltip_text("Preferences")
            .action_name("app.preferences")
            .action_target(&preferences::FIRST.to_variant())
            .build();
        let menu = gio::Menu::new();
        for sort in Sort::ALL {
            // The part after `::` is the value; the menu marks the current one.
            menu.append(
                Some(sort_label(sort)),
                Some(&format!("win.sort::{}", sort.key())),
            );
        }
        let sort = gtk::MenuButton::builder()
            .icon_name("view-sort-descending-symbolic")
            .tooltip_text("Sort")
            .menu_model(&menu)
            .build();
        let columns_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Columns")
            .menu_model(&table::columns_menu())
            .build();
        let title = adw::Clamp::builder()
            .maximum_size(520)
            .hexpand(true)
            .child(&search)
            .build();
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&add);
        header.pack_start(&sidebar_button);
        // From right to left.
        header.pack_end(&preferences);
        header.pack_end(&as_list);
        header.pack_end(&sort);
        header.pack_end(&columns_button);
        let running_now = Running::new();
        header.pack_end(&running_now.button);

        let images = Cache::default();
        images.set_pixel_covers(saved.pixel_covers);
        let keyboard = Rc::new(Cell::new(false));
        let tiles = Tiles::new(&images, &keyboard);
        let table = Table::new(&images, &keyboard);
        let scroller = gtk::ScrolledWindow::builder().child(&table.view).build();
        let grid_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&tiles.view)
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
        let selection = Selection::new();
        view.add_top_bar(&selection.bar);
        let content = adw::Bin::builder().child(&stack).build();
        let sidebar = Sidebar::new();
        sidebar.scorpion.widget.set_visible(!saved.hide_scorpion);
        if let Err(e) = app_icon::refresh(&host, saved.app_icon) {
            eprintln!("warning: can't bring back the chosen app icon: {e:#}");
        }
        let split = sidebar::split(&sidebar, &content, &sidebar_button);
        view.set_content(Some(&split));
        // Typing anywhere on this page starts a search.
        search.set_key_capture_widget(Some(&view));
        // Otherwise the focus stays on a game, and the table swallows spaces.
        search.connect_search_started(focus_text);
        let navigation = adw::NavigationView::new();
        let page = sky::behind(&view);
        navigation.add(&adw::NavigationPage::with_tag(&page, "Games", "games"));
        toasts.set_child(Some(&navigation));
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Asterism")
            .default_width(scaled(1000))
            .default_height(scaled(680))
            // The header with all of its buttons has to fit.
            .width_request(scaled(570))
            .height_request(300)
            .content(&toasts)
            .build();

        // In a narrow window the sidebar opens on top of the games.
        let narrow = adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            700.0,
            adw::LengthUnit::Sp,
        );
        let narrow = adw::Breakpoint::new(narrow);
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(narrow);

        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            downloads: Downloads::new(&host),
            host,
            window,
            toasts,
            navigation,
            page: RefCell::default(),
            opened_at: Cell::default(),
            content,
            stack,
            status,
            tiles,
            table,
            columns_button,
            selection,
            with_ctrl: Cell::default(),
            keyboard,
            undo: RefCell::default(),
            search,
            as_list,
            images,
            look,
            add_menu,
            sidebar,
            sidebar_button,
            chosen: RefCell::default(),
            games: RefCell::default(),
            settings: RefCell::default(),
            running: RefCell::default(),
            stops: RefCell::default(),
            sessions: RefCell::default(),
            in_steam: RefCell::default(),
            running_now,
            installs: RefCell::default(),
            proton_tab: RefCell::default(),
            components: RefCell::default(),
            tray: Tray::new(app.dbus_connection(), this),
            in_tray: Cell::default(),
        });
        this.set_tray_icon(saved.app_icon);
        header.pack_end(&this.downloads.button(&this));
        this.images.set_screen_scale(this.window.scale_factor());
        let weak = Rc::downgrade(&this);
        this.window.connect_scale_factor_notify(move |window| {
            if let Some(this) = weak.upgrade()
                && this.images.set_screen_scale(window.scale_factor())
            {
                this.reload_covers();
            }
        });
        this.reload();
        this.rebuild();
        this.check_steam();
        let weak = Rc::downgrade(&this);
        glib::timeout_add_local(STEAM_INTERVAL, move || match weak.upgrade() {
            Some(this) => {
                this.check_steam();
                this.show_steam_errors();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });

        let sort = gio::SimpleAction::new_stateful(
            "sort",
            Some(glib::VariantTy::STRING),
            &saved.sort.key().to_variant(),
        );
        let weak = Rc::downgrade(&this);
        sort.connect_activate(move |action, key| {
            let sort = key
                .and_then(|k| k.str())
                .and_then(|k| Sort::ALL.into_iter().find(|s| s.key() == k));
            if let (Some(this), Some(sort)) = (weak.upgrade(), sort) {
                action.set_state(&sort.key().to_variant());
                this.table.reset_sort();
                if let Err(e) = Library::new(&this.host).set_sort(sort) {
                    this.toast(&format!("Couldn't save this choice: {e:#}"));
                }
                this.reload_all();
            }
        });
        this.window.add_action(&sort);
        let columns = Library::new(&this.host)
            .columns()
            .unwrap_or(Column::DEFAULT.to_vec());
        this.table.show_columns(&columns);
        table::add_actions(&this.this, &this.window, &columns);
        let weak = this.this.clone();
        menu::attach(&this.this, &this.table.view, move |position| {
            weak.upgrade()?.table.game_at(position)
        });
        this.add_selecting(&view);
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
        let weak = Rc::downgrade(&this);
        // Only a click is a choice, and not in a narrow window, where the
        // sidebar is just opened for a moment.
        this.sidebar_button.connect_clicked(move |button| {
            if let Some(this) = weak.upgrade()
                && !split.is_collapsed()
                && let Err(e) = Library::new(&this.host).set_hide_sidebar(!button.is_active())
            {
                this.toast(&format!("Couldn't save this choice: {e:#}"));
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
                if let Some(page) = page
                    && page.widget() == popped
                {
                    this.page.replace(None);
                    // Its tile or row may be a new one, for example after playing.
                    this.focus_game(page.id(), this.opened_at.get());
                }
            }
        });
        // GTK knows whether to show what has the focus, but it forgets that after
        // some seconds, such as while playing.
        let input = gtk::EventControllerLegacy::new();
        input.set_propagation_phase(gtk::PropagationPhase::Capture);
        let keyboard = this.keyboard.clone();
        input.connect_event(move |_, event| {
            match event.event_type() {
                gdk::EventType::KeyPress => keyboard.set(true),
                gdk::EventType::ButtonPress
                | gdk::EventType::TouchBegin
                | gdk::EventType::Scroll => keyboard.set(false),
                _ => {}
            }
            glib::Propagation::Proceed
        });
        this.window.add_controller(input);
        let weak = Rc::downgrade(&this);
        this.window.connect_visible_notify(move |window| {
            if let Some(this) = weak.upgrade()
                && window.is_visible()
            {
                this.in_tray.set(false);
                this.update_tray();
            }
        });
        this.update_tray();
        let weak = Rc::downgrade(&this);
        this.window.connect_visible_dialog_notify({
            let weak = weak.clone();
            move |window| {
                if let Some(this) = weak.upgrade()
                    && window.visible_dialog().is_some()
                {
                    this.downloads.close_cards();
                }
            }
        });
        this.window.connect_close_request(move |window| {
            if let Some(this) = weak.upgrade() {
                this.leave_field();
            }
            if let Some(this) = weak.upgrade()
                && this.tray.is_shown()
                && Library::new(&this.host)
                    .global()
                    .is_ok_and(|g| g.close_to_tray)
            {
                this.hide_in_tray();
                return glib::Propagation::Stop;
            }
            // The sandbox ends together with Asterism, so while a game runs or
            // is installed, hide the window instead of quitting.
            let busy = weak
                .upgrade()
                .is_some_and(|this| !this.running.borrow().is_empty());
            if busy {
                window.set_visible(false);
                // It may only be waiting for something that is paused.
                if let Some(this) = weak.upgrade() {
                    this.quit_if_done();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        this.save_default_proton();
        this
    }

    /// Before anything else gets installed that could become the default.
    fn save_default_proton(self: &Rc<Self>) {
        let (weak, host) = (Rc::downgrade(self), self.host.clone());
        glib::spawn_future_local(async move {
            let saved = gio::spawn_blocking(move || proton_builds::save_default(&host)).await;
            if let (Some(this), Ok(Err(e))) = (weak.upgrade(), saved) {
                this.toast(&format!("{e:#}"));
            }
        });
    }

    /// Show a change in the appearance.
    pub fn restyle(&self) {
        if let Ok(settings) = Library::new(&self.host).global() {
            let old = scaled(1000);
            self.look.apply(&settings);
            let resized = scaled(1000) != old;
            self.window.set_width_request(scaled(570));
            let scorpion = &self.sidebar.scorpion;
            scorpion.widget.set_visible(!settings.hide_scorpion);
            // Those of tags aren't all changed by GTK itself.
            if self.settings.borrow().system_icons != settings.system_icons {
                self.reload_all();
            }
            // Covers get their size when they are made.
            if self.images.set_pixel_covers(settings.pixel_covers) || resized {
                self.reload_covers();
            }
        }
    }

    /// Make everything with a cover again, in the size that is right now.
    fn reload_covers(&self) {
        self.images.clear();
        self.tiles.clear();
        self.table.clear();
        self.rebuild();
    }

    /// Offer the stores that are switched on.
    pub fn update_stores(&self) {
        if let Ok(settings) = Library::new(&self.host).global() {
            fill_add_menu(&self.add_menu, &settings);
        }
        // An empty library shows buttons for them, too.
        self.reload();
    }

    pub fn present(&self) {
        // It would remember being minimized the next time it appears.
        self.window.unminimize();
        self.window.present();
    }

    pub fn set_tray_icon(&self, icon: AppIcon) {
        self.tray.set_icon(icon);
    }

    /// The icon is in the tray while it may be needed.
    pub fn update_tray(&self) {
        let settings = Library::new(&self.host).global().unwrap_or_default();
        let wanted = settings.close_to_tray || settings.minimize_on_launch;
        self.tray.set_wanted(wanted || self.in_tray.get());
    }

    /// Hide the window until it is asked for.
    fn hide_in_tray(&self) {
        self.in_tray.set(true);
        self.window.set_visible(false);
        self.update_tray();
    }

    /// Into the tray if there is one, because tiling desktops such as Hyprland
    /// can't minimize windows.
    fn minimize(&self) {
        if self.tray.is_shown() {
            self.hide_in_tray();
        } else {
            self.window.minimize();
        }
    }

    /// Start without showing the window.
    pub fn start_minimized(&self) {
        self.hide_in_tray();
        // While logging in, the tray may still be starting. If none appears,
        // nothing would show that Asterism is running.
        let weak = self.this.clone();
        glib::timeout_add_local_once(TRAY_TIMEOUT, move || {
            if let Some(this) = weak.upgrade()
                && this.in_tray.get()
                && !this.tray.is_shown()
            {
                this.window.minimize();
                this.window.present();
            }
        });
    }

    /// From the menu in the tray.
    pub fn quit(&self) {
        self.leave_field();
        let running = self.running.borrow().clone();
        if running.is_empty() {
            return self.window.destroy();
        }
        self.present();
        // Such as moving files.
        if running.iter().any(|id| !self.can_stop(id)) {
            return self.toast("Asterism is still working. Quit when that is done");
        }
        let dialog = adw::AlertDialog::new(
            Some("Stop Everything and Quit?"),
            Some(
                match !self.downloads.all().iter().any(|d| d.can_continue()) {
                    true => "Games that are running end immediately. Anything not saved is lost.",
                    false => {
                        "Games that are running end immediately. Anything not saved is lost. \
                     Downloads continue where they stopped when you start them again."
                    }
                },
            ),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("quit", "Stop and Quit")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
        let weak = self.this.clone();
        dialog.connect_response(Some("quit"), move |_, _| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            for stop in this.stops.borrow().values() {
                stop.store(true, Ordering::Relaxed);
            }
            for download in this.downloads.all() {
                download.stop_for_now();
            }
            // The last one that ends quits, as the window is hidden then.
            this.window.set_visible(false);
            this.quit_if_done();
        });
        dialog.present(Some(&self.window));
    }

    /// Hidden, but not in the tray, and nothing left to wait for: really quit.
    /// `close` does nothing if the window was never shown.
    pub fn quit_if_done(&self) {
        if self.window.is_visible() || self.in_tray.get() {
            return;
        }
        if self.running.borrow().is_empty() && self.downloads.is_empty() {
            return self.window.destroy();
        }
        // Nobody can continue a paused download now, so don't wait for it. This
        // is called again once these have ended.
        let paused = |id: &String| self.downloads.find(id).filter(|d| d.is_paused());
        let running = self.running.borrow().clone();
        let paused: Option<Vec<_>> = running.iter().map(paused).collect();
        for download in paused.unwrap_or_default() {
            download.stop_for_now();
        }
    }

    /// The actions and keys for selecting several games.
    fn add_selecting(self: &Rc<Self>, page: &adw::ToolbarView) {
        self.selection.connect(&self.this);
        let with_id = |name: &str, run: fn(&Rc<Self>, &str)| {
            let weak = self.this.clone();
            gio::ActionEntry::builder(name)
                .parameter_type(Some(glib::VariantTy::STRING))
                .activate(move |_: &adw::ApplicationWindow, _, id| {
                    if let (Some(this), Some(id)) = (weak.upgrade(), id.and_then(|v| v.str())) {
                        run(&this, id);
                    }
                })
                .build()
        };
        let plain = |name: &str, run: fn(&Rc<Self>)| {
            let weak = self.this.clone();
            gio::ActionEntry::builder(name)
                .activate(move |_: &adw::ApplicationWindow, _, _| {
                    if let Some(this) = weak.upgrade() {
                        run(&this);
                    }
                })
                .build()
        };
        self.window.add_action_entries([
            with_id("click", Self::click),
            with_id("select", Self::select),
            plain("select-all", |this| this.select_shown(true)),
            plain("select-none", |this| this.select_none()),
            plain("remove-selected", selection::confirm_remove),
        ]);
        // Its state says whether everything that is shown is selected, which the
        // box in the table's header follows.
        let shown = gio::SimpleAction::new_stateful("select-shown", None, &false.to_variant());
        let weak = self.this.clone();
        shown.connect_activate(move |action, _| {
            if let Some(this) = weak.upgrade() {
                let all = action.state().and_then(|s| s.get()).unwrap_or(false);
                this.select_shown(!all);
            }
        });
        self.window.add_action(&shown);
        // What a game's tile or row tells about a click doesn't include the keys.
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.this.clone();
        press.connect_pressed(move |press, _, _, _| {
            if let Some(this) = weak.upgrade() {
                let keys = press.current_event_state();
                let ctrl = keys.contains(gdk::ModifierType::CONTROL_MASK);
                this.with_ctrl.set(ctrl);
                // GTK marks what has the focus after any key, also after Ctrl.
                // With the mouse, that only looks like a second selection.
                GtkWindowExt::set_focus_visible(&this.window, false);
            }
        });
        self.stack.add_controller(press);
        let shortcut = |keys: &str, action: &str| {
            let trigger = gtk::ShortcutTrigger::parse_string(keys);
            gtk::Shortcut::new(trigger, Some(gtk::NamedAction::new(action)))
        };
        // The table would otherwise take this key for itself.
        let keys = gtk::ShortcutController::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.add_shortcut(shortcut("<Control>a", "win.select-all"));
        self.stack.add_controller(keys);
        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(shortcut("Escape", "win.select-none"));
        // For when a button has the focus. In the search, it selects the text.
        keys.add_shortcut(shortcut("<Control>a", "win.select-all"));
        page.add_controller(keys);
        // From the last of many games, it would be a long way back to the search,
        // and from there past all buttons and tags to the games.
        let search = self.search.clone();
        let to_search = gtk::CallbackAction::new(move |_, _| {
            search.grab_focus();
            glib::Propagation::Stop
        });
        let trigger = gtk::ShortcutTrigger::parse_string("<Control>f");
        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(gtk::Shortcut::new(trigger, Some(to_search)));
        page.add_controller(keys);
        let weak = self.this.clone();
        let to_games = gtk::CallbackAction::new(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.focus_first();
            }
            glib::Propagation::Stop
        });
        let trigger = gtk::ShortcutTrigger::parse_string("Down");
        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(gtk::Shortcut::new(trigger, Some(to_games)));
        self.search.add_controller(keys);
        // With Tab, GTK returns to the game that had the focus before. If the
        // search hides that one, the focus ends up on the area around the games.
        for name in ["grid", "list"] {
            let Some(area) = self.stack.child_by_name(name) else {
                continue;
            };
            let focus = gtk::EventControllerFocus::new();
            let weak = self.this.clone();
            focus.connect_is_focus_notify(move |focus| {
                if let Some(this) = weak.upgrade()
                    && focus.is_focus()
                {
                    glib::idle_add_local_once(move || this.focus_first());
                }
            });
            area.add_controller(focus);
        }
        // The search takes that key for itself.
        let weak = self.this.clone();
        self.search.connect_stop_search(move |_| {
            if let Some(this) = weak.upgrade() {
                this.select_none();
            }
        });
    }

    /// Where a game is among those that are shown.
    pub fn place(&self, id: &str) -> Option<usize> {
        match self.as_list.is_active() {
            true => self.table.place(id).map(|place| place as usize),
            false => self.tiles.place(id),
        }
    }

    /// Give a game the focus. If it isn't shown any more, for example because it
    /// lost the tag that was chosen, take one near the place where it was.
    pub fn focus_game(&self, id: &str, was_at: usize) {
        // With the mouse, following a game that has moved would scroll away from
        // what the user is looking at.
        let place = self.place(id).filter(|_| self.keyboard.get());
        let place = place.unwrap_or(was_at);
        let found = match self.as_list.is_active() {
            true => self.table.focus_near(place as u32),
            false => self.tiles.focus_near(place),
        };
        if !found {
            focus_text(&self.search);
        }
    }

    fn focus_first(&self) {
        // The search tells about new letters a moment later. Until then, this
        // would be a game that is about to disappear.
        self.filter();
        match self.as_list.is_active() {
            true => self.table.focus_first(),
            false => self.tiles.focus_first(),
        }
    }

    /// A click on a game opens it. With Ctrl, or while some are selected, it
    /// selects the game instead.
    fn click(self: &Rc<Self>, id: &str) {
        // Reset, as the next one may be with the keyboard.
        if self.with_ctrl.take() || self.selection.is_active() {
            self.select(id);
        } else {
            self.show_details(id.to_string());
        }
    }

    /// Select a game, or no longer.
    fn select(self: &Rc<Self>, id: &str) {
        let games = self.games.borrow().clone();
        if games.iter().any(|g| g.id == id && g.detail.is_err()) {
            return self.toast("This one can't be selected, because its settings can't be read");
        }
        self.selection.toggle(id);
        self.filter();
    }

    /// Select everything that is shown, or take it back. What the search or the
    /// sidebar hides stays as it is.
    fn select_shown(&self, on: bool) {
        let filter = self.current_filter();
        for game in self.games.borrow().iter() {
            if game.detail.is_ok() && filter.matches(game) {
                match on {
                    true => self.selection.add(&game.id),
                    false => self.selection.remove(&game.id),
                }
            }
        }
        self.filter();
    }

    pub fn select_none(&self) {
        self.selection.clear();
        self.filter();
    }

    pub fn is_selected(&self, id: &str) -> bool {
        self.selection.contains(id)
    }

    /// The selected games, also those that the search or the sidebar hides.
    pub fn selected(&self) -> Vec<Overview> {
        let games = self.games.borrow();
        let selected = games.iter().filter(|g| self.selection.contains(&g.id));
        selected.cloned().collect()
    }

    /// Refresh something once the widget that caused it has finished its own
    /// signal, because this may remove it. A click that leaves a text field is
    /// not over yet: its button has to stay until the mouse button is released.
    pub fn after_click(self: Rc<Self>, refresh: impl FnOnce() + 'static) {
        glib::spawn_future_local(async move {
            glib::timeout_future(Duration::ZERO).await;
            while self.is_pressed() {
                glib::timeout_future(Duration::from_millis(20)).await;
            }
            glib::idle_add_local_once(refresh);
        });
    }

    fn is_pressed(&self) -> bool {
        let pointer = WidgetExt::display(&self.window)
            .default_seat()
            .and_then(|seat| seat.pointer());
        let state = pointer.and_then(|p| self.window.surface()?.device_position(&p));
        state.is_some_and(|(_, _, keys)| keys.contains(gdk::ModifierType::BUTTON1_MASK))
    }

    /// Text fields save when they are left.
    fn leave_field(&self) {
        GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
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
            let (running, stoppable) = (self.is_busy(page.id()), self.can_stop(page.id()));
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
        self.opened_at.set(self.place(&id).unwrap_or(0));
        match GamePage::new(self, self.host.clone(), id) {
            Ok(page) => {
                self.page.replace(Some(page.clone()));
                self.refresh_page();
                self.navigation.push(page.widget());
            }
            Err(e) => self.show_error("Can't Open the Game", &format!("{e:#}")),
        }
    }

    /// The files of a game are somewhere else now. If its page is open, make a
    /// new one in the same place, also below other pages.
    pub fn reopen(self: &Rc<Self>, id: &str) {
        let is_open = self.page.borrow().as_ref().is_some_and(|p| p.id() == id);
        if !is_open {
            return;
        }
        // Text that is being typed is saved first.
        self.leave_field();
        let Some(old) = self.page.borrow().clone() else {
            return;
        };
        let new = match GamePage::new(self, self.host.clone(), id.into()) {
            Ok(new) => new,
            Err(_) => return self.show_games(),
        };
        if let Some(tab) = old.tab() {
            new.show_tab(&tab);
        }
        let pages = self.navigation.navigation_stack();
        let pages = pages.iter::<adw::NavigationPage>().flatten();
        let pages: Vec<adw::NavigationPage> = pages
            .map(|page| match page == *old.widget() {
                true => new.widget().clone(),
                false => page,
            })
            .collect();
        self.page.replace(Some(new));
        self.refresh_page();
        self.navigation.replace(&pages);
    }

    /// On the details page, if one is open.
    pub fn show_tab(&self, name: &str) {
        let page = self.page.borrow().clone();
        if let Some(page) = page {
            page.show_tab(name);
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Say that a game was added, without leaving the page that is open.
    pub fn toast_new_game(&self, name: &str, id: &str) {
        let toast = adw::Toast::builder()
            .title(format!("{name} is installed"))
            .use_markup(false)
            .button_label("Show")
            .action_name("app.details")
            .action_target(&id.to_variant())
            .build();
        self.toasts.add_toast(toast);
    }

    /// After a part of what a game needs was repaired. It stays until it is
    /// closed, because a download can take long.
    pub fn toast_check_again(&self, text: &str, id: &str) {
        let toast = adw::Toast::builder()
            .title(text)
            .use_markup(false)
            .timeout(0)
            .button_label("Check Again")
            .action_name("app.doctor")
            .action_target(&id.to_variant())
            .build();
        self.toasts.add_toast(toast);
    }

    pub fn downloads(&self) -> &Downloads {
        &self.downloads
    }

    pub fn toast(&self, text: &str) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        self.toasts.add_toast(toast);
    }

    /// The same, with a button to undo it. Only for the last change: the others
    /// would have to wait until this one is gone.
    pub fn toast_undo(&self, text: &str, undo: impl Fn(&Rc<Self>) + 'static) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        toast.set_button_label(Some("Undo"));
        let weak = self.this.clone();
        toast.connect_button_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                undo(&this);
            }
        });
        if let Some(old) = self.undo.replace(Some(toast.clone())) {
            old.dismiss();
        }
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
                    self.status.set_icon_name(None);
                    self.status.set_title("");
                    self.status.set_description(None);
                    self.status.set_child(Some(&first_steps(&self.host)));
                }
                let changed = *self.games.borrow() != games;
                self.selection.check(&games);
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

    /// Bring the covers and the table up to date.
    fn rebuild(&self) {
        let games = self.games.borrow().clone();
        self.check_chosen(&games);
        let badge = |id: &str| match self.is_busy(id) {
            true if self.is_playing(id) => Some("Running"),
            // Being installed or moved.
            true => Some("Busy"),
            false => None,
        };
        let games = games.into_iter().map(|game| {
            let badge = badge(&game.id);
            (game, badge)
        });
        self.tiles.fill(&self.this, &games.collect::<Vec<_>>());
        self.filter();
        self.refresh_page();
    }

    fn current_filter(&self) -> Filter {
        let mut filter = self.chosen.borrow().clone();
        filter.text = self.search.text().trim().to_string();
        filter
    }

    /// Show the games that match the sidebar and the search, in the chosen view.
    fn filter(&self) {
        let filter = self.current_filter();
        let games = self.games.borrow().clone();
        let settings = self.settings.borrow().clone();
        self.sidebar.refresh(&self.this, &games, &filter, &settings);
        // Not while something is only downloaded.
        let playing = !(self.sessions.borrow().is_empty() && self.in_steam.borrow().is_empty());
        self.sidebar.scorpion.set_asleep(playing);
        let mut entries = Vec::new();
        let selecting = self.selection.is_active();
        // How many can be selected among those shown, and how many are.
        let (mut usable, mut selected_shown) = (0, 0);
        for (i, game) in games.iter().enumerate() {
            let matching = filter.matches(game);
            let selected = selecting.then(|| self.selection.contains(&game.id));
            if matching {
                entries.push(Entry::new(
                    game.clone(),
                    self.is_busy(&game.id),
                    self.can_stop(&game.id),
                    selected,
                ));
                usable += usize::from(game.detail.is_ok());
                selected_shown += usize::from(selected == Some(true));
            }
            self.tiles.update(i, matching, selected);
        }
        let all = usable > 0 && selected_shown == usable;
        self.window
            .change_action_state("select-shown", &all.to_variant());
        let some = selected_shown > 0 && !all;
        let in_header = self.table.show_selected(selecting, some) && self.as_list.is_active();
        self.selection
            .refresh(selected_shown, (!in_header).then_some(all));
        let matches = entries.len();
        self.table.fill(entries);
        // With the sidebar hidden, this tells why games are missing.
        if filter.programs || !filter.tags.is_empty() || filter.store.is_some() {
            self.sidebar_button.add_css_class("accent");
        } else {
            self.sidebar_button.remove_css_class("accent");
        }
        self.columns_button.set_visible(self.as_list.is_active());
        let page = match (games.is_empty(), matches, self.as_list.is_active()) {
            (true, ..) => "status",
            (_, 0, _) => "no-match",
            (_, _, true) => "list",
            (_, _, false) => "grid",
        };
        self.stack.set_visible_child_name(page);
        if !self.tiles.refocus() || !self.table.refocus() {
            focus_text(&self.search);
        }
    }

    /// Forget selected tags and the selected store if they are gone.
    fn check_chosen(&self, games: &[Overview]) {
        let mut chosen = self.chosen.borrow_mut();
        chosen.programs &= games.iter().any(|g| g.program);
        chosen
            .tags
            .retain(|tag| games.iter().any(|g| g.tags.contains(tag)));
        let stores = view::stores(games);
        chosen.store = chosen.store.filter(|store| stores.contains(store));
        let settings = Library::new(&self.host).global().unwrap_or_default();
        chosen.hide(&settings);
        // The user may just have set a category to that.
        tags::leave_one(&settings, &mut chosen.tags, None);
        self.settings.replace(settings);
    }

    /// Called by the sidebar.
    pub fn choose(&self, change: impl FnOnce(&mut Filter, &Global)) {
        change(&mut self.chosen.borrow_mut(), &self.settings.borrow());
        self.filter();
    }

    pub fn set_column(&self, column: Column, shown: bool) {
        let library = Library::new(&self.host);
        if let Err(e) = library.set_column(column, shown) {
            self.toast(&format!("Couldn't save this choice: {e:#}"));
        }
        self.table
            .show_columns(&library.columns().unwrap_or_default());
    }

    /// Where the menu of a game is attached. Not the stack itself, which would
    /// not give the menu its full height.
    pub fn content(&self) -> &adw::Bin {
        &self.content
    }

    pub fn is_busy(&self, id: &str) -> bool {
        self.running.borrow().contains(id) || self.in_steam.borrow().contains_key(id)
    }

    fn is_playing(&self, id: &str) -> bool {
        self.stops.borrow().contains_key(id) || self.in_steam.borrow().contains_key(id)
    }

    pub fn can_stop(&self, id: &str) -> bool {
        let download = self.downloads.find(id);
        self.is_playing(id) || download.is_some_and(|d| d.can_stop())
    }

    /// For games that were started in Steam. Those started here say it themselves.
    fn show_steam_errors(&self) {
        let waiting = steam_error::waiting(&self.host);
        if waiting.is_empty() {
            return;
        }
        let games = self.games.borrow().clone();
        for game in games.iter().filter(|g| !self.is_busy(&g.id)) {
            if let Some(appid) = game.steam_app.filter(|id| waiting.contains(id))
                && let Some(text) = steam_error::take(&self.host, appid)
            {
                self.show_error(&format!("Couldn't Start {}", game.name), &text);
            }
        }
    }

    /// Notice games that Steam has started or ended, also without Asterism.
    fn check_steam(&self) {
        let games = self.games.borrow().clone();
        let games: Vec<Overview> = games
            .into_iter()
            .filter(|g| g.steam_app.is_some())
            .collect();
        if games.is_empty() && self.in_steam.borrow().is_empty() {
            return;
        }
        let running = steam_process::running();
        let mut old = self.in_steam.take();
        let mut started = false;
        let mut new = BTreeMap::new();
        for game in games {
            let Some(process) = game.steam_app.and_then(|appid| running.get(&appid)) else {
                continue;
            };
            let session = old.remove(&game.id).unwrap_or_else(|| {
                started = true;
                Session::since(process.age, game.play)
            });
            new.insert(game.id, session);
        }
        let ended = !old.is_empty();
        self.in_steam.replace(new);
        if started || ended {
            // Steam has counted the play time.
            self.reload();
            self.rebuild();
            self.show_running();
        }
    }

    pub fn images(&self) -> &Cache {
        &self.images
    }

    pub fn reload_all(&self) {
        self.reload();
        self.rebuild();
    }

    /// Start a game, but ask first if that would delete something.
    pub fn launch(self: &Rc<Self>, id: String, once: Once) {
        let game = Library::new(&self.host).get(&id);
        // Starting it shows any errors, so ignore them here.
        let Ok(game) = game else {
            return self.launch_now(id, once);
        };
        let Ok(Some(rebuild)) = prefix::rebuild(&self.host, &game) else {
            return self.launch_now(id, once);
        };
        let dialog = adw::AlertDialog::new(
            Some("Start With an Older Proton?"),
            Some(&format!(
                "The prefix was made by Proton {}, and {} is older. It will rebuild the prefix, \
                 which deletes the Windows registry and can break installed components. Save \
                 files stay, but a game that came with a setup program may have to be installed \
                 again.\n\nTo avoid this, choose a newer build in the game's Proton tab.",
                rebuild.made_by, rebuild.build
            )),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("start", "Start Anyway")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("start", adw::ResponseAppearance::Destructive);
        let this = self.clone();
        dialog.connect_response(Some("start"), move |_, _| {
            this.launch_older(id.clone(), game.clone(), once.clone(), false);
        });
        // It may be hidden.
        self.present();
        dialog.present(Some(self.gtk_window()));
    }

    /// Start a game although an older Proton rebuilds its prefix.
    fn launch_older(self: &Rc<Self>, id: String, game: Game, once: Once, skip_backup: bool) {
        // Something may have started since the question was asked.
        if self.is_busy(&id) {
            return;
        }
        let done = self.work(&id, {
            let (host, game) = (self.host.clone(), game.clone());
            move || prefix::allow_rebuild(&host, &game, skip_backup)
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            match done.await {
                Ok(()) => this.launch_now(id, once),
                Err(e) if e.is::<NoBackup>() => {
                    let window = this.clone();
                    ask_without(&window, &e, move || this.launch_older(id, game, once, true));
                }
                Err(e) => this.show_error("Couldn't Start the Game", &format!("{e:#}")),
            }
        });
    }

    /// From a shortcut: the window only appears if there is something to say.
    pub fn launch_from_shortcut(self: &Rc<Self>, id: String) {
        if self.is_busy(&id) {
            return self.present();
        }
        self.launch(id, Once::default());
    }

    /// Start a game without blocking the window.
    fn launch_now(self: &Rc<Self>, id: String, once: Once) {
        let settings = Library::new(&self.host).global().unwrap_or_default();
        if settings.minimize_on_launch && self.window.is_visible() && !self.is_busy(&id) {
            self.minimize();
        }
        let (host, game) = (self.host.clone(), id.clone());
        self.start(
            id.clone(),
            move |stop| play(&host, &game, &once, stop),
            move |this, result| match result {
                Ok(outcome) => this.finished(id, outcome),
                Err(e) => this.show_error("Couldn't Start the Game", &format!("{e:#}")),
            },
        );
    }

    /// Install Windows components for a game, without any window.
    pub fn install_components(self: &Rc<Self>, id: String, verbs: Vec<String>) {
        if verbs.is_empty() || self.is_busy(&id) {
            return;
        }
        self.installs.borrow_mut().insert(id.clone(), verbs.clone());
        let (host, game) = (self.host.clone(), id.clone());
        self.start(
            id.clone(),
            move |stop| {
                let library = Library::new(&host);
                let log = tricks::log_path(&host, &game);
                // Only what is in there now tells how far it is.
                let _ = std::fs::remove_file(&log);
                let game = library.get(&game)?;
                let mut plan = tricks::plan(&host, &library.global()?, &game, &verbs)?;
                plan.log = Some(log);
                plan.run_until(stop)
            },
            move |this, result| match result {
                Ok(status) if status.success() => this.toast("The components are installed"),
                Ok(_) => components::show_failure(this, &id),
                Err(e) => this.show_error("Couldn't Install the Components", &format!("{e:#}")),
            },
        );
    }

    pub fn installing(&self, id: &str) -> Option<Vec<String>> {
        self.installs.borrow().get(id).cloned()
    }

    pub fn components(&self) -> &RefCell<Option<Rc<Vec<Component>>>> {
        &self.components
    }

    pub fn proton_tab(&self) -> &RefCell<Weak<crate::proton::Tab>> {
        &self.proton_tab
    }

    /// Run something for a game that can be stopped. `after` is skipped then:
    /// being stopped is not an error.
    fn start<T: Send + 'static>(
        self: &Rc<Self>,
        id: String,
        job: impl FnOnce(&AtomicBool) -> Result<T> + Send + 'static,
        after: impl FnOnce(&Rc<Self>, Result<T>) + 'static,
    ) {
        if self.is_busy(&id) {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.stops.borrow_mut().insert(id.clone(), stop.clone());
        let session = Session::start(match self.installing(&id) {
            Some(_) => None,
            None => Some(self.play_time(&id)),
        });
        self.sessions.borrow_mut().insert(id.clone(), session);
        self.show_running();
        let done = self.work(&id, {
            let stop = stop.clone();
            move || job(&stop)
        });
        let this = self.clone();
        // Like an async method in C#: everything after `.await` is back on the
        // UI thread, once the program has ended.
        glib::spawn_future_local(async move {
            let result = done.await;
            this.stops.borrow_mut().remove(&id);
            this.installs.borrow_mut().remove(&id);
            this.sessions.borrow_mut().remove(&id);
            // Steam may have taken over.
            this.check_steam();
            this.show_running();
            // The play time has changed.
            this.changed();
            if result.is_err() || !stop.load(Ordering::Relaxed) {
                after(&this, result);
            }
            this.quit_if_done();
        });
    }

    fn play_time(&self, id: &str) -> Play {
        let games = self.games.borrow();
        let game = games.iter().find(|g| g.id == id);
        game.map(|g| g.play).unwrap_or_default()
    }

    /// Bring the card with the running games up to date.
    fn show_running(&self) {
        let mut sessions = self.in_steam.borrow().clone();
        // While Steam prepares a game, it can be in both.
        sessions.extend(self.sessions.borrow().clone());
        let games = self.games.borrow().clone();
        let running = games.into_iter().filter_map(|game| {
            let session = sessions.get(&game.id)?.clone();
            Some((game, session))
        });
        let running: Vec<(Overview, Session)> = running.collect();
        let names = running.iter().map(|(g, _)| (g.id.clone(), g.name.clone()));
        self.tray.set_running(names.collect());
        self.running_now.fill(&self.this, running);
    }

    /// Ask, then end everything the game started. Play turns into Stop under
    /// the mouse, so without asking a double click would end the game at once.
    pub fn stop(&self, id: &str) {
        if let Some(download) = self.downloads.find(id) {
            downloads::ask_stop(self, download);
            return;
        }
        let stop = self.stops.borrow().get(id).cloned();
        let games = self.games.borrow().clone();
        let appid = games.iter().find(|g| g.id == id).and_then(|g| g.steam_app);
        let appid = appid.filter(|_| self.in_steam.borrow().contains_key(id));
        if stop.is_none() && appid.is_none() {
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some("Stop It?"),
            Some("Everything this game started ends immediately. Anything not saved is lost."),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("stop", "Stop")]);
        dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
        let weak = self.this.clone();
        dialog.connect_response(Some("stop"), move |_, _| {
            if let Some(stop) = &stop {
                stop.store(true, Ordering::Relaxed);
            }
            let (Some(appid), Some(this)) = (appid, weak.upgrade()) else {
                return;
            };
            let stopped = gio::spawn_blocking(move || steam_process::stop(appid));
            glib::spawn_future_local(async move {
                if let Ok(Err(e)) = stopped.await {
                    this.show_error("Couldn't Stop the Game", &format!("{e:#}"));
                }
                this.check_steam();
            });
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
        if let Some(problem) = &outcome.no_backup {
            self.toast(&format!("No backup of the saves: {problem}"));
        }
        if let Some(problem) = &outcome.proton_not_kept {
            self.toast(problem);
        }
        if outcome.status.success() {
            return;
        }
        let Outcome {
            name,
            mode,
            status,
            duration,
            without_steam,
            protected,
            missing,
            no_backup: _,
            proton_not_kept: _,
            offline,
        } = outcome;
        if !missing.is_empty() {
            return self.show_missing(id, &name, &missing, without_steam);
        }
        if mode == Mode::Off || duration > QUICK_EXIT {
            let toast = adw::Toast::builder()
                .title(format!("{name} ended with an error ({status})"))
                .use_markup(false)
                .button_label("Show Log")
                .action_name("app.log")
                .action_target(&id.to_variant())
                .build();
            self.toasts.add_toast(toast);
            return;
        }
        if offline {
            return self.show_offline(id, &name);
        }
        let dialog = adw::AlertDialog::new(
            Some(&format!("{name} Closed Right Away")),
            Some(&format!(
                "It ended with an error ({status}). The sandbox may be blocking something it \
                 needs. You can try once with fewer restrictions; this isn't saved.{}",
                match without_steam {
                    _ if protected =>
                        "\n\nMore likely, it needs Steam: it has Steam's copy protection. Then \
                         turn off “Start without Steam”.",
                    true => "\n\nIt may also need Steam. Then turn off “Start without Steam”.",
                    false => "",
                }
            )),
        );
        dialog.add_responses(&[("close", "Close"), ("log", "Show Log")]);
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
                "log" => return crate::log::show(&this, id.clone()),
                _ => return,
            };
            let sandbox = SandboxLayer {
                mode: Some(mode),
                ..Default::default()
            };
            let once = Once {
                sandbox,
                ..Default::default()
            };
            this.launch(id.clone(), once);
        });
        self.present();
        dialog.present(Some(&self.window));
    }

    /// Only offer the one permission that it seems to need.
    fn show_offline(self: &Rc<Self>, id: String, name: &str) {
        let dialog = adw::AlertDialog::new(
            Some(&format!("{name} May Need the Network")),
            Some(
                "It ended with an error after it tried to go online, which its sandbox doesn't \
                 allow. You can try once with network; this isn't saved.",
            ),
        );
        dialog.add_responses(&[
            ("close", "Close"),
            ("log", "Show Log"),
            ("network", "Try With Network"),
        ]);
        dialog.set_close_response("close");
        dialog.set_response_appearance("network", adw::ResponseAppearance::Suggested);
        let this = self.clone();
        dialog.connect_response(None, move |_, response| match response {
            "log" => crate::log::show(&this, id.clone()),
            "network" => {
                let sandbox = SandboxLayer {
                    allow: vec![Permission::Network],
                    ..Default::default()
                };
                let once = Once {
                    sandbox,
                    ..Default::default()
                };
                this.launch(id.clone(), once);
            }
            _ => {}
        });
        self.present();
        dialog.present(Some(&self.window));
    }

    /// The sandbox has nothing to do with it, so don't offer to weaken it.
    fn show_missing(
        self: &Rc<Self>,
        id: String,
        name: &str,
        missing: &[String],
        without_steam: bool,
    ) {
        let verbs: BTreeSet<&str> = missing.iter().filter_map(|m| exe::component(m)).collect();
        let verbs: Vec<String> = verbs.into_iter().map(String::from).collect();
        let mut text = format!(
            "It needs {}, which {} not there.",
            missing.join(", "),
            if missing.len() == 1 { "is" } else { "are" }
        );
        text += match verbs.is_empty() {
            true => " It may be a part of the game or of something the game needs.",
            false => " You can install it as a Windows component.",
        };
        if without_steam {
            text += "\n\nIt may also need Steam. Then turn off “Start without Steam”.";
        }
        let dialog = adw::AlertDialog::new(Some(&format!("{name} Couldn't Start")), Some(&text));
        dialog.add_responses(&[("close", "Close"), ("log", "Show Log")]);
        dialog.set_close_response("close");
        if !verbs.is_empty() {
            dialog.add_response("install", "Choose Components");
            dialog.set_response_appearance("install", adw::ResponseAppearance::Suggested);
        }
        let this = self.clone();
        dialog.connect_response(None, move |_, response| match response {
            "install" => crate::components::show_with(&this, id.clone(), verbs.clone()),
            "log" => crate::log::show(&this, id.clone()),
            _ => {}
        });
        self.present();
        dialog.present(Some(&self.window));
    }

    pub fn show_error(&self, heading: &str, body: &str) {
        let dialog = adw::AlertDialog::new(Some(heading), Some(body));
        dialog.add_response("close", "Close");
        self.present();
        dialog.present(Some(&self.window));
    }
}

/// Changes for a single start, which are not saved.
#[derive(Clone, Default)]
pub struct Once {
    pub sandbox: SandboxLayer,
    pub detailed_log: bool,
}

/// Ways to add games from this computer: the label and the action.
const FROM_FILES: [(&str, &str); 2] = [
    ("Add Game", "app.add-game"),
    ("Install from Setup File", "app.install-game"),
];

/// The same for each store that is switched on.
fn from_stores(settings: &Global) -> Vec<(String, String)> {
    let stores = settings.stores().into_iter();
    stores
        .map(|store| {
            let label = add::import_title(store);
            (label, format!("app.import::{}", store.key()))
        })
        .collect()
}

/// Go to a text field, and keep what is in it. `grab_focus` would select all of
/// it, so that the next letter replaces it.
fn focus_text(search: &gtk::SearchEntry) {
    if let Some(text) = search.delegate().and_downcast::<gtk::Text>() {
        text.grab_focus_without_selecting();
    }
}

fn fill_add_menu(menu: &gio::Menu, settings: &Global) {
    menu.remove_all();
    let files = gio::Menu::new();
    for (label, action) in FROM_FILES {
        files.append(Some(label), Some(action));
    }
    menu.append_section(None, &files);
    let stores = gio::Menu::new();
    for (label, action) in from_stores(settings) {
        stores.append(Some(&label), Some(&action));
    }
    // Without any store there should be no heading either.
    if stores.n_items() > 0 {
        menu.append_section(Some("Stores"), &stores);
    }
}

/// The banner and buttons for an empty library.
fn first_steps(host: &Host) -> gtk::Box {
    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .halign(gtk::Align::Center)
        .build();
    buttons.append(&look::banner());
    let title = gtk::Label::builder()
        .label("No Games Yet")
        .css_classes(["title-2"])
        .margin_top(24)
        .margin_bottom(12)
        .build();
    buttons.append(&title);
    let settings = Library::new(host).global().unwrap_or_default();
    let files = FROM_FILES.map(|(label, action)| (label.to_string(), action.to_string()));
    let ways = files.into_iter().chain(from_stores(&settings));
    // Nothing for Windows works without it.
    let proton = proton::installed(host).is_empty() || proton_builds::needs_runtime(host);
    let proton = proton.then(|| {
        let label = "Set Up Proton for Windows Games";
        (label.to_string(), "app.preferences::Proton".to_string())
    });
    let ways = ways.chain(proton);
    for (i, (label, action)) in ways.enumerate() {
        let style = if i == 0 { "suggested-action" } else { "flat" };
        let button = gtk::Button::builder()
            .label(label)
            .css_classes(["pill", style])
            .halign(gtk::Align::Center)
            .build();
        // Unlike `action_name`, this understands the value after `::`.
        button.set_detailed_action_name(&action);
        buttons.append(&button);
    }
    buttons
}

/// Runs on a worker thread and returns once the game has ended.
fn play(host: &Host, id: &str, once: &Once, stop: &AtomicBool) -> Result<Outcome> {
    let library = Library::new(host);
    let mut game = library.get(id)?;
    if once.detailed_log {
        log::add_details(&mut game);
    }
    let mut plan = launch::plan(host, &library.global()?, &game, &once.sandbox)?;
    // Steam starts its games itself, so there is nothing to see.
    if game.runner != Runner::Steam {
        let date = glib::DateTime::now_local().and_then(|d| d.format("%F %T"));
        let date = date.map(String::from).unwrap_or_default();
        plan.log = Some(log::start(host, &game, &plan, &date)?);
    }
    let proton_not_kept = plan.keep_proton().err().map(|e| format!("{e:#}"));
    let start = Instant::now();
    let status = match game.steam_app() {
        Some(appid) => plan.run_in_steam(host, appid, stop),
        None => plan.run_until(stop),
    };
    let duration = start.elapsed();
    let missing = match &status {
        Ok(status) => exe::missing_libraries(host, &game, *status),
        Err(_) => Vec::new(),
    };
    if let Some(path) = &plan.log {
        if !missing.is_empty() {
            let _ = log::note(path, &format!("Missing: {}", missing.join(", ")));
        }
        let seconds = duration.as_secs();
        let text = match &status {
            Ok(status) => format!("Ended after {seconds} s ({status})"),
            Err(e) => format!("Failed after {seconds} s: {e:#}"),
        };
        let _ = log::note(path, &text);
    }
    let no_backup = match &status {
        Ok(_) => backup::automatic(host, id, Reason::Played).err(),
        Err(_) => None,
    };
    let no_backup = no_backup.map(|e| format!("{e:#}"));
    if let (Some(path), Some(problem)) = (&plan.log, &no_backup) {
        let _ = log::note(path, &format!("No backup of the saves: {problem}"));
    }
    let failed = status.as_ref().is_ok_and(|s| !s.success());
    let is_offline = plan.policy.mode != Mode::Off && !plan.policy.allows(Permission::Network);
    let log = plan.log.as_ref().filter(|_| failed && is_offline);
    let log = log.and_then(|path| std::fs::read(path).ok());
    let offline = log.is_some_and(|l| doctor::wanted_network(&String::from_utf8_lossy(&l)));
    let without_steam = without_steam::is_on(&game);
    let program = game.exe.as_ref().map(|exe| host.expand(exe));
    Ok(Outcome {
        without_steam,
        protected: without_steam && program.is_some_and(|p| exe::is_steam_protected(&p)),
        missing,
        no_backup,
        proton_not_kept,
        offline,
        name: game.name,
        mode: match game.runner {
            // This was only about Steam itself, which has no sandbox.
            Runner::Steam => Mode::Off,
            _ => plan.policy.mode,
        },
        status: status?,
        duration,
    })
}

pub fn runner_label(runner: Runner) -> &'static str {
    match runner {
        Runner::Native => "Native",
        Runner::Wine => "Wine",
        Runner::Proton => "Proton",
        Runner::Steam => "Steam",
    }
}

fn sort_label(sort: Sort) -> &'static str {
    match sort {
        Sort::Name => "Name",
        Sort::LastPlayed => "Last Played",
        Sort::PlayTime => "Most Played",
        Sort::Added => "Date Added",
    }
}

pub fn profile_label(profile: Profile) -> &'static str {
    match profile {
        Profile::Strict => "Strict",
        Profile::Relaxed => "Relaxed",
        Profile::Custom => "Custom",
        Profile::Off => "Off",
    }
}
