//! Showing covers and banners, and the dialog for choosing them.

use crate::pixelate;
use crate::scale::scaled;
use crate::window::Window;
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};
use asterism_core::art::{self, Kind, Picture};
use asterism_core::library::Library;
use gtk::gdk_pixbuf::{Colorspace, InterpType, Pixbuf};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::SystemTime;

/// Decoded images, so that rebuilding the library doesn't load them again.
#[derive(Clone, Default)]
pub struct Cache(Rc<Images>);

#[derive(Default)]
struct Images {
    loaded: RefCell<HashMap<Key, (SystemTime, gdk::Paintable)>>,
    pixel_covers: Cell<bool>,
    /// How many pixels of the screen one pixel in a size stands for.
    screen_scale: Cell<i32>,
    /// How often `loaded` was cleared. Tells whether an image that was still
    /// loading then is outdated.
    cleared: Cell<u64>,
}

/// What to make of an image file. Only kept in memory, never saved.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Form {
    Original,
    /// Just large enough to fill a frame with this many pixels. The original
    /// takes several times the memory, which adds up with hundreds of games.
    Shrunk(i32, i32),
    /// Pixel art for a frame of this size.
    Pixels(i32, i32),
}

type Key = (PathBuf, Form);

impl Cache {
    /// Whether to turn covers into pixel art; true if that is a change.
    pub fn set_pixel_covers(&self, on: bool) -> bool {
        self.0.pixel_covers.replace(on) != on
    }

    /// Tell on what kind of screen the window is; true if that is a change.
    pub fn set_screen_scale(&self, scale: i32) -> bool {
        self.0.screen_scale.replace(scale) != scale
    }

    /// Forget everything, such as covers in a size that isn't used anymore.
    pub fn clear(&self) {
        self.0.loaded.take();
        self.0.cleared.set(self.0.cleared.get() + 1);
    }

    /// Show a cover in a frame, as pixel art if the user wants that.
    pub fn show_cover(&self, frame: &gtk::Overlay, path: &Path) {
        let size = frame.child().map(|space| space.size_request());
        let scale = self.0.screen_scale.get().max(1);
        let form = match size {
            Some((width, height)) if self.0.pixel_covers.get() => Form::Pixels(width, height),
            Some((width, height)) => Form::Shrunk(width * scale, height * scale),
            None => Form::Original,
        };
        self.load(frame, path, form);
    }

    /// Show an image file in a frame as it is.
    pub fn show(&self, frame: &gtk::Overlay, path: &Path) {
        self.load(frame, path, Form::Original);
    }

    /// Load in the background, unless that already happened.
    fn load(&self, frame: &gtk::Overlay, path: &Path, form: Form) {
        // The date tells whether a file was replaced since.
        let Ok(date) = path.metadata().and_then(|m| m.modified()) else {
            return;
        };
        let key = (path.to_path_buf(), form);
        if let Some((loaded, image)) = self.0.loaded.borrow().get(&key)
            && *loaded == date
        {
            return fill(frame, image);
        }
        let (cache, frame) = (self.0.clone(), frame.downgrade());
        let cleared = cache.cleared.get();
        glib::spawn_future_local(async move {
            let file = key.0.clone();
            let texture = gio::spawn_blocking(move || {
                let texture = gdk::Texture::from_filename(file)?;
                Ok::<_, glib::Error>(match form {
                    Form::Original => texture,
                    // If that fails, it only takes more memory.
                    Form::Shrunk(width, height) => {
                        shrink(&texture, (width, height)).unwrap_or(texture)
                    }
                    Form::Pixels(width, height) => pixelate::shrink(&texture, (width, height)),
                })
            });
            let Ok(Ok(texture)) = texture.await else {
                return;
            };
            let image = match form {
                Form::Pixels(..) => pixelate::enlarge(&texture),
                _ => Some(texture.upcast()),
            };
            if let Some(image) = image {
                if let Some(frame) = frame.upgrade() {
                    fill(&frame, &image);
                }
                if cache.cleared.get() == cleared {
                    cache.loaded.borrow_mut().insert(key, (date, image));
                }
            }
        });
    }
}

