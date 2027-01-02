//! The details page: a tab each for general things, launching, the sandbox and
//! storage.

use crate::backups::{Backups, ask_without};
use crate::game_store::StoreTab;
use crate::saves::Saves;
use crate::settings::{
    Editor, Tabs, fill_text, join_args, opening_row, save_when_done, split_args,
};
use crate::steam_line::SteamLine;
use crate::tag_icon::TagIcons;
use crate::trash::{NoTrash, ask_delete, trash};
use crate::window::{Window, runner_label};
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::{Context, Result, bail};
use asterism_core::art::Kind;
use asterism_core::backup::NoBackup;
use asterism_core::config::{Game, Runner};
use asterism_core::delete::delete;
use asterism_core::host::Host;
use asterism_core::library::{Library, Part, Scope, same_tag};
use asterism_core::shortcut::{self, Place};
use asterism_core::{art, backup, gather, launch, prefix, steam, tags, tricks, without_steam};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

/// What the button of a tag shows.
#[derive(PartialEq)]
struct TagLook {
    name: String,
    icon: Option<String>,
    /// The same icon can look different then.
    system_icons: bool,
    /// The icon can come back, for example when its file does.
    missing: bool,
    /// Whether the game has the tag.
    on: bool,
}

pub struct GamePage {
    id: String,
    host: Host,
    /// `Weak`, because the window already owns this page.
    owner: Weak<Window>,
    page: adw::NavigationPage,
    stack: adw::ViewStack,
    /// Around the banner, which is replaced when the artwork changes.
    banner: adw::Bin,
    /// The places for the cover, the banner and the icon in use.
    artwork: [(Kind, adw::Bin); 3],
    play: gtk::Button,
    name: adw::EntryRow,
    args: adw::EntryRow,
    /// What the two text rows were last filled with, so that a refresh does
    /// not wipe text that is being typed.
    loaded: RefCell<(String, String)>,
    settings: Rc<Editor>,
    /// Only for games that Steam starts.
    steam_line: Option<SteamLine>,
    /// Only for games whose saves the sandbox can hide.
    saves: Option<Saves>,
    /// Not for games that Steam starts.
    backups: Option<Rc<Backups>>,
    /// Only for games from a store.
    store: Option<Rc<StoreTab>>,
    /// Leads to the Windows components; not for native games.
    tricks: adw::ActionRow,
    program: adw::SwitchRow,
    played: adw::ActionRow,
    last_played: adw::ActionRow,
    /// Those that this computer has a folder for.
    shortcuts: Vec<(Place, adw::SwitchRow)>,
    /// A button for every tag in the library, pressed if this game has it.
    tags: gtk::FlowBox,
    /// `None` until they are filled in for the first time.
    shown_tags: RefCell<Option<Vec<TagLook>>>,
    tag_group: adw::PreferencesGroup,
    remove: gtk::Button,
    /// Set while `refresh` changes widgets, so that they don't save again.
    updating: Cell<bool>,
}

