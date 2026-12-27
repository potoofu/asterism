//! The preferences: storage, artwork, and defaults for games.

use crate::settings::{Editor, Tabs};
use crate::window::{Window, runner_label};
use adw::prelude::*;
use adw::{glib, gtk};
use asterism_core::art;
use asterism_core::config::Runner;
use asterism_core::library::{Library, Scope};
use std::rc::Rc;

/// `tab` is "General", "Artwork" or "Defaults".
pub fn show(owner: &Rc<Window>, tab: String) {
    // A broken config.toml is better shown than silently replaced.
    if let Err(e) = Library::new(owner.host()).global() {
        return owner.show_error("Can't Read the Settings", &format!("{e:#}"));
    }
    let tabs = Tabs::new();
    tabs.add("General", "preferences-system-symbolic")
        .add(&storage(owner));
    tabs.add("Artwork", "image-x-generic-symbolic")
        .add(&artwork(owner));
    tabs.add("Defaults", "applications-games-symbolic")
        .add(&scopes(owner));
    tabs.stack.set_visible_child_name(&tab);
    let page = adw::NavigationPage::new(&tabs.view, "Preferences");
    owner.show_page(&page);
}

/// Where new games go.
fn storage(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let row = adw::ActionRow::builder()
        .title("Folder for new games")
        .use_markup(false)
        .build();
    let change = gtk::Button::builder()
        .icon_name("document-open-symbolic")
        .tooltip_text("Choose a folder")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let reset = gtk::Button::builder()
        .icon_name("edit-undo-symbolic")
        .tooltip_text("Back to the default")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let show = {
        let (owner, row, reset) = (Rc::downgrade(owner), row.downgrade(), reset.downgrade());
        move || {
            let (Some(owner), Some(row), Some(reset)) =
                (owner.upgrade(), row.upgrade(), reset.upgrade())
            else {
                return;
            };
            let library = Library::new(owner.host());
            let chosen = library.global().is_ok_and(|g| g.folder.is_some());
            let folder = library.games_folder().unwrap_or_default();
            row.set_subtitle(&folder.display().to_string());
            reset.set_visible(chosen);
        }
    };
    show();
    change.connect_clicked({
        let (owner, show) = (Rc::downgrade(owner), show.clone());
        move |_| {
            let (Some(owner), show) = (owner.upgrade(), show.clone()) else {
                return;
            };
            glib::spawn_future_local(async move {
                let picker = gtk::FileDialog::builder()
                    .title("Folder for New Games")
                    .build();
                if let Ok(chosen) = picker.select_folder_future(Some(owner.gtk_window())).await
                    && let Some(path) = chosen.path()
                {
                    if let Err(e) = Library::new(owner.host()).set_games_folder(&path) {
                        owner.show_error("Couldn't Save the Folder", &format!("{e:#}"));
                    }
                    show();
                }
            });
        }
    });
    reset.connect_clicked({
        let owner = Rc::downgrade(owner);
        move |_| {
            if let Some(owner) = owner.upgrade()
                && let Err(e) = Library::new(owner.host()).clear_games_folder()
            {
                owner.show_error("Couldn't Save the Folder", &format!("{e:#}"));
            }
            show();
        }
    });
    row.add_suffix(&reset);
    row.add_suffix(&change);
    let group = adw::PreferencesGroup::builder()
        .title("Storage")
        .description(
            "Installed games go here, and so do the prefix and saves of other new games. \
             Existing games stay where they are.",
        )
        .build();
    group.add(&row);
    group
}

/// The SteamGridDB key and the switch for new games.
fn artwork(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let host = owner.host();
    let group = adw::PreferencesGroup::builder()
        .title("Artwork")
        .description(
            "SteamGridDB also has covers for games that aren't on Steam. It needs a free account.",
        )
        .build();
    let key = adw::PasswordEntryRow::builder()
        .title("SteamGridDB API key")
        .show_apply_button(true)
        .text(art::key(host).unwrap_or_default())
        .build();
    let link = gtk::LinkButton::builder()
        .uri("https://www.steamgriddb.com/profile/preferences/api")
        .label("Get a key")
        .valign(gtk::Align::Center)
        .build();
    key.add_suffix(&link);
    key.connect_apply({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade()
                && let Err(e) = art::set_key(owner.host(), &row.text())
            {
                owner.show_error("Couldn't Save the Key", &format!("{e:#}"));
            }
        }
    });
    group.add(&key);

    let automatic = adw::SwitchRow::builder()
        .title("Find artwork for new games")
        .subtitle("Searches online when a game is added, and only uses exact matches")
        .active(Library::new(host).global().is_ok_and(|g| g.find_artwork))
        .build();
    automatic.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade()
                && let Err(e) = Library::new(owner.host()).set_find_artwork(row.is_active())
            {
                owner.show_error("Couldn't Save the Setting", &format!("{e:#}"));
            }
        }
    });
    group.add(&automatic);
    group
}

/// Rows that open the defaults of all games or of one runner.
fn scopes(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Defaults for Games")
        .description(
            "Games use these unless their own settings differ. Steam starts its games itself, \
             so there is nothing to set for them.",
        )
        .build();
    let scopes = [
        (None, "Native, Wine and Proton"),
        (Some(Runner::Native), "Linux games"),
        (
            Some(Runner::Proton),
            "Windows games, with fixes from Valve and others",
        ),
        (
            Some(Runner::Wine),
            "Windows programs, with your system's Wine",
        ),
    ];
    for (runner, subtitle) in scopes {
        let title = runner.map_or("All games", runner_label);
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let owner = Rc::downgrade(owner);
        row.connect_activated(move |_| {
            if let Some(owner) = owner.upgrade() {
                open_scope(&owner, runner, title);
            }
        });
        group.add(&row);
    }
    group
}

fn open_scope(owner: &Rc<Window>, runner: Option<Runner>, title: &str) {
    let scope = runner.map_or(Scope::AllGames, Scope::Runner);
    let editor = Editor::new(owner, scope, runner);
    if let Err(e) = editor.refresh() {
        return owner.show_error("Can't Read the Settings", &format!("{e:#}"));
    }
    let tabs = Tabs::new();
    let launch = tabs.add_launch();
    for group in &editor.launch {
        launch.add(group);
    }
    tabs.add_sandbox(&editor);
    let title = format!("Defaults: {title}");
    let page = adw::NavigationPage::new(&tabs.view, &title);
    // The callbacks in `editor` only hold weak references to it. This one
    // keeps it alive for as long as the page exists.
    page.connect_shown(move |_| {
        let _ = &editor;
    });
    owner.show_page(&page);
}
