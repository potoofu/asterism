//! The "Proton" tab of the preferences: the builds, and downloading new ones.

use crate::downloads::{self, Download, Part};
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::ge_proton::{self, Release};
use asterism_core::host::Host;
use asterism_core::{launch, proton};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;

/// What the download button knows the runtime as.
const RUNTIME: &str = "proton-runtime";

struct Tab {
    owner: Weak<Window>,
    runtime: adw::ActionRow,
    set_up: gtk::Button,
    installed: adw::PreferencesGroup,
    available: adw::PreferencesGroup,
    check: gtk::Button,
    releases: RefCell<Vec<Release>>,
    /// Each with the group that it is in.
    rows: RefCell<Vec<(adw::PreferencesGroup, adw::ActionRow)>>,
    checking: Cell<bool>,
}

pub fn fill(owner: &Rc<Window>, page: &adw::PreferencesPage) {
    let button = |label: &str| {
        gtk::Button::builder()
            .label(label)
            .valign(gtk::Align::Center)
            .build()
    };
    let set_up = button("Set Up");
    let check = button("Show Versions");
    let runtime = adw::ActionRow::builder().title("Runtime").build();
    runtime.add_suffix(&set_up);
    let general = adw::PreferencesGroup::new();
    general.add(&runtime);
    let installed = adw::PreferencesGroup::builder()
        .title("Installed Builds")
        .build();
    let available = adw::PreferencesGroup::builder()
        .title("GE-Proton")
        .description(
            "Proton with more fixes for games, made by GloriousEggroll. Asterism keeps it in its \
             own folder, and games only use a new version if you choose it.",
        )
        .header_suffix(&check)
        .build();
    for group in [&general, &installed, &available] {
        page.add(group);
    }
    let this = Rc::new(Tab {
        owner: Rc::downgrade(owner),
        runtime,
        set_up,
        installed,
        available,
        check,
        releases: RefCell::default(),
        rows: RefCell::default(),
        checking: Cell::default(),
    });
    // These callbacks keep the tab alive for as long as its buttons exist. The
    // tab holds the buttons, too, so this circle has to be opened at the end.
    let keep = RefCell::new(Some(this.clone()));
    page.connect_destroy(move |_| drop(keep.take()));
    let weak = Rc::downgrade(&this);
    this.set_up.connect_clicked(move |_| {
        if let Some(this) = weak.upgrade() {
            this.set_up();
        }
    });
    let weak = Rc::downgrade(&this);
    this.check.connect_clicked(move |_| {
        if let Some(this) = weak.upgrade() {
            this.look_for_versions();
        }
    });
    this.refresh();
}

fn key(name: &str) -> String {
    format!("proton-{name}")
}

impl Tab {
    fn refresh(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let host = owner.host();
        for (group, row) in self.rows.take() {
            group.remove(&row);
        }
        let builds = proton::installed(host);
        let missing = ge_proton::needs_runtime(host);
        let busy = owner.downloads().has(RUNTIME);
        self.set_up.set_visible(missing);
        self.set_up.set_sensitive(!busy && !builds.is_empty());
        self.runtime
            .set_subtitle(match (missing, builds.is_empty()) {
                (false, _) => "Ready",
                (true, _) if busy => "Being set up",
                (true, true) => "Needed by all builds. Download one first",
                (true, false) => "Needed by all builds, and only downloaded once",
            });
        self.installed.set_description(match builds.is_empty() {
            true => Some("None yet. Windows games need one. Download the newest one below"),
            false => None,
        });
        let default = ge_proton::default(host).ok();
        for build in &builds {
            let is_default = build.canonicalize().ok() == default;
            let row = self.build_row(host, build, is_default);
            self.insert(&self.installed, row);
        }
        for release in self.releases.borrow().iter() {
            let there = builds.iter().any(|b| proton::name(b) == release.name);
            let row = self.release_row(&owner, release, there);
            self.insert(&self.available, row);
        }
    }

    fn insert(&self, group: &adw::PreferencesGroup, row: adw::ActionRow) {
        group.add(&row);
        self.rows.borrow_mut().push((group.clone(), row));
    }

