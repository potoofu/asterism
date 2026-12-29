//! Stores with an account: logging in, and choosing a game to download.

use crate::add::{close, form};
use crate::gather;
use crate::install::{self, Setup};
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::host::Host;
use asterism_core::install::Install;
use asterism_core::library::Library;
use asterism_core::source::{Account, Found, Installer, Store, Transfer};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Show the games of a store, after logging in if necessary.
pub fn open(owner: &Rc<Window>, store: Store, account: &'static dyn Account) {
    if !account.is_logged_in(owner.host()) {
        return log_in(owner, store, account, move |owner| {
            open(owner, store, account)
        });
    }
    let name = store.source().name();
    let progress = gather::progress(&format!("Loading Your {name} Games"), "");
    progress.present(Some(owner.gtk_window()));
    let host = owner.host().clone();
    let games = gio::spawn_blocking(move || Library::new(&host).new_games(store));
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let games = games.await;
        progress.force_close();
        match games {
            Ok(Ok(games)) if games.is_empty() => owner.toast(&format!("No new {name} games found")),
            Ok(Ok(games)) => choose_game(&owner, store, account, games),
            Ok(Err(e)) => owner.show_error("Couldn't Load Your Games", &format!("{e:#}")),
            Err(_) => owner.show_error("Couldn't Load Your Games", "Asterism hit a bug"),
        }
    });
}

/// Log in with our own login window if it is there, or else with the browser.
/// Both only bring back the address of the last page, which holds a code.
pub fn log_in(
    owner: &Rc<Window>,
    store: Store,
    account: &'static dyn Account,
    then: impl Fn(&Rc<Window>) + 'static,
) {
    let Some(program) = login_program(owner.host()) else {
        return log_in_with_browser(owner, store, account, then);
    };
    let title = format!("Log In to {}", store.source().name());
    let progress = gather::progress(&title, "Continue in the window that opens.");
    progress.add_response("cancel", "Cancel");
    progress.present(Some(owner.gtk_window()));
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let address = ask_for_login(&program, &title, account, &progress).await;
        let result = match address {
            Ok(Some(address)) => {
                let host = owner.host().clone();
                gio::spawn_blocking(move || account.log_in(&host, &address)).await
            }
            // Closed or cancelled.
            Ok(None) => {
                progress.force_close();
                return;
            }
            Err(OtherWay) => {
                progress.force_close();
                return log_in_with_browser(&owner, store, account, then);
            }
        };
        progress.force_close();
        owner.present();
        match result {
            Ok(Ok(())) => then(&owner),
            Ok(Err(e)) => owner.show_error("Couldn't Log In", &format!("{e:#}")),
            Err(_) => owner.show_error("Couldn't Log In", "Asterism hit a bug"),
        }
    });
}

/// The login window doesn't work here, or the user prefers the browser.
struct OtherWay;

/// The address of the last page, or `None` if the user gave up.
async fn ask_for_login(
    program: &Path,
    title: &str,
    account: &'static dyn Account,
    progress: &adw::AlertDialog,
) -> Result<Option<String>, OtherWay> {
    let args = [
        program.as_os_str(),
        title.as_ref(),
        account.login_page().as_ref(),
        account.last_page().as_ref(),
    ];
    let window = gio::Subprocess::newv(&args, gio::SubprocessFlags::STDOUT_PIPE);
    let window = window.map_err(|_| OtherWay)?;
    let cancelled = Rc::new(Cell::new(false));
    progress.connect_response(Some("cancel"), {
        let (window, cancelled) = (window.clone(), cancelled.clone());
        move |_, _| {
            cancelled.set(true);
            window.force_exit();
        }
    });
    let output = window.communicate_utf8_future(None).await;
    if cancelled.get() {
        return Ok(None);
    }
    let (address, _) = output.map_err(|_| OtherWay)?;
    if !window.is_successful() {
        return Err(OtherWay);
    }
    let address = address.unwrap_or_default().trim().to_string();
    Ok((!address.is_empty()).then_some(address))
}

/// It is optional, because it needs a whole browser engine.
fn login_program(host: &Host) -> Option<PathBuf> {
    const NAME: &str = "asterism-login";
    let own = std::env::current_exe().ok()?.with_file_name(NAME);
    if own.is_file() {
        return Some(own);
    }
    host.find_program(NAME)
}

