//! The "About" tab of the preferences: version, programs, folders and licenses.

use crate::look;
use crate::sky;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::update;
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

/// Every copy of the program has to come with these texts, so they are built in.
const LICENSE: &str = include_str!("../../../LICENSE");
const FONT_LICENSE: &str = include_str!("../data/fonts/OFL.txt");

pub fn groups(owner: &Rc<Window>) -> [adw::PreferencesGroup; 5] {
    [
        app(),
        updates(owner),
        programs(owner),
        folders(owner),
        licenses(owner),
    ]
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

/// Goes online only when the button is pressed. The answer takes the place of
/// the text in the row, so that nothing below it moves.
fn updates(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let row = adw::ActionRow::builder()
        .title("Updates")
        .subtitle("Asterism only looks for them when you ask")
        .subtitle_lines(1)
        .build();
    let check = gtk::Button::builder()
        .label("Check")
        .valign(gtk::Align::Center)
        .build();
    let release = gtk::LinkButton::builder()
        .label("Show the Release")
        .uri(update::RELEASE_PAGE)
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    row.add_suffix(&release);
    row.add_suffix(&check);
    let (owner, weak) = (Rc::downgrade(owner), row.downgrade());
    check.connect_clicked(move |check| {
        let Some(row) = weak.upgrade() else {
            return;
        };
        check.set_sensitive(false);
        row.set_subtitle("Checking…");
        let (owner, check, release) = (owner.clone(), check.clone(), release.clone());
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(update::check).await;
            check.set_sensitive(true);
            let error = match result {
                Ok(Ok(Some(version))) => {
                    row.set_subtitle(&format!("Version {version} is available"));
                    check.set_visible(false);
                    release.set_visible(true);
                    return;
                }
                Ok(Ok(None)) => return row.set_subtitle("This is the newest version"),
                Ok(Err(e)) => format!("{e:#}"),
                Err(_) => "Asterism hit a bug".to_string(),
            };
            row.set_subtitle("Couldn't check. Try again later");
            if let Some(owner) = owner.upgrade() {
                owner.show_error("Couldn't Check for Updates", &error);
            }
        });
    });
    let group = adw::PreferencesGroup::new();
    group.add(&row);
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

pub fn open_folder(owner: &Rc<Window>, folder: &Path) {
    let owner = owner.clone();
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(folder)));
    glib::spawn_future_local(async move {
        if let Err(e) = launcher.launch_future(Some(owner.gtk_window())).await {
            owner.show_error("Couldn't Open the Folder", e.message());
        }
    });
}

fn licenses(owner: &Rc<Window>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Licenses").build();
    for (title, license, text) in [
        ("Asterism", "MIT License", LICENSE),
        (
            "Jersey 20, the pixel font",
            "SIL Open Font License 1.1",
            FONT_LICENSE,
        ),
    ] {
        let copyright = text.lines().find(|line| line.starts_with("Copyright"));
        let row = row(
            title,
            &format!("{license}\n{}", copyright.unwrap_or_default()),
        );
        row.set_activatable(true);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let owner = Rc::downgrade(owner);
        row.connect_activated(move |_| {
            if let Some(owner) = owner.upgrade() {
                owner.show_page(&text_page(license, text));
            }
        });
        group.add(&row);
    }
    group
}

/// A page with nothing but a long text.
fn text_page(title: &str, text: &str) -> adw::NavigationPage {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .valign(gtk::Align::Start)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    let clamp = adw::Clamp::builder()
        .maximum_size(720)
        .child(&label)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build();
    let view = adw::ToolbarView::builder().content(&scrolled).build();
    view.add_top_bar(&adw::HeaderBar::new());
    adw::NavigationPage::new(&sky::behind(&view), title)
}

fn row(title: &str, subtitle: &str) -> adw::ActionRow {
    adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(subtitle)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licenses_name_their_authors() {
        for text in [LICENSE, FONT_LICENSE] {
            assert!(text.lines().any(|line| line.starts_with("Copyright")));
        }
    }
}
