//! Settings that a game, a runner and the defaults have in common, so the
//! details page and the preferences share these widgets.
//!
//! Every change is saved right away through the core. The widgets then read
//! the files again, so they always show what is really in effect.

use crate::tools::ToolRows;
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use anyhow::{Context, Result};
use asterism_core::config::{Runner, Settings};
use asterism_core::host::Host;
use asterism_core::library::{Library, New, SandboxEdit, Scope, Scoped};
use asterism_core::proton;
use asterism_core::sandbox::{Mode, Permission, Policy, Profile};
use asterism_core::tools::Tools;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::{Rc, Weak};

pub struct Editor {
    scope: Scope,
    host: Host,
    /// `Weak`, because the window owns whatever this is shown in.
    owner: Weak<Window>,
    /// The sections to show, in order.
    pub sandbox: Vec<adw::PreferencesGroup>,
    pub launch: Vec<adw::PreferencesGroup>,
    pub tools: ToolRows,

    mode: adw::ComboRow,
    /// The profile behind each entry of `mode`; `None` follows the defaults.
    profiles: RefCell<Vec<Option<Profile>>>,
    permission_group: adw::PreferencesGroup,
    permissions: Vec<(Permission, adw::SwitchRow)>,
    folder_group: adw::PreferencesGroup,
    folders: RefCell<Vec<adw::ActionRow>>,

    proton: adw::ComboRow,
    /// The build behind each entry of `proton`; `None` is the default.
    builds: RefCell<Vec<Option<String>>>,
    wrappers: adw::EntryRow,
    /// What `wrappers` was last filled with, so that a refresh does not wipe
    /// text that is being typed.
    loaded: RefCell<Option<String>>,
    env: Entries,
    dlls: Entries,
    /// Set while `refresh` changes widgets, so that they don't save again.
    updating: Cell<bool>,
}

/// A section with a list of `NAME=value` entries.
struct Entries {
    group: adw::PreferencesGroup,
    add: adw::EntryRow,
    rows: RefCell<Vec<adw::ActionRow>>,
    save: fn(&Library, &Scope, &str, Option<&str>) -> Result<()>,
}

/// Selects one of the lists of an editor; a delegate, in C# terms.
type Pick = fn(&Editor) -> &Entries;

impl Entries {
    fn new(
        title: &str,
        example: &str,
        save: fn(&Library, &Scope, &str, Option<&str>) -> Result<()>,
    ) -> Self {
        let group = adw::PreferencesGroup::builder().title(title).build();
        let add = entry_row(&format!("Add, for example {example}"));
        group.add(&add);
        Self {
            group,
            add,
            rows: RefCell::default(),
            save,
        }
    }
}

impl Editor {
    /// `runner` is that of the game or scope, or `None` for all games.
    pub fn new(owner: &Rc<Window>, scope: Scope, runner: Option<Runner>) -> Rc<Self> {
        let steam = runner == Some(Runner::Steam);
        let mode_group = adw::PreferencesGroup::builder()
            .description(match steam {
                true => "Steam starts this game itself, so Asterism can't sandbox it.",
                false => "Changes apply the next time a game starts",
            })
            .build();
        let mode = adw::ComboRow::builder().title("Mode").build();
        let permission_group = adw::PreferencesGroup::builder()
            .title("Permissions")
            .build();
        let permissions: Vec<_> = Permission::ALL
            .into_iter()
            .map(|p| {
                let (title, subtitle) = describe(p);
                let row = adw::SwitchRow::builder()
                    .title(title)
                    .subtitle(subtitle)
                    .build();
                permission_group.add(&row);
                (p, row)
            })
            .collect();
        let add_folder = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add a folder")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let folder_group = adw::PreferencesGroup::builder()
            .title("Extra Folders")
            .description("A game can always use its own folder and its private home")
            .header_suffix(&add_folder)
            .build();
        let mut sandbox = vec![mode_group.clone()];
        if !steam {
            mode_group.add(&mode);
            sandbox.extend([permission_group.clone(), folder_group.clone()]);
        }

        let proton = adw::ComboRow::builder().title("Proton build").build();
        let wrappers = entry_row("Wrapper programs, for example strace");
        let env = Entries::new(
            "Environment variables",
            "DXVK_HUD=fps",
            |l, s, name, new| l.set_env(s, name, new),
        );
        let dlls = Entries::new("DLL overrides", "dinput8=n,b", |l, s, name, new| {
            l.set_dll_override(s, name, new)
        });
        let general = adw::PreferencesGroup::new();
        if runner == Some(Runner::Proton) {
            general.add(&proton);
        }
        general.add(&wrappers);
        let mut launch = Vec::new();
        // Steam starts its games without any of these.
        if !steam {
            launch.extend([general, env.group.clone()]);
        }
        if matches!(runner, Some(Runner::Wine | Runner::Proton)) {
            launch.push(dlls.group.clone());
        }

        let this = Rc::new(Self {
            scope,
            host: owner.host().clone(),
            owner: Rc::downgrade(owner),
            sandbox,
            launch,
            tools: ToolRows::new(),
            mode,
            profiles: RefCell::default(),
            permission_group,
            permissions,
            folder_group,
            folders: RefCell::default(),
            proton,
            builds: RefCell::default(),
            wrappers,
            loaded: RefCell::default(),
            env,
            dlls,
            updating: Cell::new(false),
        });
        this.connect(&add_folder);
        this.tools.connect(&this);
        this
    }

