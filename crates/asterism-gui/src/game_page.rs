//! The details page: a game's settings and what its sandbox allows.
//!
//! Every change is saved right away through the core. The page then reads the
//! file again, so it always shows what is really in effect.

use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::{Context, Result};
use asterism_core::config::{Game, Runner, resolve};
use asterism_core::host::Host;
use asterism_core::library::{Library, SandboxEdit};
use asterism_core::sandbox::{Mode, Permission, Policy, Profile, SandboxLayer};
use asterism_core::{art, gather, launch, proton};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

pub struct GamePage {
    id: String,
    host: Host,
    /// `Weak`, because the window already owns this page.
    owner: Weak<Window>,
    page: adw::NavigationPage,
    /// Around the banner, which is replaced when the artwork changes.
    banner: adw::Bin,
    play: gtk::Button,
    name: adw::EntryRow,
    args: adw::EntryRow,
    /// What the two text rows were last filled with, so that a refresh does
    /// not wipe text that is being typed.
    loaded: RefCell<(String, String)>,
    proton: adw::ComboRow,
    /// The build behind each entry of `proton`; `None` is the default.
    builds: RefCell<Vec<Option<String>>>,
    mode: adw::ComboRow,
    /// The profile behind each entry of `mode`.
    profiles: RefCell<Vec<Profile>>,
    permission_rows: adw::ExpanderRow,
    permissions: Vec<(Permission, adw::SwitchRow)>,
    folder_rows: adw::ExpanderRow,
    folders: RefCell<Vec<adw::ActionRow>>,
    remove: gtk::Button,
    /// Set while `refresh` changes widgets, so that they don't save again.
    updating: Cell<bool>,
}

