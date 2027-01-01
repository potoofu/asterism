//! The preferences: the look, stores, artwork, tags, and defaults for games.

use crate::about;
use crate::settings::{Editor, Tabs, add_row, opening_row, save_when_done};
use crate::sky::Canvas;
use crate::window::{Window, runner_label};
use adw::prelude::*;
use adw::{gdk, glib, gtk};
use anyhow::Result;
use asterism_core::app_icon::AppIcon;
use asterism_core::config::{Global, Runner};
use asterism_core::library::{Library, Scope};
use asterism_core::lutris;
use asterism_core::source::{Account, Store};
use asterism_core::unfinished;
use asterism_core::view::{Background, Constellation};
use asterism_core::{app_icon, art, autostart};
use gtk::{graphene, gsk};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

/// The tab that is open at first.
pub const FIRST: &str = "Appearance";

/// `tab` is the title of one of the tabs below.
pub fn show(owner: &Rc<Window>, tab: String) {
    // A broken config.toml is better shown than silently replaced.
    if let Err(e) = Library::new(owner.host()).global() {
        return owner.show_error("Can't Read the Settings", &format!("{e:#}"));
    }
    let tabs = Tabs::new();
    let page = tabs.add(FIRST, "asterism-look-symbolic");
    page.add(&size(owner));
    for group in appearance(owner) {
        page.add(&group);
    }
    page.add(&icon_choice(owner));
    page.add(&window(owner));
    tabs.add("Stores", "asterism-store-symbolic")
        .add(&stores(owner));
    tabs.add("Import", "document-open-symbolic")
        .add(&import(owner));
    let page = tabs.add("Proton", "asterism-wine-symbolic");
    crate::proton::fill(owner, &page);
    let page = tabs.add("Artwork", "image-x-generic-symbolic");
    for group in artwork(owner) {
        page.add(&group);
    }
    let page = tabs.add("Tags", "user-bookmarks-symbolic");
    for group in tags(owner) {
        page.add(&group);
    }
    let page = tabs.add("Defaults", "applications-games-symbolic");
    page.add(&storage(owner));
    page.add(&backups(owner));
    page.add(&scopes(owner));
    let page = tabs.add("About", "dialog-information-symbolic");
    for group in about::groups(owner) {
        page.add(&group);
    }
    tabs.stack.set_visible_child_name(&tab);
    tabs.header.pack_end(&owner.downloads().button(owner));
    let page = tabs.page("Preferences");
    owner.show_page(&page);
}

/// Where new games and downloads go.
fn storage(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let (games, _) = folder_row(
        owner,
        "Games",
        |library| {
            let chosen = library.global().is_ok_and(|g| g.folder.is_some());
            let folder = library.games_folder().unwrap_or_default();
            (folder.display().to_string(), chosen)
        },
        |library, folder| match folder {
            Some(folder) => library.set_games_folder(folder),
            None => library.clear_games_folder(),
        },
    );
    let (downloads, show_downloads) = folder_row(
        owner,
        "Downloads",
        {
            let host = owner.host().clone();
            move |library| {
                let chosen = library.global().is_ok_and(|g| g.download_folder.is_some());
                let folder = unfinished::usual_folder(&host).unwrap_or_default();
                (folder.display().to_string(), chosen)
            }
        },
        |library, folder| match folder {
            Some(folder) => library.set_download_folder(folder),
            None => library.clear_download_folder(),
        },
    );
    // By default, downloads are in the folder for the games.
    games.connect_subtitle_notify(move |_| show_downloads());
    let group = adw::PreferencesGroup::builder()
        .title("Folders")
        .description(
            "Installed games go to the first one, and so do the prefix and saves of other new \
             games. Downloads are next to the game by default, and deleted after installing. \
             Changes only affect what is new.",
        )
        .build();
    group.add(&games);
    group.add(&downloads);
    group
}