/// A smaller copy that still fills a frame of this size. `None` if it is small
/// enough already.
fn shrink(texture: &gdk::Texture, frame: (i32, i32)) -> Option<gdk::Texture> {
    let (width, height) = shrunk_size((texture.width(), texture.height()), frame)?;
    // Most covers have no see-through parts, and take less memory without.
    let (format, has_alpha) = match texture.format() {
        gdk::MemoryFormat::R8g8b8 => (gdk::MemoryFormat::R8g8b8, false),
        _ => (gdk::MemoryFormat::R8g8b8a8, true),
    };
    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(format);
    let (bytes, stride) = downloader.download_bytes();
    let image = Pixbuf::from_bytes(
        &bytes,
        Colorspace::Rgb,
        has_alpha,
        8,
        texture.width(),
        texture.height(),
        stride as i32,
    );
    // When shrinking, this takes the average of all pixels in a place.
    let small = image.scale_simple(width, height, InterpType::Bilinear)?;
    let (bytes, stride) = (small.read_pixel_bytes(), small.rowstride() as usize);
    Some(gdk::MemoryTexture::new(width, height, format, &bytes, stride).upcast())
}

/// The smallest size with the same shape that fills the frame, unless the image
/// isn't larger than that.
fn shrunk_size((width, height): (i32, i32), frame: (i32, i32)) -> Option<(i32, i32)> {
    let part = |frame: i32, image: i32| f64::from(frame) / f64::from(image);
    let scale = part(frame.0, width).max(part(frame.1, height));
    let size = |image: i32| (f64::from(image) * scale).round() as i32;
    (scale > 0.0 && scale < 1.0).then(|| (size(width).max(1), size(height).max(1)))
}

/// Nothing but the place for a picture. GTK would make a picture as large as
/// its image, but an overlay is only as large as its main child. The size is
/// the one at 100 %.
pub fn bare_frame(width: i32, height: i32) -> gtk::Overlay {
    let space = gtk::Box::builder()
        .width_request(scaled(width))
        .height_request(scaled(height))
        .build();
    gtk::Overlay::builder().child(&space).build()
}

/// An empty frame with stepped corners.
pub fn frame(width: i32, height: i32) -> gtk::Overlay {
    let frame = bare_frame(width, height);
    frame.set_overflow(gtk::Overflow::Hidden);
    frame.set_css_classes(&["card"]);
    // The steps have to be drawn on top of the picture.
    let corners = gtk::Box::builder()
        .can_target(false)
        .css_classes(["asterism-corners"])
        .build();
    frame.add_overlay(&corners);
    frame
}

fn fill(frame: &gtk::Overlay, image: &impl IsA<gdk::Paintable>) {
    let picture = gtk::Picture::builder()
        .paintable(image)
        .content_fit(gtk::ContentFit::Cover)
        .can_target(false)
        .build();
    frame.add_overlay(&picture);
    // Below anything else that was put on the frame, like a Play button.
    picture.insert_after(frame, frame.child().as_ref());
}

/// Look for artwork for newly added games, if the user turned that on.
pub fn find_for_new(owner: &Rc<Window>, ids: Vec<String>) {
    let host = owner.host().clone();
    if !Library::new(&host).global().is_ok_and(|g| g.find_artwork) {
        return;
    }
    let owner = Rc::downgrade(owner);
    glib::spawn_future_local(async move {
        for id in ids {
            let host = host.clone();
            let found = gio::spawn_blocking(move || {
                let game = Library::new(&host).get(&id)?;
                art::choose_automatically(&host, &game)
            });
            // Not worth a message: the game itself was added fine.
            if let Ok(Ok(true)) = found.await
                && let Some(owner) = owner.upgrade()
            {
                owner.reload_all();
            }
        }
    });
}

const ALL_SITES: &str = "All sources";

