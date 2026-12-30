//! Stores with an account: logging in, and choosing a game to download.

use crate::add::{close, form};
use crate::downloads::{self, Download, Part};
use crate::gather;
use crate::install::{self, Setup};
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::gather::disk_usage;
use asterism_core::host::Host;
use asterism_core::library::Library;
use asterism_core::source::{Account, Found, Installer, Origin, Store};
use asterism_core::unfinished::{self, Order};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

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
        let games = games.map(|found| {
            found.map(|mut games| {
                // These are about to be in the library.
                games.retain(|(_, game)| !owner.downloads().has(&unfinished::key(&game.origin)));
                games
            })
        });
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
                let (name, game) = (game.name.clone(), game.clone());
                choose_version(&owner, account, &name, None, move || Ok(game));
            }
        }
    });
    dialog.present(Some(owner.gtk_window()));
    search.grab_focus();
}

/// Install a game of which only the files of a download are left.
pub fn install_rest(owner: &Rc<Window>, name: &str, game: &Origin, folder: &Path) {
    let store = game.store;
    let Some(account) = store.source().account() else {
        return;
    };
    let (name, game, folder) = (name.to_string(), game.clone(), folder.to_path_buf());
    let start = move |owner: &Rc<Window>| {
        let id = game.id.clone();
        let find = move || account.find(&id);
        choose_version(owner, account, &name, Some(folder.clone()), find);
    };
    match account.is_logged_in(owner.host()) {
        true => start(owner),
        false => log_in(owner, store, account, start),
    }
}

/// Ask the store what there is, then show the same form as for a setup file.
/// `find` runs on another thread. `folder` is where a part of the download is
/// already, if known.
fn choose_version(
    owner: &Rc<Window>,
    account: &'static dyn Account,
    name: &str,
    folder: Option<PathBuf>,
    find: impl FnOnce() -> anyhow::Result<Found> + Send + 'static,
) {
    let progress = gather::progress(name, "Looking for installers");
    progress.present(Some(owner.gtk_window()));
    let (host, there) = (owner.host().clone(), folder.clone());
    let found = gio::spawn_blocking(move || {
        let game = find()?;
        let mut installers = account.installers(&host, &game)?;
        if let Some(folder) = there {
            unfinished::prefer_downloaded(&folder, &mut installers);
        }
        anyhow::Ok((game, installers))
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let found = found.await;
        progress.force_close();
        match found {
            Ok(Ok((game, installers))) => {
                let setup = Setup::Download {
                    account,
                    game,
                    installers,
                    folder,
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

/// Download a game, then install it. With `again` this was started before, and
/// the store may have a newer version by now.
pub fn download(owner: &Rc<Window>, account: &'static dyn Account, order: &Rc<Order>, again: bool) {
    let key = order.key();
    if owner.downloads().has(&key) {
        return owner.toast("This is being installed already");
    }
    if let Some(old) = owner.downloads().stop_waiting(&key)
        && old.folder != order.folder
    {
        // Started once more for another place, so nothing would use the old one.
        remove_download(owner, &old.folder);
    }
    if let Err(e) = order.save(owner.host()) {
        // Only means that it is not there after a restart.
        owner.toast(&format!("{e:#}"));
    }
    let part = Part {
        name: order.name.clone(),
        size: order.installer.size,
    };
    let download = Download::new(&key, &order.name, vec![part]);
    download.uses(vec![order.folder.clone()]);
    downloads::start(owner, &download);
    let done = owner.work(&key, {
        let (host, order) = (owner.host().clone(), Order::clone(order));
        let progress = download.progress.clone();
        move || {
            let installer = match again {
                true => order.newest(&host, account),
                false => order.installer.clone(),
            };
            let transfer = &progress.transfer;
            let (files, size) = (&installer.files, installer.size);
            let file = account.download(&host, files, size, &order.folder, transfer)?;
            Ok((installer, file))
        }
    });
    let (owner, order) = (owner.clone(), order.clone());
    glib::spawn_future_local(async move {
        match done.await {
            _ if download.is_stopped() => {
                if !download.is_kept() {
                    remove_download(&owner, &order.folder);
                }
                owner.toast("Download stopped");
            }
            Ok((installer, file)) => {
                return install::run_download(&owner, order, &installer, download, &file);
            }
            Err(e) => {
                owner.downloads().wait(&order);
                owner.show_error(
                    &format!("Couldn't Download {}", download.name()),
                    &format!(
                        "{e:#}\n\nYou can continue or delete it with the download button at the \
                         top. What is there so far is in {}.",
                        order.folder.display()
                    ),
                );
            }
        }
        downloads::end(&owner, &download);
    });
}

/// Go on with a download that was not installed.
pub fn resume(owner: &Rc<Window>, order: &Rc<Order>) {
    let store = order.game.origin.store;
    let Some(account) = store.source().account() else {
        return;
    };
    if account.is_logged_in(owner.host()) {
        return download(owner, account, order, true);
    }
    let order = order.clone();
    log_in(owner, store, account, move |owner| {
        download(owner, account, &order, true)
    });
}

/// Delete a downloaded installer for good: it is large, and can be downloaded
/// again. True if it is gone.
pub fn remove_download(owner: &Rc<Window>, folder: &Path) -> bool {
    let result = unfinished::delete(owner.host(), folder);
    // Shows it again if it is still there.
    owner.downloads().read_again();
    if let Err(e) = &result {
        let text = format!("{} is still there: {e:#}", folder.display());
        owner.show_error("Couldn't Delete the Download", &text);
    }
    result.is_ok()
}

/// Asked when a downloaded game was not installed. Until then it is kept.
pub fn ask_keep_download(owner: &Rc<Window>, order: &Rc<Order>) {
    owner.downloads().wait(order);
    let dialog = adw::AlertDialog::new(
        Some("Keep the Download?"),
        Some(&format!(
            "{} wasn't installed, but its download is complete ({}). If you keep it, you can \
             install or delete it later with the download button at the top.\n\nIt is in {}.",
            order.name,
            glib::format_size(disk_usage(&order.folder)),
            order.folder.display()
        )),
    );
    dialog.add_responses(&[("keep", "Keep"), ("delete", "Delete")]);
    dialog.set_close_response("keep");
    delete_on(&dialog, owner, &order.folder);
}

/// Returns the question.
pub fn ask_delete_download(owner: &Rc<Window>, name: &str, folder: &Path) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::new(
        Some("Delete the Download?"),
        Some(&format!(
            "The download of {name} would have to start over without these files. They are in {}.",
            folder.display()
        )),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
    dialog.set_close_response("cancel");
    delete_on(&dialog, owner, folder);
    dialog
}

/// Show the dialog, and delete the download after its response "delete".
fn delete_on(dialog: &adw::AlertDialog, owner: &Rc<Window>, folder: &Path) {
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    let (weak, folder) = (Rc::downgrade(owner), folder.to_path_buf());
    dialog.connect_response(Some("delete"), move |_, _| {
        let Some(owner) = weak.upgrade() else {
            return;
        };
        // It may have been continued meanwhile.
        if !owner.downloads().is_used(&folder) && remove_download(&owner, &folder) {
            owner.toast("Deleted the download");
        }
    });
    dialog.present(Some(owner.gtk_window()));
}