/// Automatic backups of saves.
fn backups(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let saved = Library::new(owner.host()).global().unwrap_or_default();
    let automatic = adw::SwitchRow::builder()
        .title("Back up automatically")
        .subtitle("After playing, and before updates or resetting a prefix")
        .active(saved.backups.automatic)
        .build();
    let keep = adw::SpinRow::with_range(1.0, 50.0, 1.0);
    keep.set_title("Keep the newest");
    keep.set_subtitle("For each game. Those that you make yourself always stay");
    keep.set_value(saved.backups.keep.into());
    keep.set_sensitive(automatic.is_active());
    automatic.connect_active_notify({
        let (owner, keep) = (Rc::downgrade(owner), keep.clone());
        move |row| {
            keep.set_sensitive(row.is_active());
            if let Some(owner) = owner.upgrade() {
                change_window(&owner, |l| l.set_automatic_backups(row.is_active()));
            }
        }
    });
    keep.connect_value_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                change_window(&owner, |l| l.set_kept_backups(row.value() as u32));
            }
        }
    });
    let (folder, _) = folder_row(
        owner,
        "Backups",
        |library| {
            let chosen = library.global().is_ok_and(|g| g.backups.folder.is_some());
            let folder = library.backup_folder().unwrap_or_default();
            (folder.display().to_string(), chosen)
        },
        |library, folder| library.set_backup_folder(folder),
    );
    let group = adw::PreferencesGroup::builder()
        .title("Backups")
        .description("If you choose another folder, the backups in the old one stay there")
        .build();
    group.add(&automatic);
    group.add(&keep);
    group.add(&folder);
    group
}

/// `read` returns what to show, and whether the user chose it. `save` gets `None`
/// for the default. Also returns what reads it again.
fn folder_row(
    owner: &Rc<Window>,
    title: &str,
    read: impl Fn(&Library) -> (String, bool) + Clone + 'static,
    save: impl Fn(&Library, Option<&Path>) -> Result<()> + Clone + 'static,
) -> (adw::ActionRow, impl Fn() + 'static) {
    let row = adw::ActionRow::builder()
        .title(title)
        .use_markup(false)
        .build();
    let change = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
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
            let (text, chosen) = read(&Library::new(owner.host()));
            row.set_subtitle(&text);
            reset.set_sensitive(chosen);
        }
    };
    show();
    let again = show.clone();
    let set = {
        let owner = Rc::downgrade(owner);
        move |folder: Option<&Path>| {
            if let Some(owner) = owner.upgrade()
                && let Err(e) = save(&Library::new(owner.host()), folder)
            {
                owner.show_error("Couldn't Save the Folder", &format!("{e:#}"));
            }
            show();
        }
    };
    change.connect_clicked({
        let (owner, set) = (Rc::downgrade(owner), set.clone());
        let title = format!("Folder for {title}");
        move |_| {
            let (Some(owner), set) = (owner.upgrade(), set.clone()) else {
                return;
            };
            let picker = gtk::FileDialog::builder().title(&title).build();
            glib::spawn_future_local(async move {
                if let Ok(chosen) = picker.select_folder_future(Some(owner.gtk_window())).await
                    && let Some(path) = chosen.path()
                {
                    set(Some(&path));
                }
            });
        }
    });
    reset.connect_clicked(move |_| set(None));
    row.add_suffix(&reset);
    row.add_suffix(&change);
    (row, again)
}

/// What happens to the window when it is closed or a game starts.
fn window(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let saved = Library::new(owner.host()).global().unwrap_or_default();
    let close = adw::SwitchRow::builder()
        .title("Close to the tray")
        .subtitle("Closing the window keeps Asterism running. Quit from the icon's menu")
        .active(saved.close_to_tray)
        .build();
    close.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                change_window(&owner, |l| l.set_close_to_tray(row.is_active()));
            }
        }
    });
    let minimize = adw::SwitchRow::builder()
        .title("Minimize when a game starts")
        .subtitle("Into the tray, if your desktop has one")
        .active(saved.minimize_on_launch)
        .build();
    minimize.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                change_window(&owner, |l| l.set_minimize_on_launch(row.is_active()));
            }
        }
    });
    let group = adw::PreferencesGroup::builder().title("Window").build();
    group.add(&login(owner));
    group.add(&close);
    group.add(&minimize);
    group
}

