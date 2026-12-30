//! The button in the header that shows what is being downloaded, installed or moved. All of that
//! happens on other threads, so the rest of the window stays usable meanwhile.

use crate::card::keep_inside;
use crate::sky::Canvas;
use crate::store;
use crate::window::Window;
use adw::gtk::graphene;
use adw::prelude::*;
use adw::{gdk, glib, gtk};
use asterism_core::addons::Progress;
use asterism_core::gather::disk_usage;
use asterism_core::host::Host;
use asterism_core::source::Origin;
use asterism_core::unfinished::{self, Order, Rest};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

const INTERVAL: Duration = Duration::from_millis(500);

/// One part of a download, such as a DLC.
pub struct Part {
    pub name: String,
    /// Roughly, in bytes; 0 if unknown.
    pub size: u64,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// And installing what was downloaded.
    Download,
    /// The files of one game, which can't be stopped.
    Move,
    /// Can only stop between two games.
    MoveMany,
    Import,
    /// Not going on now: the user can continue or delete it.
    Waiting,
    /// Only files, which the user can delete. Some can also be installed.
    Rest,
}

/// A game that is being downloaded or installed, or something for a game. Moving files and
/// importing games are shown the same way.
pub struct Download {
    kind: Kind,
    /// Stays the same from the download until the end of the installation.
    key: String,
    /// What counts as running in the window. A new game only gets its ID after the download.
    id: RefCell<String>,
    /// Of the game.
    name: String,
    parts: Vec<Part>,
    pub progress: Arc<Progress>,
    /// Only of those that are waiting.
    order: Option<Rc<Order>>,
    /// The game that these files can install, only of `Kind::Rest`.
    game: Option<Origin>,
    /// Where its downloads are.
    folders: RefCell<Vec<PathBuf>>,
}

impl Download {
    pub fn new(key: &str, name: &str, parts: Vec<Part>) -> Rc<Self> {
        Self::of_kind(Kind::Download, key, name, parts)
    }

    pub fn of_kind(kind: Kind, key: &str, name: &str, parts: Vec<Part>) -> Rc<Self> {
        Rc::new(Self::plain(kind, key, name, parts))
    }

    fn plain(kind: Kind, key: &str, name: &str, parts: Vec<Part>) -> Self {
        Self {
            kind,
            key: key.into(),
            id: RefCell::new(key.into()),
            name: name.into(),
            parts,
            progress: Arc::default(),
            order: None,
            game: None,
            folders: RefCell::default(),
        }
    }

    /// Nobody may delete these folders while it runs.
    pub fn uses(&self, folders: Vec<PathBuf>) {
        self.folders.replace(folders);
    }

    fn rest(rest: Rest) -> Rc<Self> {
        let mut this = Self::plain(Kind::Rest, "", &rest.name, Vec::new());
        this.game = rest.game;
        let done = disk_usage(&rest.folder);
        this.progress.transfer.done.store(done, Ordering::Relaxed);
        this.uses(vec![rest.folder]);
        Rc::new(this)
    }

