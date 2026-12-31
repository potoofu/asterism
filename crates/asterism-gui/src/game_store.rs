//! The tab of a game that is named after its store: what the store has for it, and what of that is
//! installed.

use crate::backups::ask_without;
use crate::downloads::{self, Download, Part};
use crate::game_page::info_row;
use crate::store;
use crate::trash::{NoTrash, ask_delete, trash};
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::addons::{self, Job, State};
use asterism_core::backup::NoBackup;
use asterism_core::config::{Game, Runner};
use asterism_core::delete::delete;
use asterism_core::library::Library;
use asterism_core::source::{Account, Details, Extra, Installer, Origin, Product, Store};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;

pub struct StoreTab {
    /// `Weak`, because the window owns the page that this is on.
    owner: Weak<Window>,
    /// Of the game in the library.
    id: String,
    origin: Origin,
    page: adw::PreferencesPage,
    /// What is on the page now.
    groups: RefCell<Vec<adw::PreferencesGroup>>,
    details: RefCell<Option<Details>>,
    /// What the store says is installed, if nothing on this computer does.
    found_version: RefCell<Option<String>>,
    loading: Cell<bool>,
    /// What the page was last filled with, so that it is only rebuilt, and
    /// scrolled back up, if something is different.
    shown: RefCell<Option<Shown>>,
}

#[derive(PartialEq)]
struct Shown {
    busy: bool,
    installed: BTreeMap<String, String>,
    /// These are downloaded.
    extras: Vec<bool>,
}