/// The switch for starting together with the desktop.
fn login(owner: &Rc<Window>) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title("Start when you log in")
        .subtitle(match autostart::is_supported(owner.host()) {
            true => "In the tray, without opening the window",
            false => {
                "Your desktop may ignore this. If so, add “asterism-gui --minimized” to its \
                 startup programs"
            }
        })
        .active(autostart::is_on(owner.host()))
        .build();
    let owner = Rc::downgrade(owner);
    row.connect_active_notify(move |row| {
        if let Some(owner) = owner.upgrade()
            && let Err(e) = autostart::set(owner.host(), row.is_active())
        {
            owner.show_error("Couldn't Save the Setting", &format!("{e:#}"));
        }
    });
    row
}

fn change_window(owner: &Rc<Window>, change: impl FnOnce(&Library) -> anyhow::Result<()>) {
    if let Err(e) = change(&Library::new(owner.host())) {
        owner.show_error("Couldn't Save the Setting", &format!("{e:#}"));
    }
    owner.update_tray();
}

/// A switch for each store.
fn stores(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let host = owner.host();
    let on = Library::new(host).global().unwrap_or_default().stores();
    let group = adw::PreferencesGroup::builder()
        .title("Stores")
        .description("Games you already added stay in the library when you turn a store off.")
        .build();
    for store in Store::ALL {
        let source = store.source();
        // Not a `SwitchRow`, which would put the login button behind the switch.
        let row = adw::ActionRow::builder().title(source.name()).build();
        let switch = gtk::Switch::builder()
            .active(on.contains(&store))
            .valign(gtk::Align::Center)
            .build();
        match source.account() {
            Some(account) => add_login(owner, &row, store, account),
            None => {
                let problem = source.problem(host);
                row.set_subtitle(problem.as_deref().unwrap_or(source.about()));
            }
        }
        row.add_suffix(&switch);
        row.set_activatable_widget(Some(&switch));
        let owner = Rc::downgrade(owner);
        switch.connect_active_notify(move |switch| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            if let Err(e) = Library::new(owner.host()).set_store(store, switch.is_active()) {
                owner.show_error("Couldn't Save the Setting", &format!("{e:#}"));
            }
            owner.update_stores();
        });
        group.add(&row);
    }
    group
}

/// Taking over the library of another launcher.
fn import(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let found = lutris::is_there(owner.host());
    let row = opening_row(
        "Lutris",
        match found {
            true => "Choose which games to import, with their settings and play time",
            false => "Lutris has no games on this computer",
        },
    );
    row.set_sensitive(found);
    let weak = Rc::downgrade(owner);
    row.connect_activated(move |_| {
        if let Some(owner) = weak.upgrade() {
            crate::lutris::open(&owner);
        }
    });
    let group = adw::PreferencesGroup::builder()
        .title("Other Launchers")
        .description("Asterism doesn't need the other launcher afterwards")
        .build();
    group.add(&row);
    group
}

/// A button for logging in or out, in front of the switch.
fn add_login(
    owner: &Rc<Window>,
    row: &adw::ActionRow,
    store: Store,
    account: &'static dyn Account,
) {
    let button = gtk::Button::builder().valign(gtk::Align::Center).build();
    row.add_suffix(&button);
    let show = {
        // Weak, because the row owns the button, which owns this callback.
        let (row, button) = (row.downgrade(), button.downgrade());
        move |owner: &Rc<Window>| {
            if let (Some(row), Some(button)) = (row.upgrade(), button.upgrade()) {
                let source = store.source();
                let problem = source.problem(owner.host());
                row.set_subtitle(problem.as_deref().unwrap_or(source.about()));
                button.set_label(match account.is_logged_in(owner.host()) {
                    true => "Log Out",
                    false => "Log In",
                });
            }
        }
    };
    show(owner);
    let owner = Rc::downgrade(owner);
    button.connect_clicked(move |_| {
        let Some(owner) = owner.upgrade() else {
            return;
        };
        if !account.is_logged_in(owner.host()) {
            return crate::store::log_in(&owner, store, account, show.clone());
        }
        if let Err(e) = account.log_out(owner.host()) {
            owner.show_error("Couldn't Log Out", &format!("{e:#}"));
        }
        show(&owner);
    });
}

