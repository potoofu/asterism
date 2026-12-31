//! Settings that a game, a runner and the defaults have in common, so the
//! details page and the preferences share these widgets.
//!
//! Every change is saved right away through the core. The widgets then read
//! the files again, so they always show what is really in effect.

use crate::sky;
use crate::tools::ToolRows;
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use anyhow::{Context, Result};
use asterism_core::config::{Resolved, Runner, Settings};
use asterism_core::host::Host;
use asterism_core::library::{Library, New, SandboxEdit, Scope, Scoped};
use asterism_core::locale;
use asterism_core::proton::{self, Family, Problem};
use asterism_core::sandbox::{Mode, Permission, Policy, Profile};
use asterism_core::tools::Tools;
use asterism_core::{timezone, umu_database, variables};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::{Rc, Weak};

pub struct Editor {
    scope: Scope,
    host: Host,
    /// `Weak`, because the window owns whatever this is shown in.
    owner: Weak<Window>,
    runner_group: Option<adw::PreferencesGroup>,
    dll_group: Option<adw::PreferencesGroup>,
    /// The sections to show, in order.
    sandbox: Vec<adw::PreferencesGroup>,
    launch: Vec<adw::PreferencesGroup>,
    pub tools: ToolRows,

    mode: adw::ComboRow,
    /// The profile behind each entry of `mode`; `None` follows the defaults.
    profiles: RefCell<Vec<Option<Profile>>>,
    permission_group: adw::PreferencesGroup,
    permissions: Vec<(Permission, adw::SwitchRow)>,
    folder_group: adw::PreferencesGroup,
    folders: RefCell<Vec<adw::ActionRow>>,

