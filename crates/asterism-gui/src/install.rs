//! Installing a game: choose the setup file, run it, then choose which of the
//! installed programs is the game. GOG's Linux games are only unpacked.

use crate::add::{close, form, form_with_cancel, path_row};
use crate::downloads::{self, Download};
use crate::gather;
use crate::program::{self, Choice};
use crate::store;
use crate::trash::{NoTrash, ask_delete, trash};
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::Result;
use asterism_core::config::Runner;
use asterism_core::delete::delete;
use asterism_core::gog;
use asterism_core::install::{Install, name_from_setup};
use asterism_core::library::Library;
use asterism_core::sandbox::{Permission, SandboxLayer};
use asterism_core::source::{Account, Found, Installer};
use asterism_core::unfinished::{self, Order};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::rc::Rc;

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
        /// Where a part of it is already, if known.
        folder: Option<PathBuf>,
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
    let ask = adw::SwitchRow::builder()
        .title("Choose the setup's options")
        .subtitle("Opens the setup's own window, for example to pick a language")
        .build();
    let library = Library::new(owner.host());
    let default = library.games_folder().unwrap_or_default();
    let place = path_row("Install to", &default);
    let change = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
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
    let from_store = matches!(setup, Setup::Download { .. });
    let show_linux = {
        let (group, runner, network) = (group.downgrade(), runner.clone(), network.clone());
        let ask = ask.clone();
        move |linux: bool| {
            if let Some(group) = group.upgrade() {
                group.set_description(Some(match linux {
                    true => {
                        "The game is unpacked without running the installer. The game and its \
                         saves get one folder together."
                    }
                    false if from_store => {
                        "The setup runs in the game's own sandbox. It needs no answers, unless \
                         you want to choose its options. The game, its prefix and its saves get \
                         one folder together."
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
            // Other setup programs always ask.
            ask.set_visible(!linux && from_store);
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
    group.add(&ask);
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
            // Everything that can go wrong should do so before a long download.
            let ready = match &setup {
                Setup::File(file) => {
                    let host = owner.host();
                    Install::new(host, file, Some(name.clone()), runner, location.clone())
                        .map(|install| Ready::Install(Box::new(install)))
                }
                Setup::Download { game, folder, .. } => {
                    unfinished::places(owner.host(), location.clone(), &game.origin).map(
                        |(location, usual)| {
                            Ready::Download((location, folder.clone().unwrap_or(usual)))
                        },
                    )
                }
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
                        ..
                    },
                    Ready::Download((location, folder)),
                ) => {
                    let Some(installer) = installers.get(version.selected() as usize) else {
                        return;
                    };
                    let order = Order {
                        game: game.clone(),
                        installer: installer.clone(),
                        name: name.trim().into(),
                        runner,
                        network,
                        ask: ask.is_active(),
                        location,
                        folder,
                    };
                    store::download(&owner, *account, &Rc::new(order), false);
                }
                (_, Ready::Install(install)) => {
                    let task = Download::new(install.id(), &install.name, Vec::new());
                    task.install_as(install.id());
                    // Its folder may not exist yet, so the ID can still look free.
                    if owner.is_busy(install.id()) {
                        return owner.toast("This is being installed already");
                    }
                    downloads::start(&owner, &task);
                    run(&owner, *install, network, task, None, false);
                }
                (Setup::File(_), Ready::Download(_)) => unreachable!("files are here already"),
            }
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

enum Ready {
    Install(Box<Install>),
    /// The folders for the games and for the download.
    Download((PathBuf, PathBuf)),
}

enum Done {
    /// The setup program ended; its game isn't in the library yet.
    Ended(ExitStatus),
    /// The same, but it needed no answers.
    Unclear,
    /// Installed and added, with this ID.
    Added(String),
}

/// Install a game from the setup file that was downloaded for it.
pub fn run_download(
    owner: &Rc<Window>,
    order: Rc<Order>,
    installer: &Installer,
    task: Rc<Download>,
    file: &Path,
) {
    match order.install(owner.host(), installer, file) {
        Ok(install) => {
            let silent = install.can_be_silent() && !order.ask;
            run(owner, install, order.network, task, Some(order), silent);
        }
        Err(e) => {
            // The error is on top, so this is asked after it.
            store::ask_keep_download(owner, &order);
            owner.show_error(&format!("Can't Install {}", order.name), &format!("{e:#}"));
            downloads::end(owner, &task);
        }
    }
}

/// `download` is what the setup file was downloaded for. That is deleted once the
/// game is installed. `task` is what the header shows, and ends with this.
/// With `silent` the setup program gets no window for its questions.
fn run(
    owner: &Rc<Window>,
    install: Install,
    network: bool,
    task: Rc<Download>,
    download: Option<Rc<Order>>,
    silent: bool,
) {
    task.install_as(install.id());
    let screen =
        (!install.is_archive() && !silent).then(|| Screen::waiting(owner, &install, &task));

    let mut one_off = SandboxLayer::default();
    if network {
        one_off.allow.push(Permission::Network);
    }
    let done = owner.work(install.id(), {
        let (host, install) = (owner.host().clone(), install.clone());
        let progress = task.progress.clone();
        move || -> Result<Done> {
            let stop = &progress.transfer.stop;
            if install.is_archive() {
                return Ok(Done::Added(install.unpack(&host, stop)?));
            }
            if silent {
                let id = install.install_silently(&host, &one_off, &progress)?;
                return Ok(id.map_or(Done::Unclear, Done::Added));
            }
            let global = Library::new(&host).global()?;
            let plan = install.plan(&host, &global, &one_off)?;
            Ok(Done::Ended(plan.run_until(stop)?))
        }
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        // The user may have closed it, to do something else meanwhile.
        let screen = screen.filter(|screen| !screen.is_closed.get());
        let choosing = matches!(result, Ok(Done::Ended(_))) && !task.is_stopped();
        if let Some(screen) = screen.as_ref().filter(|_| !choosing) {
            screen.dialog.force_close();
        }
        match result {
            // Too late to stop: the game is in the library already.
            Ok(Done::Added(id)) => {
                if let Some(order) = &download {
                    store::remove_download(&owner, &order.folder);
                }
                owner.changed();
                crate::art::find_for_new(&owner, vec![id.clone()]);
                match install.is_archive() {
                    true => owner.toast_new_game(&install.name, &id),
                    // Take the game out of the prefix, next to it.
                    false => gather::run_for_new(&owner, id, install.location(owner.host())),
                }
            }
            _ if task.is_stopped() => {
                // Without a question if Asterism is quitting.
                let ask = download.as_ref().filter(|_| !task.is_kept());
                discard(&owner, &install, ask);
                owner.toast("Installation stopped");
            }
            Err(e) if silent => {
                owner.present();
                ask_with_window(&owner, install, network, download, &format!("{e:#}"));
            }
            Err(e) => {
                discard(&owner, &install, download.as_ref());
                let title = match install.is_archive() {
                    true => format!("Couldn't Unpack {}", install.name),
                    false => format!("Couldn't Run the Setup of {}", install.name),
                };
                owner.show_error(&title, &format!("{e:#}"));
            }
            Ok(Done::Ended(status)) => {
                owner.present();
                choose_program(&owner, install, Some(status), download, screen);
            }
            Ok(Done::Unclear) => {
                owner.present();
                choose_program(&owner, install, None, download, None);
            }
        }
        downloads::end(&owner, &task);
    });
}

/// Installing without questions didn't work: offer the setup's own window.
fn ask_with_window(
    owner: &Rc<Window>,
    install: Install,
    network: bool,
    download: Option<Rc<Order>>,
    error: &str,
) {
    let dialog = adw::AlertDialog::new(
        Some(&format!("Couldn't Install {} by Itself", install.name)),
        Some(&format!(
            "It may work in the setup's own window, where you choose the options yourself.\n\n\
             What went wrong: {error}."
        )),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("open", "Open the Setup")]);
    dialog.set_close_response("cancel");
    dialog.set_default_response(Some("open"));
    dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    let window = owner.gtk_window().clone();
    let owner = owner.clone();
    dialog.connect_response(None, move |_, response| {
        if response != "open" {
            return discard(&owner, &install, download.as_ref());
        }
        let key = download.as_ref().map(|order| order.key());
        let key = key.unwrap_or_else(|| install.id().into());
        let task = Download::new(&key, &install.name, Vec::new());
        task.uses(download.iter().map(|order| order.folder.clone()).collect());
        task.install_as(install.id());
        downloads::start(&owner, &task);
        run(
            &owner,
            install.clone(),
            network,
            task,
            download.clone(),
            false,
        );
    });
    dialog.present(Some(&window));
}

/// Where the user chooses the program of a new game. It is there while the setup
/// runs, so that it's clear what comes next.
struct Screen {
    dialog: adw::Dialog,
    cancel: gtk::Button,
    finish: gtk::Button,
    group: adw::PreferencesGroup,
    /// Only there while the setup runs.
    wait: Option<adw::ActionRow>,
    is_closed: Rc<Cell<bool>>,
}

impl Screen {
    fn new(name: &str) -> Self {
        let group = adw::PreferencesGroup::new();
        let title = format!("Finish Installing {name}");
        let (dialog, cancel, finish) = form_with_cancel(&title, "Add Game", &[&group]);
        let is_closed = Rc::new(Cell::new(false));
        dialog.connect_closed({
            let is_closed = is_closed.clone();
            move |_| is_closed.set(true)
        });
        Self {
            dialog,
            cancel,
            finish,
            group,
            wait: None,
            is_closed,
        }
    }

    /// Show it until the setup program ends. Closing it changes nothing.
    fn waiting(owner: &Rc<Window>, install: &Install, task: &Rc<Download>) -> Self {
        let mut this = Self::new(&install.name);
        this.group.set_description(Some(
            "Follow the steps in the setup window, which may take a moment to appear. Keep the \
             folder it suggests, and don't start the game from there.\n\nYou can close this. It \
             opens again when the setup is done.",
        ));
        let row = adw::ActionRow::builder()
            .title("Waiting for the setup to finish")
            .build();
        row.add_prefix(&gtk::Spinner::builder().spinning(true).build());
        let stop = gtk::Button::builder()
            .label("Stop")
            .valign(gtk::Align::Center)
            .build();
        stop.connect_clicked({
            let (owner, task) = (Rc::downgrade(owner), task.clone());
            move |_| {
                if let Some(owner) = owner.upgrade() {
                    downloads::ask_stop(&owner, task.clone());
                }
            }
        });
        row.add_suffix(&stop);
        this.group.add(&row);
        this.wait = Some(row);
        this.cancel.set_label("Close");
        this.finish.set_sensitive(false);
        this.dialog.present(Some(owner.gtk_window()));
        this
    }
}

/// `screen` is the one that waited for this, if it is still open. `status` is how
/// the setup ended, if that can be a problem.
fn choose_program(
    owner: &Rc<Window>,
    install: Install,
    status: Option<ExitStatus>,
    download: Option<Rc<Order>>,
    screen: Option<Screen>,
) {
    let programs = install.programs(owner.host());
    let prefix = install.prefix(owner.host());
    let mut text = match programs.len() {
        0 => "No game was found. If the setup did finish, choose the program yourself.".into(),
        1 => "This looks like the game.".to_string(),
        _ => "Which of these programs starts the game?".into(),
    };
    if let Some(status) = status.filter(|status| !status.success()) {
        text += &format!(" The setup ended with an error ({status}).");
    }
    let is_open = screen.is_some();
    let Screen {
        dialog,
        cancel,
        finish,
        group,
        wait,
        ..
    } = screen.unwrap_or_else(|| Screen::new(&install.name));
    if let Some(row) = wait {
        group.remove(&row);
    }
    group.set_description(Some(&text));
    cancel.set_label("Cancel");
    finish.set_sensitive(!programs.is_empty());
    let chosen = Rc::new(RefCell::new(programs.first().cloned()));

    let drive = prefix.join("drive_c");
    let choices = programs.into_iter().map(|program| {
        let folder = program.parent().unwrap_or(&program);
        let folder = folder.strip_prefix(&drive).unwrap_or(folder);
        Choice {
            title: program::name(&program),
            subtitle: folder.display().to_string(),
            program,
        }
    });
    program::list(&group, choices.collect(), {
        let chosen = chosen.clone();
        move |program| drop(chosen.replace(Some(program.into())))
    });

    let add = {
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        let (install, download) = (install.clone(), download.clone());
        move |program: PathBuf| match install.finish(owner.host(), &program) {
            Ok(id) => {
                if let Some(order) = &download {
                    store::remove_download(&owner, &order.folder);
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.force_close();
                }
                owner.changed();
                crate::art::find_for_new(&owner, vec![id.clone()]);
                owner.show_details(id.clone());
                // Take the game out of the prefix, next to it.
                gather::run(&owner, id, install.location(owner.host()));
            }
            Err(e) => owner.show_error("Couldn't Add the Game", &format!("{e:#}")),
        }
    };
    group.add(&program::other_button(owner, drive, add.clone()));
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
                discard(&owner, &install, download.as_ref());
            });
            question.present(Some(&window));
        }
    });
    if !is_open {
        dialog.present(Some(owner.gtk_window()));
    }
}

/// Move what an unfinished install created to the trash, and ask whether to keep
/// the download for another try.
fn discard(owner: &Rc<Window>, install: &Install, download: Option<&Rc<Order>>) {
    if let Some(order) = download {
        store::ask_keep_download(owner, order);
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