impl GamePage {
    pub fn new(owner: &Rc<Window>, host: Host, id: String) -> Result<Rc<Self>> {
        let game = Library::new(&host).get(&id)?;
        let content = adw::PreferencesPage::new();

        let banner = adw::Bin::new();
        let banner_group = adw::PreferencesGroup::new();
        banner_group.add(&banner);
        content.add(&banner_group);
        // An empty group would still leave a gap.
        banner
            .bind_property("visible", &banner_group, "visible")
            .sync_create()
            .build();

        let general = adw::PreferencesGroup::new();
        let name = entry_row("Name");
        let args = entry_row("Launch arguments");
        let proton = adw::ComboRow::builder()
            .title("Proton build")
            .visible(game.runner == Runner::Proton)
            .build();
        general.add(&name);
        general.add(&args);
        general.add(&proton);
        let artwork = gtk::Button::builder()
            .label("Change…")
            .valign(gtk::Align::Center)
            .action_name("app.artwork")
            .action_target(&id.to_variant())
            .build();
        let artwork_row = adw::ActionRow::builder()
            .title("Artwork")
            .subtitle("Cover and banner")
            .build();
        artwork_row.add_suffix(&artwork);
        general.add(&artwork_row);
        content.add(&general);

        let steam = game.runner == Runner::Steam;
        let sandbox = adw::PreferencesGroup::builder().title("Sandbox").build();
        if steam {
            sandbox.set_description(Some(
                "Steam starts this game itself, so Asterism can't sandbox it.",
            ));
        }
        let mode = adw::ComboRow::builder()
            .title("Mode")
            .visible(!steam)
            .build();
        sandbox.add(&mode);
        content.add(&sandbox);

        if !steam {
            sandbox.set_description(Some("Changes apply the next time the game starts"));
        }
        let permission_rows = adw::ExpanderRow::builder().title("Permissions").build();
        let permissions: Vec<_> = Permission::ALL
            .into_iter()
            .map(|p| {
                let (title, subtitle) = describe(p);
                let row = adw::SwitchRow::builder()
                    .title(title)
                    .subtitle(subtitle)
                    .build();
                permission_rows.add_row(&row);
                (p, row)
            })
            .collect();
        sandbox.add(&permission_rows);

        let add_folder = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add a folder")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let folder_rows = adw::ExpanderRow::builder().title("Extra folders").build();
        folder_rows.add_suffix(&add_folder);
        sandbox.add(&folder_rows);
        content.add(&files_group(owner, &host, &game)?);

        let remove = gtk::Button::builder()
            .label("Remove from Library…")
            .halign(gtk::Align::Center)
            .css_classes(["destructive-action"])
            .build();
        let remove_group = adw::PreferencesGroup::new();
        remove_group.add(&remove);
        content.add(&remove_group);

        let play = gtk::Button::new();
        let header = adw::HeaderBar::new();
        header.pack_end(&play);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&content));

        let this = Rc::new(Self {
            id,
            host,
            owner: Rc::downgrade(owner),
            page: adw::NavigationPage::new(&view, &game.name),
            banner,
            play,
            name,
            args,
            loaded: RefCell::default(),
            proton,
            builds: RefCell::default(),
            mode,
            profiles: RefCell::default(),
            permission_rows,
            permissions,
            folder_rows,
            folders: RefCell::default(),
            remove,
            updating: Cell::new(false),
        });
        this.connect(&add_folder);
        Ok(this)
    }

    fn connect(self: &Rc<Self>, add_folder: &gtk::Button) {
        // Callbacks hold a weak reference: the page owns the widget, which
        // owns the callback, and a strong one would close that circle.
        let weak = Rc::downgrade(self);
        self.name.connect_apply(move |row| {
            with(&weak, |this| {
                this.save(|l| l.set_name(&this.id, &row.text()))
            });
        });
        let weak = Rc::downgrade(self);
        self.args.connect_apply(move |row| {
            with(&weak, |this| {
                this.save(|l| l.set_args(&this.id, split_args(&row.text())?));
            });
        });
        let weak = Rc::downgrade(self);
        self.proton.connect_selected_notify(move |row| {
            with(&weak, |this| {
                let build = this.builds.borrow().get(row.selected() as usize).cloned();
                if let Some(build) = build {
                    this.save(|l| l.set_proton(&this.id, build.as_deref()));
                }
            });
        });
        let weak = Rc::downgrade(self);
        self.mode.connect_selected_notify(move |row| {
            with(&weak, |this| {
                let profile = this.profiles.borrow().get(row.selected() as usize).copied();
                if let Some(profile) = profile {
                    this.save(|l| l.set_profile(&this.id, profile));
                }
            });
        });
        for (permission, row) in &self.permissions {
            let (weak, permission) = (Rc::downgrade(self), *permission);
            row.connect_active_notify(move |row| {
                with(&weak, |this| {
                    this.save(|l| l.set_permission(&this.id, permission, row.is_active()));
                });
            });
        }
        // Start on Play instead of the name, where a stray key would edit it.
        let play = self.play.clone();
        self.page.connect_shown(move |_| {
            play.grab_focus();
        });
        let weak = Rc::downgrade(self);
        add_folder.connect_clicked(move |_| with(&weak, |this| this.pick_folder()));
        let weak = Rc::downgrade(self);
        self.remove
            .connect_clicked(move |_| with(&weak, |this| this.confirm_remove()));
    }

    pub fn id(&self) -> &str {
        &self.id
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

    fn fill(self: &Rc<Self>, running: bool, stoppable: bool) -> Result<()> {
        let library = Library::new(&self.host);
        let global = library.global()?;
        let game = library.get(&self.id)?;
        let resolved = resolve(&global, &game, &SandboxLayer::default());
        let policy = Policy::resolve(&resolved.sandbox)?;

        self.page.set_title(&game.name);
        let banner = art::find(&self.host, &game, art::Kind::Banner);
        self.banner.set_visible(banner.is_some());
        if let (Some(path), Some(owner)) = (banner, self.owner.upgrade()) {
            let frame = crate::art::frame(-1, 180);
            owner.images().show(&frame, &path);
            self.banner.set_child(Some(&frame));
        }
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

        let args = join_args(&game.args);
        let mut loaded = self.loaded.borrow_mut();
        if loaded.0 != game.name {
            self.name.set_text(&game.name);
        }
        if loaded.1 != args {
            self.args.set_text(&args);
        }
        *loaded = (game.name.clone(), args);
        drop(loaded);

        if game.runner == Runner::Proton {
            let mut inherited = game.clone();
            inherited.settings.proton = None;
            let inherited = resolve(&global, &inherited, &SandboxLayer::default()).proton;
            self.fill_proton(game.settings.proton.clone(), inherited);
        }

        self.fill_mode(&game, policy.profile());
        let sandboxed = policy.mode != Mode::Off && game.runner != Runner::Steam;
        self.permission_rows.set_visible(sandboxed);
        self.folder_rows.set_visible(sandboxed);
        let blocked: Vec<&str> = Permission::ALL
            .into_iter()
            .filter(|p| !policy.allows(*p))
            .map(|p| describe(p).0)
            .collect();
        self.permission_rows
            .set_subtitle(&match blocked.is_empty() {
                true => "Nothing is blocked".to_string(),
                false => format!("Blocked: {}", blocked.join(", ")),
            });
        for (permission, row) in &self.permissions {
            row.set_active(policy.allows(*permission));
        }
        self.fill_folders(&game, &policy);
        Ok(())
    }

    fn fill_mode(&self, game: &Game, current: Profile) {
        let own = &game.settings.sandbox;
        let mut profiles = vec![Profile::Strict, Profile::Relaxed];
        // Custom is a result of changing permissions, not something to pick,
        // unless there is a selection to return to.
        let remembered = current == Profile::Off && !(own.allow.is_empty() && own.deny.is_empty());
        if current == Profile::Custom || remembered {
            profiles.push(Profile::Custom);
        }
        profiles.push(Profile::Off);
        let selected = profiles.iter().position(|p| *p == current).unwrap_or(0);
        if *self.profiles.borrow() != profiles {
            let names: Vec<&str> = profiles
                .iter()
                .map(|p| match p {
                    Profile::Strict => "Strict",
                    Profile::Relaxed => "Relaxed",
                    Profile::Custom => "Custom",
                    Profile::Off => "Off",
                })
                .collect();
            let model = gtk::StringList::new(&names);
            // GTK reports a selection as soon as the model changes, so
            // `profiles` must not be borrowed at that point.
            self.profiles.replace(profiles);
            self.mode.set_model(Some(&model));
        }
        self.mode.set_selected(selected as u32);
        self.mode.set_subtitle(match current {
            Profile::Strict => "Only what most games need, without network",
            Profile::Relaxed => "Also network and all input devices",
            Profile::Custom => "Your own selection; choose a preset to reset it",
            Profile::Off => "No protection: the game can access all your files",
        });
    }

    fn fill_proton(&self, current: Option<String>, inherited: Option<String>) {
        let installed: Vec<String> = proton::installed(&self.host)
            .iter()
            .map(|p| proton::name(p))
            .collect();
        let default = inherited.or_else(|| installed.first().cloned());
        let default = default.unwrap_or_else(|| "none installed".into());
        let mut labels = vec![format!("Default ({default})")];
        let mut builds = vec![None];
        for name in installed {
            labels.push(name.clone());
            builds.push(Some(name));
        }
        if !builds.contains(&current) {
            // A path, or a build that has been uninstalled.
            labels.extend(current.clone());
            builds.push(current.clone());
        }
        let selected = builds.iter().position(|b| *b == current).unwrap_or(0);
        if *self.builds.borrow() != builds {
            // GTK reports a new selection as soon as the model changes, so
            // `builds` must not be borrowed at that point.
            self.builds.replace(builds);
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            self.proton.set_model(Some(&gtk::StringList::new(&labels)));
        }
        self.proton.set_selected(selected as u32);
    }

    fn fill_folders(self: &Rc<Self>, game: &Game, policy: &Policy) {
        for row in self.folders.take() {
            self.folder_rows.remove(&row);
        }
        let own = &game.settings.sandbox;
        let lists = [
            (&policy.read, &own.read, false),
            (&policy.write, &own.write, true),
        ];
        let mut rows = Vec::new();
        for (all, own, writable) in lists {
            for path in all {
                let row = self.folder_row(path, writable, own.contains(path));
                self.folder_rows.add_row(&row);
                rows.push(row);
            }
        }
        self.folder_rows.set_subtitle(&match rows.len() {
            0 => "None, apart from the game's own folder and private home".to_string(),
            1 => "1 folder".to_string(),
            n => format!("{n} folders"),
        });
        self.folder_rows.set_enable_expansion(!rows.is_empty());
        self.folders.replace(rows);
    }

    fn folder_row(self: &Rc<Self>, path: &Path, writable: bool, own: bool) -> adw::ActionRow {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&path.display().to_string());
        let access = if writable {
            "Read and write"
        } else {
            "Read only"
        };
        if !own {
            row.set_subtitle(&format!("{access} · from config.toml"));
            return row;
        }
        row.set_subtitle(access);

        let toggle = gtk::Switch::builder()
            .active(writable)
            .tooltip_text("Allow writing")
            .valign(gtk::Align::Center)
            .build();
        let (weak, folder) = (Rc::downgrade(self), path.to_path_buf());
        toggle.connect_active_notify(move |toggle| {
            with(&weak, |this| {
                let mut edit = SandboxEdit::default();
                edit.forget.push(folder.clone());
                let list = if toggle.is_active() {
                    &mut edit.write
                } else {
                    &mut edit.read
                };
                list.push(folder.clone());
                this.save_sandbox(edit);
            });
        });
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove access")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let (weak, folder) = (Rc::downgrade(self), path.to_path_buf());
        remove.connect_clicked(move |_| {
            with(&weak, |this| {
                let forget = vec![folder.clone()];
                this.save_sandbox(SandboxEdit {
                    forget,
                    ..Default::default()
                });
            });
        });
        row.add_suffix(&toggle);
        row.add_suffix(&remove);
        row
    }

    fn pick_folder(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let this = self.clone();
        glib::spawn_future_local(async move {
            let dialog = gtk::FileDialog::builder()
                .title("Allow Access to a Folder")
                .build();
            // An error here only means that the dialog was cancelled.
            if let Ok(folder) = dialog.select_folder_future(Some(owner.gtk_window())).await
                && let Some(path) = folder.path()
            {
                this.save_sandbox(SandboxEdit {
                    read: vec![path],
                    ..Default::default()
                });
            }
        });
    }

    fn confirm_remove(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let library = Library::new(&self.host);
        let leftovers = match library.leftovers(&self.id) {
            Ok(leftovers) => leftovers,
            Err(e) => return owner.show_error("Can't Read the Game", &format!("{e:#}")),
        };
        let name = self.page.title().to_string();
        let dialog = adw::AlertDialog::new(
            Some(&format!("Remove {name}?")),
            Some("Its settings are deleted. All other files stay, unless you tick them below."),
        );
        let group = adw::PreferencesGroup::new();
        let mut choices = Vec::new();
        for leftover in leftovers {
            let check = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(if leftover.holds_game {
                "Move to trash: the game, prefix and saves"
            } else {
                "Move to trash: prefix and saves"
            });
            row.set_subtitle(&leftover.path.display().to_string());
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            group.add(&row);
            choices.push((check, leftover.path));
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
            for (_, path) in choices.iter().filter(|(check, _)| check.is_active()) {
                if let Err(e) = gio::File::for_path(path).trash(gio::Cancellable::NONE) {
                    return owner.show_error("Couldn't Move to Trash", &e.to_string());
                }
            }
            match Library::new(&this.host).remove(&this.id) {
                Ok(()) => owner.removed(&name),
                Err(e) => owner.show_error("Couldn't Remove the Game", &format!("{e:#}")),
            }
        });
        dialog.present(Some(&window));
    }

    fn save_sandbox(self: &Rc<Self>, edit: SandboxEdit) {
        self.save(|library| library.edit_sandbox(&self.id, &edit));
    }

    /// Save a change and show the result, unless `refresh` caused the change.
    fn save(self: &Rc<Self>, change: impl FnOnce(&Library) -> Result<()>) {
        if self.updating.get() {
            return;
        }
        let result = change(&Library::new(&self.host));
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if let Err(e) = result {
            owner.show_error("Couldn't Save", &format!("{e:#}"));
        }
        // Wait until the widget has finished its own signal: the refresh may
        // remove it.
        glib::idle_add_local_once(move || owner.changed());
    }
}