    fn build_row(self: &Rc<Self>, host: &Host, build: &Path, is_default: bool) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(proton::name(build))
            .subtitle(build.display().to_string())
            .build();
        if is_default {
            let label = gtk::Label::builder()
                .label("Default")
                .tooltip_text("Change it under Defaults, for all games or only for some")
                .css_classes(["dim-label"])
                .build();
            row.add_suffix(&label);
        }
        if ge_proton::is_own(host, build) {
            let delete = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text("Delete")
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let (this, build) = (Rc::downgrade(self), build.to_path_buf());
            delete.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.ask_delete(build.clone());
                }
            });
            row.add_suffix(&delete);
        }
        row
    }

    fn release_row(
        self: &Rc<Self>,
        owner: &Rc<Window>,
        release: &Release,
        there: bool,
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(&release.name)
            .subtitle(glib::format_size(release.size))
            .build();
        let loading = owner.downloads().has(&key(&release.name));
        if there || loading {
            let text = if there { "Installed" } else { "Downloading" };
            row.add_suffix(&gtk::Label::new(Some(text)));
            return row;
        }
        let button = gtk::Button::builder()
            .icon_name("folder-download-symbolic")
            .tooltip_text("Download")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let (this, release) = (Rc::downgrade(self), release.clone());
        button.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.download(release.clone());
            }
        });
        row.add_suffix(&button);
        row
    }

    fn look_for_versions(self: &Rc<Self>) {
        if self.checking.replace(true) {
            return;
        }
        self.check.set_sensitive(false);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(ge_proton::releases).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.checking.set(false);
            this.check.set_sensitive(true);
            let error = match result {
                Ok(Ok(releases)) => {
                    this.releases.replace(releases);
                    return this.refresh();
                }
                Ok(Err(e)) => format!("{e:#}"),
                Err(_) => "Asterism hit a bug".into(),
            };
            if let Some(owner) = this.owner.upgrade() {
                owner.show_error("Couldn't Look for Versions", &error);
            }
        });
    }

    fn download(self: &Rc<Self>, release: Release) {
        let part = Part {
            name: release.name.clone(),
            size: release.size,
        };
        let download = Download::new(&key(&release.name), &release.name, vec![part]);
        let name = release.name.clone();
        self.run(
            download,
            move |host, progress| {
                let result =
                    ge_proton::install(host, &release, &progress.transfer, &progress.installing);
                let transfer = &progress.transfer;
                if transfer.stop.load(Ordering::Relaxed) && !transfer.keep.load(Ordering::Relaxed) {
                    ge_proton::forget(host, &release.name);
                }
                result
            },
            format!("Couldn't Download {name}"),
            format!("{name} is installed"),
        );
    }

    fn set_up(self: &Rc<Self>) {
        let download = Download::new(RUNTIME, "Proton's runtime", Vec::new());
        download.progress.installing.store(true, Ordering::Relaxed);
        self.run(
            download,
            |host, progress| launch::setup_proton_until(host, &progress.transfer.stop),
            "Couldn't Set Up the Runtime".into(),
            "Windows games can start now".into(),
        );
    }

    /// Do it in the background, where the button for downloads shows it.
    fn run(
        self: &Rc<Self>,
        download: Rc<Download>,
        job: impl FnOnce(&Host, &asterism_core::addons::Progress) -> anyhow::Result<()> + Send + 'static,
        problem: String,
        done: String,
    ) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if owner.downloads().has(download.key()) {
            return;
        }
        downloads::start(&owner, &download);
        let (host, progress) = (owner.host().clone(), download.progress.clone());
        let result = owner.work(download.key(), move || job(&host, &progress));
        // Not now: this removes the button that was clicked.
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once({
            let weak = weak.clone();
            move || {
                if let Some(this) = weak.upgrade() {
                    this.refresh();
                }
            }
        });
        glib::spawn_future_local(async move {
            let result = result.await;
            match result {
                _ if download.is_stopped() => owner.toast("Stopped"),
                Ok(()) => owner.toast(&done),
                Err(e) => owner.show_error(&problem, &format!("{e:#}")),
            }
            // Also shows the new build to choose from.
            owner.changed();
            downloads::end(&owner, &download);
            if let Some(this) = weak.upgrade() {
                this.refresh();
            }
        });
    }

    fn ask_delete(self: &Rc<Self>, build: PathBuf) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let title = format!("Delete {}?", proton::name(&build));
        let dialog = adw::AlertDialog::new(
            Some(&title),
            Some("You can download it again. Not possible while a game uses it."),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        let (weak, window) = (Rc::downgrade(self), owner.gtk_window().clone());
        dialog.connect_response(Some("delete"), move |_, _| {
            let (owner, weak, build) = (owner.clone(), weak.clone(), build.clone());
            glib::spawn_future_local(async move {
                let host = owner.host().clone();
                let result = gio::spawn_blocking(move || ge_proton::delete(&host, &build)).await;
                match result {
                    Ok(Ok(())) => owner.toast("Deleted"),
                    Ok(Err(e)) => owner.show_error("Couldn't Delete It", &format!("{e:#}")),
                    Err(_) => owner.show_error("Couldn't Delete It", "Asterism hit a bug"),
                }
                owner.changed();
                if let Some(this) = weak.upgrade() {
                    this.refresh();
                }
            });
        });
        dialog.present(Some(&window));
    }
}
