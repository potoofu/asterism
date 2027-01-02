//! Icons of tags: showing them, and choosing one.

use crate::about::open_folder;
use crate::scale::scaled;
use crate::table::leave_with_tab;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::config::Global;
use asterism_core::host::Host;
use asterism_core::library::Library;
use asterism_core::tags::{self, IconSource};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Instead of an icon that isn't there any more.
const MISSING: &str = "user-bookmarks-symbolic";

/// The drawing for one of `tags::ICONS`.
pub fn icon_name(icon: &str) -> String {
    format!("asterism-tag-{icon}-symbolic")
}

/// What icon themes call the same thing, without "-symbolic" at the end. They have
/// nothing for the others.
fn usual_name(icon: &str) -> Option<&'static str> {
    Some(match icon {
        "star" => "starred",
        "check" => "object-select",
        "shield" => "security-high",
        "people" => "system-users",
        "clock" => "alarm",
        "pause" => "media-playback-pause",
        "music" => "audio-x-generic",
        "moon" => "weather-clear-night",
        _ => return None,
    })
}

thread_local! {
    /// Reading a theme takes a moment, so each is only read once. The name of the
    /// desktop's is empty.
    static THEMES: RefCell<HashMap<String, gtk::IconTheme>> = RefCell::default();
}

/// The theme that the user has chosen for the desktop. With pixel icons, GTK
/// itself uses an empty one, see look.rs.
pub fn set_desktop_theme(name: Option<&str>) {
    THEMES.with_borrow_mut(|themes| themes.insert(String::new(), new_theme(name)));
}

fn new_theme(name: Option<&str>) -> gtk::IconTheme {
    let theme = gtk::IconTheme::new();
    theme.set_theme_name(name);
    // Without the icons that are part of GTK, which every theme would have.
    theme.set_resource_path(&[]);
    theme
}

/// An empty name for the desktop's theme.
fn theme(name: &str) -> gtk::IconTheme {
    THEMES.with_borrow_mut(|themes| {
        let new = || new_theme(Some(name).filter(|name| !name.is_empty()));
        themes.entry(name.into()).or_insert_with(new).clone()
    })
}

pub struct TagIcons {
    folder: PathBuf,
    system_icons: bool,
    /// Pixels per pixel, on a screen with a high resolution.
    scale: i32,
    /// What GTK itself uses, which has our pixel icons, too.
    gtk_theme: gtk::IconTheme,
}

impl TagIcons {
    pub fn new(owner: &Window, settings: &Global) -> Self {
        Self {
            folder: tags::icon_folder(owner.host()),
            system_icons: settings.system_icons,
            scale: owner.gtk_window().scale_factor(),
            gtk_theme: gtk::IconTheme::for_display(&WidgetExt::display(owner.gtk_window())),
        }
    }

    /// Empty for a tag without an icon.
    pub fn image(&self, icon: Option<&str>) -> gtk::Image {
        let image = gtk::Image::new();
        if let Some(icon) = icon {
            self.show(&image, icon);
        }
        image.set_pixel_size(scaled(16));
        image
    }

    /// Why an icon can't be shown, and what to do.
    pub fn problem(&self, icon: &str) -> Option<String> {
        let (name, icon) = match IconSource::of(icon) {
            IconSource::Asterism => return None,
            IconSource::File => return file_problem(&self.folder, icon),
            IconSource::Desktop => ("", icon),
            IconSource::Theme(name) => (name, without_theme(icon)),
        };
        let theme = theme(name);
        if theme.has_icon(icon) || self.gtk_theme.has_icon(icon) {
            return None;
        }
        let installed = theme.search_path().iter().any(|f| f.join(name).is_dir());
        Some(match name {
            "" => format!("Your icon theme has no “{icon}”. Click to choose another icon."),
            _ if installed => {
                format!("The icon theme {name} has no “{icon}”. Click to choose another icon.")
            }
            _ => format!(
                "The icon theme {name} is not installed any more. Install it again, or click to \
                 choose another icon."
            ),
        })
    }

