//! The "About" tab of the preferences: version, programs, folders and licenses.

use crate::look;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use std::path::Path;
use std::rc::Rc;

/// The program to look for, its name, and what it is for.
const PROGRAMS: [(&str, &str, &str); 8] = [
    ("bwrap", "bubblewrap", "The sandbox"),
    ("umu-run", "umu-launcher", "Runs Windows games with Proton"),
    ("wine", "Wine", "Runs Windows games without Proton"),
    (
        "gamescope",
        "gamescope",
        "Runs a game on its own virtual screen",
    ),
    ("mangohud", "MangoHud", "Shows frames per second"),
    ("gamemoded", "GameMode", "Tunes the system for speed"),
    ("winetricks", "winetricks", "Installs Windows components"),
    ("protontricks", "protontricks", "The same, for Steam games"),
];

pub fn groups(owner: &Rc<Window>) -> [adw::PreferencesGroup; 4] {
    [app(), programs(owner), folders(owner), licenses()]
}

fn app() -> adw::PreferencesGroup {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_bottom(12)
        .build();
    content.append(&look::banner());
    // Set in Cargo.toml, and put in here by the compiler.
    let version = gtk::Label::builder()
        .label(concat!("Version ", env!("CARGO_PKG_VERSION")))
        .css_classes(["title-4"])
        .margin_top(12)
        .build();
    content.append(&version);
    let text = gtk::Label::builder()
        .label("A small game launcher for Linux, sandboxed by default")
        .css_classes(["dim-label"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .build();
    content.append(&text);
    let group = adw::PreferencesGroup::new();
    group.add(&content);
    group
}

fn programs(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Programs")
        .description("Asterism uses these if they are installed. The sandbox needs bubblewrap.")
        .build();
    for (program, name, purpose) in PROGRAMS {
        let found = owner.host().find_program(program);
        let state = gtk::Label::new(Some(match found {
            Some(_) => "Installed",
            None => "Not installed",
        }));
        let row = row(name, purpose);
        row.add_suffix(&state);
        row.set_sensitive(found.is_some());
        group.add(&row);
    }
    group
}

fn folders(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Folders").build();
    let host = owner.host();
    for (title, folder) in [
        ("Settings and games list", &host.config_dir),
        ("Artwork, play time and saves", &host.data_dir),
    ] {
        let row = row(title, &folder.display().to_string());
        let open = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("Open the folder")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            // They are created when something is first saved.
            .sensitive(folder.is_dir())
            .build();
        open.connect_clicked({
            let (owner, folder) = (Rc::downgrade(owner), folder.clone());
            move |_| {
                if let Some(owner) = owner.upgrade() {
                    open_folder(&owner, &folder);
                }
            }
        });
        row.add_suffix(&open);
        group.add(&row);
    }
    group
}

fn open_folder(owner: &Rc<Window>, folder: &Path) {
    let owner = owner.clone();
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(folder)));
    glib::spawn_future_local(async move {
        if let Err(e) = launcher.launch_future(Some(owner.gtk_window())).await {
            owner.show_error("Couldn't Open the Folder", e.message());
        }
    });
}

fn licenses() -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Licenses").build();
    group.add(&row("Asterism", "MIT License"));
    group.add(&row(
        "Jersey 20, the pixel font",
        "SIL Open Font License 1.1",
    ));
    group
}

fn row(title: &str, subtitle: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(subtitle)
        .build()
}