impl GamePage {
    pub fn new(owner: &Rc<Window>, host: Host, id: String) -> Result<Rc<Self>> {
        let game = Library::new(&host).get(&id)?;
        let tabs = Tabs::new();
        let content = tabs.add("General", "dialog-information-symbolic");

        let banner = adw::Bin::new();
        let banner_group = adw::PreferencesGroup::new();
        banner_group.add(&banner);
        content.add(&banner_group);
        // An empty group would still leave a gap.
        banner
            .bind_property("visible", &banner_group, "visible")
            .sync_create()
            .build();

        let general = adw::PreferencesGroup::builder().title("Game").build();
        let name = adw::EntryRow::builder().title("Name").build();
        let args = adw::EntryRow::builder().title("Launch arguments").build();
        general.add(&name);
        let program = adw::SwitchRow::builder()
            .title("This is a program, not a game")
            .subtitle("Listed under Programs instead")
            .build();
        general.add(&program);
        content.add(&general);
        let (artwork_group, artwork) = artwork_tiles(owner, &id);
        content.add(&artwork_group);

        let manage = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Create, rename, hide or delete tags")
            .css_classes(["flat"])
            .action_name("app.preferences")
            .action_target(&"Tags".to_variant())
            .build();
        let tag_group = adw::PreferencesGroup::builder()
            .title("Tags")
            .description("Click a tag to add or remove it")
            .header_suffix(&manage)
            .build();
        let tags = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(20)
            .column_spacing(6)
            .row_spacing(6)
            .build();
        tag_group.add(&tags);
        content.add(&tag_group);
        let shortcut_group = adw::PreferencesGroup::builder().title("Shortcuts").build();
        let mut shortcuts = Vec::new();
        for (place, title) in [
            (Place::Menu, "In the app menu"),
            (Place::Desktop, "On the desktop"),
        ] {
            if shortcut::folder(&host, place).is_some() {
                let row = adw::SwitchRow::builder().title(title).build();
                shortcut_group.add(&row);
                shortcuts.push((place, row));
            }
        }
        content.add(&shortcut_group);
        let info = adw::PreferencesGroup::builder()
            .title("Information")
            .build();
        let played = info_row("Play time", "");
        let last_played = info_row("Last played", "");
        info.add(&played);
        info.add(&last_played);
        info.add(&info_row("Runs with", runner_label(game.runner)));
        if let Some(exe) = &game.exe {
            info.add(&info_row(
                "Program",
                &host.expand(exe).display().to_string(),
            ));
        }
        if let Some(appid) = game.appid {
            info.add(&info_row("Steam app ID", &appid.to_string()));
        }
        content.add(&info);
        if game.runner != Runner::Steam {
            let log = opening_row("Log", "What the game printed the last time it ran");
            log.set_detailed_action_name(&format!("app.log::{id}"));
            let group = adw::PreferencesGroup::builder()
                .title("Troubleshooting")
                .build();
            group.add(&log);
            let doctor = opening_row("Check for problems", "Whether everything it needs is there");
            doctor.set_detailed_action_name(&format!("app.doctor::{id}"));
            group.add(&doctor);
            content.add(&group);
        }

        let settings = Editor::new(owner, Scope::Game(id.clone()), Some(game.runner));
        let steam_line = game.steam_app();
        let steam_line = steam_line.map(|appid| SteamLine::new(owner, &tabs, appid));
        let warnings = steam_line.as_ref().map(|line| &line.warnings);
        let exe = game.exe.as_ref().filter(|_| game.runner != Runner::Steam);
        let exe = exe.map(|exe| crate::program::row(owner, &id, &host.expand(exe)));
        tabs.add_launch(
            &settings,
            exe.as_ref(),
            Some(&args),
            warnings.map(|w| &w[0]),
        );
        let tricks = opening_row("Install components", "");
        tricks.set_detailed_action_name(&format!("app.components::{id}"));
        let components = tricks::applies(&host, &game).then(|| {
            let group = adw::PreferencesGroup::builder().title("Components").build();
            group.add(&tricks);
            group
        });
        tabs.add_wine(&settings, components.as_ref());
        tabs.add_performance(&settings, warnings.map(|w| &w[1]));
        let saves = Saves::new(owner, &game);
        let saves_group = saves.as_ref().map(|s| &s.group);
        tabs.add_sandbox(&settings, warnings.map(|w| &w[2]), saves_group);
        let backups = backup::applies(&game).then(|| {
            let page = tabs.add("Backups", "asterism-save-symbolic");
            Backups::new(owner, &game, &page)
        });
        let storage = tabs.add("Storage", "drive-harddisk-symbolic");
        fill_storage(owner, &game, &storage);
        let store = game.origin().map(|origin| {
            let page = tabs.add(origin.store.source().name(), "asterism-store-symbolic");
            // For games from Steam. What the store itself says goes below.
            let without_steam = crate::without_steam::group(owner, &game);
            let line = steam_line.iter().flat_map(|l| [&l.group, &l.own]);
            for group in without_steam.iter().chain(line) {
                page.add(group);
            }
            StoreTab::new(owner, &id, origin, page)
        });

        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove")
            .valign(gtk::Align::Center)
            .css_classes(["destructive-action"])
            .build();
        let remove_row = adw::ActionRow::builder()
            .title("Remove from the library")
            .subtitle("You are asked before anything is deleted")
            .build();
        remove_row.add_suffix(&remove);
        let remove_group = adw::PreferencesGroup::builder().title("Library").build();
        remove_group.add(&remove_row);
        content.add(&remove_group);

        let play = gtk::Button::new();
        tabs.header.pack_end(&play);
        tabs.header.pack_end(&owner.downloads().button(owner));

        let this = Rc::new(Self {
            id,
            host,
            owner: Rc::downgrade(owner),
            page: tabs.page(&game.name),
            stack: tabs.stack,
            banner,
            artwork,
            play,
            name,
            args,
            loaded: RefCell::default(),
            settings,
            steam_line,
            saves,
            backups,
            store,
            tricks,
            program,
            played,
            last_played,
            shortcuts,
            tags,
            shown_tags: RefCell::default(),
            tag_group,
            remove,
            updating: Cell::new(false),
        });
        this.connect();
        Ok(this)
    }