struct Chooser {
    owner: Weak<Window>,
    id: String,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    search: gtk::SearchEntry,
    kind: Cell<Kind>,
    results: gtk::FlowBox,
    pictures: RefCell<Vec<Picture>>,
    /// Shows only the pictures of one site. The first entry is for all.
    sites: gtk::DropDown,
    /// The site that was chosen last. The next results may have none from it.
    site: Cell<Option<&'static str>>,
    /// Set while `sites` gets new entries, which isn't the user's choice.
    updating: Cell<bool>,
    stack: gtk::Stack,
    status: adw::StatusPage,
    reset: gtk::Button,
    /// Counts searches, so that late answers to an older one are ignored.
    round: Cell<u32>,
}

pub fn choose_for(owner: &Rc<Window>, id: String) {
    choose_kind(owner, &id, Kind::Cover);
}

/// Start with this kind of picture.
pub fn choose_kind(owner: &Rc<Window>, id: &str, kind: Kind) {
    let game = match Library::new(owner.host()).get(id) {
        Ok(game) => game,
        Err(e) => return owner.show_error("Can't Read the Game", &format!("{e:#}")),
    };
    let search = gtk::SearchEntry::builder()
        .text(&game.name)
        .hexpand(true)
        .build();
    let find = gtk::Button::builder()
        .label("Search")
        .css_classes(["suggested-action"])
        .build();
    let search_line = gtk::Box::builder().spacing(6).build();
    search_line.append(&search);
    search_line.append(&find);
    let sites = gtk::DropDown::builder()
        .tooltip_text("Show only one source")
        // Enough for every entry. It would change with the chosen one otherwise.
        .width_request(150)
        .sensitive(false)
        .model(&gtk::StringList::new(&[ALL_SITES]))
        .build();
    search_line.append(&sites);

    let cover = gtk::ToggleButton::builder()
        .label("Cover")
        .active(kind == Kind::Cover)
        .build();
    let banner = gtk::ToggleButton::builder()
        .label("Banner")
        .group(&cover)
        .active(kind == Kind::Banner)
        .build();
    let kinds = gtk::Box::builder()
        .css_classes(["linked", "asterism-choice"])
        .build();
    let icon = gtk::ToggleButton::builder()
        .label("Icon")
        .group(&cover)
        .active(kind == Kind::Icon)
        .build();
    let choices = [
        (cover, Kind::Cover),
        (banner, Kind::Banner),
        (icon, Kind::Icon),
    ];
    for (button, _) in &choices {
        kinds.append(button);
    }

    let results = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .homogeneous(true)
        .valign(gtk::Align::Start)
        .max_children_per_line(4)
        .column_spacing(6)
        .row_spacing(6)
        .build();
    let status = adw::StatusPage::builder().css_classes(["compact"]).build();
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&results)
        .build();
    let spinner = gtk::Spinner::builder()
        .spinning(true)
        .width_request(32)
        .halign(gtk::Align::Center)
        .build();
    let stack = gtk::Stack::builder().vexpand(true).build();
    stack.add_named(&status, Some("status"));
    stack.add_named(&spinner, Some("busy"));
    stack.add_named(&scroller, Some("results"));

    let file = gtk::Button::builder().label("Choose File").build();
    let reset = gtk::Button::builder().label("Remove").build();
    let bottom = gtk::Box::builder().spacing(6).build();
    bottom.append(&file);
    bottom.append(&reset);
    let options = gtk::Button::builder()
        .label("Options")
        .tooltip_text("SteamGridDB, and artwork for new games")
        .hexpand(true)
        .halign(gtk::Align::End)
        .css_classes(["flat"])
        .build();
    bottom.append(&options);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(6)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&search_line);
    content.append(&stack);
    content.append(&bottom);

    let header = adw::HeaderBar::builder().title_widget(&kinds).build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&content));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&view));
    let dialog = adw::Dialog::builder()
        .title("Artwork")
        .content_width(scaled(640))
        .content_height(scaled(600))
        .child(&toasts)
        .build();

    let this = Rc::new(Chooser {
        owner: Rc::downgrade(owner),
        id: id.to_string(),
        dialog,
        toasts,
        search,
        kind: Cell::new(kind),
        results,
        pictures: RefCell::default(),
        sites,
        site: Cell::new(None),
        updating: Cell::new(false),
        stack,
        status,
        reset,
        round: Cell::new(0),
    });
    this.start_over();

    // Callbacks get weak references; the dialog keeps `this` alive below.
    let weak = Rc::downgrade(&this);
    let start = move || {
        if let Some(this) = weak.upgrade() {
            this.find();
        }
    };
    find.connect_clicked({
        let start = start.clone();
        move |_| start()
    });
    this.search.connect_activate(move |_| start());
    for (button, kind) in choices {
        let weak = Rc::downgrade(&this);
        button.connect_toggled(move |button| {
            // The one that was active before is toggled, too.
            if let Some(this) = weak.upgrade().filter(|_| button.is_active()) {
                this.kind.set(kind);
                // Switching continues a search, but never starts the first one.
                let searched = this.round.get() > 0;
                this.start_over();
                if searched {
                    this.find();
                }
            }
        });
    }
    let weak = Rc::downgrade(&this);
    this.results.connect_child_activated(move |_, child| {
        if let Some(this) = weak.upgrade() {
            let picture = this.pictures.borrow().get(child.index() as usize).cloned();
            if let Some(picture) = picture {
                this.use_picture(picture);
            }
        }
    });
    let weak = Rc::downgrade(&this);
    this.results.set_filter_func(move |child| {
        let Some(this) = weak.upgrade() else {
            return true;
        };
        let shown = this.selected_site();
        let pictures = this.pictures.borrow();
        let picture = pictures.get(child.index() as usize);
        shown.is_none() || picture.map(|p| p.site.name()) == shown
    });
    let weak = Rc::downgrade(&this);
    this.sites.connect_selected_notify(move |_| {
        if let Some(this) = weak.upgrade().filter(|t| !t.updating.get()) {
            this.site.set(this.selected_site());
            this.results.invalidate_filter();
        }
    });
    let weak = Rc::downgrade(&this);
    file.connect_clicked(move |_| {
        if let Some(this) = weak.upgrade() {
            this.pick_file();
        }
    });
    let weak = Rc::downgrade(&this);
    this.reset.connect_clicked(move |_| {
        if let (Some(this), Some(owner)) = (weak.upgrade(), owner_of(&weak)) {
            let result = art::reset(owner.host(), &this.id, this.kind.get());
            this.done(result, "Removed");
        }
    });
    let weak = Rc::downgrade(&this);
    options.connect_clicked(move |_| {
        // The preferences are a page of the window, behind this dialog.
        if let (Some(this), Some(owner)) = (weak.upgrade(), owner_of(&weak)) {
            this.dialog.close();
            crate::preferences::show(&owner, "Artwork".into());
        }
    });
    let keep = RefCell::new(Some(this.clone()));
    this.dialog.connect_closed(move |_| {
        keep.take();
    });
    this.dialog.present(Some(owner.gtk_window()));
}

