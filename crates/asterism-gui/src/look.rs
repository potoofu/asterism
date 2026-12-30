//! How Asterism looks: stepped corners, pixel headings and icons, and the
//! background. Colors always come from the GTK theme.

use crate::{scale, sky};
use adw::prelude::*;
use adw::{gdk, glib, gtk};
use asterism_core::config::Global;
use asterism_core::host::Host;
use asterism_core::view::Background;
use std::cell::Cell;
use std::ffi::{CString, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const PIXEL_ICONS: &str = "/io/github/potoofu/Asterism/pixel/icons";
const FONT: &[u8] = include_bytes!("../data/fonts/Jersey20-Regular.ttf");

/// The size of one step in a corner. Icons are drawn with the same step.
const STEP: u32 = 2;

/// What gets lighter below the mouse, see style.css.
const LIGHT: &str = "alpha(@window_fg_color, 0.07)";

thread_local! {
    /// Whether banners show the sleepy scorpion. See `TWINKLING` in sky.rs.
    static SLEEPY: Cell<bool> = const { Cell::new(false) };
}

pub struct Look {
    css: gtk::CssProvider,
    /// The sizes of the theme at another scale; empty at 100 %.
    sizes: gtk::CssProvider,
    /// Of `sizes`, in percent.
    scale: Cell<u32>,
    display: gdk::Display,
    /// Where GTK finds icons by itself: its own and our line icons.
    icons: Vec<glib::GString>,
}

impl Look {
    pub fn new(host: &Host, settings: &Global) -> Self {
        let display = gdk::Display::default().expect("GTK has started");
        let css = gtk::CssProvider::new();
        let priority = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION;
        gtk::style_context_add_provider_for_display(&display, &css, priority);
        // Above the theme, but below our own rules.
        let sizes = gtk::CssProvider::new();
        let priority = gtk::STYLE_PROVIDER_PRIORITY_SETTINGS;
        gtk::style_context_add_provider_for_display(&display, &sizes, priority);
        // The user's own rules win over all of ours.
        let own = host.config_dir.join("style.css");
        if own.exists() {
            let css = gtk::CssProvider::new();
            css.load_from_path(&own);
            let priority = gtk::STYLE_PROVIDER_PRIORITY_USER;
            gtk::style_context_add_provider_for_display(&display, &css, priority);
        }
        let icons = gtk::IconTheme::for_display(&display).resource_path();
        let look = Self {
            css,
            sizes,
            scale: Cell::new(100),
            display,
            icons,
        };
        look.apply(settings);
        look
    }

    /// Can be called again at any time; open pages change right away.
    pub fn apply(&self, settings: &Global) {
        let percent = settings.scale();
        let factor = f64::from(percent) / 100.0;
        // The style sheet of the theme is large, so only when needed.
        if self.scale.replace(percent) != percent {
            let gtk_settings = gtk::Settings::for_display(&self.display);
            let sizes = scale::set(&gtk_settings, factor);
            self.sizes.load_from_data(&sizes);
        }
        let mut css = corners();
        css += &scale::scale_pixels(include_str!("../data/style.css"), factor);
        if settings.basic_hover {
            // The tile around a cover gets lighter, and the corners with it.
            css += &stepped("flowboxchild:hover", STEP, &["@window_bg_color"]);
            let behind = &[LIGHT, "@window_bg_color"];
            css += &stepped("flowboxchild:hover .asterism-corners", STEP + 1, behind);
        } else {
            css += include_str!("../data/hover.css");
            css += &risen_arrows(factor);
        }
        if !settings.system_font {
            css += &scale::scale_pixels(include_str!("../data/pixel-font.css"), factor);
        }
        match settings.background {
            Background::NightSky => {
                css += include_str!("../data/night-sky.css");
                // Every page has all of them; this shows the chosen one.
                let class = sky::class(settings.constellation);
                css += &format!(".{class} {{ opacity: 1; }}\n");
            }
            Background::Plain => {}
        }
        self.css.load_from_data(&css);
        let night = settings.background == Background::NightSky;
        SLEEPY.set(settings.sleepy_scorpion);
        sky::set_twinkling(night && settings.twinkling_stars);

        let theme = gtk::IconTheme::for_display(&self.display);
        let gtk_settings = gtk::Settings::for_display(&self.display);
        let mut icons: Vec<&str> = self.icons.iter().map(|path| path.as_str()).collect();
        if settings.system_icons {
            // For icons that neither the theme nor GTK has. GTK would prefer them
            // to its own if this were the folder above.
            let last = format!("{PIXEL_ICONS}/scalable/actions");
            icons.push(&last);
            theme.set_resource_path(&icons);
            gtk_settings.reset_property("gtk-icon-theme-name");
        } else {
            icons.insert(0, PIXEL_ICONS);
            theme.set_resource_path(&icons);
            // The icon theme comes before our own icons. "hicolor" is the empty
            // theme that all others build on, so nothing gets in the way.
            gtk_settings.set_gtk_icon_theme_name(Some("hicolor"));
        }
    }
}

/// The arrows of a number field are the only buttons with a margin of their own,
/// which the one in hover.css would replace. So they need the sum of both.
fn risen_arrows(factor: f64) -> String {
    // From the theme, which is scaled.
    let (y, x) = ((10.0 * factor).round(), (2.0 * factor).round());
    format!(
        "row.spin spinbutton > button:hover {{ margin: {y}px {side}px {}px; }}
         row.spin spinbutton > button:active {{ margin: {}px {side}px {}px; }}\n",
        y - 5.0,
        y - 3.0,
        y - 2.0,
        side = x - 2.0,
    )
}

/// Stepped corners for everything that has a background.
fn corners() -> String {
    let window = &["@window_bg_color"][..];
    // The color of a card can be see-through, so it needs the window's below.
    let card = &["@card_bg_color", "@window_bg_color"][..];
    let popover = &["@popover_bg_color"][..];
    let table_row = &[LIGHT, "@window_bg_color"][..];
    let card_row = &[LIGHT, "@card_bg_color", "@window_bg_color"][..];
    let dialog = &["@dialog_bg_color"][..];
    [
        stepped(
            "button, entry, .asterism-side, .asterism-chip, list.boxed-list",
            STEP,
            window,
        ),
        stepped(
            "dialog button, dialog entry, dialog list.boxed-list",
            STEP,
            dialog,
        ),
        stepped(".asterism-corners", STEP + 1, window),
        stepped(
            "list.boxed-list button, list.boxed-list switch, list.boxed-list switch > slider",
            STEP,
            card,
        ),
        stepped(
            "popover button, popover entry, popover modelbutton",
            STEP,
            popover,
        ),
        stepped(
            "columnview row:hover .asterism-corners",
            STEP + 1,
            table_row,
        ),
        stepped("columnview row:hover button", STEP, table_row),
        stepped("popover .asterism-corners", STEP + 1, popover),
        stepped(
            "list.boxed-list > row.activatable:hover button, \
             list.boxed-list > row.activatable:hover switch, \
             list.boxed-list > row.activatable:hover switch > slider",
            STEP,
            card_row,
        ),
    ]
    .concat()
}

/// GTK only knows round corners. This covers each corner with small rectangles
/// in the colors behind the widget, which works whatever its own color is:
///
/// ```text
/// ##XX    # covered
/// #XXX    X the widget
/// ```
fn stepped(selector: &str, step: u32, behind: &[&str]) -> String {
    let (mut images, mut sizes, mut places) = (vec![], vec![], vec![]);
    for color in behind {
        for side in ["left", "right"] {
            for edge in ["top", "bottom"] {
                for (width, height) in [(2 * step, step), (step, 2 * step)] {
                    images.push(format!("linear-gradient({color}, {color})"));
                    sizes.push(format!("{width}px {height}px"));
                    places.push(format!("{side} {edge}"));
                }
            }
        }
    }
    format!(
        "{selector} {{
            border-radius: 0;
            background-image: {};
            background-size: {};
            background-position: {};
            background-repeat: no-repeat;
            background-origin: padding-box;
            background-clip: padding-box;
        }}\n",
        images.join(", "),
        sizes.join(", "),
        places.join(", "),
    )
}

