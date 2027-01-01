//! The "Proton" tab of the preferences: the builds, and downloading new ones.

use crate::add::close;
use crate::downloads::{self, Download, Part};
use crate::gather;
use crate::scale::scaled;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::host::Host;
use asterism_core::proton::Family;
use asterism_core::proton_builds::{self, Release};
use asterism_core::{launch, proton};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;

/// What the download button knows the runtime as.
const RUNTIME: &str = "proton-runtime";

/// Shows what is installed. Downloading works without it, see `choose_family`.
pub struct Tab {
    owner: Weak<Window>,
    runtime: adw::ActionRow,
    set_up: gtk::Button,
    installed: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
}

pub fn fill(owner: &Rc<Window>, page: &adw::PreferencesPage) {
    let button = |label: &str| {
        gtk::Button::builder()
            .label(label)
            .valign(gtk::Align::Center)
            .build()
    };
    let set_up = button("Set Up");
    let download = button("Download");
    download.set_tooltip_text(Some("Choose a kind of Proton, and a version"));
    let runtime = adw::ActionRow::builder().title("Runtime").build();
    runtime.add_suffix(&set_up);
    let general = adw::PreferencesGroup::new();
    general.add(&runtime);
    let installed = adw::PreferencesGroup::builder()
        .title("Installed Builds")
        .header_suffix(&download)
        .build();
    page.add(&general);
    page.add(&installed);
    let this = Rc::new(Tab {
        owner: Rc::downgrade(owner),
        runtime,
        set_up,
        installed,
        rows: RefCell::default(),
    });
    // These callbacks keep the tab alive for as long as its buttons exist. The
    // tab holds the buttons, too, so this circle has to be opened at the end.
    let keep = RefCell::new(Some(this.clone()));
    page.connect_destroy(move |_| drop(keep.take()));
    owner.proton_tab().replace(Rc::downgrade(&this));
    let weak = Rc::downgrade(owner);
    this.set_up.connect_clicked(move |_| {
        if let Some(owner) = weak.upgrade() {
            set_up_default(&owner);
        }
    });
    let weak = Rc::downgrade(owner);
    download.connect_clicked(move |_| {
        if let Some(owner) = weak.upgrade() {
            choose_family(&owner, None);
        }
    });
    // The default can change in another tab.
    let weak = Rc::downgrade(&this);
    page.connect_map(move |_| {
        if let Some(this) = weak.upgrade() {
            this.refresh();
        }
    });
    this.refresh();
}

fn key(name: &str) -> String {
    format!("proton-{name}")
}

fn about(family: Family) -> &'static str {
    match family {
        Family::Ge => "By GloriousEggroll, with fixes for many games",
        Family::CachyOs => "By the makers of CachyOS, with their own improvements",
        Family::CachyOsV3 => "The same for newer processors, from about 2015 on",
        Family::Dw => "Made from Proton-CachyOS, with more fixes, mostly for anime games",
    }
}

fn download_dialog(title: &str, group: &adw::PreferencesGroup) -> adw::Dialog {
    let page = adw::PreferencesPage::new();
    page.add(group);
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&adw::HeaderBar::new());
    adw::Dialog::builder()
        .title(title)
        .content_width(scaled(520))
        .content_height(scaled(600))
        .child(&view)
        .build()
}

impl Tab {
    fn refresh(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let host = owner.host();
        for row in self.rows.take() {
            self.installed.remove(&row);
        }
        let builds = proton_builds::marked(host);
        let missing = proton_builds::needs_runtime(host);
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
        let problem = proton_builds::default_problem(host).map(|p| p + " under Defaults");
        self.installed
            .set_description(Some(match (&problem, builds.is_empty()) {
                (Some(problem), _) => problem,
                (None, true) => "None yet, but Windows games need one",
                (None, false) => {
                    "Games only use a new one if you choose it, or the latest of its kind"
                }
            }));
        for (build, mark) in &builds {
            let row = self.build_row(host, build, *mark);
            self.installed.add(&row);
            self.rows.borrow_mut().push(row);
        }
    }

    fn build_row(self: &Rc<Self>, host: &Host, build: &Path, mark: Option<&str>) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(proton::name(build))
            .subtitle(build.display().to_string())
            .build();
        if let Some(text) = mark {
            let label = gtk::Label::builder()
                .label(text)
                .tooltip_text("Choose another one under Defaults, for all games or only for some")
                .css_classes(["dim-label"])
                .build();
            row.add_suffix(&label);
        }
        if proton_builds::is_own(host, build) {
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
                let result =
                    gio::spawn_blocking(move || proton_builds::delete(&host, &build)).await;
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

/// The tab in the preferences, if they are open.
fn refresh_tab(owner: &Window) {
    let tab = owner.proton_tab().borrow().upgrade();
    if let Some(tab) = tab {
        tab.refresh();
    }
}

/// Ask which kind of Proton to download, and then which version. With `game`, it
/// is to repair the game with this ID, which can be checked again afterwards.
pub fn choose_family(owner: &Rc<Window>, game: Option<String>) {
    let group = adw::PreferencesGroup::builder()
        .description(
            "If you aren't sure, take GE-Proton. Asterism keeps all of them in its own folder.",
        )
        .build();
    let dialog = download_dialog("Download Proton", &group);
    for family in Family::ALL {
        let works = family.works_here();
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(family.label())
            .subtitle(match works {
                true => about(family),
                false => "Your processor is too old for this",
            })
            .sensitive(works)
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let (owner, dialog) = (Rc::downgrade(owner), dialog.downgrade());
        let game = game.clone();
        row.connect_activated(move |_| {
            close(&dialog);
            if let Some(owner) = owner.upgrade() {
                choose_version(&owner, family, game.clone());
            }
        });
        group.add(&row);
    }
    dialog.present(Some(owner.gtk_window()));
}

/// Ask GitHub which versions there are, then show them.
pub fn choose_version(owner: &Rc<Window>, family: Family, game: Option<String>) {
    let progress = gather::progress("Looking for Versions", "");
    progress.present(Some(owner.gtk_window()));
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let releases = gio::spawn_blocking(move || proton_builds::releases(family)).await;
        progress.force_close();
        match releases {
            Ok(Ok(releases)) => show_versions(&owner, family, releases, game),
            Ok(Err(e)) => owner.show_error("Couldn't Look for Versions", &format!("{e:#}")),
            Err(_) => owner.show_error("Couldn't Look for Versions", "Asterism hit a bug"),
        }
    });
}