    fn waiting(order: &Rc<Order>) -> Rc<Self> {
        let part = Part {
            name: order.name.clone(),
            size: order.installer.size,
        };
        let progress = Progress::default();
        let done = disk_usage(&order.folder);
        progress.transfer.done.store(done, Ordering::Relaxed);
        Rc::new(Self {
            kind: Kind::Waiting,
            key: order.key(),
            id: RefCell::default(),
            name: order.name.clone(),
            parts: vec![part],
            progress: Arc::new(progress),
            order: Some(order.clone()),
            game: None,
            folders: RefCell::new(vec![order.folder.clone()]),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// The download is done, and what it brought is installed as this game.
    pub fn install_as(&self, id: &str) {
        self.id.replace(id.into());
        self.progress.installing.store(true, Ordering::Relaxed);
    }

    /// Go on with this part, which is about the game with this ID.
    pub fn go_on(&self, number: usize, id: &str) {
        self.id.replace(id.into());
        self.progress.job.store(number, Ordering::Relaxed);
    }

    pub fn can_stop(&self) -> bool {
        self.kind != Kind::Move
    }

    /// Whether it can continue another time after Asterism quits.
    pub fn can_continue(&self) -> bool {
        self.kind == Kind::Download
    }

    pub fn is_paused(&self) -> bool {
        self.is_loading() && self.progress.transfer.pause.load(Ordering::Relaxed)
    }

    /// Pause it, or go on.
    fn toggle_pause(&self) {
        self.progress
            .transfer
            .pause
            .fetch_xor(true, Ordering::Relaxed);
    }

    /// Stop it because Asterism quits. A download can continue another time.
    pub fn stop_for_now(&self) {
        let transfer = &self.progress.transfer;
        transfer.keep.store(true, Ordering::Relaxed);
        transfer.stop.store(true, Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.progress.transfer.stop.load(Ordering::Relaxed)
    }

    pub fn is_kept(&self) -> bool {
        self.progress.transfer.keep.load(Ordering::Relaxed)
    }

    fn is_installing(&self) -> bool {
        self.progress.installing.load(Ordering::Relaxed)
    }

    /// How far a setup program is, if it runs hidden and that is known.
    fn installed(&self) -> Option<u64> {
        let percent = self.progress.percent.load(Ordering::Relaxed);
        (self.is_installing() && percent > 0).then_some(percent)
    }

    fn is_loading(&self) -> bool {
        self.kind == Kind::Download && !self.is_installing()
    }

    /// Whether something happens with it, instead of only waiting for the user.
    fn is_active(&self) -> bool {
        !matches!(self.kind, Kind::Waiting | Kind::Rest)
    }

    /// Whether it is known how far it is.
    fn has_amount(&self) -> bool {
        self.is_loading() || self.kind == Kind::Waiting
    }

    /// The bytes so far and the total, over all parts.
    fn amount(&self) -> (u64, u64) {
        let number = self.progress.job.load(Ordering::Relaxed);
        let sizes = |parts: &[Part]| parts.iter().map(|p| p.size).sum::<u64>();
        let (before, rest) = self.parts.split_at(number.min(self.parts.len()));
        let size = rest.first().map_or(0, |p| p.size);
        let done = match self.is_installing() {
            true => size,
            false => self.progress.transfer.done.load(Ordering::Relaxed),
        };
        // The store only says roughly how large a download is.
        let total = sizes(before) + size.max(done) + sizes(rest.get(1..).unwrap_or_default());
        (sizes(before) + done, total)
    }

    /// What it is doing, and on a second line how far it is.
    fn describe(&self) -> String {
        let number = self.progress.job.load(Ordering::Relaxed);
        if self.kind == Kind::Rest {
            let size = glib::format_size(self.progress.transfer.done.load(Ordering::Relaxed));
            return match self.game {
                Some(_) => format!("Not installed yet\n{size}"),
                None => format!("Unfinished, {size}\nStart it again to continue, or delete it"),
            };
        }
        let mut text = String::from(match self.kind {
            Kind::Download if self.is_stopped() => "Stopping",
            Kind::Download if self.is_installing() => "Installing",
            Kind::Download if self.is_paused() => "Paused",
            Kind::Download => "Downloading",
            Kind::Move | Kind::MoveMany => "Moving",
            Kind::Import => "Importing",
            Kind::Waiting | Kind::Rest => "Not installed yet",
        });
        if let Some(part) = self.parts.get(number).filter(|p| p.name != self.name) {
            text += &format!(" {}", part.name);
        }
        if self.parts.len() > 1 {
            text += &format!(" ({} of {})", number + 1, self.parts.len());
        }
        if self.kind == Kind::MoveMany && self.is_stopped() {
            return text + "\nStops after this game";
        }
        if let Some(percent) = self.installed() {
            return format!("{text}\n{percent}%");
        }
        if !self.has_amount() {
            return text + "\nThis can take a while";
        }
        let nothing = self.progress.transfer.done.load(Ordering::Relaxed) == 0;
        if nothing && self.is_loading() && !self.is_paused() {
            return text + "\nConnecting";
        }
        let (done, total) = self.amount();
        let (done, total) = (glib::format_size(done), glib::format_size(total));
        format!("{text}\n{done} of {total}")
    }
}

/// How far all downloads are together, or else all installations. `None` if
/// nothing is known.
fn percent(all: &[Rc<Download>]) -> Option<u64> {
    if !all.iter().any(|d| d.is_loading()) {
        let known: Vec<u64> = all.iter().filter_map(|d| d.installed()).collect();
        return known.iter().sum::<u64>().checked_div(known.len() as u64);
    }
    let loading = all.iter().filter(|d| d.is_loading());
    let (done, total) = loading
        .map(|d| d.amount())
        .reduce(|(a, b), (c, d)| (a + c, b + d))?;
    Some(done * 100 / total.max(1))
}

/// Everything that is being downloaded, installed or moved right now.
pub struct Downloads {
    host: Host,
    all: RefCell<Vec<Rc<Download>>>,
    /// Downloads that were not installed. Nothing happens with these, so they
    /// don't count anywhere else.
    waiting: RefCell<Vec<Rc<Download>>>,
    /// Files of other downloads, for which nothing else is known.
    rest: RefCell<Vec<Rc<Download>>>,
    /// One for each page with such a button.
    views: RefCell<Vec<Rc<View>>>,
    ticking: Cell<bool>,
}

impl Downloads {
    /// With what is left from the last time.
    pub fn new(host: &Host) -> Self {
        let this = Self {
            host: host.clone(),
            all: RefCell::default(),
            waiting: RefCell::default(),
            rest: RefCell::default(),
            views: RefCell::default(),
            ticking: Cell::default(),
        };
        let orders = unfinished::all(host).into_iter().map(Rc::new);
        let waiting = orders.map(|order| Download::waiting(&order)).collect();
        this.waiting.replace(waiting);
        this.read_again();
        this
    }

    /// Look at which files there still are.
    pub fn read_again(&self) {
        let gone = |d: &Rc<Download>| d.folders.borrow().iter().all(|f| !f.is_dir());
        self.waiting.borrow_mut().retain(|d| !gone(d));
        let rest = unfinished::rest(&self.host).into_iter();
        let rest = rest.filter(|rest| !self.is_used(&rest.folder));
        self.rest.replace(rest.map(Download::rest).collect());
        self.refresh();
    }

    /// Whether something is downloaded to this folder, or installed from it.
    pub fn is_used(&self, folder: &Path) -> bool {
        let all = self.all.borrow();
        let mut uses = all.iter().map(|d| d.folders.borrow());
        uses.any(|folders| folders.iter().any(|f| f == folder))
    }

    /// Offer to continue or delete this.
    pub fn wait(&self, order: &Rc<Order>) {
        self.stop_waiting(&order.key());
        self.waiting.borrow_mut().push(Download::waiting(order));
        self.refresh();
    }

    /// Returns what was waiting, if anything. The card shows this with the next
    /// change, so that it doesn't close if this was the only one.
    pub fn stop_waiting(&self, key: &str) -> Option<Rc<Order>> {
        let mut waiting = self.waiting.borrow_mut();
        let position = waiting.iter().position(|d| d.key == key)?;
        let found = waiting.remove(position);
        found.order.clone()
    }

    /// The card would be in front of a dialog.
    pub fn close_cards(&self) {
        let views = self.views.borrow().clone();
        for view in views {
            view.popover.popdown();
        }
    }

    /// What the card lists.
    fn shown(&self) -> Vec<Rc<Download>> {
        let mut shown = self.all();
        shown.extend(self.waiting.borrow().iter().cloned());
        shown.extend(self.rest.borrow().iter().cloned());
        shown
    }

    pub fn all(&self) -> Vec<Rc<Download>> {
        self.all.borrow().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.all.borrow().is_empty()
    }

    pub fn has(&self, key: &str) -> bool {
        self.all.borrow().iter().any(|d| d.key == key)
    }

    /// The one that makes this ID count as running.
    pub fn find(&self, id: &str) -> Option<Rc<Download>> {
        let all = self.all.borrow();
        all.iter().find(|d| *d.id.borrow() == id).cloned()
    }

    /// A button for a header, which is only visible while there is something to show.
    pub fn button(&self, owner: &Rc<Window>) -> gtk::MenuButton {
        let (view, button) = View::new(Rc::downgrade(owner));
        view.refresh(&self.shown());
        self.views.borrow_mut().push(Rc::new(view));
        button
    }

    fn refresh(&self) {
        // Forget those whose page was closed.
        self.views
            .borrow_mut()
            .retain(|view| view.button.upgrade().is_some());
        // Not borrowed anymore while GTK is called.
        let views = self.views.borrow().clone();
        for view in views {
            view.refresh(&self.shown());
        }
    }
}

/// Show it until `end`.
pub fn start(owner: &Rc<Window>, download: &Rc<Download>) {
    let downloads = owner.downloads();
    downloads.all.borrow_mut().push(download.clone());
    downloads.read_again();
    if downloads.ticking.replace(true) {
        return;
    }
    let owner = Rc::downgrade(owner);
    glib::timeout_add_local(INTERVAL, move || {
        let Some(owner) = owner.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let downloads = owner.downloads();
        if downloads.is_empty() {
            downloads.ticking.set(false);
            return glib::ControlFlow::Break;
        }
        downloads.refresh();
        glib::ControlFlow::Continue
    });
}

/// Call this last, because Asterism may only have waited for this to quit.
pub fn end(owner: &Rc<Window>, download: &Rc<Download>) {
    let downloads = owner.downloads();
    let mut all = downloads.all.borrow_mut();
    all.retain(|d| !Rc::ptr_eq(d, download));
    drop(all);
    downloads.read_again();
    owner.quit_if_done();
}

/// Ask, then stop it. Returns the question, if there is one.
pub fn ask_stop(owner: &Window, download: Rc<Download>) -> Option<adw::AlertDialog> {
    if !download.can_stop() {
        return None;
    }
    let (title, text) = match download.kind {
        Kind::Import => (
            "Stop Importing?".into(),
            "The games that are done stay in Asterism.",
        ),
        Kind::Move | Kind::MoveMany => (
            "Stop Moving Games?".into(),
            "The current one is still moved. The others stay where they are.",
        ),
        Kind::Download if download.is_installing() => (
            format!("Stop Installing {}?", download.name),
            "It stays unfinished, and has to be installed again.",
        ),
        Kind::Download | Kind::Waiting | Kind::Rest => (
            format!("Stop Downloading {}?", download.name),
            "An unfinished download is deleted.",
        ),
    };
    let dialog = adw::AlertDialog::new(Some(&title), Some(text));
    dialog.add_responses(&[("cancel", "Cancel"), ("stop", "Stop")]);
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
    dialog.connect_response(Some("stop"), move |_, _| {
        let stop = &download.progress.transfer.stop;
        stop.store(true, Ordering::Relaxed);
    });
    dialog.present(Some(owner.gtk_window()));
    Some(dialog)
}

/// Show the card again after this question.
fn reopen_after(
    dialog: &adw::AlertDialog,
    owner: &Rc<Window>,
    button: &glib::WeakRef<gtk::MenuButton>,
) {
    let (owner, button) = (Rc::downgrade(owner), button.clone());
    dialog.connect_closed(move |_| {
        let (owner, button) = (owner.clone(), button.clone());
        // The answer can lead to another dialog.
        glib::idle_add_local_once(move || {
            let (Some(owner), Some(button)) = (owner.upgrade(), button.upgrade()) else {
                return;
            };
            owner.downloads().refresh();
            if button.is_visible() && owner.gtk_window().visible_dialog().is_none() {
                button.popup();
            }
        });
    });
}

const TOOLTIP: &str = "Downloads and other work in progress";

/// In the bar of the button.
const BLOCKS: usize = 5;

#[derive(Clone, Copy, Default, PartialEq)]
enum Level {
    /// Nothing is going on, so there is no bar.
    #[default]
    Nothing,
    Percent(u64),
    Unknown,
}

/// A small bar below the icon of the button. It is drawn on top of what is in
/// the button and never asks for space, so no change can move anything.
struct Meter {
    canvas: Canvas,
    /// The level, and how often it was set.
    state: Rc<Cell<(Level, usize)>>,
}

impl Meter {
    fn new() -> Self {
        let state = Rc::<Cell<(Level, usize)>>::default();
        let canvas = Canvas::new("asterism-meter", {
            let state = state.clone();
            move |canvas, snapshot| {
                let (level, tick) = state.get();
                let Some(filled) = filled(level, tick) else {
                    return;
                };
                // The same steps as in the corners and icons.
                let step = crate::scale::scaled(2);
                // Each block is two steps wide, with one between them.
                let left = (canvas.width() - (3 * BLOCKS as i32 - 1) * step) / 2;
                // One step below the icon. It ends in the padding of the button, which has
                // room for it.
                let top = canvas.height() - step;
                let color = canvas.color();
                let empty = color.with_alpha(color.alpha() * 0.3);
                let bar = |x: i32, width: i32, color: &gdk::RGBA| {
                    let (x, y) = ((left + x * step) as f32, top as f32);
                    let (width, height) = ((width * step) as f32, (2 * step) as f32);
                    snapshot.append_color(color, &graphene::Rect::new(x, y, width, height));
                };
                for block in 0..BLOCKS {
                    let x = 3 * block as i32;
                    match (
                        filled.contains(&(2 * block)),
                        filled.contains(&(2 * block + 1)),
                    ) {
                        (true, false) => {
                            bar(x, 1, &color);
                            bar(x + 1, 1, &empty);
                        }
                        (_, true) => bar(x, 2, &color),
                        (false, false) => bar(x, 2, &empty),
                    }
                }
            }
        });
        Self { canvas, state }
    }

    fn set(&self, level: Level) {
        let (old, tick) = self.state.get();
        if old != level || level == Level::Unknown {
            self.state.set((level, tick.wrapping_add(1)));
            self.canvas.queue_draw();
        }
    }
}

/// Which halves of the blocks are filled. `None` if there is no bar.
fn filled(level: Level, tick: usize) -> Option<Range<usize>> {
    match level {
        Level::Nothing => None,
        Level::Percent(0) => Some(0..0),
        // Something from the start, but only full at the end.
        Level::Percent(percent) => {
            let halves = 2 * BLOCKS * percent.min(100) as usize / 100;
            Some(0..halves.max(1))
        }
        // Two whole blocks, back and forth.
        Level::Unknown => {
            let way = BLOCKS - 2;
            let place = tick % (2 * way);
            let start = 2 * place.min(2 * way - place);
            Some(start..start + 4)
        }
    }
}

struct Row {
    download: Rc<Download>,
    text: gtk::Label,
    bar: gtk::ProgressBar,
    pause: gtk::Button,
}

struct View {
    owner: Weak<Window>,
    /// The page has it. Without the button, nobody needs the rest.
    button: glib::WeakRef<gtk::MenuButton>,
    popover: gtk::Popover,
    /// Below the icon.
    meter: Meter,
    list: gtk::ListBox,
    rows: RefCell<Vec<Row>>,
}

impl View {
    fn new(owner: Weak<Window>) -> (Self, gtk::MenuButton) {
        let meter = Meter::new();
        let content = gtk::Overlay::builder()
            .child(&gtk::Image::from_icon_name("folder-download-symbolic"))
            .build();
        content.add_overlay(&meter.canvas);
        let title = gtk::Label::builder()
            .label("In Progress")
            .halign(gtk::Align::Start)
            .margin_start(6)
            .css_classes(["title-4"])
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .width_request(crate::scale::scaled(320))
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        card.append(&title);
        card.append(&scroller);
        let popover = gtk::Popover::builder()
            .child(&card)
            .css_classes(["asterism-running"])
            .build();
        let button = gtk::MenuButton::builder()
            .child(&content)
            .tooltip_text(TOOLTIP)
            .popover(&popover)
            .visible(false)
            .build();
        // As narrow as the buttons that only have an icon. GTK doesn't know this is one.
        if let Some(inner) = button.first_child() {
            inner.add_css_class("image-button");
        }
        keep_inside(&button, &scroller);
        let view = Self {
            owner,
            button: button.downgrade(),
            popover,
            meter,
            list,
            rows: RefCell::default(),
        };
        (view, button)
    }

    fn refresh(&self, all: &[Rc<Download>]) {
        let Some(button) = self.button.upgrade() else {
            return;
        };
        if all.is_empty() {
            self.popover.popdown();
        }
        button.set_visible(!all.is_empty());
        let percent = percent(all);
        self.meter.set(match percent {
            Some(percent) => Level::Percent(percent),
            None if all.iter().any(|d| d.is_active()) => Level::Unknown,
            None => Level::Nothing,
        });
        let tooltip = match percent {
            Some(percent) => format!("{TOOLTIP}: {percent}%"),
            None => TOOLTIP.into(),
        };
        // An open tooltip is only touched if it has something new to say.
        if button.tooltip_text().is_none_or(|old| old != tooltip) {
            button.set_tooltip_text(Some(&tooltip));
        }

        let same = {
            let rows = self.rows.borrow();
            let mut pairs = rows.iter().zip(all);
            rows.len() == all.len() && pairs.all(|(row, d)| Rc::ptr_eq(&row.download, d))
        };
        if !same {
            while let Some(row) = self.list.row_at_index(0) {
                self.list.remove(&row);
            }
            let rows = all.iter().map(|download| self.row(download)).collect();
            self.rows.replace(rows);
        }
        for Row {
            download,
            text,
            bar,
            pause,
        } in self.rows.borrow().iter()
        {
            text.set_label(&download.describe());
            pause.set_visible(download.has_amount() || download.game.is_some());
            let still = download.is_paused() || download.order.is_some() || download.game.is_some();
            let (icon, tooltip) = match still {
                true => ("media-playback-start-symbolic", "Continue"),
                false => ("media-playback-pause-symbolic", "Pause"),
            };
            pause.set_icon_name(icon);
            pause.set_tooltip_text(Some(tooltip));
            bar.set_visible(download.kind != Kind::Rest);
            if let Some(percent) = download.installed() {
                bar.set_fraction(percent as f64 / 100.0);
            } else if download.has_amount() {
                let (done, total) = download.amount();
                bar.set_fraction(done as f64 / total.max(1) as f64);
            } else {
                bar.pulse();
            }
        }
    }

    fn row(&self, download: &Rc<Download>) -> Row {
        let name = gtk::Label::builder()
            .label(&download.name)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        let text = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label", "caption"])
            .build();
        let bar = gtk::ProgressBar::builder().margin_top(3).build();
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        column.append(&name);
        column.append(&text);
        column.append(&bar);
        let pause = gtk::Button::builder().valign(gtk::Align::Center).build();
        pause.connect_clicked({
            let (owner, download) = (self.owner.clone(), download.clone());
            move |_| {
                let Some(owner) = owner.upgrade() else {
                    return;
                };
                if download.order.is_some() || download.game.is_some() {
                    // Not now, because this removes the button.
                    let download = download.clone();
                    glib::idle_add_local_once(move || go_on(&owner, &download));
                    return;
                }
                download.toggle_pause();
                owner.downloads().refresh();
            }
        });
        let stop = gtk::Button::builder()
            .icon_name(match download.kind {
                Kind::Waiting | Kind::Rest => "user-trash-symbolic",
                _ => "media-playback-stop-symbolic",
            })
            .tooltip_text(match download.kind {
                Kind::Waiting | Kind::Rest => "Delete",
                _ => "Stop",
            })
            .valign(gtk::Align::Center)
            .visible(download.can_stop())
            .build();
        stop.connect_clicked({
            let (owner, popover) = (self.owner.clone(), self.popover.downgrade());
            let (download, button) = (download.clone(), self.button.clone());
            move |_| {
                // The card has to close before the question.
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                if let Some(owner) = owner.upgrade() {
                    let folder = download.folders.borrow().first().cloned();
                    let question = match (download.kind, folder) {
                        (Kind::Waiting | Kind::Rest, Some(folder)) => {
                            let name = &download.name;
                            Some(store::ask_delete_download(&owner, name, &folder))
                        }
                        _ => ask_stop(&owner, download.clone()),
                    };
                    if let Some(question) = question {
                        reopen_after(&question, &owner, &button);
                    }
                }
            }
        });
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        content.append(&column);
        content.append(&pause);
        content.append(&stop);
        let row = gtk::ListBoxRow::builder()
            .child(&content)
            .activatable(false)
            .tooltip_text(&download.name)
            .build();
        self.list.append(&row);
        Row {
            download: download.clone(),
            text,
            bar,
            pause,
        }
    }
}

/// Continue something that is only waiting.
fn go_on(owner: &Rc<Window>, download: &Download) {
    if let Some(order) = &download.order {
        return store::resume(owner, order);
    }
    let folder = download.folders.borrow().first().cloned();
    if let (Some(game), Some(folder)) = (&download.game, folder) {
        store::install_rest(owner, &download.name, game, &folder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_fills_up_and_stays_inside() {
        let percent = |percent| filled(Level::Percent(percent), 0);
        assert_eq!(percent(0), Some(0..0));
        assert_eq!(percent(1), Some(0..1));
        assert_eq!(percent(50), Some(0..5));
        assert_eq!(percent(99), Some(0..9));
        assert_eq!(percent(100), Some(0..10));
        assert_eq!(filled(Level::Nothing, 0), None);
        let places = (0..7).map(|tick| filled(Level::Unknown, tick).unwrap());
        assert!(places.eq([0..4, 2..6, 4..8, 6..10, 4..8, 2..6, 0..4]));
    }

    #[test]
    fn counts_all_parts() {
        let part = |name: &str, size| Part {
            name: name.into(),
            size,
        };
        let two = Download::new("foo", "Foo", vec![part("Foo", 100), part("Music", 300)]);
        assert_eq!(two.describe(), "Downloading (1 of 2)\nConnecting");
        two.progress.transfer.done.store(50, Ordering::Relaxed);
        assert_eq!(two.amount(), (50, 400));
        two.toggle_pause();
        assert!(two.describe().starts_with("Paused (1 of 2)\n50"));
        two.toggle_pause();
        two.progress.installing.store(true, Ordering::Relaxed);
        assert_eq!(two.amount(), (100, 400));
        assert_eq!(percent(std::slice::from_ref(&two)), None);
        two.progress.percent.store(30, Ordering::Relaxed);
        assert_eq!(percent(std::slice::from_ref(&two)), Some(30));
        assert_eq!(two.describe(), "Installing (1 of 2)\n30%");
        two.progress.percent.store(0, Ordering::Relaxed);

        two.progress.installing.store(false, Ordering::Relaxed);
        two.progress.job.store(1, Ordering::Relaxed);
        assert_eq!(two.amount(), (150, 400));
        assert!(
            two.describe()
                .starts_with("Downloading Music (2 of 2)\n150")
        );
        // More than the store said.
        let small = Download::new("bar", "Bar", vec![part("Bar", 0)]);
        assert_eq!(percent(std::slice::from_ref(&small)), Some(0));
        small.progress.transfer.done.store(100, Ordering::Relaxed);
        assert_eq!(small.amount(), (100, 100));
        assert_eq!(percent(&[two, small]), Some(50));

        let games = vec![part("Foo", 0), part("Bar", 0)];
        let many = Download::of_kind(Kind::MoveMany, "all", "Games", games);
        many.go_on(1, "bar");
        assert_eq!(
            many.describe(),
            "Moving Bar (2 of 2)\nThis can take a while"
        );
        assert_eq!(percent(&[many]), None);
    }
}