/// Run `action` if the page still exists.
fn with(weak: &Weak<GamePage>, action: impl FnOnce(&Rc<GamePage>)) {
    if let Some(page) = weak.upgrade() {
        action(&page);
    }
}

fn entry_row(title: &str) -> adw::EntryRow {
    adw::EntryRow::builder()
        .title(title)
        .show_apply_button(true)
        .build()
}

fn describe(permission: Permission) -> (&'static str, &'static str) {
    match permission {
        Permission::Network => ("Network", "Internet, local network and local services"),
        Permission::Gpu => (
            "Graphics card",
            "Without it, 3D games are very slow or fail",
        ),
        Permission::Audio => ("Audio", "Includes the microphone"),
        Permission::Wayland => ("Wayland", "Show windows on Wayland"),
        Permission::X11 => (
            "X11",
            "Most Windows games need this; can see other X11 programs",
        ),
        Permission::Gamepads => ("Controllers", "Those connected when the game starts"),
        Permission::AllInput => (
            "All input devices",
            "Plug in controllers any time; may expose your typing",
        ),
        Permission::SessionBus => ("Session bus", "Unsafe: allows escaping the sandbox"),
    }
}

/// Where everything is, with buttons to open it.
fn files_group(owner: &Rc<Window>, host: &Host, game: &Game) -> Result<adw::PreferencesGroup> {
    let group = adw::PreferencesGroup::builder().title("Files").build();
    let mut entries: Vec<(&str, PathBuf)> = Vec::new();
    if let Some(exe) = &game.exe {
        let exe = host.expand(exe);
        let folder = exe.parent().context("`exe` has no parent directory")?;
        entries.push(("Game folder", folder.to_path_buf()));
    }
    if matches!(game.runner, Runner::Wine | Runner::Proton) {
        entries.push(("Prefix", launch::prefix_dir(host, game)));
    }
    if game.runner != Runner::Steam {
        entries.push(("Private home", launch::data_dir(host, game).join("home")));
    }
    entries.push(("Settings file", Library::new(host).path(&game.id)?));
    if !matches!(game.runner, Runner::Steam) {
        if gather::is_gathered(host, game) {
            // One entry says it all; the subfolders have obvious names.
            entries.retain(|(title, _)| *title == "Settings file");
            entries.insert(0, ("Game, prefix and saves", launch::data_dir(host, game)));
        } else {
            let row = adw::ActionRow::builder()
                .title("Keep everything together")
                .subtitle("Move the game, its prefix and its saves into one folder")
                .build();
            let button = gtk::Button::builder()
                .label("Move…")
                .valign(gtk::Align::Center)
                .build();
            let (owner, id) = (Rc::downgrade(owner), game.id.clone());
            button.connect_clicked(move |_| {
                if let Some(owner) = owner.upgrade() {
                    crate::gather::ask(&owner, &id);
                }
            });
            row.add_suffix(&button);
            group.add(&row);
        }
    }
    for (title, path) in entries {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(title);
        row.set_subtitle(&path.display().to_string());
        row.set_subtitle_selectable(true);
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
        row.add_suffix(&open);
        group.add(&row);
    }
    Ok(group)
}

/// Split like a shell would, so that quotes keep spaces together.
fn split_args(text: &str) -> Result<Vec<String>> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    glib::shell_parse_argv(text)
        .context("can't read the arguments")?
        .into_iter()
        .map(|a| a.into_string().ok().context("arguments must be UTF-8"))
        .collect()
}

fn join_args(args: &[String]) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_=+./:,@%".contains(c);
    let quoted: Vec<String> = args
        .iter()
        .map(|a| match !a.is_empty() && a.chars().all(plain) {
            true => a.clone(),
            false => glib::shell_quote(a).to_string_lossy().into_owned(),
        })
        .collect();
    quoted.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_survive_a_round_trip() {
        for args in [
            vec![],
            vec!["-w", "1920"],
            vec!["two words", "it's", "", "$HOME \"q\""],
        ] {
            let args: Vec<String> = args.into_iter().map(String::from).collect();
            assert_eq!(split_args(&join_args(&args)).unwrap(), args);
        }
        assert_eq!(join_args(&["-w".into(), "a=1".into()]), "-w a=1");
        assert!(split_args("'open").is_err());
    }
}