fn show_versions(owner: &Rc<Window>, family: Family, releases: Vec<Release>, game: Option<String>) {
    let group = adw::PreferencesGroup::builder()
        .description(about(family))
        .build();
    let dialog = download_dialog(&format!("Download {}", family.label()), &group);
    let builds = proton::installed(owner.host());
    for release in releases {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(&release.name)
            .subtitle(glib::format_size(release.size))
            .build();
        group.add(&row);
        let there = builds.iter().any(|b| proton::name(b) == release.name);
        if there || owner.downloads().has(&key(&release.name)) {
            let text = if there { "Installed" } else { "Downloading" };
            row.add_suffix(&gtk::Label::new(Some(text)));
            row.set_sensitive(false);
            continue;
        }
        row.add_suffix(&gtk::Image::from_icon_name("folder-download-symbolic"));
        row.set_activatable(true);
        let (owner, dialog) = (Rc::downgrade(owner), dialog.downgrade());
        let game = game.clone();
        row.connect_activated(move |_| {
            close(&dialog);
            if let Some(owner) = owner.upgrade() {
                download(&owner, release.clone(), game.clone());
            }
        });
    }
    dialog.present(Some(owner.gtk_window()));
}

fn download(owner: &Rc<Window>, release: Release, game: Option<String>) {
    let part = Part {
        name: release.name.clone(),
        size: release.size,
    };
    let download = Download::new(&key(&release.name), &release.name, vec![part]);
    let name = release.name.clone();
    run(
        owner,
        download,
        move |host, progress| {
            let result =
                proton_builds::install(host, &release, &progress.transfer, &progress.installing);
            let transfer = &progress.transfer;
            if transfer.stop.load(Ordering::Relaxed) && !transfer.keep.load(Ordering::Relaxed) {
                proton_builds::forget(host, &release);
            }
            result
        },
        format!("Couldn't Download {name}"),
        move |owner| {
            let text = format!("{name} is installed");
            match &game {
                // The game may still have to choose it, or need the runtime.
                Some(id) => owner.toast_check_again(&text, id),
                None => owner.toast(&text),
            }
        },
    );
}

const NO_RUNTIME: &str = "Couldn't Set Up the Runtime";

fn set_up_default(owner: &Rc<Window>) {
    match proton_builds::default(owner.host()) {
        Ok(build) => set_up(owner, build),
        Err(e) => owner.show_error(NO_RUNTIME, &format!("{e:#}")),
    }
}

/// Get the runtime that this build needs.
pub fn set_up(owner: &Rc<Window>, build: PathBuf) {
    if owner.downloads().has(RUNTIME) {
        return owner.toast("The runtime is already being set up");
    }
    let download = Download::new(RUNTIME, "Proton's runtime", Vec::new());
    download.progress.installing.store(true, Ordering::Relaxed);
    run(
        owner,
        download,
        move |host, progress| launch::setup_proton_until(host, &build, &progress.transfer.stop),
        NO_RUNTIME.into(),
        |owner| owner.toast("Windows games can start now"),
    );
}

/// Do it in the background, where the button for downloads shows it.
fn run(
    owner: &Rc<Window>,
    download: Rc<Download>,
    job: impl FnOnce(&Host, &asterism_core::addons::Progress) -> anyhow::Result<()> + Send + 'static,
    problem: String,
    done: impl FnOnce(&Window) + 'static,
) {
    if owner.downloads().has(download.key()) {
        return;
    }
    downloads::start(owner, &download);
    let (host, progress) = (owner.host().clone(), download.progress.clone());
    let result = owner.work(download.key(), move || job(&host, &progress));
    // Not now: this removes the button that was clicked.
    let weak = Rc::downgrade(owner);
    glib::idle_add_local_once(move || {
        if let Some(owner) = weak.upgrade() {
            refresh_tab(&owner);
        }
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = result.await;
        match result {
            _ if download.is_stopped() => owner.toast("Stopped"),
            Ok(()) => done(&owner),
            Err(e) => owner.show_error(&problem, &format!("{e:#}")),
        }
        // Also shows the new build to choose from.
        owner.changed();
        downloads::end(&owner, &download);
        refresh_tab(&owner);
    });
}