/// The scale of the whole window.
fn size(owner: &Rc<Window>) -> adw::PreferencesGroup {
    /// Everything moves when this changes, also the button that is being
    /// clicked. So wait until the user is done.
    const DELAY: Duration = Duration::from_millis(700);
    let saved = Library::new(owner.host()).global().unwrap_or_default();
    let (least, most) = (*Global::SCALES.start(), *Global::SCALES.end());
    let row = adw::SpinRow::with_range(f64::from(least), f64::from(most), 5.0);
    row.set_title("Scale");
    row.set_subtitle("In percent, on top of the scale of your desktop");
    row.set_value(f64::from(saved.scale()));
    let waiting: Rc<Cell<Option<glib::SourceId>>> = Rc::default();
    let owner = Rc::downgrade(owner);
    row.connect_value_notify(move |row| {
        if let Some(earlier) = waiting.take() {
            earlier.remove();
        }
        let (owner, scale) = (owner.clone(), row.value().round() as u32);
        let done = waiting.clone();
        waiting.set(Some(glib::timeout_add_local_once(DELAY, move || {
            done.take();
            if let Some(owner) = owner.upgrade() {
                restyle(&owner, |l| l.set_ui_scale(scale));
            }
        })));
    });
    let group = adw::PreferencesGroup::builder().title("Size").build();
    group.add(&row);
    group
}

/// The icon that app menus, docks and the tray show for Asterism.
fn icon_choice(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let saved = Library::new(owner.host()).global().unwrap_or_default();
    let group = adw::PreferencesGroup::builder()
        .title("App Icon")
        .description("If your app menu keeps showing the old one, restart it or log in again")
        .build();
    let mut first: Option<gtk::CheckButton> = None;
    for icon in AppIcon::ALL {
        let title = match icon {
            AppIcon::Original => "Original",
            AppIcon::Scorpion => "Scorpion",
            AppIcon::NightSky => "Night sky",
            AppIcon::Constellation => "Constellation",
        };
        let picture = icon_preview(icon);
        // Buttons in a group are radio buttons.
        let button = gtk::CheckButton::builder()
            .active(icon == saved.app_icon)
            .valign(gtk::Align::Center)
            .build();
        button.set_group(first.as_ref());
        first.get_or_insert_with(|| button.clone());
        let row = adw::ActionRow::builder()
            .title(title)
            .activatable_widget(&button)
            .build();
        row.add_prefix(&picture);
        row.add_suffix(&button);
        group.add(&row);
        let owner = Rc::downgrade(owner);
        button.connect_toggled(move |button| {
            // The one that was chosen before reports a change, too.
            let Some(owner) = owner.upgrade().filter(|_| button.is_active()) else {
                return;
            };
            if let Err(e) = app_icon::set(owner.host(), icon) {
                owner.show_error("Couldn't Change the App Icon", &format!("{e:#}"));
            }
            owner.set_tray_icon(icon);
        });
    }
    group
}

/// As one enlarged image, like the scorpion in the sidebar: between the shapes of
/// an SVG, gaps would show on a scaled screen.
fn icon_preview(icon: AppIcon) -> Canvas {
    /// Twice the drawing. Also at a screen scale of 1.5, its pixels are then all
    /// equally large.
    const SIZE: i32 = 32;
    // One pixel for each square of the drawing.
    let svg = icon.svg().replacen("\"128\"", "\"16\"", 2);
    let image = gdk::Texture::from_bytes(&glib::Bytes::from_owned(svg.into_bytes()));
    let canvas = Canvas::new("asterism-app-icon", move |_, snapshot| {
        if let Ok(image) = &image {
            let area = graphene::Rect::new(0.0, 0.0, SIZE as f32, SIZE as f32);
            snapshot.append_scaled_texture(image, gsk::ScalingFilter::Nearest, &area);
        }
    });
    canvas.set_size_request(SIZE, SIZE);
    canvas.set_valign(gtk::Align::Center);
    canvas
}

