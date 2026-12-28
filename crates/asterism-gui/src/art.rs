//! Showing covers and banners, and the dialog for choosing them.

use crate::pixelate;
use crate::window::Window;
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};
use asterism_core::art::{self, Kind, Picture};
use asterism_core::library::Library;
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
}

/// The file, and the size of the frame if it was turned into pixel art for it.
type Key = (PathBuf, Option<(i32, i32)>);

impl Cache {
    /// Whether to turn covers into pixel art; true if that is a change.
    pub fn set_pixel_covers(&self, on: bool) -> bool {
        self.0.pixel_covers.replace(on) != on
    }

    /// Show a cover in a frame, as pixel art if the user wants that.
    pub fn show_cover(&self, frame: &gtk::Overlay, path: &Path) {
        let size = frame.child().map(|space| space.size_request());
        self.load(frame, path, size.filter(|_| self.0.pixel_covers.get()));
    }

    /// Show an image file in a frame as it is.
    pub fn show(&self, frame: &gtk::Overlay, path: &Path) {
        self.load(frame, path, None);
    }

    /// Load in the background, unless that already happened.
    fn load(&self, frame: &gtk::Overlay, path: &Path, pixelated: Option<(i32, i32)>) {
        // The date tells whether a file was replaced since.
        let Ok(date) = path.metadata().and_then(|m| m.modified()) else {
            return;
        };
        let key = (path.to_path_buf(), pixelated);
        if let Some((loaded, image)) = self.0.loaded.borrow().get(&key)
            && *loaded == date
        {
            return fill(frame, image);
        }
        let (cache, frame) = (self.0.clone(), frame.downgrade());
        glib::spawn_future_local(async move {
            let file = key.0.clone();
            let texture = gio::spawn_blocking(move || {
                let texture = gdk::Texture::from_filename(file)?;
                Ok::<_, glib::Error>(match pixelated {
                    Some(size) => pixelate::shrink(&texture, size),
                    None => texture,
                })
            });
            let Ok(Ok(texture)) = texture.await else {
                return;
            };
            let image = match pixelated {
                Some(_) => pixelate::enlarge(&texture),
                None => Some(texture.upcast()),
            };
            if let Some(image) = image {
                if let Some(frame) = frame.upgrade() {
                    fill(&frame, &image);
                }
                cache.loaded.borrow_mut().insert(key, (date, image));
            }
        });
    }
}

/// An empty frame with stepped corners. GTK would make a picture as large as
/// its image, but an overlay is only as large as its main child.
pub fn frame(width: i32, height: i32) -> gtk::Overlay {
    let space = gtk::Box::builder()
        .width_request(width)
        .height_request(height)
        .build();
    let frame = gtk::Overlay::builder()
        .child(&space)
        .overflow(gtk::Overflow::Hidden)
        .css_classes(["card"])
        .build();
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

struct Chooser {
    owner: Weak<Window>,
    id: String,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    search: gtk::SearchEntry,
    kind: Cell<Kind>,
    results: gtk::FlowBox,
    pictures: RefCell<Vec<Picture>>,
    stack: gtk::Stack,
    status: adw::StatusPage,
    reset: gtk::Button,
    /// Counts searches, so that late answers to an older one are ignored.
    round: Cell<u32>,
}

pub fn choose_for(owner: &Rc<Window>, id: String) {
    let id = id.as_str();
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

    let cover = gtk::ToggleButton::builder()
        .label("Cover")
        .active(true)
        .build();
    let banner = gtk::ToggleButton::builder()
        .label("Banner")
        .group(&cover)
        .build();
    let kinds = gtk::Box::builder()
        .css_classes(["linked", "asterism-choice"])
        .build();
    let icon = gtk::ToggleButton::builder()
        .label("Icon")
        .group(&cover)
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
        .content_width(640)
        .content_height(600)
        .child(&toasts)
        .build();

    let this = Rc::new(Chooser {
        owner: Rc::downgrade(owner),
        id: id.to_string(),
        dialog,
        toasts,
        search,
        kind: Cell::new(Kind::Cover),
        results,
        pictures: RefCell::default(),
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
                return;
            }
            for problem in &found.problems {
                this.toast(problem);
            }
            this.show(found.pictures, round);
        });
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
            self.results.append(&tile);
            frames.push((frame, picture.preview.clone()));
        }
        self.pictures.replace(pictures);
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

fn label(text: &str, width: i32) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .width_request(width)
        .max_width_chars(1)
        .build()
}
