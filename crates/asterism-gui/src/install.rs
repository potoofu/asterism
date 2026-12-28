//! Installing a game: choose the setup file, run it, then choose which of the
//! installed programs is the game. GOG's Linux games are only unpacked.

use crate::add::{close, form, path_row};
use crate::gather;
use crate::store;
use crate::trash::{NoTrash, ask_delete, trash};
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::Result;
use asterism_core::config::Runner;
use asterism_core::delete::delete;
use asterism_core::gog;
use asterism_core::install::{Install, check_location, download_folder, name_from_setup};
use asterism_core::library::Library;
use asterism_core::sandbox::{Permission, SandboxLayer};
use asterism_core::source::{Account, Found, Installer};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const RUNNERS: [Runner; 2] = [Runner::Proton, Runner::Wine];

pub fn pick_setup(owner: &Rc<Window>) {
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let dialog = gtk::FileDialog::builder()
            .title("Choose the Setup File")
            .build();
        // An error here only means that the dialog was cancelled.
        if let Ok(file) = dialog.open_future(Some(owner.gtk_window())).await
            && let Some(setup) = file.path()
        {
            prepare(&owner, Setup::File(setup));
        }
    });
}

/// What to install.
pub enum Setup {
    File(PathBuf),
    /// One of these, which is not on this computer yet.
    Download {
        account: &'static dyn Account,
        game: Found,
        installers: Vec<Installer>,
    },
}