    fn show(&self, image: &gtk::Image, icon: &str) {
        if self.problem(icon).is_some() {
            return image.set_icon_name(Some(MISSING));
        }
        match IconSource::of(icon) {
            IconSource::Asterism => {
                // Looked for here, as GTK would also take a colored one.
                let usual = usual_name(icon).filter(|_| self.system_icons);
                let usual = usual.map(|name| format!("{name}-symbolic"));
                let usual = usual.filter(|name| self.gtk_theme.has_icon(name));
                image.set_icon_name(Some(&usual.unwrap_or_else(|| icon_name(icon))));
            }
            IconSource::File => {
                let file = gio::File::for_path(self.folder.join(icon));
                image.set_from_gicon(&gio::FileIcon::new(&file));
            }
            IconSource::Desktop => self.show_from(image, "", icon),
            IconSource::Theme(name) => self.show_from(image, name, without_theme(icon)),
        }
    }

    fn show_from(&self, image: &gtk::Image, name: &str, icon: &str) {
        let theme = theme(name);
        if theme.has_icon(icon) {
            let (size, direction) = (scaled(16), gtk::TextDirection::None);
            let flags = gtk::IconLookupFlags::empty();
            let found = theme.lookup_icon(icon, &[], size, self.scale, direction, flags);
            return image.set_paintable(Some(&found));
        }
        // The pixel icons have many of the usual ones.
        image.set_icon_name(Some(icon));
    }
}

/// "Adwaita:folder" without the "Adwaita:".
fn without_theme(icon: &str) -> &str {
    icon.split_once(':').map_or(icon, |(_, icon)| icon)
}

fn file_problem(folder: &Path, icon: &str) -> Option<String> {
    match std::fs::File::open(folder.join(icon)) {
        Ok(_) => None,
        Err(e) if e.kind() == ErrorKind::NotFound => Some(format!(
            "{icon} is not in your icon folder any more. Put it back, or click to choose another \
             icon."
        )),
        Err(e) => Some(format!(
            "{icon} in your icon folder can't be read: {e}. Click to choose another icon."
        )),
    }
}

/// An entry in the list of where icons come from.
struct Source {
    title: String,
    icons: Vec<String>,
}

fn sources(host: &Host) -> anyhow::Result<Vec<Source>> {
    let desktop = theme("");
    let current = desktop.theme_name();
    let mut sources = vec![
        Source {
            title: "Asterism".into(),
            icons: tags::ICONS.map(String::from).into(),
        },
        Source {
            title: "Your Folder".into(),
            icons: tags::own_icons(host)?,
        },
    ];
    let mut others = Vec::new();
    for (name, title) in installed_themes(&desktop.search_path()) {
        if name == current.as_str() {
            let names = desktop.icon_names().into_iter().map(String::from);
            // A name that looks like one from elsewhere would show that one.
            let names = names.filter(|name| IconSource::of(name) == IconSource::Desktop);
            sources.push(Source {
                title,
                icons: sorted(names.collect()),
            });
        } else {
            let icons = own_names(&theme(&name), &name);
            if !icons.is_empty() {
                others.push(Source { title, icons });
            }
        }
    }
    sources.extend(others);
    Ok(sources)
}

/// What is in this theme itself. They also have all icons of the themes that they
/// build on, which would be in the list many times.
fn own_names(theme: &gtk::IconTheme, folder: &str) -> Vec<String> {
    let is_own = |name: &glib::GString| {
        let (direction, flags) = (gtk::TextDirection::None, gtk::IconLookupFlags::empty());
        let found = theme.lookup_icon(name, &[], 16, 1, direction, flags);
        let path = found.file().and_then(|file| file.path());
        path.is_some_and(|path| path.iter().any(|part| part == folder))
    };
    let names = theme.icon_names().into_iter().filter(is_own);
    sorted(names.map(|name| format!("{folder}:{name}")).collect())
}

/// Simple icons first, as these fit the sidebar best.
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort_by_cached_key(|name| (!name.ends_with("-symbolic"), name.to_lowercase()));
    names
}

/// The folder and the title of each theme that has icons, sorted by title.
fn installed_themes(folders: &[PathBuf]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in folders.iter().filter_map(|f| f.read_dir().ok()).flatten() {
        let Some(entry) = entry.ok() else { continue };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // All themes build on hicolor. A colon would be taken for the end of the name.
        if name == "hicolor" || name.contains(':') || seen.contains(&name) {
            continue;
        }
        if let Some(title) = theme_title(&entry.path().join("index.theme")) {
            seen.insert(name.clone());
            found.push((name, title));
        }
    }
    found.sort_by_key(|(_, title)| title.to_lowercase());
    found
}