    fn connect(self: &Rc<Self>) {
        // Callbacks hold a weak reference: the page owns the widget, which
        // owns the callback, and a strong one would close that circle.
        let weak = Rc::downgrade(self);
        save_when_done(&self.name, move |row| {
            weak.upgrade()
                .is_some_and(|this| this.save(|l| l.set_name(&this.id, &row.text())))
        });
        let weak = Rc::downgrade(self);
        save_when_done(&self.args, move |row| {
            weak.upgrade()
                .is_some_and(|this| this.save(|l| l.set_args(&this.id, split_args(&row.text())?)))
        });
        let weak = Rc::downgrade(self);
        self.program.connect_active_notify(move |row| {
            with(&weak, |this| {
                this.save(|l| l.set_program(&this.id, row.is_active()));
            });
        });
        for (place, row) in &self.shortcuts {
            let (weak, place) = (Rc::downgrade(self), *place);
            row.connect_active_notify(move |row| {
                with(&weak, |this| {
                    this.save(|_| shortcut::set(&this.host, &this.id, place, row.is_active()));
                });
            });
        }
        // Start on Play instead of the name, where a stray key would edit it.
        let play = self.play.clone();
        self.page.connect_shown(move |_| {
            play.grab_focus();
        });
        let weak = Rc::downgrade(self);
        self.remove
            .connect_clicked(move |_| with(&weak, |this| this.confirm_remove()));
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn show_tab(&self, name: &str) {
        self.stack.set_visible_child_name(name);
    }

    /// The name of the tab that is open.
    pub fn tab(&self) -> Option<glib::GString> {
        self.stack.visible_child_name()
    }

    pub fn widget(&self) -> &adw::NavigationPage {
        &self.page
    }

    /// Show the current settings; false if the game can no longer be read.
    pub fn refresh(self: &Rc<Self>, running: bool, stoppable: bool) -> bool {
        self.updating.set(true);
        let result = self.fill(running, stoppable);
        self.updating.set(false);
        result.is_ok()
    }

    /// What is in use, also if it is Steam's or from the game's program.
    fn show_artwork(&self, game: &Game) {
        for (kind, place) in &self.artwork {
            let (kind, place, owner) = (*kind, place.downgrade(), self.owner.clone());
            let (host, game) = (self.host.clone(), game.clone());
            // An icon may have to be read from a large program first.
            let path = gio::spawn_blocking(move || art::find(&host, &game, kind));
            glib::spawn_future_local(async move {
                let path = path.await.ok().flatten();
                if let (Some(place), Some(owner)) = (place.upgrade(), owner.upgrade()) {
                    place.set_child(Some(&artwork_frame(&owner, kind, path.as_deref())));
                }
            });
        }
    }

    fn fill(self: &Rc<Self>, running: bool, stoppable: bool) -> Result<()> {
        let library = Library::new(&self.host);
        let game = library.get(&self.id)?;

        self.page.set_title(&game.name);
        let banner = art::find(&self.host, &game, art::Kind::Banner);
        self.banner.set_visible(banner.is_some());
        if let (Some(path), Some(owner)) = (banner, self.owner.upgrade()) {
            let frame = crate::art::frame(-1, 180);
            owner.images().show(&frame, &path);
            self.banner.set_child(Some(&frame));
        }
        self.show_artwork(&game);
        let (label, action, style) = match (running, stoppable) {
            (false, _) => ("Play", Some("app.launch"), "suggested-action"),
            (true, true) => ("Stop", Some("app.stop"), "destructive-action"),
            // Being installed or moved.
            (true, false) => ("Busy", None, "flat"),
        };
        self.play.set_label(label);
        self.play.set_css_classes(&[style]);
        self.play
            .set_action_target_value(Some(&self.id.to_variant()));
        self.play.set_action_name(action);
        self.play.set_sensitive(action.is_some());
        self.remove.set_sensitive(!running);

        let problem = tricks::problem(&self.host, &game);
        // Stays open to a look while they are being installed.
        self.tricks.set_sensitive(problem.is_none());
        let text = match tricks::deleted(&self.host, &game).len() {
            0 => "Fonts, runtimes and settings that some games need",
            _ => "Those from the old prefix are missing, and already ticked for you",
        };
        self.tricks.set_subtitle(problem.as_deref().unwrap_or(text));

        let args = join_args(&game.args);
        let mut loaded = self.loaded.borrow_mut();
        if loaded.0 != game.name {
            fill_text(&self.name, &game.name);
        }
        if loaded.1 != args {
            fill_text(&self.args, &args);
        }
        *loaded = (game.name.clone(), args);
        drop(loaded);

        self.program.set_active(game.program);
        for (place, row) in &self.shortcuts {
            row.set_active(shortcut::exists(&self.host, &self.id, *place));
        }
        self.fill_tags(library.sorted_tags()?, &game.tags);
        let play = library.play_time(&game);
        let total = play.total().unwrap_or("Not played yet".into());
        self.played.set_subtitle(&total);
        self.last_played.set_subtitle(&match play.last_played {
            0 => "Never".into(),
            time => day(time),
        });
        if let Some(line) = &self.steam_line {
            line.refresh(&self.host, &self.id);
        }
        if let Some(saves) = &self.saves {
            saves.refresh(&self.host)?;
        }
        if let Some(backups) = &self.backups {
            backups.refresh(running);
        }
        if let Some(store) = &self.store {
            store.refresh();
        }
        self.settings.refresh()
    }

    fn fill_tags(self: &Rc<Self>, all: Vec<String>, own: &[String]) {
        let settings = Library::new(&self.host).global().unwrap_or_default();
        let on = |tag: &str| own.iter().any(|t| same_tag(t, tag));
        let owner = self.owner.upgrade();
        let icons = owner.map(|owner| TagIcons::new(&owner, &settings));
        let look = |tag: &String| {
            let icon = tags::icon(&settings, tag);
            let problem = icon.and_then(|icon| icons.as_ref()?.problem(icon));
            TagLook {
                name: tag.clone(),
                icon: icon.map(String::from),
                system_icons: settings.system_icons,
                missing: problem.is_some(),
                on: on(tag),
            }
        };
        // New buttons would take the focus away from the one that was just used.
        let looks = Some(all.iter().map(look).collect::<Vec<_>>());
        if *self.shown_tags.borrow() == looks {
            return;
        }
        self.shown_tags.replace(looks);
        while let Some(chip) = self.tags.child_at_index(0) {
            self.tags.remove(&chip);
        }
        self.tag_group.set_description(Some(match all.is_empty() {
            true => "No tags yet; create them with the pencil button",
            false => "Click a tag to add or remove it",
        }));
        for tag in all {
            let content = gtk::Box::builder().spacing(6).build();
            if let (Some(icons), Some(icon)) = (&icons, tags::icon(&settings, &tag)) {
                content.append(&icons.image(Some(icon)));
            }
            content.append(&gtk::Label::new(Some(&tag)));
            let chip = gtk::ToggleButton::builder()
                .child(&content)
                .active(on(&tag))
                .css_classes(["asterism-chip"])
                .build();
            let weak = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                with(&weak, |this| {
                    for look in this.shown_tags.borrow_mut().iter_mut().flatten() {
                        if look.name == tag {
                            look.on = chip.is_active();
                        }
                    }
                    this.save(|l| match chip.is_active() {
                        true => l.add_tag(&this.id, &tag),
                        false => l.remove_tag(&this.id, &tag),
                    });
                });
            });
            // The button can be focused, so its place in the box shouldn't be.
            let child = gtk::FlowBoxChild::builder()
                .child(&chip)
                .focusable(false)
                .build();
            self.tags.append(&child);
        }
    }

    fn confirm_remove(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let library = Library::new(&self.host);
        let found = library.get(&self.id).and_then(|game| {
            let folder = launch::data_dir(&self.host, &game);
            let options = game.steam_app();
            let options = options.and_then(|appid| steam::launch_options(&self.host, appid));
            let in_steam = options.is_some_and(|o| steam::uses_asterism(&o));
            Ok((folder, library.leftovers(&self.id)?, in_steam))
        });
        let (folder, leftovers, in_steam) = match found {
            Ok(found) => found,
            Err(e) => return owner.show_error("Can't Read the Game", &format!("{e:#}")),
        };
        let name = self.page.title().to_string();
        let mut text =
            "Its settings are deleted. All other files stay, unless you tick them below."
                .to_string();
        if in_steam {
            text += "\n\nIts launch options in Steam still contain Asterism. The game starts \
                     anyway, but take that out before you uninstall Asterism.";
        }
        let scattered = gather::scattered(&self.host, &self.id);
        if !scattered.is_empty() {
            text = "Its settings are deleted. Moving this game was interrupted, so its files stay \
                    where they are. Look for them in:"
                .into();
            for folder in scattered {
                text += &format!("\n{}", folder.display());
            }
        }
        let dialog = adw::AlertDialog::new(Some(&format!("Remove {name}?")), Some(&text));
        let group = adw::PreferencesGroup::builder()
            .title("Move to Trash")
            .description(format!(
                "From {}. Saves are usually in the prefix or the private home, but some games \
                 keep them with the game files.",
                folder.display()
            ))
            .build();
        let mut choices = Vec::new();
        for leftover in leftovers {
            let check = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(match (leftover.part, leftover.holds_game) {
                (Part::Game, _) => "Game files",
                (Part::Prefix, false) => "Prefix",
                (Part::Prefix, true) => "Prefix, with the game in it",
                (Part::Home, false) => "Private home",
                (Part::Home, true) => "Private home, with the game in it",
                (Part::Extras, _) => "Extras",
                (Part::Other, false) => "Other files",
                (Part::Other, true) => "Other files, with the game in them",
            });
            // The group already names the folder that has most of them.
            match leftover.path.strip_prefix(&folder) {
                Ok(name) if leftover.part == Part::Other => {
                    row.set_subtitle(&name.display().to_string());
                }
                Ok(_) => {}
                Err(_) => row.set_subtitle(&leftover.path.display().to_string()),
            }
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            show_size(&row, &leftover.path);
            group.add(&row);
            let saves = match leftover.part {
                Part::Prefix => prefix::saves(&leftover.path),
                _ => Ok(Default::default()),
            };
            // Also if they can't be read: then nothing is deleted by accident.
            let keep = has_saves(&saves).then(|| {
                let keep = adw::SwitchRow::builder()
                    .use_markup(false)
                    .title("Keep the saves in it")
                    .subtitle(saves_text(&saves))
                    .active(true)
                    .build();
                check
                    .bind_property("active", &keep, "sensitive")
                    .sync_create()
                    .build();
                group.add(&keep);
                keep
            });
            choices.push((check, keep, leftover.path));
        }
        if !choices.is_empty() {
            dialog.set_extra_child(Some(&group));
        }
        dialog.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        let (this, window) = (self.clone(), owner.gtk_window().clone());
        dialog.connect_response(Some("remove"), move |_, _| {
            // Trash first: if that fails, the game is still there to retry.
            let (mut rest, mut failed) = (Vec::new(), Vec::new());
            for (_, keep, path) in choices.iter().filter(|(check, ..)| check.is_active()) {
                let keep = keep.as_ref().is_some_and(|k| k.is_active());
                let result = match keep {
                    true => prefix::trash_but_saves(path, trash),
                    false => trash(path),
                };
                match result.map_err(|e| e.downcast::<NoTrash>()) {
                    Ok(()) => {}
                    Err(Ok(e)) => {
                        rest.push((path.clone(), keep));
                        failed.push(e);
                    }
                    Err(Err(e)) => {
                        return owner.show_error("Couldn't Move to Trash", &format!("{e:#}"));
                    }
                }
            }
            if failed.is_empty() {
                return this.remove(&owner, &name);
            }
            let note = match rest.iter().any(|(_, keep)| *keep) {
                true => "The saves in the prefix are kept.",
                false => "",
            };
            let (this, window, name) = (this.clone(), owner.clone(), name.clone());
            ask_delete(&owner, &failed, note, move || {
                this.delete_and_remove(&window, name, rest);
            });
        });
        dialog.present(Some(&window));
    }

    /// Delete files for good, then remove the game. With `true`, the path is a
    /// prefix that keeps its saves.
    fn delete_and_remove(
        self: &Rc<Self>,
        owner: &Rc<Window>,
        name: String,
        files: Vec<(PathBuf, bool)>,
    ) {
        if owner.is_busy(&self.id) {
            return owner.show_error("Couldn't Delete", "Not possible while the game is running.");
        }
        let (host, id) = (self.host.clone(), self.id.clone());
        let done = owner.work(&self.id, move || {
            let _lock = launch::lock_out(&host, &id)?;
            files.iter().try_for_each(|(path, keep)| match keep {
                true => prefix::delete_but_saves(path),
                false => delete(path),
            })
        });
        let (this, owner) = (self.clone(), owner.clone());
        glib::spawn_future_local(async move {
            match done.await {
                Ok(()) => this.remove(&owner, &name),
                Err(e) => {
                    owner.changed();
                    owner.show_error("Couldn't Delete", &format!("{e:#}"));
                }
            }
        });
    }

    fn remove(&self, owner: &Rc<Window>, name: &str) {
        match Library::new(&self.host).remove(&self.id) {
            Ok(()) => owner.removed(name),
            Err(e) => owner.show_error("Couldn't Remove the Game", &format!("{e:#}")),
        }
    }

    /// Save a change and show the result, unless `refresh` caused the change.
    /// True if it was saved.
    fn save(self: &Rc<Self>, change: impl FnOnce(&Library) -> Result<()>) -> bool {
        if self.updating.get() {
            return false;
        }
        let result = change(&Library::new(&self.host));
        let Some(owner) = self.owner.upgrade() else {
            return false;
        };
        let saved = result.is_ok();
        if let Err(e) = result {
            owner.show_error("Couldn't Save", &format!("{e:#}"));
        }
        owner.clone().after_click(move || owner.changed());
        saved
    }
}