fn owner_of(chooser: &Weak<Chooser>) -> Option<Rc<Window>> {
    chooser.upgrade()?.owner.upgrade()
}

impl Chooser {
    fn start_over(&self) {
        self.status.set_icon_name(Some("system-search-symbolic"));
        self.status.set_title("Search by Name");
        let text = match self.kind.get() {
            Kind::Icon => {
                "Shortcuts show the icon. Without one, they use that of the game's program, or \
                 the cover.\n\nOnly the name is sent, to GOG, Steam and, with a key, to \
                 SteamGridDB."
            }
            _ => "Only the name is sent, to Steam and, with a key, to SteamGridDB.",
        };
        self.status.set_description(Some(text));
        self.stack.set_visible_child_name("status");
        self.update_reset();
    }

    fn update_reset(&self) {
        if let Some(owner) = self.owner.upgrade() {
            let chosen = art::is_chosen(owner.host(), &self.id, self.kind.get());
            self.reset.set_sensitive(chosen);
        }
    }

    fn find(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let name = self.search.text().to_string();
        if name.trim().is_empty() {
            return;
        }
        let (round, kind) = (self.round.get() + 1, self.kind.get());
        self.round.set(round);
        self.stack.set_visible_child_name("busy");
        let host = owner.host().clone();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(move || art::search(&host, &name, kind)).await;
            if this.round.get() != round {
                return;
            }
            let found = found.unwrap_or_default();
            if found.pictures.is_empty() {
                this.status.set_title("Nothing Found");
                let text = match found.problems.is_empty() {
                    true => "Try a different spelling, or choose a file.".to_string(),
                    false => found.problems.join("\n"),
                };
                let text = glib::markup_escape_text(&text);
                this.status.set_description(Some(&text));
                this.stack.set_visible_child_name("status");
                this.sites.set_sensitive(false);
                return;
            }
            for problem in &found.problems {
                this.toast(problem);
            }
            this.show(found.pictures, round);
        });
    }

    /// The site that is selected above the results, or none for all of them.
    fn selected_site(&self) -> Option<&'static str> {
        let index = (self.sites.selected() as usize).checked_sub(1)?;
        sites(&self.pictures.borrow()).get(index).copied()
    }

    /// Offer the sites that these results are from.
    fn update_sites(&self) {
        let names = sites(&self.pictures.borrow());
        let mut entries = vec![ALL_SITES];
        entries.extend(&names);
        let wanted = names.iter().position(|name| Some(*name) == self.site.get());
        self.updating.set(true);
        self.sites.set_model(Some(&gtk::StringList::new(&entries)));
        self.sites.set_selected(wanted.map_or(0, |i| i as u32 + 1));
        self.updating.set(false);
        self.sites.set_sensitive(names.len() > 1);
        self.results.invalidate_filter();
    }

    fn show(self: &Rc<Self>, pictures: Vec<Picture>, round: u32) {
        while let Some(tile) = self.results.child_at_index(0) {
            self.results.remove(&tile);
        }
        let (width, height, columns) = match self.kind.get() {
            Kind::Cover => (130, 195, 4),
            Kind::Banner => (280, 90, 2),
            Kind::Icon => (96, 96, 5),
        };
        self.results.set_max_children_per_line(columns);
        self.results.set_min_children_per_line(columns);
        let mut frames = Vec::new();
        for picture in &pictures {
            let frame = frame(width, height);
            let title = label(&picture.title, width);
            let site = label(picture.site.name(), width);
            site.set_css_classes(&["caption", "dim-label"]);
            let tile = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(3)
                .halign(gtk::Align::Center)
                .tooltip_text(&picture.title)
                .build();
            tile.append(&frame);
            tile.append(&title);
            tile.append(&site);
            if let Some(votes) = picture.votes {
                let text = match votes {
                    1 => "1 vote".into(),
                    n => format!("{n} votes"),
                };
                let votes = label(&text, width);
                votes.set_css_classes(&["caption", "dim-label"]);
                tile.append(&votes);
            }
            self.results.append(&tile);
            frames.push((frame, picture.preview.clone()));
        }
        self.pictures.replace(pictures);
        self.update_sites();
        self.stack.set_visible_child_name("results");

        for (frame, url) in frames {
            let this = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let texture = gio::spawn_blocking(move || {
                    let image = glib::Bytes::from_owned(art::download(&url)?);
                    anyhow::Ok(gdk::Texture::from_bytes(&image)?)
                });
                if let Ok(Ok(texture)) = texture.await
                    && this.upgrade().is_some_and(|t| t.round.get() == round)
                {
                    fill(&frame, &texture);
                }
            });
        }
    }

    fn use_picture(self: &Rc<Self>, picture: Picture) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        self.results.set_sensitive(false);
        let (host, id, kind) = (owner.host().clone(), self.id.clone(), self.kind.get());
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let game = Library::new(&host).get(&id)?;
                art::choose(&host, &game, kind, &picture)
            });
            let result = result
                .await
                .unwrap_or_else(|_| anyhow::bail!("Asterism hit a bug"));
            this.results.set_sensitive(true);
            this.done(result, "Artwork saved");
        });
    }

    fn pick_file(self: &Rc<Self>) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let images = gtk::FileFilter::new();
            images.set_name(Some("Images"));
            for kind in ["image/png", "image/jpeg", "image/webp"] {
                images.add_mime_type(kind);
            }
            let picker = gtk::FileDialog::builder()
                .title("Choose an Image")
                .default_filter(&images)
                .build();
            let Some(owner) = this.owner.upgrade() else {
                return;
            };
            if let Ok(file) = picker.open_future(Some(owner.gtk_window())).await
                && let Some(path) = file.path()
            {
                let result = art::use_file(owner.host(), &this.id, this.kind.get(), &path);
                this.done(result, "Artwork saved");
            }
        });
    }

    fn done(&self, result: anyhow::Result<()>, success: &str) {
        match result {
            Ok(()) => self.toast(success),
            Err(e) => self.toast(&format!("{e:#}")),
        }
        self.update_reset();
        if let Some(owner) = self.owner.upgrade() {
            owner.reload_all();
        }
    }

    fn toast(&self, text: &str) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        self.toasts.add_toast(toast);
    }
}