/// `None` for cursors, which have no folders in there. Adwaita says that it is
/// hidden, but nearly everybody has it, and its icons fit well.
fn theme_title(index: &Path) -> Option<String> {
    const GROUP: &str = "Icon Theme";
    let file = glib::KeyFile::new();
    file.load_from_file(index, glib::KeyFileFlags::NONE).ok()?;
    let folders = file.string(GROUP, "Directories").ok()?;
    let title = file.string(GROUP, "Name").ok()?;
    (!folders.is_empty()).then(|| title.into())
}

/// Whether the name has all words that were typed.
fn matches(icon: &str, search: &str) -> bool {
    // The theme is chosen in the other list.
    let icon = without_theme(icon).to_lowercase();
    search.split_whitespace().all(|word| icon.contains(word))
}

/// Show all icons. `choose` gets `None` for no icon.
pub fn ask_icon(owner: &Rc<Window>, chosen: Option<&str>, choose: impl Fn(Option<&str>) + 'static) {
    let sources = match sources(owner.host()) {
        Ok(sources) => Rc::new(sources),
        Err(e) => return owner.show_error("Couldn't Look for Icons", &format!("{e:#}")),
    };
    let settings = Library::new(owner.host()).global().unwrap_or_default();
    let icons = TagIcons::new(owner, &settings);

    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search icons")
        .hexpand(true)
        .build();
    let titles: Vec<&str> = sources.iter().map(|s| s.title.as_str()).collect();
    let from = gtk::DropDown::from_strings(&[&["All Icons"], titles.as_slice()].concat());
    from.set_tooltip_text(Some("Where the icons come from"));

    // Only what is found is in the list, as themes can have many thousands.
    let found = gtk::StringList::new(&[]);
    let selection = gtk::SingleSelection::builder()
        .model(&found)
        .autoselect(false)
        .can_unselect(true)
        .build();
    let grid = gtk::GridView::builder()
        .model(&selection)
        .factory(&factory(icons))
        .min_columns(10)
        .max_columns(10)
        .single_click_activate(true)
        .build();
    leave_with_tab(&grid);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&grid)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let nothing = gtk::Label::builder()
        .wrap(true)
        .justify(gtk::Justification::Center)
        .css_classes(["dim-label"])
        .build();
    let stack = gtk::Stack::builder().vexpand(true).build();
    stack.add_child(&scrolled);
    stack.add_child(&nothing);

    let fill = {
        let stack = stack.clone();
        let (found, search, from) = (found.clone(), search.downgrade(), from.downgrade());
        move || {
            let (Some(search), Some(from)) = (search.upgrade(), from.upgrade()) else {
                return;
            };
            // 0 is "All Icons".
            let (text, which) = (search.text().to_lowercase(), from.selected() as usize);
            let wanted = match which {
                0 => &sources[..],
                _ => &sources[which - 1..which],
            };
            let names = wanted.iter().flat_map(|source| &source.icons);
            let names = names.map(String::as_str).filter(|n| matches(n, &text));
            let names: Vec<&str> = names.collect();
            found.splice(0, found.n_items(), &names);
            nothing.set_label(match text.is_empty() {
                false => "No icon has this name",
                true => "Put SVG or PNG files into the icon folder, then open this list again",
            });
            match names.is_empty() {
                true => stack.set_visible_child(&nothing),
                false => stack.set_visible_child(&scrolled),
            }
        }
    };
    fill();
    let fill_again = fill.clone();
    from.connect_selected_notify(move |_| fill_again());
    let fill_first = fill.clone();
    search.connect_search_changed(move |_| fill());
    let place = (0..found.n_items()).find(|i| found.string(*i).as_deref() == chosen);
    if let Some(place) = place.filter(|_| chosen.is_some()) {
        selection.set_selected(place);
    }

    let none = gtk::Button::builder()
        .label("No Icon")
        .sensitive(chosen.is_some())
        .hexpand(true)
        .build();
    let folder = gtk::Button::builder()
        .label("Open Icon Folder")
        .tooltip_text("SVG and PNG files in it can be chosen here")
        .hexpand(true)
        .build();
    let content = gtk::Grid::builder()
        .row_spacing(6)
        .column_spacing(6)
        .column_homogeneous(true)
        .margin_start(12)
        .margin_end(12)
        .margin_bottom(12)
        .build();
    content.attach(&search, 0, 0, 1, 1);
    content.attach(&from, 1, 0, 1, 1);
    content.attach(&stack, 0, 1, 2, 1);
    content.attach(&none, 0, 2, 1, 1);
    content.attach(&folder, 1, 2, 1, 1);
    let view = adw::ToolbarView::builder().content(&content).build();
    view.add_top_bar(&adw::HeaderBar::new());
    let dialog = adw::Dialog::builder()
        .title("Choose an Icon")
        .child(&view)
        .content_width(scaled(500))
        .content_height(scaled(560))
        .build();

    let weak = dialog.downgrade();
    let close = move || {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    };
    let choose = Rc::new(choose);
    let take = {
        let (choose, close) = (choose.clone(), close.clone());
        move |place| {
            if let Some(name) = found.string(place) {
                close();
                choose(Some(&name));
            }
        }
    };
    let take_first = take.clone();
    grid.connect_activate(move |_, place| take(place));
    search.connect_activate(move |_| {
        // GTK waits a moment after typing before it reports a change, so the list
        // can still be that of the text before.
        fill_first();
        take_first(0);
    });
    let close_first = close.clone();
    none.connect_clicked(move |_| {
        close_first();
        choose(None);
    });
    let weak = Rc::downgrade(owner);
    folder.connect_clicked(move |_| {
        close();
        let Some(owner) = weak.upgrade() else {
            return;
        };
        let folder = tags::icon_folder(owner.host());
        match std::fs::create_dir_all(&folder) {
            Ok(()) => open_folder(&owner, &folder),
            Err(e) => owner.show_error("Couldn't Create the Icon Folder", &e.to_string()),
        }
    });
    dialog.present(Some(owner.gtk_window()));
    search.grab_focus();
}