    fn connect(self: &Rc<Self>, add_folder: &gtk::Button) {
        // Callbacks hold a weak reference: `self` owns the widget, which owns
        // the callback, and a strong one would close that circle.
        let weak = Rc::downgrade(self);
        self.mode.connect_selected_notify(move |row| {
            with(&weak, |this| {
                let profile = this.profiles.borrow().get(row.selected() as usize).copied();
                if let Some(profile) = profile {
                    this.save(|l| match profile {
                        Some(profile) => l.set_profile(&this.scope, profile),
                        None => l.inherit_sandbox(&this.scope),
                    });
                }
            });
        });
        for (permission, row) in &self.permissions {
            let (weak, permission) = (Rc::downgrade(self), *permission);
            row.connect_active_notify(move |row| {
                with(&weak, |this| {
                    this.save(|l| l.set_permission(&this.scope, permission, row.is_active()));
                });
            });
        }
        let weak = Rc::downgrade(self);
        add_folder.connect_clicked(move |_| with(&weak, |this| this.pick_folder()));

        let weak = Rc::downgrade(self);
        self.proton.connect_selected_notify(move |row| {
            with(&weak, |this| {
                let build = this.builds.borrow().get(row.selected() as usize).cloned();
                if let Some(build) = build {
                    this.save(|l| l.set_proton(&this.scope, build.as_deref()));
                }
            });
        });
        let weak = Rc::downgrade(self);
        self.wrappers.connect_apply(move |row| {
            with(&weak, |this| {
                this.save(|l| l.set_wrappers(&this.scope, split_args(&row.text())?));
            });
        });
        let lists: [Pick; 2] = [|e| &e.env, |e| &e.dlls];
        for pick in lists {
            let weak = Rc::downgrade(self);
            pick(self).add.connect_apply(move |row| {
                with(&weak, |this| {
                    let text = row.text();
                    let saved = this.save(|l| {
                        let (name, new) = text.split_once('=').context("write it as NAME=value")?;
                        (pick(this).save)(l, &this.scope, name.trim(), Some(new.trim()))
                    });
                    if saved {
                        row.set_text("");
                    }
                });
            });
        }
    }

    /// Show the current settings.
    pub fn refresh(self: &Rc<Self>) -> Result<()> {
        self.updating.set(true);
        let result = self.fill();
        self.updating.set(false);
        result
    }

