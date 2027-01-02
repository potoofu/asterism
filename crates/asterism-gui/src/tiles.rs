//! The library as a grid of covers.

use crate::art::{self, Cache};
use crate::menu;
use crate::tag_page::after_layout;
use crate::window::Window;
use adw::gtk;
use adw::prelude::*;
use asterism_core::library::Overview;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::SystemTime;

/// Marks the sign on the cover of a selected game.
const CHECK: &str = "asterism-check";

/// Everything that a tile shows. While this is the same, the tile can stay.
#[derive(Clone, PartialEq)]
struct Look {
    id: String,
    name: String,
    /// Why the game can't be used.
    error: Option<String>,
    cover: Option<PathBuf>,
    /// Tells whether the cover was replaced.
    cover_date: Option<SystemTime>,
    badge: Option<&'static str>,
}

impl Look {
    fn new(game: &Overview, badge: Option<&'static str>) -> Self {
        let cover = game.cover.as_ref().and_then(|c| c.metadata().ok());
        Self {
            id: game.id.clone(),
            name: game.name.clone(),
            error: game.detail.as_ref().err().cloned(),
            cover: game.cover.clone(),
            cover_date: cover.and_then(|m| m.modified().ok()),
            badge,
        }
    }
}

pub struct Tiles {
    pub view: gtk::FlowBox,
    images: Cache,
    shown: RefCell<Vec<(Look, gtk::FlowBoxChild)>>,
    /// The place of a game that had the focus and isn't shown any more.
    lost: Cell<Option<usize>>,
    keyboard: Rc<Cell<bool>>,
}

impl Tiles {
    /// `keyboard` tells whether it was used last, and not the mouse.
    pub fn new(images: &Cache, keyboard: &Rc<Cell<bool>>) -> Self {
        let view = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .valign(gtk::Align::Start)
            .max_children_per_line(12)
            .column_spacing(6)
            .row_spacing(12)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(12)
            .margin_end(12)
            .build();
        // Each tile names its game's action, which is run from here because
        // a FlowBoxChild can't do that itself.
        view.connect_child_activated(|_, tile| {
            let _ = tile.activate_action("win.click", Some(&tile.widget_name().to_variant()));
        });
        Self {
            view,
            images: images.clone(),
            shown: RefCell::default(),
            lost: Cell::default(),
            keyboard: keyboard.clone(),
        }
    }

    /// Make all tiles again when they are filled in next.
    pub fn clear(&self) {
        self.shown.take();
        while let Some(tile) = self.view.child_at_index(0) {
            self.view.remove(&tile);
        }
    }