    /// Only shown if Proton has some for this game.
    fixes: adw::ActionRow,
    proton: adw::ComboRow,
    /// The build behind each entry of `proton`; `None` is the default.
    builds: RefCell<Vec<Option<String>>>,
    locale: adw::ComboRow,
    /// The locale behind each entry of `locale`; `None` is the default.
    locales: RefCell<Vec<Option<String>>>,
    known_locales: Vec<(String, String)>,
    timezone: adw::ComboRow,
    timezones: RefCell<Vec<Option<String>>>,
    known_timezones: Vec<(String, String)>,
    /// `None` for all games.
    runner: Option<Runner>,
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
    field: adw::EntryRow,
    add: gtk::Button,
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
        let (field, add) = add_row(&format!("Add, for example {example}"));
        group.add(&field);
        Self {
            group,
            field,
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
            .title("Protection")
            .description(match steam {
                true => {
                    "Changes apply the next time the game starts. There is no Steam overlay in \
                     the sandbox."
                }
                false => "Changes apply the next time a game starts",
            })
            .build();
        let mode = adw::ComboRow::builder().title("Mode").build();
        let permission_group = adw::PreferencesGroup::builder()
            .title("Permissions")
            .build();
        if steam {
            permission_group.add(&steam_access());
        }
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
        mode_group.add(&mode);
        let mut sandbox = vec![
            mode_group.clone(),
            permission_group.clone(),
            folder_group.clone(),
        ];
        if steam {
            sandbox.insert(0, experimental());
        }

        let proton = adw::ComboRow::builder()
            .title("Proton build")
            .use_markup(false)
            .build();
        let fixes = adw::ActionRow::builder()
            .title("Proton has a fix for this game")
            .subtitle("It is used by itself")
            .visible(false)
            .build();
        let locale = adw::ComboRow::builder()
            .title("Language and region")
            .build();
        let timezone = adw::ComboRow::builder()
            .title("Time zone")
            .enable_search(true)
            // What the search looks at.
            .expression(gtk::PropertyExpression::new(
                gtk::StringObject::static_type(),
                gtk::Expression::NONE,
                "string",
            ))
            .build();
        let wrappers = adw::EntryRow::new();
        let env = Entries::new(
            "Environment Variables",
            "DXVK_HUD=fps",
            |l, s, name, new| l.set_env(s, name, new),
        );
        let dlls = Entries::new("DLL Overrides", "dinput8=n,b", |l, s, name, new| {
            l.set_dll_override(s, name, new)
        });
        let region = adw::PreferencesGroup::builder()
            .title("Region")
            .description(format!(
                "What the game believes your system is set to. {}.",
                locale::how_to_add()
            ))
            .build();
        region.add(&locale);
        region.add(&timezone);
        let launch = vec![region, env.group.clone()];
        let runner_group = (runner == Some(Runner::Proton)).then(|| {
            let group = adw::PreferencesGroup::builder().title("Version").build();
            group.add(&proton);
            if matches!(scope, Scope::Game(_)) {
                group.add(&fixes);
            }
            group
        });
        let windows = matches!(runner, Some(Runner::Wine | Runner::Proton));
        let dll_group = windows.then(|| dlls.group.clone());

        let this = Rc::new(Self {
            scope,
            host: owner.host().clone(),
            owner: Rc::downgrade(owner),
            runner_group,
            dll_group,
            sandbox,
            launch,
            tools: ToolRows::new(),
            mode,
            profiles: RefCell::default(),
            permission_group,
            permissions,
            folder_group,
            folders: RefCell::default(),
            fixes,
            proton,
            builds: RefCell::default(),
            locale,
            locales: RefCell::default(),
            known_locales: locale::installed(owner.host())
                .into_iter()
                .map(|l| (l.name, l.label))
                .collect(),
            timezone,
            timezones: RefCell::default(),
            known_timezones: timezone::known(),
            runner,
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
        self.locale.connect_selected_notify(move |row| {
            with(&weak, |this| {
                let locale = this.locales.borrow().get(row.selected() as usize).cloned();
                if let Some(locale) = locale {
                    this.save(|l| l.set_locale(&this.scope, locale.as_deref()));
                }
            });
        });
        let weak = Rc::downgrade(self);
        self.timezone.connect_selected_notify(move |row| {
            with(&weak, |this| {
                let zone = this
                    .timezones
                    .borrow()
                    .get(row.selected() as usize)
                    .cloned();
                if let Some(zone) = zone {
                    this.save(|l| l.set_timezone(&this.scope, zone.as_deref()));
                }
            });
        });
        let weak = Rc::downgrade(self);
        save_when_done(&self.wrappers, move |row| {
            weak.upgrade().is_some_and(|this| {
                this.save(|l| l.set_wrappers(&this.scope, split_args(&row.text())?))
            })
        });
        let lists: [Pick; 2] = [|e| &e.env, |e| &e.dlls];
        for pick in lists {
            let weak = Rc::downgrade(self);
            pick(self).add.connect_clicked(move |_| {
                with(&weak, |this| {
                    let row = &pick(this).field;
                    let text = row.text();
                    let saved = this.save(|l| {
                        let (name, new) = text.split_once('=').context("write it as NAME=value")?;
                        (pick(this).save)(l, &this.scope, name.trim(), Some(unquote(new)))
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
        self.permission_group.set_sensitive(sandboxed);
        self.folder_group.set_sensitive(sandboxed);
        for (permission, row) in &self.permissions {
            // Without a sandbox, a game can use everything.
            row.set_active(!sandboxed || policy.allows(*permission));
        }
        self.fill_folders(&scoped.own, &policy);

        self.fill_proton(scoped.own.proton.clone(), scoped.inherited.proton.clone());
        self.fill_fixes(scoped.effective.proton.as_deref())?;
        self.fill_region(&scoped.own, &scoped.inherited);
        let wrappers = join_args(scoped.own.wrappers.as_deref().unwrap_or_default());
        if self.loaded.borrow().as_ref() != Some(&wrappers) {
            fill_text(&self.wrappers, &wrappers);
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
        self.mark_conflicts(&scoped.effective);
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
        let installed = proton::installed(&self.host);
        // On a line of its own, because the chosen entry has little space.
        let is_default = current.is_none();
        let used = current.as_ref().or(inherited.as_ref());
        let about = used.map(|name| {
            let state = match proton::problem(&self.host, name) {
                None => Family::from_latest(name)
                    .and_then(|family| proton::latest(family, &installed))
                    .map(|build| format!("Now {}", proton::name(build))),
                Some(Problem::NotInstalled) => Some("Not installed. Choose another build".into()),
                Some(Problem::OldProcessor) => {
                    Some("Needs a newer processor. Choose another build".into())
                }
            };
            // The entry of another choice has the name already.
            let name = is_default.then(|| proton::label(name));
            let parts: Vec<String> = name.into_iter().chain(state).collect();
            parts.join(" · ")
        });
        self.proton.set_subtitle(&about.unwrap_or_default());
        let works = installed.iter().filter(|build| proton::works_here(build));
        let names = works.map(|build| proton::name(build));
        // Without a build, there is nothing to follow.
        let latest = Family::ALL
            .into_iter()
            .filter(|family| family.works_here())
            .filter(|family| proton::latest(*family, &installed).is_some())
            .map(Family::latest_key);
        let mut names: Vec<String> = latest.chain(names).collect();
        // Written by hand, no longer installed, or not for this processor.
        names.extend(current.clone().filter(|name| !names.contains(name)));
        let builds = names
            .into_iter()
            .map(|n| (n.clone(), proton::label(&n)))
            .collect();
        // Only a saved choice is called a default. So where the default itself
        // is chosen, there is no entry for having none.
        let nothing = match inherited {
            Some(_) => Some("Default".into()),
            None if current.is_some() => None,
            None => Some("Not chosen yet".into()),
        };
        fill_choice(&self.proton, &self.builds, nothing, builds, current);
    }

    fn fill_fixes(&self, wanted: Option<&str>) -> Result<()> {
        if let Scope::Game(id) = &self.scope {
            let game = Library::new(&self.host).get(id)?;
            let build = proton::select(&self.host, wanted);
            let found = build.is_ok_and(|build| umu_database::fixes(&game, &build).found);
            self.fixes.set_visible(found);
        }
        Ok(())
    }

    fn fill_region(&self, own: &Settings, inherited: &Resolved) {
        // What the default is, by its label if it has one.
        let default = |inherited: &Option<String>, known: &[(String, String)]| {
            let name = match inherited {
                Some(name) => {
                    let known = known.iter().find(|(n, _)| n == name);
                    known.map_or(name.clone(), |(_, label)| label.clone())
                }
                None => "system".into(),
            };
            format!("Default ({name})")
        };
        fill_choice(
            &self.locale,
            &self.locales,
            Some(default(&inherited.locale, &self.known_locales)),
            self.known_locales.clone(),
            own.locale.clone(),
        );
        fill_choice(
            &self.timezone,
            &self.timezones,
            Some(default(&inherited.timezone, &self.known_timezones)),
            self.known_timezones.clone(),
            own.timezone.clone(),
        );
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
                let edit = gtk::Button::builder()
                    .icon_name("document-edit-symbolic")
                    .tooltip_text("Edit")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (weak, old) = (Rc::downgrade(self), (name.clone(), current.clone()));
                edit.connect_clicked(move |_| {
                    with(&weak, |this| this.edit_entry(pick, &old.0, &old.1));
                });
                row.add_suffix(&edit);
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

    fn edit_entry(self: &Rc<Self>, pick: Pick, name: &str, value: &str) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let field = |title: &str, text: &str| {
            let row = adw::EntryRow::builder()
                .title(title)
                .activates_default(true)
                .build();
            row.set_text(text);
            row
        };
        let (new_name, new_value) = (field("Name", name), field("Value", value));
        let group = adw::PreferencesGroup::new();
        group.add(&new_name);
        group.add(&new_value);
        let dialog = adw::AlertDialog::new(Some(&format!("Edit {name}")), None);
        dialog.set_extra_child(Some(&group));
        dialog.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("save"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        new_name.connect_changed({
            let dialog = dialog.downgrade();
            move |row| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_enabled("save", !row.text().trim().is_empty());
                }
            }
        });
        let (weak, old) = (Rc::downgrade(self), name.to_string());
        let value = new_value.clone();
        dialog.connect_response(Some("save"), move |_, _| {
            with(&weak, |this| {
                let (name, value) = (new_name.text(), value.text());
                let name = name.trim();
                let save = pick(this).save;
                this.save(|l| {
                    save(l, &this.scope, name, Some(unquote(&value)))?;
                    match name == old {
                        true => Ok(()),
                        false => save(l, &this.scope, &old, None),
                    }
                });
            });
        });
        dialog.present(Some(owner.gtk_window()));
        new_value.grab_focus();
    }

    /// Warn about variables that keep an option from working.
    fn mark_conflicts(&self, effective: &Resolved) {
        // For all games, check what any of them could use.
        let runner = self.runner.unwrap_or(Runner::Proton);
        for conflict in variables::conflicts(effective, runner) {
            for row in self.env.rows.borrow().iter() {
                if row.title() == conflict.name {
                    let subtitle = row.subtitle().unwrap_or_default();
                    row.set_subtitle(&format!("{subtitle}\n{}", conflict.effect));
                    let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
                    icon.add_css_class("warning");
                    row.add_prefix(&icon);
                }
            }
        }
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
        let this = self.clone();
        owner.clone().after_click(move || {
            if let Err(e) = this.refresh() {
                owner.show_error("Can't Read the Settings", &format!("{e:#}"));
            }
            owner.changed();
        });
        saved
    }
}

fn narrower_than(width: u32) -> adw::BreakpointCondition {
    adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        f64::from(width),
        adw::LengthUnit::Sp,
    )
}

/// A row that opens something when it is clicked anywhere.
pub fn opening_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .activatable(true)
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row
}

/// Among the permissions of games that Steam starts. Not a real one: with
/// network, nothing could keep a game from reaching Steam.
fn steam_access() -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title("Steam")
        .subtitle(
            "Always allowed. Steam isn't sandboxed, so a game made to attack it could get out",
        )
        .build();
    let switch = gtk::Switch::builder()
        .active(true)
        .sensitive(false)
        .valign(gtk::Align::Center)
        .build();
    row.add_suffix(&switch);
    row
}

/// Shown above the sandbox of games that Steam starts.
fn experimental() -> adw::PreferencesGroup {
    let row = adw::ActionRow::builder()
        .title("This is experimental")
        .subtitle(
            "Some Steam games may not start or work properly in the sandbox, especially with \
             anti-cheat. If so, set the mode to Off",
        )
        .build();
    row.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    group
}

/// A page with a header and, below it, tabs to switch between.
pub struct Tabs {
    pub view: adw::ToolbarView,
    pub header: adw::HeaderBar,
    /// Holds the tabs, in one row or in two.
    pub switcher: gtk::Box,
    pub stack: adw::ViewStack,
    /// The tabs once more, for a window where even short ones don't fit into
    /// one row. libadwaita's switcher would cut off their names.
    rows: gtk::FlowBox,
    /// Applies when the names of the tabs don't fit beside their icons.
    narrow: adw::Breakpoint,
    /// Applies when they don't fit below their icons either.
    tiny: adw::Breakpoint,
}

impl Tabs {
    pub fn new() -> Self {
        let stack = adw::ViewStack::new();
        let row = adw::ViewSwitcher::builder()
            .stack(&stack)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .build();
        let rows = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .visible(false)
            .build();
        let switcher = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .margin_bottom(6)
            .build();
        switcher.append(&row);
        switcher.append(&rows);
        let header = adw::HeaderBar::new();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.add_top_bar(&switcher);
        view.set_content(Some(&stack));
        let narrow = adw::Breakpoint::new(narrower_than(0));
        // Icons above the names.
        let policy = adw::ViewSwitcherPolicy::Narrow.to_value();
        narrow.add_setter(&row, "policy", Some(&policy));
        let tiny = adw::Breakpoint::new(narrower_than(0));
        tiny.add_setter(&row, "visible", Some(&false.to_value()));
        tiny.add_setter(&rows, "visible", Some(&true.to_value()));
        Self {
            view,
            header,
            switcher,
            stack,
            rows,
            narrow,
            tiny,
        }
    }

    /// The finished page. Tabs can still be added later.
    pub fn page(&self, title: &str) -> adw::NavigationPage {
        // Tells the breakpoint how wide the page is.
        let bin = adw::BreakpointBin::builder()
            .child(&self.view)
            .width_request(360)
            .height_request(200)
            .build();
        bin.add_breakpoint(self.narrow.clone());
        // If both apply, the last one counts.
        bin.add_breakpoint(self.tiny.clone());
        adw::NavigationPage::new(&sky::behind(&bin), title)
    }

    pub fn add(&self, title: &str, icon: &str) -> adw::PreferencesPage {
        let page = adw::PreferencesPage::new();
        self.stack
            .add_titled_with_icon(&page, Some(title), title, icon);
        // All tabs are as wide as the widest one, "Performance".
        let tabs = self.stack.pages().n_items();
        self.narrow.set_condition(Some(&narrower_than(tabs * 145)));
        self.tiny.set_condition(Some(&narrower_than(tabs * 84)));
        self.add_to_rows(title, icon);
        // Two rows of about the same length.
        let half = tabs.div_ceil(2);
        self.rows.set_min_children_per_line(half);
        self.rows.set_max_children_per_line(half);
        page
    }

    fn add_to_rows(&self, title: &str, icon: &str) {
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        content.append(&gtk::Image::from_icon_name(icon));
        content.append(&gtk::Label::new(Some(title)));
        let tab = gtk::ToggleButton::builder()
            .child(&content)
            .css_classes(["flat", "asterism-tab"])
            .build();
        // The button can be focused, so its place in the box shouldn't be.
        let child = gtk::FlowBoxChild::builder()
            .child(&tab)
            .focusable(false)
            .build();
        self.rows.insert(&child, -1);

        // The stack decides which tab is on, like with libadwaita's switcher.
        let name = title.to_string();
        self.stack
            .bind_property("visible-child-name", &tab, "active")
            .transform_to(move |_, shown: Option<String>| Some(shown.as_ref() == Some(&name)))
            .sync_create()
            .build();
        let (stack, name) = (self.stack.downgrade(), title.to_string());
        tab.connect_clicked(move |tab| {
            // A second click would turn it off.
            tab.set_active(true);
            if let Some(stack) = stack.upgrade() {
                stack.set_visible_child_name(&name);
            }
        });
    }

    /// `args` are the launch arguments, which only a single game has. `first`
    /// goes above everything else.
    pub fn add_launch(
        &self,
        editor: &Editor,
        program: Option<&adw::ActionRow>,
        args: Option<&adw::EntryRow>,
        first: Option<&adw::PreferencesGroup>,
    ) {
        let page = self.add("Launch", "applications-system-symbolic");
        if let Some(first) = first {
            page.add(first);
        }
        let command = adw::PreferencesGroup::builder().title("Command").build();
        if let Some(program) = program {
            command.add(program);
        }
        if let Some(args) = args {
            command.add(args);
        }
        command.add(&editor.wrappers);
        page.add(&command);
        for group in &editor.launch {
            page.add(group);
        }
    }

    /// What only games on Wine or Proton have; no tab at all for others.
    pub fn add_wine(&self, editor: &Editor, components: Option<&adw::PreferencesGroup>) {
        let groups = [
            editor.runner_group.as_ref(),
            components,
            editor.dll_group.as_ref(),
        ];
        let groups: Vec<_> = groups.into_iter().flatten().collect();
        if groups.is_empty() {
            return;
        }
        // Named after what the game uses. Not "Windows", which sounds like
        // something about the display. Steam uses Proton.
        let title = match editor.runner {
            Some(Runner::Wine) => "Wine",
            _ => "Proton",
        };
        let page = self.add(title, "asterism-wine-symbolic");
        for group in groups {
            page.add(group);
        }
    }

    /// `first` goes above everything else.
    pub fn add_performance(&self, editor: &Editor, first: Option<&adw::PreferencesGroup>) {
        let page = self.add("Performance", "power-profile-performance-symbolic");
        if let Some(first) = first {
            page.add(first);
        }
        for section in &editor.tools.sections {
            page.add(&section.group);
        }
    }

    pub fn add_sandbox(
        &self,
        editor: &Editor,
        first: Option<&adw::PreferencesGroup>,
        saves: Option<&adw::PreferencesGroup>,
    ) {
        let page = self.add("Sandbox", "security-high-symbolic");
        if let Some(first) = first {
            page.add(first);
        }
        for group in &editor.sandbox {
            // Next to the other folders, which come last.
            if *group == editor.folder_group
                && let Some(saves) = saves
            {
                page.add(saves);
            }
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

/// Call `save` when the user is done with a field: with Enter, or on leaving it
/// for anything else. So nothing has to be confirmed, as with all other options.
/// `save` returns false if it failed, and then the field stays marked.
pub fn save_when_done(
    row: &impl IsA<adw::EntryRow>,
    save: impl Fn(&adw::EntryRow) -> bool + 'static,
) {
    let row: &adw::EntryRow = row.upcast_ref();
    let before = Rc::new(RefCell::new(row.text()));
    let done = {
        let before = before.clone();
        Rc::new(move |row: &adw::EntryRow| {
            let text = row.text();
            // Not borrowed anymore while saving, which may change the field.
            if before.replace(text.clone()) == text {
                return;
            }
            match save(row) {
                true => row.remove_css_class("error"),
                false => row.add_css_class("error"),
            }
        })
    };
    let focus = gtk::EventControllerFocus::new();
    let weak = row.downgrade();
    focus.connect_enter(move |_| {
        if let Some(row) = weak.upgrade() {
            before.replace(row.text());
        }
    });
    let (weak, leave) = (row.downgrade(), done.clone());
    focus.connect_leave(move |_| {
        if let Some(row) = weak.upgrade() {
            leave(&row);
        }
    });
    row.add_controller(focus);
    row.connect_entry_activated(move |row| done(row));
}

/// A field for something new, with a button to add it. Enter does the same.
pub fn add_row(title: &str) -> (adw::EntryRow, gtk::Button) {
    let row = adw::EntryRow::builder().title(title).build();
    let button = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Add")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .sensitive(false)
        .build();
    row.add_suffix(&button);
    let (weak, add) = (button.downgrade(), button.downgrade());
    row.connect_changed(move |row| {
        if let Some(button) = weak.upgrade() {
            button.set_sensitive(!row.text().trim().is_empty());
        }
    });
    row.connect_entry_activated(move |_| {
        if let Some(button) = add.upgrade().filter(|b| b.is_sensitive()) {
            button.emit_clicked();
        }
    });
    (row, button)
}

/// Leaves the cursor alone if nothing is different.
pub fn fill_text(row: &adw::EntryRow, text: &str) {
    if row.text() != text {
        row.set_text(text);
    }
}

/// Offer all `options`, which are values with their labels, and first of all
/// `nothing`: the label for having no value. `values` gets what is behind each entry.
fn fill_choice(
    row: &adw::ComboRow,
    values: &RefCell<Vec<Option<String>>>,
    nothing: Option<String>,
    options: Vec<(String, String)>,
    current: Option<String>,
) {
    let mut new: Vec<Option<String>> = nothing.iter().map(|_| None).collect();
    let mut labels: Vec<String> = nothing.into_iter().collect();
    for (value, label) in options {
        labels.push(label);
        new.push(Some(value));
    }
    if !new.contains(&current) {
        // Written by hand, or no longer installed.
        labels.extend(current.clone());
        new.push(current.clone());
    }
    let selected = new.iter().position(|v| *v == current).unwrap_or(0);
    let shown: Vec<String> = match row.model().and_downcast::<gtk::StringList>() {
        Some(list) => (0..list.n_items())
            .filter_map(|i| list.string(i).map(String::from))
            .collect(),
        None => Vec::new(),
    };
    // The labels can change alone, such as that of the default.
    if *values.borrow() != new || shown != labels {
        // GTK reports a new selection as soon as the model changes, so
        // `values` must not be borrowed at that point.
        values.replace(new);
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        row.set_model(Some(&gtk::StringList::new(&labels)));
    }
    row.set_selected(selected as u32);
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
/// A value as somebody would write it in a shell. There, quotes around it are
/// not a part of it.
fn unquote(text: &str) -> &str {
    let text = text.trim();
    let inside = |q: char| text.strip_prefix(q)?.strip_suffix(q);
    let inside = ['"', '\''].into_iter().find_map(|q| Some((q, inside(q)?)));
    match inside {
        Some((q, inside)) if !inside.contains(q) => inside,
        _ => text,
    }
}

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
    fn values_lose_only_the_quotes_around_them() {
        for (text, value) in [
            (" \"16:0,1\" ", "16:0,1"),
            ("'a b'", "a b"),
            ("n,b", "n,b"),
            ("\"\"", ""),
            ("\"", "\""),
            ("\"a\" \"b\"", "\"a\" \"b\""),
            ("a\"b\"", "a\"b\""),
        ] {
            assert_eq!(unquote(text), value);
        }
    }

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

    #[test]
    #[ignore = "needs a display"]
    fn only_a_saved_proton_is_called_the_default() {
        adw::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        for name in ["GE-Proton900-1", "GE-Proton900-2"] {
            let build = host.xdg_data.join("Steam/compatibilitytools.d").join(name);
            std::fs::create_dir_all(&build).unwrap();
            for file in ["proton", "toolmanifest.vdf"] {
                std::fs::write(build.join(file), "").unwrap();
            }
        }
        let games = host.config_dir.join("games");
        std::fs::create_dir_all(&games).unwrap();
        std::fs::write(games.join("g.toml"), "name='G'\nrunner='proton'\nexe='/g'").unwrap();
        let app = adw::Application::builder().build();
        app.register(adw::gio::Cancellable::NONE).unwrap();
        let owner = Window::new(&app, host.clone());
        let editor = |scope| Editor::new(&owner, scope, Some(Runner::Proton));
        let (defaults, game) = (
            editor(Scope::Runner(Runner::Proton)),
            editor(Scope::Game("g".into())),
        );
        // The first entry, the chosen one, and the line below the title.
        let shown = |editor: &Rc<Editor>| {
            editor.refresh().unwrap();
            let list = editor.proton.model().and_downcast::<gtk::StringList>();
            let list = list.unwrap();
            let text = |i| list.string(i).unwrap().to_string();
            let below = editor.proton.subtitle().unwrap_or_default().to_string();
            (text(0), text(editor.proton.selected()), below)
        };
        let library = Library::new(&host);
        let choose = |name| {
            let scope = Scope::Runner(Runner::Proton);
            library.set_proton(&scope, name).unwrap();
        };
        let expect = |editor: &Rc<Editor>, first: &str, chosen: &str, below: &str| {
            assert_eq!(shown(editor), (first.into(), chosen.into(), below.into()));
        };
        let latest = "Latest GE-Proton";

        expect(&game, "Not chosen yet", "Not chosen yet", "");
        choose(Some("GE-Proton900-1"));
        // The default can't be deleted by choosing "Default".
        expect(&defaults, latest, "GE-Proton900-1", "");
        expect(&game, "Default", "Default", "GE-Proton900-1");
        choose(Some("GE-Proton900-2"));
        expect(&game, "Default", "Default", "GE-Proton900-2");
        choose(Some("latest-ge"));
        expect(&defaults, latest, latest, "Now GE-Proton900-2");
        let below = "Latest GE-Proton · Now GE-Proton900-2";
        expect(&game, "Default", "Default", below);
        choose(Some("GE-Proton800-1"));
        let missing = "Not installed. Choose another build";
        expect(&defaults, latest, "GE-Proton800-1", missing);
        let below = "GE-Proton800-1 · Not installed. Choose another build";
        expect(&game, "Default", "Default", below);
        // The game's own choice says nothing about the default.
        let own = Scope::Game("g".into());
        library.set_proton(&own, Some("GE-Proton900-1")).unwrap();
        expect(&game, "Default", "GE-Proton900-1", "");
        // Showing all of this has changed nothing.
        let text = std::fs::read_to_string(host.config_dir.join("config.toml")).unwrap();
        assert!(text.contains("GE-Proton800-1"), "{text}");
    }

    #[test]
    #[ignore = "needs a display"]
    fn fields_save_when_they_are_left() {
        adw::init().unwrap();
        let (field, other) = (adw::EntryRow::new(), gtk::Button::new());
        field.set_text("old");
        let (new, add) = add_row("New");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&field);
        content.append(&new);
        content.append(&other);
        let window = adw::Window::builder().content(&content).build();
        window.present();

        let saved: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = saved.clone();
        save_when_done(&field, move |row| {
            log.borrow_mut().push(row.text().into());
            row.text() != "bad"
        });
        let edit = |text: &str| {
            field.grab_focus();
            field.set_text(text);
            other.grab_focus();
        };
        // Only looking at it saves nothing.
        edit("old");
        assert!(saved.borrow().is_empty());
        edit("new");
        assert_eq!(*saved.borrow(), ["new"]);
        // Enter saves, and leaving doesn't do it again.
        field.grab_focus();
        field.set_text("enter");
        field.emit_by_name::<()>("entry-activated", &[]);
        other.grab_focus();
        assert_eq!(*saved.borrow(), ["new", "enter"]);
        // What can't be saved is marked until it is corrected.
        edit("bad");
        assert!(field.has_css_class("error"));
        edit("good");
        assert!(!field.has_css_class("error"));
        // Closing the window while typing.
        field.grab_focus();
        field.set_text("last");
        GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
        assert_eq!(saved.borrow().last().unwrap(), "last");

        let added = Rc::new(Cell::new(0));
        let count = added.clone();
        add.connect_clicked(move |_| count.set(count.get() + 1));
        new.emit_by_name::<()>("entry-activated", &[]);
        assert_eq!(added.get(), 0);
        new.set_text("A=1");
        new.emit_by_name::<()>("entry-activated", &[]);
        assert_eq!(added.get(), 1);
    }
}