/// Run `action` if the page still exists.
fn with(weak: &Weak<GamePage>, action: impl FnOnce(&Rc<GamePage>)) {
    if let Some(page) = weak.upgrade() {
        action(&page);
    }
}

/// A tile each for the cover, the banner and the icon. Clicking one opens the
/// dialog for choosing another picture.
fn artwork_tiles(owner: &Rc<Window>, id: &str) -> (adw::PreferencesGroup, [(Kind, adw::Bin); 3]) {
    let line = gtk::Box::builder().spacing(6).build();
    let tiles = [
        (Kind::Cover, "Cover"),
        (Kind::Banner, "Banner"),
        (Kind::Icon, "Icon"),
    ];
    let tiles = tiles.map(|(kind, name)| {
        let place = adw::Bin::builder()
            .vexpand(true)
            .valign(gtk::Align::Center)
            .build();
        place.set_child(Some(&artwork_frame(owner, kind, None)));
        let label = gtk::Label::builder()
            .label(name)
            .css_classes(["caption", "dim-label"])
            .build();
        let tile = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .build();
        tile.append(&place);
        tile.append(&label);
        let button = gtk::Button::builder()
            .child(&tile)
            .tooltip_text(format!("Choose another {}", name.to_lowercase()))
            // The banner gets the space that the others leave.
            .hexpand(kind == Kind::Banner)
            .css_classes(["flat"])
            .build();
        let (owner, id) = (Rc::downgrade(owner), id.to_string());
        button.connect_clicked(move |_| {
            if let Some(owner) = owner.upgrade() {
                crate::art::choose_kind(&owner, &id, kind);
            }
        });
        line.append(&button);
        (kind, place)
    });
    let group = adw::PreferencesGroup::builder()
        .title("Artwork")
        .description("Click a picture to choose another one")
        .build();
    group.add(&line);
    (group, tiles)
}