/// The pixel style and the background.
fn appearance(owner: &Rc<Window>) -> [adw::PreferencesGroup; 2] {
    let saved = Library::new(owner.host()).global().unwrap_or_default();
    let style = adw::PreferencesGroup::builder()
        .title("Pixel Style")
        .description("Turn these off for the look of your desktop")
        .build();
    let switch = |title: &str, subtitle: &str, active: bool| {
        let row = adw::SwitchRow::builder()
            .title(title)
            .subtitle(subtitle)
            .active(active)
            .build();
        style.add(&row);
        row
    };
    let font = switch(
        "Pixel font",
        "Off: the font set for apps on your desktop",
        !saved.system_font,
    );
    let icons = switch("Pixel icons", "Off: your icon theme", !saved.system_icons);
    let covers = switch(
        "Pixel covers",
        "Turns the covers in the library into pixel art",
        saved.pixel_covers,
    );
    let lift = switch(
        "Lift effect",
        "Raises what the mouse is on. Off: a simple highlight",
        !saved.basic_hover,
    );
    let scorpion = switch(
        "Scorpion",
        "Lives at the bottom of the sidebar",
        !saved.hide_scorpion,
    );
    scorpion.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                restyle(&owner, |l| l.set_hide_scorpion(!row.is_active()));
            }
        }
    });
    lift.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                restyle(&owner, |l| l.set_basic_hover(!row.is_active()));
            }
        }
    });
    font.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                restyle(&owner, |l| l.set_system_font(!row.is_active()));
            }
        }
    });
    icons.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                restyle(&owner, |l| l.set_system_icons(!row.is_active()));
            }
        }
    });
    covers.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                restyle(&owner, |l| l.set_pixel_covers(row.is_active()));
            }
        }
    });

    let behind = adw::PreferencesGroup::builder().title("Background").build();
    let names = Background::ALL.map(|background| match background {
        Background::NightSky => "Night sky",
        Background::Plain => "Plain",
    });
    let picture = adw::ComboRow::builder()
        .title("Picture")
        .model(&gtk::StringList::new(&names))
        .build();
    let current = Background::ALL.iter().position(|b| *b == saved.background);
    picture.set_selected(current.unwrap_or(0) as u32);
    picture.connect_selected_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade()
                && let Some(background) = Background::ALL.get(row.selected() as usize)
            {
                restyle(&owner, |l| l.set_background(*background));
            }
        }
    });
    behind.add(&picture);

    let names = Constellation::ALL.map(|constellation| match constellation {
        Constellation::BigDipper => "Big Dipper",
        Constellation::Cassiopeia => "Cassiopeia",
        Constellation::Cygnus => "Cygnus, the swan",
        Constellation::Leo => "Leo, the lion",
        Constellation::Lyra => "Lyra, the harp",
        Constellation::Orion => "Orion, the hunter",
        Constellation::Scorpius => "Scorpius, the scorpion",
        Constellation::SouthernCross => "Southern Cross",
        Constellation::SummerTriangle => "Summer Triangle",
    });
    let constellation = adw::ComboRow::builder()
        .title("Constellation")
        .subtitle("In the lower right corner, if the window is large enough")
        .model(&gtk::StringList::new(&names))
        .sensitive(saved.background == Background::NightSky)
        .build();
    let current = Constellation::ALL
        .iter()
        .position(|c| *c == saved.constellation);
    constellation.set_selected(current.unwrap_or(0) as u32);
    constellation.connect_selected_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade()
                && let Some(constellation) = Constellation::ALL.get(row.selected() as usize)
            {
                restyle(&owner, |l| l.set_constellation(*constellation));
            }
        }
    });
    behind.add(&constellation);
    let twinkle = adw::SwitchRow::builder()
        .title("Twinkling stars")
        .subtitle("The stars slowly fade in and out while you use this window")
        .active(saved.twinkling_stars)
        .sensitive(saved.background == Background::NightSky)
        .build();
    twinkle.connect_active_notify({
        let owner = Rc::downgrade(owner);
        move |row| {
            if let Some(owner) = owner.upgrade() {
                restyle(&owner, |l| l.set_twinkling_stars(row.is_active()));
            }
        }
    });
    behind.add(&twinkle);
    // Only the night sky has these.
    picture.connect_selected_notify(move |row| {
        let background = Background::ALL.get(row.selected() as usize);
        let night = background == Some(&Background::NightSky);
        constellation.set_sensitive(night);
        twinkle.set_sensitive(night);
    });
    [style, behind]
}