impl StoreTab {
    pub fn new(
        owner: &Rc<Window>,
        id: &str,
        origin: Origin,
        page: adw::PreferencesPage,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            owner: Rc::downgrade(owner),
            id: id.into(),
            origin,
            page,
            groups: RefCell::default(),
            details: RefCell::default(),
            found_version: RefCell::default(),
            loading: Cell::new(false),
            shown: RefCell::default(),
        });
        // Only go online once somebody looks at this tab.
        let weak = Rc::downgrade(&this);
        this.page.connect_map(move |_| {
            if let Some(this) = weak.upgrade()
                && this.details.borrow().is_none()
            {
                this.load();
            }
        });
        this
    }

    /// Show what has changed on this computer.
    pub fn refresh(self: &Rc<Self>) {
        let details = self.details.borrow();
        let Some((details, owner)) = details.as_ref().zip(self.owner.upgrade()) else {
            return;
        };
        let host = owner.host();
        let Ok(game) = Library::new(host).get(&self.id) else {
            return;
        };
        let mut installed = addons::installed(host, &game);
        if let Some(found) = &*self.found_version.borrow()
            && let Some(version) = installed.get_mut(&self.origin.id)
            && version.is_empty()
        {
            version.clone_from(found);
        }
        let is_there = |extra| addons::has_extra(host, &game, extra);
        let now = Shown {
            busy: owner.is_busy(&self.id),
            installed,
            extras: details.extras.iter().map(is_there).collect(),
        };
        if self.shown.borrow().as_ref() == Some(&now) {
            return;
        }
        self.show_details(&owner, &game, details, &now);
        self.shown.replace(Some(now));
    }

    fn show(&self, groups: Vec<adw::PreferencesGroup>) {
        for group in &groups {
            self.page.add(group);
        }
        for old in self.groups.replace(groups) {
            self.page.remove(&old);
        }
    }

    /// Something other than details.
    fn show_text(&self, text: &str, button: Option<&gtk::Button>) {
        self.shown.take();
        let group = self.group(self.origin.store.source().name());
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(text);
        if let Some(button) = button {
            row.add_suffix(button);
        }
        group.add(&row);
        self.show(vec![group]);
    }

    fn group(&self, title: &str) -> adw::PreferencesGroup {
        adw::PreferencesGroup::builder()
            .title(glib::markup_escape_text(title))
            .build()
    }

    fn load(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let store = self.origin.store;
        let name = store.source().name();
        let Some(account) = store.source().account() else {
            return self.show_other();
        };
        let library = Library::new(owner.host());
        if library.global().is_ok_and(|g| !g.stores().contains(&store)) {
            return self.show_text(&format!("{name} is switched off in the preferences"), None);
        }
        if !account.is_logged_in(owner.host()) {
            let button = self.button("Log In", move |this, owner| {
                let weak = Rc::downgrade(this);
                store::log_in(owner, store, account, move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.load();
                    }
                });
            });
            let text = format!("Log in to {name} to see updates, DLC and extras");
            return self.show_text(&text, Some(&button));
        }
        if self.loading.replace(true) {
            return;
        }
        self.show_text(&format!("Asking {name}"), None);
        let game = library.get(&self.id).ok();
        let answer = gio::spawn_blocking({
            let (host, id) = (owner.host().clone(), self.origin.id.clone());
            move || {
                let language = game.as_ref().and_then(|g| g.installed.language.as_deref());
                let details = account.details(&host, &id, language)?;
                let version = game.and_then(|g| addons::find_version(&host, &g, account));
                anyhow::Ok((details, version))
            }
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            let answer = answer.await;
            this.loading.set(false);
            let error = match answer {
                Ok(Ok((details, version))) => {
                    this.found_version.replace(version);
                    this.details.replace(Some(details));
                    return this.refresh();
                }
                Ok(Err(e)) => format!("{e:#}"),
                Err(_) => "Asterism hit a bug".into(),
            };
            let retry = this.button("Try Again", |this, _| this.load());
            this.show_text(&format!("Couldn't ask {name}: {error}"), Some(&retry));
        });
    }

    /// For stores that manage their games themselves.
    fn show_other(self: &Rc<Self>) {
        let group = self.group("In the Store");
        if self.origin.store == Store::Steam {
            group.set_description(Some("Steam itself installs updates and DLC"));
            let page = format!("https://store.steampowered.com/app/{}/", self.origin.id);
            group.add(&self.page_row(&page));
        }
        group.add(&info_row("ID", &self.origin.id));
        self.show(vec![group]);
    }

    fn show_details(
        self: &Rc<Self>,
        owner: &Rc<Window>,
        game: &Game,
        details: &Details,
        now: &Shown,
    ) {
        let mut groups = vec![self.game_group(game, details, now)];
        if !details.addons.is_empty() || details.not_owned > 0 {
            groups.push(self.addons_group(game, details, now));
        }
        if !details.extras.is_empty() {
            groups.push(self.extras_group(owner, game, details, now));
        }
        self.show(groups);
    }

    fn game_group(
        self: &Rc<Self>,
        game: &Game,
        details: &Details,
        now: &Shown,
    ) -> adw::PreferencesGroup {
        let group = self.group(self.origin.store.source().name());
        let again = self.button("Check Again", |this, _| this.load());
        again.add_css_class("flat");
        group.set_header_suffix(Some(&again));

        let or_unknown = |version: Option<&str>| match version {
            None | Some("") => "Unknown".to_string(),
            Some(version) => version.to_string(),
        };
        let version = now.installed.get(&details.game.id).map(String::as_str);
        group.add(&info_row("Installed version", &or_unknown(version)));
        let newest = addons::installer(game, &details.game);
        let latest = or_unknown(newest.and_then(|i| i.version.as_deref()));
        let row = info_row("Newest version", &latest);
        let old = match addons::state(game, &details.game, &now.installed) {
            State::Old(version) => Some(Some(version)),
            State::Unknown => Some(None),
            State::Missing | State::Current => None,
        };
        if let (Some(version), Some(full)) = (old, newest) {
            // Without a version this can't be called an update.
            let known = version.is_some();
            let patch = version.and_then(|v| addons::patch(game, &details.game, &v).cloned());
            let verb = if known { "Update" } else { "Reinstall" };
            let (product, full) = (details.game.clone(), full.clone());
            let update = self.button(verb, move |this, owner| {
                this.ask_update(owner, verb, &product, full.clone(), patch.clone());
            });
            if known {
                update.add_css_class("suggested-action");
            }
            update.set_sensitive(!now.busy);
            row.add_suffix(&update);
        }
        group.add(&row);
        if let Some(date) = &details.released {
            group.add(&info_row("Released", &shown_date(date)));
        }
        if let Some(page) = &details.page {
            group.add(&self.page_row(page));
        }
        group.add(&info_row("ID", &self.origin.id));
        group
    }

    fn addons_group(
        self: &Rc<Self>,
        game: &Game,
        details: &Details,
        now: &Shown,
    ) -> adw::PreferencesGroup {
        let group = self.group("DLC");
        let others = details.not_owned;
        let text = match others {
            0 => None,
            1 => Some("1 more isn't in your account".to_string()),
            _ => Some(format!("{others} more aren't in your account")),
        };
        group.set_description(text.as_deref());
        let mut missing = Vec::new();
        for addon in &details.addons {
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&addon.name);
            let state = addons::state(game, addon, &now.installed);
            let Some(installer) = addons::installer(game, addon) else {
                row.set_subtitle(match (&state, game.runner) {
                    (State::Missing, Runner::Native) => "Not available for Linux",
                    (State::Missing, _) => "Not available for Windows",
                    _ => "Installed",
                });
                group.add(&row);
                continue;
            };
            let job = Job::Install {
                product: addon.id.clone(),
                name: addon.name.clone(),
                installer: installer.clone(),
                patch: false,
            };
            let label = match &state {
                State::Missing => "Install",
                State::Old(_) => "Update",
                State::Unknown => "Reinstall",
                State::Current => "",
            };
            row.set_subtitle(&match &state {
                State::Current => "Installed".to_string(),
                State::Missing => size(installer.size),
                State::Unknown => {
                    format!("Installed, unknown version, {}", size(installer.size))
                }
                State::Old(_) => {
                    let version = installer.version.as_deref().unwrap_or_default();
                    format!("Update to {version}, {}", size(installer.size))
                }
            });
            if state != State::Current {
                let button = self.job_button(label, vec![job.clone()], now.busy);
                row.add_suffix(&button);
            }
            if matches!(state, State::Missing | State::Old(_)) {
                missing.push(job);
            }
            group.add(&row);
        }
        if missing.len() > 1 {
            group.set_header_suffix(Some(&self.all_button("Install", missing, now.busy)));
        }
        group
    }

    fn extras_group(
        self: &Rc<Self>,
        owner: &Rc<Window>,
        game: &Game,
        details: &Details,
        now: &Shown,
    ) -> adw::PreferencesGroup {
        let group = self.group("Extras");
        let mut missing = Vec::new();
        for (extra, is_there) in details.extras.iter().zip(&now.extras) {
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&extra.name);
            row.set_subtitle(&describe(extra));
            if *is_there {
                let folder = folder_of(owner, game, extra);
                let open = self.button("Open", move |_, owner| open_folder(owner, &folder));
                if let Some(file) = addons::extra_setup(game, &folder_of(owner, game, extra)) {
                    let name = extra.name.clone();
                    let install = self.button("Install", move |this, owner| {
                        this.ask_setup(owner, &name, &file);
                    });
                    install.set_sensitive(!now.busy);
                    row.add_suffix(&install);
                }
                row.add_suffix(&open);
                let (name, folder) = (extra.name.clone(), folder_of(owner, game, extra));
                let delete = self.button("", move |this, owner| {
                    this.trash_extra(owner, &name, &folder);
                });
                delete.set_icon_name("user-trash-symbolic");
                delete.set_tooltip_text(Some("Move to the trash"));
                delete.add_css_class("flat");
                delete.set_sensitive(!now.busy);
                row.add_suffix(&delete);
            } else {
                let job = Job::Extra(extra.clone());
                row.add_suffix(&self.job_button("Download", vec![job.clone()], now.busy));
                missing.push(job);
            }
            group.add(&row);
        }
        if missing.len() > 1 {
            group.set_header_suffix(Some(&self.all_button("Download", missing, now.busy)));
        }
        group
    }

    // ---- Buttons ----

    fn button(
        self: &Rc<Self>,
        label: &str,
        action: impl Fn(&Rc<Self>, &Rc<Window>) + 'static,
    ) -> gtk::Button {
        let button = gtk::Button::builder()
            .label(label)
            .valign(gtk::Align::Center)
            .build();
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade()
                && let Some(owner) = this.owner.upgrade()
            {
                action(&this, &owner);
            }
        });
        button
    }

    fn job_button(self: &Rc<Self>, label: &str, jobs: Vec<Job>, busy: bool) -> gtk::Button {
        let button = self.button(label, move |this, owner| this.run(owner, jobs.clone()));
        button.set_sensitive(!busy);
        button
    }

    /// Asks first, because this can be a lot.
    fn all_button(self: &Rc<Self>, verb: &'static str, jobs: Vec<Job>, busy: bool) -> gtk::Button {
        let button = self.button(&format!("{verb} All"), move |this, owner| {
            let total = jobs.iter().map(Job::size).sum();
            let dialog = adw::AlertDialog::new(
                Some(&format!("{verb} All {}?", jobs.len())),
                Some(&format!("The download is {} in total.", size(total))),
            );
            dialog.add_responses(&[("cancel", "Cancel"), ("start", verb)]);
            dialog.set_response_appearance("start", adw::ResponseAppearance::Suggested);
            let (this, jobs) = (this.clone(), jobs.clone());
            let window = owner.clone();
            dialog.connect_response(Some("start"), move |_, _| this.run(&window, jobs.clone()));
            dialog.present(Some(owner.gtk_window()));
        });
        button.add_css_class("flat");
        button.set_sensitive(!busy);
        button
    }

    fn page_row(self: &Rc<Self>, page: &str) -> adw::ActionRow {
        let row = info_row("Store page", page);
        let page = page.to_string();
        let open = self.button("Open", move |_, owner| {
            let (launcher, owner) = (gtk::UriLauncher::new(&page), owner.clone());
            let window = owner.gtk_window().clone();
            launcher.launch(Some(&window), gio::Cancellable::NONE, move |result| {
                if let Err(e) = result {
                    owner.show_error("Couldn't Open It", &e.to_string());
                }
            });
        });
        row.add_suffix(&open);
        row
    }

    fn ask_update(
        self: &Rc<Self>,
        owner: &Rc<Window>,
        verb: &str,
        product: &Product,
        full: Installer,
        patch: Option<Installer>,
    ) {
        let dialog = adw::AlertDialog::new(
            Some(&format!("{verb} {}?", product.name)),
            Some(
                "Your saves stay. Game files that you changed yourself, for example with mods, \
                 can be replaced.",
            ),
        );
        dialog.add_response("cancel", "Cancel");
        dialog.set_close_response("cancel");
        // The patch is quicker, but only the full one repairs a broken game.
        let label = match patch {
            Some(_) => format!("Everything ({})", size(full.size)),
            None => format!("{verb} ({})", size(full.size)),
        };
        dialog.add_response("full", &label);
        let main = match &patch {
            Some(patch) => {
                dialog.add_response("patch", &format!("Only Changes ({})", size(patch.size)));
                "patch"
            }
            None => "full",
        };
        dialog.set_response_appearance(main, adw::ResponseAppearance::Suggested);
        let (this, window) = (self.clone(), owner.clone());
        let (id, name) = (product.id.clone(), product.name.clone());
        dialog.connect_response(None, move |_, response| {
            let installer = match response {
                "full" => full.clone(),
                "patch" => patch.clone().unwrap_or_else(|| full.clone()),
                _ => return,
            };
            let job = Job::Install {
                product: id.clone(),
                name: name.clone(),
                installer,
                patch: response == "patch",
            };
            this.run(&window, vec![job]);
        });
        dialog.present(Some(owner.gtk_window()));
    }

    fn ask_setup(self: &Rc<Self>, owner: &Rc<Window>, name: &str, file: &Path) {
        let dialog = adw::AlertDialog::new(
            Some(&format!("Install {name}?")),
            Some(
                "This extra is a setup program, which can change or replace the game. It runs in \
                 the game's sandbox. Keep the folder that it suggests.",
            ),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("start", "Install")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("start", adw::ResponseAppearance::Suggested);
        let (this, window) = (self.clone(), owner.clone());
        let job = Job::Setup {
            name: name.into(),
            file: file.into(),
        };
        dialog.connect_response(Some("start"), move |_, _| {
            this.run(&window, vec![job.clone()]);
        });
        dialog.present(Some(owner.gtk_window()));
    }

    /// Doesn't ask, because it can be brought back or downloaded again.
    fn trash_extra(self: &Rc<Self>, owner: &Rc<Window>, name: &str, folder: &Path) {
        // Something may have started since the button was drawn.
        if owner.is_busy(&self.id) {
            return;
        }
        match trash(folder).map_err(|e| e.downcast::<NoTrash>()) {
            Ok(()) => owner.toast(&format!("{name} is in the trash")),
            Err(Ok(e)) => {
                let (this, window) = (self.clone(), owner.clone());
                let (name, folder) = (name.to_string(), folder.to_path_buf());
                ask_delete(owner, &[e], "", move || {
                    this.delete_extra(&window, name, folder);
                });
            }
            Err(Err(e)) => owner.show_error("Couldn't Delete It", &format!("{e:#}")),
        }
        self.refresh();
    }

    /// For good, on a drive without a trash.
    fn delete_extra(self: &Rc<Self>, owner: &Rc<Window>, name: String, folder: PathBuf) {
        let done = owner.work(&self.id, move || delete(&folder));
        let (this, owner) = (self.clone(), owner.clone());
        glib::spawn_future_local(async move {
            match done.await {
                Ok(()) => owner.toast(&format!("Deleted {name}")),
                Err(e) => owner.show_error("Couldn't Delete It", &format!("{e:#}")),
            }
            this.refresh();
        });
    }

    fn run(self: &Rc<Self>, owner: &Rc<Window>, jobs: Vec<Job>) {
        self.run_jobs(owner, jobs, false);
    }

    fn run_jobs(self: &Rc<Self>, owner: &Rc<Window>, mut jobs: Vec<Job>, skip_backup: bool) {
        let account: Option<&'static dyn Account> = self.origin.store.source().account();
        let Some(account) = account.filter(|_| !owner.is_busy(&self.id)) else {
            return;
        };
        let game = Library::new(owner.host()).get(&self.id);
        let folders = game
            .as_ref()
            .map(|g| addons::folders(owner.host(), g, &jobs));
        let folders = folders.unwrap_or_default();
        let name = game.map_or_else(|_| self.id.clone(), |game| game.name);
        let parts = jobs.iter().map(|job| Part {
            name: job.name().into(),
            size: job.size(),
        });
        let done_text = match jobs.as_slice() {
            [Job::Extra(extra)] => format!("{} is downloaded", extra.name),
            [job] => format!("{} is installed", job.name()),
            _ => format!("{name}: all {} downloads are done", jobs.len()),
        };
        let download = Download::new(&self.id, &name, parts.collect());
        download.uses(folders);
        downloads::start(owner, &download);
        let done = owner.work(&self.id, {
            let (host, id) = (owner.host().clone(), self.id.clone());
            let progress = download.progress.clone();
            let jobs = jobs.clone();
            move || addons::run(&host, &id, account, &jobs, skip_backup, &progress)
        });
        let (owner, this) = (owner.clone(), self.clone());
        glib::spawn_future_local(async move {
            let result = done.await;
            // Some of the jobs can be done even if a later one wasn't.
            owner.changed();
            this.refresh();
            match result {
                Ok(()) => owner.toast(&done_text),
                Err(_) if download.is_stopped() => {
                    let installing = &download.progress.installing;
                    owner.toast(match installing.load(Ordering::Relaxed) {
                        true => "Stopped while installing. Try again if the game has problems",
                        false => "Download stopped",
                    });
                }
                Err(e) if e.is::<NoBackup>() => {
                    // Those before this one are done.
                    let rest = jobs.split_off(download.progress.job.load(Ordering::Relaxed));
                    let window = owner.clone();
                    ask_without(&owner, &e, move || this.run_jobs(&window, rest, true));
                }
                Err(e) => owner.show_error(
                    &format!("Couldn't Finish This for {name}"),
                    &format!("{e:#}"),
                ),
            }
            downloads::end(&owner, &download);
        });
    }
}

fn folder_of(owner: &Rc<Window>, game: &Game, extra: &Extra) -> PathBuf {
    addons::extra_folder(owner.host(), game, extra)
}

fn open_folder(owner: &Rc<Window>, folder: &Path) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(folder)));
    let (owner, window) = (owner.clone(), owner.gtk_window().clone());
    launcher.launch(Some(&window), gio::Cancellable::NONE, move |result| {
        if let Err(e) = result {
            owner.show_error("Couldn't Open It", &e.to_string());
        }
    });
}

fn size(bytes: u64) -> String {
    match bytes {
        0 => "size unknown".into(),
        bytes => glib::format_size(bytes).into(),
    }
}

/// "audio, 331 MB"
fn describe(extra: &Extra) -> String {
    match extra.kind.is_empty() {
        true => size(extra.size),
        false => format!("{}, {}", extra.kind, size(extra.size)),
    }
}

/// "2016-02-26" the way the user writes dates.
fn shown_date(date: &str) -> String {
    let parsed = glib::DateTime::from_iso8601(&format!("{date}T12:00:00Z"), None);
    let shown = parsed.ok().and_then(|d| d.format("%x").ok());
    shown.map_or_else(|| date.to_string(), String::from)
}