    fn fill(self: &Rc<Self>) -> Result<()> {
        let scoped = Library::new(&self.host).scoped(&self.scope)?;
        let policy = Policy::resolve(&scoped.effective.sandbox)?;
        let above = Policy::resolve(&scoped.inherited.sandbox)?;
        self.fill_mode(&scoped, policy.profile(), above.profile());
        let sandboxed = policy.mode != Mode::Off;
        self.permission_group.set_visible(sandboxed);
        self.folder_group.set_visible(sandboxed);
        for (permission, row) in &self.permissions {
            row.set_active(policy.allows(*permission));
        }
        self.fill_folders(&scoped.own, &policy);

        self.fill_proton(scoped.own.proton.clone(), scoped.inherited.proton.clone());
        let wrappers = join_args(scoped.own.wrappers.as_deref().unwrap_or_default());
        if self.loaded.borrow().as_ref() != Some(&wrappers) {
            self.wrappers.set_text(&wrappers);
            self.loaded.replace(Some(wrappers));
        }
        let inherited = &scoped.inherited.wrappers;
        self.wrappers.set_title(&match inherited.is_empty() {
            true => "Wrapper programs, for example strace".to_string(),
            false => glib::markup_escape_text(&format!(
                "Wrapper programs (default: {})",
                join_args(inherited)
            ))
            .to_string(),
        });
        self.tools.fill(
            &self.host,
            &scoped.own.tools(),
            &scoped.inherited.tools,
            &scoped.effective.tools,
        );
        self.fill_entries(|e| &e.env, &scoped.own.env, &scoped.effective.env);
        self.fill_entries(
            |e| &e.dlls,
            &scoped.own.dll_overrides,
            &scoped.effective.dll_overrides,
        );
        Ok(())
    }