/// The user brings the address back by hand.
fn log_in_with_browser(
    owner: &Rc<Window>,
    store: Store,
    account: &'static dyn Account,
    then: impl Fn(&Rc<Window>) + 'static,
) {
    let name = store.source().name();
    let group = adw::PreferencesGroup::builder()
        .description(format!(
            "Log in on {name}'s website. You then end up on an empty page: copy its address from \
             the browser and paste it here. Asterism never sees your password."
        ))
        .build();
    let website = adw::ActionRow::builder()
        .title(format!("1. Log in to {name}"))
        .build();
    let browser = gtk::Button::builder()
        .label("Open Browser")
        .valign(gtk::Align::Center)
        .build();
    website.add_suffix(&browser);
    let address = adw::EntryRow::builder()
        .title("2. Paste the address of the empty page")
        .build();
    group.add(&website);
    group.add(&address);
    let (dialog, confirm) = form(&format!("Log In to {name}"), "Log In", &[&group]);
    confirm.set_sensitive(false);

    browser.connect_clicked({
        let owner = Rc::downgrade(owner);
        move |_| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            glib::spawn_future_local(async move {
                let page = gtk::UriLauncher::new(account.login_page());
                if let Err(e) = page.launch_future(Some(owner.gtk_window())).await {
                    owner.show_error("Couldn't Open the Browser", &e.to_string());
                }
            });
        }
    });
    address.connect_changed({
        let confirm = confirm.clone();
        move |row| confirm.set_sensitive(!row.text().trim().is_empty())
    });
    let then = Rc::new(then);
    confirm.connect_clicked({
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |confirm| {
            confirm.set_sensitive(false);
            let (host, text) = (owner.host().clone(), address.text().to_string());
            let result = gio::spawn_blocking(move || account.log_in(&host, &text));
            let (owner, dialog) = (owner.clone(), dialog.clone());
            let (confirm, then) = (confirm.clone(), then.clone());
            glib::spawn_future_local(async move {
                match result.await {
                    Ok(Ok(())) => {
                        close(&dialog);
                        then(&owner);
                    }
                    // The dialog stays open for another try.
                    Ok(Err(e)) => owner.show_error("Couldn't Log In", &format!("{e:#}")),
                    Err(_) => owner.show_error("Couldn't Log In", "Asterism hit a bug"),
                }
                confirm.set_sensitive(true);
            });
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

fn choose_game(
    owner: &Rc<Window>,
    store: Store,
    account: &'static dyn Account,
    games: Vec<(String, Found)>,
) {
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search your games")
        .hexpand(true)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .valign(gtk::Align::Start)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    let nothing = gtk::Label::builder()
        .label("No game with this name")
        .css_classes(["dim-label"])
        .margin_top(24)
        .build();
    list.set_placeholder(Some(&nothing));
    for (_, game) in &games {
        let row = adw::ActionRow::builder().activatable(true).build();
        row.set_use_markup(false);
        row.set_title(&game.name);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        list.append(&row);
    }
    let names: Vec<String> = games.iter().map(|(_, g)| g.name.to_lowercase()).collect();
    list.set_filter_func({
        let search = search.downgrade();
        move |row| {
            let text = search.upgrade().map(|s| s.text().trim().to_lowercase());
            let name = names.get(row.index() as usize);
            name.is_some_and(|name| name.contains(&text.unwrap_or_default()))
        }
    });
    search.connect_search_changed({
        let list = list.downgrade();
        move |_| {
            if let Some(list) = list.upgrade() {
                list.invalidate_filter();
            }
        }
    });

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list)
        .build();
    let bar = gtk::Box::builder().margin_start(12).margin_end(12).build();
    bar.append(&search);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.add_top_bar(&bar);
    view.set_content(Some(&scroller));
    let dialog = adw::Dialog::builder()
        .title(format!("Install from {}", store.source().name()))
        .content_width(crate::scale::scaled(520))
        .content_height(crate::scale::scaled(600))
        .child(&view)
        .build();
    list.connect_row_activated({
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |_, row| {
            if let Some((_, game)) = games.get(row.index() as usize) {
                close(&dialog);
                choose_version(&owner, account, game.clone());
            }
        }
    });
    dialog.present(Some(owner.gtk_window()));
    search.grab_focus();
}

/// Ask the store what there is, then show the same form as for a setup file.
fn choose_version(owner: &Rc<Window>, account: &'static dyn Account, game: Found) {
    let progress = gather::progress(&game.name, "Looking for installers");
    progress.present(Some(owner.gtk_window()));
    let (host, wanted) = (owner.host().clone(), game.clone());
    let found = gio::spawn_blocking(move || account.installers(&host, &wanted));
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let found = found.await;
        progress.force_close();
        match found {
            Ok(Ok(installers)) => {
                let setup = Setup::Download {
                    account,
                    game,
                    installers,
                };
                install::prepare(&owner, setup);
            }
            Ok(Err(e)) => owner.show_error("Can't Install This Game", &format!("{e:#}")),
            Err(_) => owner.show_error("Can't Install This Game", "Asterism hit a bug"),
        }
    });
}