/// A small picture, or a plus sign if there is none.
fn artwork_frame(owner: &Window, kind: Kind, path: Option<&Path>) -> gtk::Overlay {
    let (width, height) = match kind {
        Kind::Cover => (80, 120),
        Kind::Banner => (-1, 120),
        Kind::Icon => (96, 96),
    };
    let Some(path) = path else {
        let frame = crate::art::frame(width, height);
        frame.add_overlay(&gtk::Image::from_icon_name("list-add-symbolic"));
        return frame;
    };
    // Icons have their own shape, and nothing behind it.
    let frame = match kind {
        Kind::Icon => crate::art::bare_frame(width, height),
        _ => crate::art::frame(width, height),
    };
    match kind {
        Kind::Cover => owner.images().show_cover(&frame, path),
        _ => owner.images().show(&frame, path),
    }
    frame
}

/// "Today", "Yesterday" or a date.
pub fn day(seconds: u64) -> String {
    let then = glib::DateTime::from_unix_local(seconds as i64);
    let (Ok(then), Ok(now)) = (then, glib::DateTime::now_local()) else {
        return String::new();
    };
    let date = |d: &glib::DateTime| d.format("%x").map(String::from).unwrap_or_default();
    let yesterday = now.add_days(-1).map(|d| date(&d)).unwrap_or_default();
    match date(&then) {
        d if d == date(&now) => "Today".into(),
        d if d == yesterday => "Yesterday".into(),
        d => d,
    }
}