pub fn prepare(owner: &Rc<Window>, setup: Setup) {
    let name = match &setup {
        Setup::File(file) => name_from_setup(file),
        Setup::Download { game, .. } => game.name.clone(),
    };
    let name = adw::EntryRow::builder().title("Name").text(name).build();
    let runner = adw::ComboRow::builder()
        .title("Run with")
        .model(&gtk::StringList::new(&["Proton", "Wine"]))
        .build();
    let network = adw::SwitchRow::builder()
        .title("Allow network")
        .subtitle("For setup files that download the game; only while installing")
        .build();
    let library = Library::new(owner.host());
    let default = library.games_folder().unwrap_or_default();
    let place = path_row("Install to", &default);
    let change = gtk::Button::builder()
        .icon_name("document-open-symbolic")
        .tooltip_text("Choose another folder, for example on a bigger drive")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    place.add_suffix(&change);
    let remember = adw::SwitchRow::builder()
        .title("Use this folder for all new games")
        .sensitive(false)
        .build();
    // `None` keeps the default place.
    let location: Rc<RefCell<Option<PathBuf>>> = Rc::default();

    let group = adw::PreferencesGroup::builder().build();
    let show_linux = {
        let (group, runner, network) = (group.downgrade(), runner.clone(), network.clone());
        move |linux: bool| {
            if let Some(group) = group.upgrade() {
                group.set_description(Some(match linux {
                    true => {
                        "The game is unpacked without running the installer. The game and its \
                         saves get one folder together."
                    }
                    false => {
                        "The setup runs in the game's own sandbox. It can read the folder it is \
                         in, but not change it. The game, its prefix and its saves get one \
                         folder together."
                    }
                }));
            }
            runner.set_visible(!linux);
            network.set_visible(!linux);
        }
    };
    let version = adw::ComboRow::builder()
        .title("Version")
        // Below the title, where there is more space.
        .use_subtitle(true)
        .build();
    group.add(&name);
    match &setup {
        Setup::File(file) => {
            show_linux(gog::is_linux_installer(file));
            group.add(&path_row("Setup file", file));
        }
        Setup::Download { installers, .. } => {
            let names: Vec<String> = installers.iter().map(store::describe).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            version.set_model(Some(&gtk::StringList::new(&names)));
            group.add(&version);
            let windows: Vec<bool> = installers.iter().map(|i| i.windows).collect();
            show_linux(!windows[0]);
            version.connect_selected_notify(move |row| {
                show_linux(windows.get(row.selected() as usize) == Some(&false));
            });
        }
    }
    group.add(&runner);
    group.add(&place);
    group.add(&remember);
    group.add(&network);
    let (dialog, start) = form("Install Game", "Install", &[&group]);

    change.connect_clicked({
        // Weak, because the row owns this button, which owns this callback.
        let (owner, location, place) = (owner.clone(), location.clone(), place.downgrade());
        let remember = remember.clone();
        move |_| {
            let (owner, location, place) = (owner.clone(), location.clone(), place.clone());
            let remember = remember.clone();
            glib::spawn_future_local(async move {
                let picker = gtk::FileDialog::builder().title("Install To").build();
                if let Ok(chosen) = picker.select_folder_future(Some(owner.gtk_window())).await
                    && let Some(path) = chosen.path()
                    && let Some(place) = place.upgrade()
                {
                    place.set_subtitle(&path.display().to_string());
                    remember.set_sensitive(true);
                    location.replace(Some(path));
                }
            });
        }
    });
    name.connect_changed({
        let start = start.clone();
        move |name| start.set_sensitive(!name.text().trim().is_empty())
    });
    start.connect_clicked({
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |_| {
            let (name, network) = (name.text().to_string(), network.is_active());
            let runner = RUNNERS.get(runner.selected() as usize).copied();
            let location = location.borrow().clone();
            let create = {
                let (host, location) = (owner.host().clone(), location.clone());
                move |file: &Path| {
                    Install::new(&host, file, Some(name.clone()), runner, location.clone())
                }
            };
            // Everything that can go wrong should do so before a long download.
            let ready = match &setup {
                Setup::File(file) => create(file).map(|install| Ready::Install(Box::new(install))),
                Setup::Download { game, .. } => check_location(owner.host(), location.clone())
                    .map(|parent| Ready::Download(download_folder(&parent, &game.origin))),
            };
            let ready = match ready {
                Ok(ready) => ready,
                Err(e) => return owner.show_error("Can't Install This", &format!("{e:#}")),
            };
            if let Some(place) = location.filter(|_| remember.is_active())
                && let Err(e) = Library::new(owner.host()).set_games_folder(&place)
            {
                return owner.show_error("Couldn't Save the Folder", &format!("{e:#}"));
            }
            close(&dialog);
            match (&setup, ready) {
                (
                    Setup::Download {
                        account,
                        game,
                        installers,
                    },
                    Ready::Download(folder),
                ) => {
                    let Some(installer) = installers.get(version.selected() as usize) else {
                        return;
                    };
                    let (origin, kept) = (game.origin.clone(), folder.clone());
                    let installed = installer.as_installed(&origin.id);
                    let then = move |owner: &Rc<Window>, file: PathBuf| match create(&file) {
                        Ok(install) => {
                            let install = install.from_store(origin, installed);
                            run(owner, install, network, Some(kept));
                        }
                        Err(e) => {
                            let text = format!("{e:#}\n\nThe download is in {}", kept.display());
                            owner.show_error("Can't Install This", &text);
                        }
                    };
                    store::download(&owner, *account, game, installer.clone(), folder, then);
                }
                (_, Ready::Install(install)) => run(&owner, *install, network, None),
                (Setup::File(_), Ready::Download(_)) => unreachable!("files are here already"),
            }
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

enum Ready {
    Install(Box<Install>),
    /// Into this folder.
    Download(PathBuf),
}

enum Done {
    /// The setup program ended; its game isn't in the library yet.
    Ended(ExitStatus),
    /// Unpacked and added, with this ID.
    Added(String),
}

/// `download` is the folder of a downloaded setup file, which is deleted once the
/// game is installed.
fn run(owner: &Rc<Window>, install: Install, network: bool, download: Option<PathBuf>) {
    let text = match install.is_archive() {
        true => "Unpacking the game. This can take a while.",
        false => {
            "Follow the steps in the setup window, which may take a moment to appear. Keep the \
             folder it suggests, and don't start the game from there."
        }
    };
    let progress = gather::progress(&format!("Installing {}", install.name), text);
    progress.add_response("stop", "Stop");
    progress.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
    let stop = Arc::new(AtomicBool::new(false));
    progress.connect_response(Some("stop"), {
        let stop = stop.clone();
        move |_, _| stop.store(true, Ordering::Relaxed)
    });
    progress.present(Some(owner.gtk_window()));

    let mut one_off = SandboxLayer::default();
    if network {
        one_off.allow.push(Permission::Network);
    }
    let done = owner.work(install.id(), {
        let (host, install, stop) = (owner.host().clone(), install.clone(), stop.clone());
        move || -> Result<Done> {
            if install.is_archive() {
                return Ok(Done::Added(install.unpack(&host, &stop)?));
            }
            let global = Library::new(&host).global()?;
            let plan = install.plan(&host, &global, &one_off)?;
            Ok(Done::Ended(plan.run_until(&stop)?))
        }
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        progress.force_close();
        owner.present();
        match result {
            // Too late to stop: the game is in the library already.
            Ok(Done::Added(id)) => {
                if let Some(folder) = &download {
                    store::remove_download(&owner, folder);
                }
                owner.changed();
                crate::art::find_for_new(&owner, vec![id.clone()]);
                owner.show_details(id);
            }
            _ if stop.load(Ordering::Relaxed) => {
                discard(&owner, &install, download.as_deref());
                owner.toast("Installation stopped");
            }
            Err(e) => {
                discard(&owner, &install, download.as_deref());
                let title = match install.is_archive() {
                    true => "Couldn't Unpack the Game",
                    false => "Couldn't Run the Setup",
                };
                owner.show_error(title, &format!("{e:#}"));
            }
            Ok(Done::Ended(status)) => choose_program(&owner, install, status, download),
        }
    });
}

fn choose_program(
    owner: &Rc<Window>,
    install: Install,
    status: ExitStatus,
    download: Option<PathBuf>,
) {
    let programs = install.programs(owner.host());
    let prefix = install.prefix(owner.host());
    let mut text = match programs.len() {
        0 => "No game was found. If the setup did finish, choose the program yourself.".into(),
        1 => "This looks like the game.".to_string(),
        _ => "Which of these programs starts the game?".into(),
    };
    if !status.success() {
        text += &format!(" The setup ended with an error ({status}).");
    }
    let group = adw::PreferencesGroup::builder().description(text).build();
    let (dialog, finish) = form("Finish Installing", "Add Game", &[&group]);
    finish.set_sensitive(!programs.is_empty());
    let chosen = Rc::new(RefCell::new(programs.first().cloned()));

    let drive = prefix.join("drive_c");
    let mut first: Option<gtk::CheckButton> = None;
    for program in programs {
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .active(first.is_none())
            .build();
        check.set_group(first.as_ref());
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        row.set_title(&name);
        let folder = program.parent().unwrap_or(&program);
        let folder = folder.strip_prefix(&drive).unwrap_or(folder);
        row.set_subtitle(&folder.display().to_string());
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        let chosen = chosen.clone();
        check.connect_toggled(move |check| {
            if check.is_active() {
                chosen.replace(Some(program.clone()));
            }
        });
        group.add(&row);
        first.get_or_insert(check);
    }

    let add = {
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        let (install, download) = (install.clone(), download.clone());
        move |program: PathBuf| match install.finish(owner.host(), &program) {
            Ok(id) => {
                if let Some(folder) = &download {
                    store::remove_download(&owner, folder);
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.force_close();
                }
                owner.changed();
                crate::art::find_for_new(&owner, vec![id.clone()]);
                // Take the game out of the prefix, next to it.
                gather::run(&owner, id, install.location(owner.host()));
            }
            Err(e) => owner.show_error("Couldn't Add the Game", &format!("{e:#}")),
        }
    };
    let other = gtk::Button::builder()
        .label("Another Program")
        .halign(gtk::Align::Center)
        .margin_top(12)
        .build();
    group.add(&other);
    other.connect_clicked({
        let (owner, add) = (owner.clone(), add.clone());
        move |_| {
            let (owner, add, drive) = (owner.clone(), add.clone(), drive.clone());
            glib::spawn_future_local(async move {
                let picker = gtk::FileDialog::builder()
                    .title("Choose the Game's Program")
                    .initial_folder(&gio::File::for_path(drive))
                    .build();
                if let Ok(file) = picker.open_future(Some(owner.gtk_window())).await
                    && let Some(path) = file.path()
                {
                    add(path);
                }
            });
        }
    });
    finish.connect_clicked(move |_| {
        let program = chosen.borrow().clone();
        if let Some(program) = program {
            add(program);
        }
    });

    // Cancelling throws the installed files away, so ask first.
    dialog.set_can_close(false);
    dialog.connect_close_attempt({
        let owner = owner.clone();
        move |dialog| {
            let question = adw::AlertDialog::new(
                Some("Discard the Installation?"),
                Some(&format!(
                    "Everything the setup installed for {} is moved to the trash.",
                    install.name
                )),
            );
            question.add_responses(&[("back", "Go Back"), ("discard", "Discard")]);
            question.set_close_response("back");
            question.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
            let (owner, install, dialog) = (owner.clone(), install.clone(), dialog.downgrade());
            let (window, download) = (owner.gtk_window().clone(), download.clone());
            question.connect_response(Some("discard"), move |_, _| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.force_close();
                }
                discard(&owner, &install, download.as_deref());
            });
            question.present(Some(&window));
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

/// Move what an unfinished install created to the trash. A download stays, so
/// that another try doesn't have to start with that.
fn discard(owner: &Rc<Window>, install: &Install, download: Option<&Path>) {
    if let Some(folder) = download {
        store::keep_download(owner, install, folder);
    }
    let (mut folders, mut failed) = (Vec::new(), Vec::new());
    for folder in install.created(owner.host()) {
        match trash(&folder).map_err(|e| e.downcast::<NoTrash>()) {
            Ok(()) => {}
            Err(Ok(e)) => {
                folders.push(folder);
                failed.push(e);
            }
            Err(Err(e)) => owner.show_error("Couldn't Clean Up", &format!("{e:#}")),
        }
    }
    let this = owner.clone();
    ask_delete(owner, &failed, "", move || {
        glib::spawn_future_local(async move {
            let job = gio::spawn_blocking(move || folders.iter().try_for_each(|f| delete(f)));
            match job.await {
                Ok(Ok(())) => this.toast("Deleted the installed files"),
                Ok(Err(e)) => this.show_error("Couldn't Clean Up", &format!("{e:#}")),
                Err(_) => this.show_error("Couldn't Clean Up", "Asterism hit a bug"),
            }
        });
    });
}