    /// Show these games, each with a word on its cover if there is something to
    /// say. Only touches tiles that changed: with many games, making all of them
    /// again would stop the window for a moment.
    pub fn fill(&self, owner: &Weak<Window>, games: &[(Overview, Option<&'static str>)]) {
        let looks: Vec<Look> = games
            .iter()
            .map(|(g, badge)| Look::new(g, *badge))
            .collect();
        let places: HashMap<&str, usize> = looks
            .iter()
            .enumerate()
            .map(|(i, look)| (look.id.as_str(), i))
            .collect();
        // Not borrowed while calling GTK, which may call right back into here.
        let old = self.shown.take();
        let focus = self.view.focus_child().and_downcast::<gtk::FlowBoxChild>();
        let focus = focus.filter(|tile| tile.is_focus());
        let mut kept: Vec<Option<gtk::FlowBoxChild>> = vec![None; looks.len()];
        let mut before = Vec::new();
        for (look, tile) in old {
            let place = places.get(look.id.as_str()).copied();
            let place = place.filter(|i| looks[*i] == look);
            if let Some(i) = place {
                kept[i] = Some(tile);
            }
            before.push(place);
        }
        let tiles: Vec<gtk::FlowBoxChild> = kept
            .into_iter()
            .zip(&looks)
            .map(|(tile, look)| tile.unwrap_or_else(|| self.tile(owner, look)))
            .collect();
        let steps = steps(before, tiles.len());
        // If the focus was on a tile that is removed, GTK would move it on with
        // the next frame, even from the new tile. So take it away before.
        let focus = focus.filter(|_| !steps.is_empty());
        let focus = focus.map(|tile| (tile.widget_name().to_string(), tile.index() as usize));
        if focus.is_some()
            && let Some(root) = self.view.root()
        {
            root.set_focus(None::<&gtk::Widget>);
        }
        for step in steps {
            match step {
                Step::Remove(at) => {
                    if let Some(tile) = self.view.child_at_index(at as i32) {
                        self.view.remove(&tile);
                    }
                }
                Step::Insert(i) => self.view.insert(&tiles[i], i as i32),
            }
        }
        self.shown.replace(looks.into_iter().zip(tiles).collect());
        if let Some((id, place)) = focus {
            self.focus(&id);
            match self.place(&id) {
                None => self.lost.set(Some(place)),
                // It is somewhere else now, for example first after playing it.
                Some(new) if new != place => self.reveal(&id),
                Some(_) => {}
            }
        }
    }

    pub fn place(&self, id: &str) -> Option<usize> {
        self.shown
            .borrow()
            .iter()
            .position(|(look, _)| look.id == id)
    }

    /// Give the focus to a game near this place: the one that is there, or else
    /// the next one, or the one before. False if no game is shown.
    pub fn focus_near(&self, place: usize) -> bool {
        let id = {
            let shown = self.shown.borrow();
            let place = place.min(shown.len());
            let (before, after) = shown.split_at(place);
            let mut nearest = after.iter().chain(before.iter().rev());
            let found = nearest.find(|(_, tile)| tile.get_visible());
            found.map(|(look, _)| look.id.clone())
        };
        let Some(id) = id else { return false };
        self.focus(&id);
        self.reveal(&id);
        true
    }

    /// If the game with the focus has just disappeared, go to one near it. False
    /// if there is none.
    pub fn refocus(&self) -> bool {
        self.lost.take().is_none_or(|place| self.focus_near(place))
    }

    /// Go to the first game that is shown.
    pub fn focus_first(&self) {
        let shown = self.shown.borrow();
        let first = shown.iter().find(|(_, tile)| tile.is_visible());
        let id = first.map(|(look, _)| look.id.clone());
        // Not borrowed while calling GTK, which may call right back into here.
        drop(shown);
        let Some(id) = id else { return };
        let viewport = self.view.parent().and_downcast::<gtk::Viewport>();
        if let Some(scroll) = viewport.and_then(|v| v.vadjustment()) {
            scroll.set_value(0.0);
        }
        self.focus(&id);
    }

    /// Give a game the focus, without scrolling to it.
    pub fn focus(&self, id: &str) {
        let viewport = self.view.parent().and_downcast::<gtk::Viewport>();
        if let (Some(tile), Some(viewport)) = (self.tile_of(id), viewport) {
            // A new tile has no place yet, so GTK would scroll to the top.
            viewport.set_scroll_to_focus(false);
            // Like with Tab. After `grab_focus`, the arrow keys would do nothing.
            tile.child_focus(gtk::DirectionType::TabForward);
            viewport.set_scroll_to_focus(true);
        }
    }

    /// Scroll to a game, if the keyboard is used. With the mouse, the page would
    /// only jump away from what the user is looking at.
    pub fn reveal(&self, id: &str) {
        let viewport = self.view.parent().and_downcast::<gtk::Viewport>();
        let (Some(tile), Some(viewport)) = (self.tile_of(id), viewport) else {
            return;
        };
        if !self.keyboard.get() {
            return;
        }
        after_layout(&self.view, move || {
            let place = tile.compute_bounds(&viewport);
            if let (Some(place), Some(scroll)) = (place, viewport.vadjustment()) {
                let top = scroll.value() + f64::from(place.y());
                scroll.clamp_page(top, top + f64::from(place.height()));
            }
        });
    }

    fn tile_of(&self, id: &str) -> Option<gtk::FlowBoxChild> {
        let shown = self.shown.borrow();
        let found = shown.iter().find(|(look, _)| look.id == id);
        found.map(|(_, tile)| tile.clone())
    }

    /// Show or hide the tile at this place, and whether its game is selected.
    /// That is `None` while nothing is being selected.
    pub fn update(&self, place: usize, visible: bool, selected: Option<bool>) {
        let Some(tile) = self.view.child_at_index(place as i32) else {
            return;
        };
        if !visible
            && tile.is_focus()
            && let Some(root) = self.view.root()
        {
            root.set_focus(None::<&gtk::Widget>);
            self.lost.set(Some(place));
        }
        tile.set_visible(visible);
        let frame = tile.child().and_then(|content| content.first_child());
        let Some(frame) = frame.and_downcast::<gtk::Overlay>() else {
            return;
        };
        // Without the button to play, a click anywhere selects the game.
        for button in children(&frame).filter(|w| w.is::<gtk::Button>()) {
            button.set_visible(selected.is_none());
        }
        let selected = selected == Some(true);
        if selected != tile.has_css_class("asterism-selected") {
            mark(&tile, &frame, selected);
        }
    }

    fn tile(&self, owner: &Weak<Window>, look: &Look) -> gtk::FlowBoxChild {
        let tile = tile(look, &self.images);
        if look.error.is_none() {
            let id = look.id.clone();
            menu::attach(owner, &tile, move |_| Some(id.clone()));
        }
        tile
    }
}

fn mark(tile: &gtk::FlowBoxChild, frame: &gtk::Overlay, selected: bool) {
    // For screen readers, which don't see the sign.
    tile.update_state(&[gtk::accessible::State::Selected(Some(selected))]);
    if selected {
        tile.add_css_class("asterism-selected");
        let check = gtk::Image::builder()
            .icon_name("object-select-symbolic")
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .margin_start(8)
            .margin_top(8)
            .css_classes([CHECK])
            .build();
        frame.add_overlay(&check);
        return;
    }
    tile.remove_css_class("asterism-selected");
    for check in children(frame).filter(|w| w.has_css_class(CHECK)) {
        frame.remove_overlay(&check);
    }
}

/// What is on a cover. Collected first, so that some can be removed meanwhile.
fn children(frame: &gtk::Overlay) -> impl Iterator<Item = gtk::Widget> {
    let all = std::iter::successors(frame.first_child(), |child| child.next_sibling());
    all.collect::<Vec<_>>().into_iter()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// What is at this place.
    Remove(usize),
    /// The new tile with this number, at the same place.
    Insert(usize),
}

/// How to get from the old tiles to `count` new ones. `old` has the new place of
/// each old tile, or `None` if it can't stay.
pub fn steps(old: Vec<Option<usize>>, count: usize) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut now = Vec::new();
    for place in old {
        match place {
            Some(place) => now.push(place),
            // Those before it that can't stay are gone by then.
            None => steps.push(Step::Remove(now.len())),
        }
    }
    // Saves looking for all those that are new.
    let mut is_old = vec![false; count];
    for place in &now {
        is_old[*place] = true;
    }
    for (i, is_old) in is_old.into_iter().enumerate() {
        if now.get(i) == Some(&i) {
            continue;
        }
        // The one that is here belongs further back. It is inserted there later.
        if now.get(i + 1) == Some(&i) {
            now.remove(i);
            steps.push(Step::Remove(i));
            continue;
        }
        if is_old && let Some(at) = now.iter().position(|place| *place == i) {
            now.remove(at);
            steps.push(Step::Remove(at));
        }
        now.insert(i, i);
        steps.push(Step::Insert(i));
    }
    steps
}

/// A cover with the name below it.
fn tile(game: &Look, images: &Cache) -> gtk::FlowBoxChild {
    const WIDTH: i32 = 160;
    let frame = art::frame(WIDTH, WIDTH * 3 / 2);
    match &game.cover {
        Some(cover) => images.show_cover(&frame, cover),
        None => {
            let name = gtk::Label::builder()
                .label(&game.name)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .justify(gtk::Justification::Center)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .lines(5)
                .margin_start(12)
                .margin_end(12)
                .css_classes(["title-4", "dim-label"])
                .build();
            frame.add_overlay(&name);
        }
    }
    let name = gtk::Label::builder()
        .label(&game.name)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        // Without this a long name would widen every tile.
        .max_width_chars(1)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .halign(gtk::Align::Center)
        .build();
    content.append(&frame);
    content.append(&name);
    let tile = gtk::FlowBoxChild::builder()
        .child(&content)
        .tooltip_text(&game.name)
        .build();
    tile.set_widget_name(&game.id);
    if let Some(e) = &game.error {
        name.add_css_class("error");
        tile.set_tooltip_text(Some(e));
        return tile;
    }
    let corner = |widget: &gtk::Widget| {
        widget.set_halign(gtk::Align::End);
        widget.set_valign(gtk::Align::End);
        widget.set_margin_end(8);
        widget.set_margin_bottom(8);
    };
    if let Some(badge) = game.badge {
        let label = gtk::Label::builder()
            .label(badge)
            .css_classes(["osd", "asterism-badge"])
            .build();
        corner(label.upcast_ref());
        frame.add_overlay(&label);
        return tile;
    }
    let play = gtk::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .tooltip_text("Play")
        // With the keyboard, Tab would stop twice at each game. The menu and the
        // game's page have this as well.
        .focusable(false)
        .css_classes(["osd", "circular"])
        .action_name("app.launch")
        .action_target(&game.id.to_variant())
        .build();
    corner(play.upcast_ref());
    frame.add_overlay(&play);
    tile
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait::wait_for;
    use asterism_core::host::Host;
    use asterism_core::library::Library;

    /// Follow the steps, and count the tiles that are inserted.
    fn apply(old: &[Option<usize>], count: usize) -> usize {
        let mut now = old.to_vec();
        let mut inserted = 0;
        for step in steps(old.to_vec(), count) {
            match step {
                Step::Remove(at) => drop(now.remove(at)),
                Step::Insert(i) => {
                    now.insert(i, Some(i));
                    inserted += 1;
                }
            }
        }
        let wanted: Vec<_> = (0..count).map(Some).collect();
        assert_eq!(now, wanted, "from {old:?}");
        inserted
    }

    #[test]
    fn only_changed_tiles_are_touched() {
        let same: Vec<_> = (0..5).map(Some).collect();
        assert_eq!(steps(same, 5), []);
        // One has changed, and one is gone.
        assert_eq!(apply(&[Some(0), None, Some(2)], 3), 1);
        assert_eq!(apply(&[Some(0), None, Some(1)], 2), 0);
        // One is new.
        assert_eq!(apply(&[Some(0), Some(2)], 3), 1);
        // The last one was just played, so it is the first one now, or back.
        assert_eq!(apply(&[Some(1), Some(2), Some(3), Some(0)], 4), 1);
        assert_eq!(apply(&[Some(3), Some(0), Some(1), Some(2)], 4), 1);
    }

    #[test]
    fn every_order_is_reached() {
        assert_eq!(apply(&[], 0), 0);
        assert_eq!(apply(&[None, None], 0), 0);
        // All orders of five old tiles among seven new ones, with a gap.
        for number in 0..7_usize.pow(5) {
            let places: Vec<usize> = (0..5).map(|i| number / 7_usize.pow(i) % 7).collect();
            let is_twice = |i: usize| places[..i].contains(&places[i]);
            if (0..5).any(is_twice) {
                continue;
            }
            let mut old: Vec<_> = places.into_iter().map(Some).collect();
            old.insert(number % 6, None);
            apply(&old, 7);
        }
    }

    #[test]
    #[ignore = "needs a display"]
    fn tiles_stay_while_nothing_about_them_changes() {
        adw::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let folder = host.config_dir.join("games");
        std::fs::create_dir_all(&folder).unwrap();
        for id in ["a", "b", "c"] {
            let text = format!("name='{id}'\nrunner='native'\nexe='/g'");
            std::fs::write(folder.join(format!("{id}.toml")), text).unwrap();
        }
        let mut games: Vec<_> = Library::new(&host).overview().unwrap();
        let three = games.clone();
        let tiles = Tiles::new(&Cache::default(), &Rc::default());
        let show = |games: &[Overview], running: &str| {
            let badge = |g: &Overview| (g.id == running).then_some("Running");
            let games: Vec<_> = games.iter().map(|g| (g.clone(), badge(g))).collect();
            tiles.fill(&Weak::new(), &games);
            let all: Vec<_> = (0..).map_while(|i| tiles.view.child_at_index(i)).collect();
            let names: Vec<_> = all.iter().map(|t| t.widget_name().to_string()).collect();
            let wanted: Vec<_> = games.iter().map(|(g, _)| g.id.clone()).collect();
            assert_eq!(names, wanted);
            all
        };
        let first = show(&games, "");
        assert_eq!(show(&games, ""), first);
        // Only the one that runs is another one, and again when it has ended.
        let running = show(&games, "b");
        assert_eq!((&running[0], &running[2]), (&first[0], &first[2]));
        assert_ne!(running[1], first[1]);
        assert_ne!(show(&games, "")[1], running[1]);

        let scroller = gtk::ScrolledWindow::builder().child(&tiles.view).build();
        let window = gtk::Window::builder().child(&scroller).build();
        window.present();
        let focused = || gtk::prelude::RootExt::focus(&window);
        let wait_focus = |tile: &gtk::FlowBoxChild| {
            wait_for(&tiles.view, Some(tile.clone().upcast()), focused);
        };
        wait_for(&tiles.view, true, || tiles.view.is_mapped());
        // A tile that only moves keeps the focus.
        let second = tiles.view.child_at_index(1).unwrap();
        assert!(second.grab_focus());
        games.swap(1, 2);
        assert_eq!(show(&games, "")[2], second);
        wait_focus(&second);
        games.swap(1, 2);
        show(&games, "");

        games.rotate_right(1);
        let moved = show(&games, "");
        assert_eq!((&moved[0], &moved[1]), (&first[2], &first[0]));
        games[0].name = "another".into();
        let renamed = show(&games, "");
        assert_ne!(renamed[0], moved[0]);
        assert_eq!(renamed[1..], moved[1..]);
        games.remove(1);
        assert_eq!(show(&games, ""), [renamed[0].clone(), renamed[2].clone()]);

        // So does a new tile of the same game, also while another window
        // is in front, such as the game's.
        let last = show(&games, "")[1].clone();
        assert!(last.grab_focus());
        let running = show(&games, &games[1].id)[1].clone();
        assert_ne!(running, last);
        wait_focus(&running);

        // If that game disappears, one near it gets the focus: the next one, or
        // the one before.
        let wait_focus = |id: &str| {
            let name = || focused().map(|w| w.widget_name().to_string());
            wait_for(&tiles.view, Some(id.to_string()), name);
        };
        let start = || {
            let all = show(&three, "");
            all.iter().for_each(|tile| tile.set_visible(true));
            tiles.focus("b");
            wait_focus("b");
        };
        start();
        tiles.update(1, false, None);
        assert!(tiles.refocus());
        wait_focus("c");
        start();
        tiles.update(1, false, None);
        tiles.update(2, false, None);
        assert!(tiles.refocus());
        wait_focus("a");
        start();
        show(&[three[0].clone(), three[2].clone()], "");
        assert!(tiles.refocus());
        wait_focus("c");
        start();
        show(&[], "");
        assert!(!tiles.refocus());
        // Nothing is lost any more.
        assert!(tiles.refocus());

        // A cover that is replaced under the same name.
        let cover = tmp.path().join("cover");
        games[0].cover = Some(cover.clone());
        let missing = show(&games, "");
        std::fs::write(&cover, "").unwrap();
        assert_ne!(show(&games, "")[0], missing[0]);
        tiles.clear();
        assert!(tiles.view.child_at_index(0).is_none());
        show(&games, "");
    }
}