pub fn info_row(title: &str, text: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(text);
    row.set_subtitle_selectable(true);
    // Shows the text as the important part, not the title.
    row.add_css_class("property");
    row
}

/// A row that moves the files of a game.
fn move_group(
    owner: &Rc<Window>,
    game: &Game,
    row: adw::ActionRow,
    action: fn(&Rc<Window>, &str),
) -> adw::PreferencesGroup {
    let (owner, id) = (Rc::downgrade(owner), game.id.clone());
    row.connect_activated(move |_| {
        if let Some(owner) = owner.upgrade() {
            action(&owner, &id);
        }
    });
    let group = adw::PreferencesGroup::builder().title("Move Files").build();
    group.add(&row);
    group
}

/// What the Storage tab has to look up.
struct Files {
    interrupted: bool,
    gathered: bool,
    can_put_back: bool,
    not_resettable: Option<&'static str>,
}

/// Look in the background, because the game can be on a slow drive.
fn fill_storage(owner: &Rc<Window>, game: &Game, page: &adw::PreferencesPage) {
    let look = gio::spawn_blocking({
        let (host, game) = (owner.host().clone(), game.clone());
        move || Files {
            interrupted: gather::is_interrupted(&host, &game.id),
            gathered: gather::is_gathered(&host, &game),
            can_put_back: gather::installed_at(&host, &game).is_some(),
            not_resettable: prefix::not_resettable(&host, &game),
        }
    });
    let (owner, page, game) = (Rc::downgrade(owner), page.downgrade(), game.clone());
    glib::spawn_future_local(async move {
        let Ok(files) = look.await else { return };
        let (Some(owner), Some(page)) = (owner.upgrade(), page.upgrade()) else {
            return;
        };
        match files_groups(&owner, &game, &files) {
            Ok(groups) => groups.iter().for_each(|group| page.add(group)),
            Err(e) => owner.show_error("Can't Show Where the Files Are", &format!("{e:#}")),
        }
    });
}