    fn fill_mode(&self, scoped: &Scoped, current: Profile, above: Profile) {
        let own = &scoped.own.sandbox;
        let mut profiles = Vec::new();
        if self.scope != Scope::AllGames {
            profiles.push(None);
        }
        profiles.extend([Some(Profile::Strict), Some(Profile::Relaxed)]);
        // Custom is a result of changing permissions, not something to pick,
        // unless there is a selection to return to.
        let has_own = scoped.has_own_sandbox() || self.scope == Scope::AllGames;
        let remembered = current == Profile::Off && !(own.allow.is_empty() && own.deny.is_empty());
        if (current == Profile::Custom && has_own) || remembered {
            profiles.push(Some(Profile::Custom));
        }
        profiles.push(Some(Profile::Off));
        let names: Vec<String> = profiles
            .iter()
            .map(|p| match p {
                None => format!("Default ({})", profile_name(above)),
                Some(p) => profile_name(*p).to_string(),
            })
            .collect();
        let shown: Vec<String> = match self.mode.model().and_downcast::<gtk::StringList>() {
            Some(list) => (0..list.n_items())
                .filter_map(|i| list.string(i).map(String::from))
                .collect(),
            None => Vec::new(),
        };
        let selected = has_own.then_some(current);
        let selected = profiles.iter().position(|p| *p == selected).unwrap_or(0);
        if shown != names {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            // GTK reports a selection as soon as the model changes, so
            // `profiles` must not be borrowed at that point.
            self.profiles.replace(profiles);
            self.mode.set_model(Some(&gtk::StringList::new(&names)));
        }
        self.mode.set_selected(selected as u32);
        self.mode.set_subtitle(match current {
            Profile::Strict => "Only what most games need, without network",
            Profile::Relaxed => "Also network and all input devices",
            Profile::Custom if has_own => "Your own selection; choose a preset to reset it",
            Profile::Custom => "The selection from the defaults",
            Profile::Off => "No protection: games can access all your files",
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

    fn fill_entries(
        self: &Rc<Self>,
        pick: Pick,
        own: &BTreeMap<String, String>,
        effective: &BTreeMap<String, String>,
    ) {
        let entries = pick(self);
        for row in entries.rows.take() {
            entries.group.remove(&row);
        }
        let mut rows = Vec::new();
        for (name, current) in effective {
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(name);
            if own.contains_key(name) {
                row.set_subtitle(current);
                let remove = gtk::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .tooltip_text("Remove")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (weak, name) = (Rc::downgrade(self), name.clone());
                remove.connect_clicked(move |_| {
                    with(&weak, |this| {
                        this.save(|l| (pick(this).save)(l, &this.scope, &name, None));
                    });
                });
                row.add_suffix(&remove);
            } else {
                row.set_subtitle(&format!("{current} · from the defaults"));
            }
            entries.group.add(&row);
            rows.push(row);
        }
        entries.rows.replace(rows);
    }

    fn fill_folders(self: &Rc<Self>, own: &Settings, policy: &Policy) {
        for row in self.folders.take() {
            self.folder_group.remove(&row);
        }
        let own = &own.sandbox;
        let lists = [
            (&policy.read, &own.read, false),
            (&policy.write, &own.write, true),
        ];
        let mut rows = Vec::new();
        for (all, own, writable) in lists {
            for path in all {
                let row = self.folder_row(path, writable, own.contains(path));
                self.folder_group.add(&row);
                rows.push(row);
            }
        }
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
            row.set_subtitle(&format!("{access} · from the defaults"));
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

    fn save_sandbox(self: &Rc<Self>, edit: SandboxEdit) {
        self.save(|library| library.edit_sandbox(&self.scope, &edit));
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// Switching back to what the defaults say follows them again.
    pub fn save_switch(self: &Rc<Self>, option: &str, get: fn(&Tools) -> Option<String>, on: bool) {
        self.save(|library| {
            let inherited = library.scoped(&self.scope)?.inherited.tools;
            let above = get(&inherited).as_deref() == Some("true");
            let new = match on == above {
                true => New::Inherit,
                false => New::Switch(on),
            };
            library.set_tool(&self.scope, option, new)
        });
    }

    /// Save a change and show the result, unless `refresh` caused the change.
    /// True if it was saved.
    pub fn save(self: &Rc<Self>, change: impl FnOnce(&Library) -> Result<()>) -> bool {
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
        // Wait until the widget has finished its own signal: the refresh may
        // remove it.
        let this = self.clone();
        glib::idle_add_local_once(move || {
            if let Err(e) = this.refresh() {
                owner.show_error("Can't Read the Settings", &format!("{e:#}"));
            }
            owner.changed();
        });
        saved
    }
}

/// A page with a header and, below it, tabs to switch between.
pub struct Tabs {
    pub view: adw::ToolbarView,
    pub header: adw::HeaderBar,
    pub switcher: adw::ViewSwitcher,
    pub stack: adw::ViewStack,
}

impl Tabs {
    pub fn new() -> Self {
        let stack = adw::ViewStack::new();
        let switcher = adw::ViewSwitcher::builder()
            .stack(&stack)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .halign(gtk::Align::Center)
            .margin_bottom(6)
            .build();
        let header = adw::HeaderBar::new();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.add_top_bar(&switcher);
        view.set_content(Some(&stack));
        Self {
            view,
            header,
            switcher,
            stack,
        }
    }

    pub fn add(&self, title: &str, icon: &str) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        self.stack
            .add_titled_with_icon(&page, Some(title), title, icon);
        page
    }

    pub fn add_launch(&self) -> adw::PreferencesPage {
        self.add("Launch", "applications-system-symbolic")
    }

    pub fn add_performance(&self, editor: &Editor) {
        let page = self.add("Performance", "power-profile-performance-symbolic");
        for group in &editor.tools.groups {
            page.add(group);
        }
    }

    pub fn add_sandbox(&self, editor: &Editor) {
        let page = self.add("Sandbox", "security-high-symbolic");
        for group in &editor.sandbox {
            page.add(group);
        }
    }
}

/// Run `action` if the editor still exists.
pub fn with(weak: &Weak<Editor>, action: impl FnOnce(&Rc<Editor>)) {
    if let Some(editor) = weak.upgrade() {
        action(&editor);
    }
}

pub fn entry_row(title: &str) -> adw::EntryRow {
    adw::EntryRow::builder()
        .title(title)
        .show_apply_button(true)
        .build()
}

fn profile_name(profile: Profile) -> &'static str {
    match profile {
        Profile::Strict => "Strict",
        Profile::Relaxed => "Relaxed",
        Profile::Custom => "Custom",
        Profile::Off => "Off",
    }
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

/// Split like a shell would, so that quotes keep spaces together.
pub fn split_args(text: &str) -> Result<Vec<String>> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    glib::shell_parse_argv(text)
        .context("can't read the arguments")?
        .into_iter()
        .map(|a| a.into_string().ok().context("arguments must be UTF-8"))
        .collect()
}

pub fn join_args(args: &[String]) -> String {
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