fn restyle(owner: &Rc<Window>, change: impl FnOnce(&Library) -> anyhow::Result<()>) {
    if let Err(e) = change(&Library::new(owner.host())) {
        owner.show_error("Couldn't Save the Setting", &format!("{e:#}"));
    }
    owner.restyle();
}

/// The SteamGridDB key and the switch for new games.
fn artwork(owner: &Rc<Window>) -> [adw::PreferencesGroup; 2] {
    let host = owner.host();
    let group = adw::PreferencesGroup::builder()
        .title("SteamGridDB")
        .description(
            "On this website, people make and rate covers, also for games that aren't on Steam. \
             With a key, new games get the best-rated ones instead of those from Steam or GOG. It \
             needs a free account.",
        )
        .build();
    let key = adw::PasswordEntryRow::builder()
        .title("SteamGridDB API key")
        .text(art::key(host).unwrap_or_default())
        .build();
    let link = gtk::LinkButton::builder()
        .uri("https://www.steamgriddb.com/profile/preferences/api")
        .label("Get a key")
        .valign(gtk::Align::Center)
        .build();
    key.add_suffix(&link);
    save_when_done(&key, {
        let owner = Rc::downgrade(owner);
        move |row| {
            let Some(owner) = owner.upgrade() else {
                return false;
            };
            let result = art::set_key(owner.host(), &row.text());
            if let Err(e) = &result {
                owner.show_error("Couldn't Save the Key", &format!("{e:#}"));
            }
            result.is_ok()
        }
    });
    group.add(&key);
    let new = adw::PreferencesGroup::builder().title("New Games").build();

    let automatic = adw::SwitchRow::builder()
        .title("Find artwork")
        .subtitle(
            "Searches online when a game is added, and only uses exact matches. You can choose \
             others on the game's page",
        )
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
    new.add(&automatic);
    [new, group]
}

/// Creating, renaming, hiding and deleting tags.
fn tags(owner: &Rc<Window>) -> [adw::PreferencesGroup; 2] {
    let new_group = adw::PreferencesGroup::builder().title("New Tag").build();
    let group = adw::PreferencesGroup::builder()
        .title("Your Tags")
        .description(
            "Games with a hidden tag are left out of the library until you select that tag. \
             This only tidies up; it doesn't protect anything.",
        )
        .build();
    let library = Library::new(owner.host());
    let hidden = library.global().unwrap_or_default().hidden_tags;
    let mut tags: Vec<_> = library.tags().unwrap_or_default().into_iter().collect();
    tags.sort_by_key(|(tag, _)| tag.to_lowercase());
    let (new, add) = add_row("Name, for example co-op");
    add.connect_clicked({
        let (owner, new) = (Rc::downgrade(owner), new.downgrade());
        move |_| {
            if let (Some(owner), Some(new)) = (owner.upgrade(), new.upgrade()) {
                let text = new.text();
                change_tags(&owner, |l| {
                    text.split(',')
                        .try_for_each(|tag| l.create_tag(tag).map(drop))
                });
            }
        }
    });
    new_group.add(&new);
    group.set_visible(!tags.is_empty());
    for (tag, count) in tags {
        let row = adw::EntryRow::builder()
            .title(match count {
                0 => "Not used".to_string(),
                1 => "1 entry".to_string(),
                n => format!("{n} entries"),
            })
            .text(&tag)
            .build();
        // Renaming keeps the page as it is: the user may be in the next field.
        let tag = Rc::new(RefCell::new(tag));
        save_when_done(&row, {
            let (owner, tag) = (Rc::downgrade(owner), tag.clone());
            move |row| {
                let Some(owner) = owner.upgrade() else {
                    return false;
                };
                let new = row.text().trim().to_string();
                let result = Library::new(owner.host()).rename_tag(&tag.borrow(), &new);
                match &result {
                    Ok(()) => drop(tag.replace(new)),
                    Err(e) => owner.show_error("Couldn't Change the Tag", &format!("{e:#}")),
                }
                owner.reload_all();
                result.is_ok()
            }
        });
        let hide = gtk::Switch::builder()
            .active(hidden.contains(&*tag.borrow()))
            .valign(gtk::Align::Center)
            .build();
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Delete this tag")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let label = gtk::Label::builder()
            .label("Hide")
            .css_classes(["dim-label"])
            .build();
        row.add_suffix(&label);
        row.add_suffix(&hide);
        row.add_suffix(&delete);
        group.add(&row);

        hide.connect_active_notify({
            let (owner, tag) = (Rc::downgrade(owner), tag.clone());
            move |hide| {
                if let Some(owner) = owner.upgrade() {
                    let library = Library::new(owner.host());
                    if let Err(e) = library.hide_tag(&tag.borrow(), hide.is_active()) {
                        owner.show_error("Couldn't Save", &format!("{e:#}"));
                    }
                    owner.reload_all();
                }
            }
        });
        let owner = Rc::downgrade(owner);
        delete.connect_clicked(move |_| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let tag = tag.borrow().clone();
            match count {
                0 => change_tags(&owner, |l| l.delete_tag(&tag)),
                _ => confirm_delete(&owner, tag, count),
            }
        });
    }
    [new_group, group]
}