/// Where everything is, with buttons to open it.
fn files_groups(
    owner: &Rc<Window>,
    game: &Game,
    files: &Files,
) -> Result<Vec<adw::PreferencesGroup>> {
    let host = owner.host();
    let mut groups = Vec::new();
    let group = adw::PreferencesGroup::builder().title("Locations").build();
    let mut entries: Vec<(&str, PathBuf)> = Vec::new();
    if let Some(exe) = &game.exe {
        let exe = host.expand(exe);
        let folder = exe.parent().context("`exe` has no parent directory")?;
        entries.push(("Game folder", folder.to_path_buf()));
    }
    if matches!(game.runner, Runner::Wine | Runner::Proton) {
        entries.push(("Prefix", launch::prefix_dir(host, game)));
    }
    // Games that Steam starts only have one if they use the sandbox.
    let private_home = launch::data_dir(host, game).join("home");
    if game.runner != Runner::Steam || private_home.is_dir() {
        entries.push(("Private home", private_home));
    }
    entries.push(("Settings file", Library::new(host).path(&game.id)?));
    if !matches!(game.runner, Runner::Steam) {
        if files.interrupted {
            // The others can be in two places, or missing.
            entries.retain(|(title, _)| *title == "Settings file");
            let row = opening_row(
                "Finish moving this game",
                "This was interrupted. The game can't start until it is finished.",
            );
            groups.push(move_group(owner, game, row, crate::gather::ask));
        } else if files.gathered {
            // One entry says it all; the subfolders have obvious names.
            entries.retain(|(title, _)| *title == "Settings file");
            entries.insert(0, ("Game, prefix and saves", launch::data_dir(host, game)));
            if files.can_put_back {
                let row = opening_row(
                    "Put the game back where it was installed",
                    "Some games can't update themselves from where it is now. Everything stays \
                     in the same folder.",
                );
                groups.push(move_group(owner, game, row, crate::gather::ask_put_back));
            }
        } else if !without_steam::is_on(game) {
            let row = opening_row(
                "Keep everything together",
                "Move all files of this game into one folder",
            );
            groups.push(move_group(owner, game, row, crate::gather::ask));
        }
    }
    for (title, path) in entries {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(title);
        row.set_subtitle(&path.display().to_string());
        row.set_subtitle_selectable(true);
        let path_for_size = path.clone();
        let open = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("Open")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let owner = Rc::downgrade(owner);
        open.connect_clicked(move |_| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            if !path.exists() {
                let text = "It is created the first time the game starts.";
                owner.show_error("Not There Yet", text);
                return;
            }
            let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
            let window = owner.gtk_window().clone();
            launcher.launch(Some(&window), gio::Cancellable::NONE, move |result| {
                if let Err(e) = result {
                    owner.show_error("Couldn't Open It", &e.to_string());
                }
            });
        });
        show_size(&row, &path_for_size);
        row.add_suffix(&open);
        group.add(&row);
    }
    groups.insert(0, group);
    if matches!(game.runner, Runner::Wine | Runner::Proton) {
        groups.push(prefix_group(owner, &game.id, files.not_resettable));
    }
    Ok(groups)
}

/// Whether there are saves to keep, or may be.
fn has_saves(saves: &Result<BTreeSet<PathBuf>>) -> bool {
    !saves.as_ref().is_ok_and(BTreeSet::is_empty)
}

/// Name some of the folders that hold saves.
fn saves_text(saves: &Result<BTreeSet<PathBuf>>) -> String {
    const MOST: usize = 3;
    let saves = match saves {
        Ok(saves) if saves.is_empty() => return "None found in its Windows user folder".into(),
        Ok(saves) => saves,
        Err(e) => {
            return format!(
                "Asterism can't check all of them ({e:#}). While this is on, the prefix is only \
                 touched if all of them can be kept."
            );
        }
    };
    let names = saves.iter().take(MOST).map(|f| f.display().to_string());
    let mut text = names.collect::<Vec<_>>().join(", ");
    if saves.len() > MOST {
        text += &format!(" and {} more", saves.len() - MOST);
    }
    text
}