/// Makes the cells of the grid, and only as many as fit on the screen.
fn factory(icons: TagIcons) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, cell| {
        if let Some(cell) = cell.downcast_ref::<gtk::ListItem>() {
            let image = gtk::Image::builder()
                .pixel_size(scaled(16))
                .margin_top(8)
                .margin_bottom(8)
                .build();
            cell.set_child(Some(&image));
        }
    });
    factory.connect_bind(move |_, cell| {
        let Some(cell) = cell.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let image = cell.child().and_downcast::<gtk::Image>();
        let name = cell.item().and_downcast::<gtk::StringObject>();
        if let (Some(image), Some(name)) = (image, name) {
            icons.show(&image, &name.string());
            image.set_tooltip_text(Some(&name.string()));
            image.update_property(&[gtk::accessible::Property::Label(&name.string())]);
        }
    });
    factory
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searching_needs_all_words() {
        assert!(matches("applications-games-symbolic", "game app"));
        assert!(!matches("applications-games-symbolic", "game star"));
        assert!(matches("Robot.PNG", "robot"));
        assert!(!matches("Adwaita:folder", "adwaita"));
    }

    #[test]
    fn a_missing_file_is_not_an_unreadable_one() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("there.png"), "").unwrap();
        // A link to itself can never be opened.
        std::os::unix::fs::symlink("loop.png", tmp.path().join("loop.png")).unwrap();
        let problem = |icon| file_problem(tmp.path(), icon);
        assert_eq!(problem("there.png"), None);
        assert!(problem("gone.png").unwrap().contains("any more"));
        assert!(problem("loop.png").unwrap().contains("can't be read"));
    }

    #[test]
    fn cursors_are_not_listed() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("b", "Name=B\nDirectories=16x16"),
            ("a", "Name=a theme\nDirectories=16x16"),
            ("cursors", "Name=Cursors"),
            ("hicolor", "Name=Hicolor\nDirectories=16x16"),
        ] {
            let folder = tmp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(
                folder.join("index.theme"),
                format!("[Icon Theme]\n{text}\n"),
            )
            .unwrap();
        }
        let folders = [tmp.path().to_path_buf(), tmp.path().join("missing")];
        let found = installed_themes(&[&folders[..], &folders[..1]].concat());
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(found, [pair("a", "a theme"), pair("b", "B")]);
    }
}