// A function of a C library, like `DllImport` in C#. GTK finds fonts with
// fontconfig, but only offers this itself in very new versions.
#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcConfigAppFontAddFile(config: *mut c_void, file: *const u8) -> c_int;
}

/// Make the pixel font available to this program only, without installing it.
/// Must happen before GTK starts, which reads the list of fonts once.
pub fn load_font() {
    let folder = glib::user_cache_dir().join("asterism");
    let file = folder.join("Jersey20-Regular.ttf");
    if let Err(e) = write_font(&folder, &file) {
        return eprintln!("warning: can't store the pixel font: {e}");
    }
    let Ok(path) = CString::new(file.as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY: null means the current configuration, and `path` is a valid C
    // string that lives until the call is over.
    let added = unsafe { FcConfigAppFontAddFile(std::ptr::null_mut(), path.as_ptr().cast()) };
    if added == 0 {
        eprintln!("warning: can't load the pixel font");
    }
}

/// Fontconfig can only read files, not the copy inside of the program.
fn write_font(folder: &Path, file: &Path) -> std::io::Result<()> {
    if std::fs::read(file).is_ok_and(|old| old == FONT) {
        return Ok(());
    }
    std::fs::create_dir_all(folder)?;
    std::fs::write(file, FONT)
}

/// The scorpion and the name, for the empty library and the "About" tab.
pub fn banner() -> adw::Clamp {
    let picture = gtk::Picture::new();
    picture.set_alternative_text(Some("Asterism"));
    let clamp = adw::Clamp::builder().child(&picture).build();
    // Each time it appears, as the setting may have changed since.
    clamp.connect_map(move |clamp| {
        // The size in pixels of the drawing, and how large to show each of them.
        let (file, width, height, pixel) = if SLEEPY.get() {
            // Made from artwork/night-light-banner.svg with rsvg-convert. GTK would
            // leave gaps between the shapes of an SVG that has a background.
            ("sleepy-banner.png", 180, 48, 3)
        } else {
            ("banner.svg", 95, 18, 4)
        };
        picture.set_resource(Some(&format!("/io/github/potoofu/Asterism/{file}")));
        // Pictures can shrink to nothing, and do so in the preferences.
        picture.set_height_request(height * pixel);
        clamp.set_maximum_size(width * pixel);
        clamp.set_tightening_threshold(width * pixel);
    });
    clamp
}

#[cfg(test)]
mod tests {
    use super::*;
    use adw::gio;

    /// Icon themes may lack any of them, so each needs one of our own.
    #[test]
    fn every_icon_has_a_pixel_version() {
        gio::resources_register_include!("asterism.gresource").unwrap();
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = 0;
        for file in std::fs::read_dir(folder).unwrap() {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            let names = text.split('"').filter(|part| {
                let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
                part.strip_suffix("-symbolic")
                    .is_some_and(|name| !name.is_empty() && name.chars().all(plain))
            });
            for name in names {
                let path = format!("{PIXEL_ICONS}/scalable/actions/{name}.svg");
                let icon = gio::resources_lookup_data(&path, gio::ResourceLookupFlags::NONE);
                assert!(icon.is_ok(), "no pixel icon for {name}");
                found += 1;
            }
        }
        assert!(found > 50, "{found}");
    }
}