fn change_tags(owner: &Rc<Window>, change: impl FnOnce(&Library) -> anyhow::Result<()>) {
    if let Err(e) = change(&Library::new(owner.host())) {
        owner.show_error("Couldn't Change the Tag", &format!("{e:#}"));
    }
    owner.reload_all();
    // Open the page again with the new list, but only after the widget that
    // caused this has finished its own signal.
    let owner = owner.clone();
    glib::idle_add_local_once(move || show(&owner, "Tags".into()));
}

fn confirm_delete(owner: &Rc<Window>, tag: String, count: usize) {
    let dialog = adw::AlertDialog::new(
        Some(&format!("Delete the Tag “{tag}”?")),
        Some(&format!(
            "It is taken off everything that has it ({count}). Nothing else is deleted."
        )),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    let window = owner.gtk_window().clone();
    let owner = owner.clone();
    dialog.connect_response(Some("delete"), move |_, _| {
        change_tags(&owner, |l| l.delete_tag(&tag));
    });
    dialog.present(Some(&window));
}

/// Rows that open the defaults of all games or of one runner.
fn scopes(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Defaults for Games")
        .description(
            "Games use these unless their own settings differ. Steam games need a line in Steam \
             for that, which is on their Steam tab.",
        )
        .build();
    let scopes = [
        (None, "Native, Wine, Proton and Steam"),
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
                open_scope(&owner, runner, title, "Launch");
            }
        });
        group.add(&row);
    }
    group
}

/// Where to choose the Proton of all games that have no other.
pub fn show_default_proton(owner: &Rc<Window>) {
    let runner = Runner::Proton;
    open_scope(owner, Some(runner), runner_label(runner), "Proton");
}

/// `tab` is the title of the tab that is open at first.
fn open_scope(owner: &Rc<Window>, runner: Option<Runner>, title: &str, tab: &str) {
    let scope = runner.map_or(Scope::AllGames, Scope::Runner);
    let editor = Editor::new(owner, scope, runner);
    if let Err(e) = editor.refresh() {
        return owner.show_error("Can't Read the Settings", &format!("{e:#}"));
    }
    let tabs = Tabs::new();
    tabs.add_launch(&editor, None, None, None);
    tabs.add_wine(&editor, None);
    tabs.add_performance(&editor, None);
    tabs.add_sandbox(&editor, None, None);
    tabs.stack.set_visible_child_name(tab);
    let title = format!("Defaults: {title}");
    let page = tabs.page(&title);
    // The callbacks in `editor` only hold weak references to it. This one
    // keeps it alive for as long as the page exists.
    page.connect_shown(move |_| {
        let _ = &editor;
    });
    owner.show_page(&page);
}