/// `reason` says why resetting is not possible.
fn prefix_group(owner: &Rc<Window>, id: &str, reason: Option<&str>) -> adw::PreferencesGroup {
    let row = adw::ActionRow::builder()
        .title("Reset the prefix")
        .subtitle("Start over with a new one, for example if Windows components broke it")
        .build();
    let button = gtk::Button::builder()
        .icon_name("edit-undo-symbolic")
        .tooltip_text("Reset")
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    let (owner, id) = (Rc::downgrade(owner), id.to_string());
    button.connect_clicked(move |_| {
        if let Some(owner) = owner.upgrade()
            && let Err(e) = ask_reset(&owner, &id)
        {
            owner.show_error("Can't Reset the Prefix", &format!("{e:#}"));
        }
    });
    if let Some(reason) = reason {
        button.set_sensitive(false);
        row.set_subtitle(&format!("Not possible: {reason}"));
    }
    row.add_suffix(&button);
    let group = adw::PreferencesGroup::builder().title("Prefix").build();
    group.add(&row);
    group
}

fn ask_reset(owner: &Rc<Window>, id: &str) -> Result<()> {
    if owner.is_busy(id) {
        bail!("Not possible while the game is running.");
    }
    let host = owner.host().clone();
    let game = Library::new(&host).get(id)?;
    let folder = launch::prefix_dir(&host, &game);
    if !folder.is_dir() {
        bail!("There is none yet. It is created the first time the game starts.");
    }
    let saves = prefix::saves(&folder);
    let mut text = String::from(
        "The prefix goes to the trash, and the game gets a new one when it starts. A game \
         that came with a setup program may have to be installed again.",
    );
    let components = tricks::installed(&host, &game).len();
    if components > 0 {
        text += &format!(
            "\n\nThis also deletes its Windows components ({components}). After the next start \
             you can install them again: they are already ticked in “Install components”."
        );
    }
    let keep = adw::SwitchRow::builder()
        .use_markup(false)
        .title("Keep saves and settings")
        .active(has_saves(&saves))
        .sensitive(has_saves(&saves))
        .subtitle(saves_text(&saves))
        .build();
    let group = adw::PreferencesGroup::new();
    group.add(&keep);
    let dialog = adw::AlertDialog::new(Some("Reset the Prefix?"), Some(&text));
    dialog.set_extra_child(Some(&group));
    dialog.add_responses(&[("cancel", "Cancel"), ("reset", "Reset")]);
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
    let (this, id) = (owner.clone(), id.to_string());
    dialog.connect_response(Some("reset"), move |_, _| {
        reset(&this, id.clone(), keep.is_active(), false, false);
    });
    dialog.present(Some(owner.gtk_window()));
    Ok(())
}

/// Reset the prefix. If the trash doesn't work, this asks and then runs again
/// with `for_good`, which deletes the old prefix instead. The same goes for a
/// backup that fails, and `skip_backup`.
fn reset(owner: &Rc<Window>, id: String, keep: bool, for_good: bool, skip_backup: bool) {
    if owner.is_busy(&id) {
        let text = "Not possible while the game is running.";
        return owner.show_error("Can't Reset the Prefix", text);
    }
    let (host, game) = (owner.host().clone(), id.clone());
    let done = owner.work(&id, move || match for_good {
        true => prefix::reset_for_good(&host, &game, keep, skip_backup),
        false => prefix::reset(&host, &game, keep, skip_backup, trash),
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        owner.changed();
        if let Err(e) = &result
            && e.is::<NoBackup>()
        {
            let this = owner.clone();
            return ask_without(&owner, e, move || reset(&this, id, keep, for_good, true));
        }
        match result.map_err(|e| e.downcast::<NoTrash>()) {
            Ok(()) if for_good => owner.toast("The old prefix is deleted"),
            Ok(()) => owner.toast("The old prefix is in the trash"),
            Err(Ok(e)) => {
                let note = match keep {
                    true => "The saves and settings are kept.",
                    false => "",
                };
                let this = owner.clone();
                ask_delete(&owner, &[e], note, move || {
                    reset(&this, id, keep, true, skip_backup)
                });
            }
            Err(Err(e)) => owner.show_error("Couldn't Reset the Prefix", &format!("{e:#}")),
        }
    });
}

/// Add up the files of a folder in the background, and show the result.
fn show_size(row: &adw::ActionRow, path: &Path) {
    if !path.is_dir() {
        return;
    }
    let label = gtk::Label::builder().css_classes(["dim-label"]).build();
    row.add_suffix(&label);
    let path = path.to_path_buf();
    glib::spawn_future_local(async move {
        if let Ok(bytes) = gio::spawn_blocking(move || gather::disk_usage(&path)).await {
            label.set_label(&glib::format_size(bytes));
        }
    });
}