/// "Linux, English, 1.2 (300 MB)"
pub fn describe(installer: &Installer) -> String {
    let system = if installer.windows {
        "Windows"
    } else {
        "Linux"
    };
    let mut text = format!("{system}, {}", installer.language);
    if let Some(version) = &installer.version {
        text += &format!(", {version}");
    }
    format!("{text} ({})", glib::format_size(installer.size))
}

/// Download into `folder`, then call `then` with the setup file.
pub fn download(
    owner: &Rc<Window>,
    account: &'static dyn Account,
    game: &Found,
    installer: Installer,
    folder: PathBuf,
    then: impl FnOnce(&Rc<Window>, PathBuf) + 'static,
) {
    let progress = gather::progress(&format!("Downloading {}", game.name), "");
    let bar = gtk::ProgressBar::builder().show_text(true).build();
    bar.set_text(Some("Connecting"));
    progress.set_extra_child(Some(&bar));
    progress.add_response("stop", "Stop");
    progress.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
    let transfer = Arc::new(Transfer::default());
    progress.connect_response(Some("stop"), {
        let transfer = transfer.clone();
        move |_, _| transfer.stop.store(true, Ordering::Relaxed)
    });
    progress.present(Some(owner.gtk_window()));

    let size = installer.size;
    glib::timeout_add_local(Duration::from_millis(250), {
        let (bar, transfer) = (bar.downgrade(), Arc::downgrade(&transfer));
        move || {
            let (Some(bar), Some(transfer)) = (bar.upgrade(), transfer.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let done = transfer.done.load(Ordering::Relaxed);
            if done > 0 {
                show_transfer(&bar, done, size);
            }
            glib::ControlFlow::Continue
        }
    });

    let key = format!("{}-{}", game.origin.store.key(), game.origin.id);
    let done = owner.work(&key, {
        let (host, folder, transfer) = (owner.host().clone(), folder.clone(), transfer.clone());
        move || account.download(&host, &installer.files, &folder, &transfer)
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        progress.force_close();
        match result {
            _ if transfer.stop.load(Ordering::Relaxed) => {
                remove_download(&owner, &folder);
                owner.toast("Download stopped");
            }
            Ok(file) => then(&owner, file),
            Err(e) => owner.show_error(
                "Couldn't Download the Game",
                &format!(
                    "{e:#}\n\nInstall it again to continue where this stopped. What is there so \
                     far is in {}.",
                    folder.display()
                ),
            ),
        }
    });
}

/// The store only says roughly how large a download is.
pub fn show_transfer(bar: &gtk::ProgressBar, done: u64, size: u64) {
    let total = size.max(done).max(1);
    bar.set_fraction(done as f64 / total as f64);
    bar.set_text(Some(&format!(
        "{} of {}",
        glib::format_size(done),
        glib::format_size(total)
    )));
}

/// Delete a downloaded installer for good: it is large, and can be downloaded
/// again. Only ever a folder that `download` was given.
pub fn remove_download(owner: &Rc<Window>, folder: &Path) {
    if let Err(e) = std::fs::remove_dir_all(folder)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        let text = format!("{} is still there: {e}", folder.display());
        owner.show_error("Couldn't Delete the Download", &text);
    }
}

/// Shown when a downloaded game could not be installed.
pub fn keep_download(owner: &Rc<Window>, install: &Install, folder: &Path) {
    owner.toast(&format!(
        "The download of {} is still in {}",
        install.name,
        folder.display()
    ));
}