/// The sites of these pictures, each once and in the same order.
fn sites(pictures: &[Picture]) -> Vec<&'static str> {
    let mut names = Vec::new();
    for picture in pictures {
        let name = picture.site.name();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn label(text: &str, width: i32) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .width_request(scaled(width))
        .max_width_chars(1)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use asterism_core::art::Site;

    #[test]
    fn shrunk_covers_still_fill_the_frame() {
        let frame = (160, 240);
        assert_eq!(shrunk_size((600, 900), frame), Some((160, 240)));
        // Another shape is cut off by the frame, so one side is longer.
        assert_eq!(shrunk_size((1920, 620), frame), Some((743, 240)));
        assert_eq!(shrunk_size((400, 4000), frame), Some((160, 1600)));
        // Nothing gets larger.
        assert_eq!(shrunk_size((160, 240), frame), None);
        assert_eq!(shrunk_size((100, 2000), frame), None);
        // A frame that is as wide as it can be.
        assert_eq!(shrunk_size((600, 900), (-1, -1)), None);
    }

    #[test]
    fn lists_each_site_once() {
        let picture = |site| Picture {
            title: "G".into(),
            site,
            preview: String::new(),
            url: String::new(),
            votes: None,
        };
        let all = [
            Site::SteamGridDb(1),
            Site::SteamGridDb(2),
            Site::Steam(1),
            Site::SteamGridDb(1),
        ];
        assert_eq!(sites(&all.map(picture)), ["SteamGridDB", "Steam"]);
        assert!(sites(&[]).is_empty());
    }

    #[test]
    #[ignore = "needs a display"]
    fn covers_of_an_old_size_are_not_kept() {
        gtk::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("cover");
        let bytes = glib::Bytes::from_owned(vec![9; 600 * 900 * 3]);
        let format = gdk::MemoryFormat::R8g8b8;
        let cover = gdk::MemoryTexture::new(600, 900, format, &bytes, 600 * 3);
        cover.save_to_png(&file).unwrap();
        let cache = Cache::default();
        // Wait until the frame has its picture, and return how wide that is.
        let wait = |frame: &gtk::Overlay| {
            let start = std::time::Instant::now();
            loop {
                glib::MainContext::default().iteration(false);
                let picture = frame.child().and_then(|space| space.next_sibling());
                if let Some(picture) = picture.and_downcast::<gtk::Picture>() {
                    break picture.paintable().unwrap().intrinsic_width();
                }
                assert!(start.elapsed().as_secs() < 10, "no picture");
            }
        };
        let show = || {
            let frame = bare_frame(160, 240);
            cache.show_cover(&frame, &file);
            frame
        };
        assert_eq!(wait(&show()), 160);
        assert_eq!(cache.0.loaded.borrow().len(), 1);

        // The size changes while it loads. The frame may be on a page that stays.
        cache.clear();
        let old = show();
        cache.set_screen_scale(2);
        cache.clear();
        assert_eq!(wait(&old), 160);
        assert!(cache.0.loaded.borrow().is_empty());
        assert_eq!(wait(&show()), 320);
        assert_eq!(cache.0.loaded.borrow().len(), 1);
    }
}
