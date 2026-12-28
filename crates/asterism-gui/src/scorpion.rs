//! The scorpion at the bottom of the sidebar. It blinks, hops when the mouse is
//! on it (see hover.css), and sleeps while a game runs.

use crate::sky::Canvas;
use adw::prelude::*;
use adw::{gdk, glib, gtk};
use gtk::graphene;
use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::time::Duration;

/// How large one letter of the drawings below is on screen.
const PIXEL: f32 = 3.0;

/// The icon, see data/dev.asterism.Asterism.svg. Letters are colors, see `color`.
const AWAKE: [&str; 16] = [
    "........s.......",
    ".......sss.cc...",
    "........s.cccc..",
    "............ccc.",
    "c.c......c.c.cc.",
    "ccc......ccc.cc.",
    ".c........c..cc.",
    ".c.cccccc.c.ccc.",
    ".cccccccccccccc.",
    "..ceccccecccccc.",
    "..ceccccecccccc.",
    "..pccmmccpcccc..",
    "..cccccccccccc..",
    "...cccccccccc...",
    "...d.d..d.d.d...",
    "................",
];

/// "e" is an eye that is open, "z" is only there half of the time.
const ASLEEP: [&str; 16] = [
    ".zzzz...........",
    "...z............",
    "..z.............",
    ".zzzz...s..cc...",
    ".......sss.ccc..",
    "........s...ccc.",
    ".............cc.",
    ".............cc.",
    "...cccccc....cc.",
    "..cccccccccc.cc.",
    "..ccccccccccccc.",
    "..mmccmmccccccc.",
    "..pccccccpccccc.",
    "..cccccccccccc..",
    "ccc.cccccc.ccc..",
    "c.c........c.c..",
];

pub struct Scorpion {
    pub widget: gtk::Button,
    canvas: Canvas,
    state: Rc<State>,
}

/// Shared with the function that draws.
#[derive(Default)]
struct State {
    asleep: Cell<bool>,
    /// Eyes closed for a moment when awake, no "z" when asleep.
    other_picture: Cell<bool>,
}

impl Scorpion {
    pub fn new() -> Rc<Self> {
        let state = Rc::new(State::default());
        let canvas = Canvas::new("asterism-scorpion", {
            let state = state.clone();
            move |_, snapshot| draw(snapshot, &state)
        });
        let size = AWAKE.len() as i32 * PIXEL as i32;
        canvas.set_size_request(size, size);
        let widget = gtk::Button::builder()
            .child(&canvas)
            .tooltip_text("About Asterism")
            .halign(gtk::Align::Start)
            .margin_start(10)
            .margin_top(8)
            .margin_bottom(8)
            .css_classes(["flat", "asterism-pet"])
            .action_name("app.preferences")
            .action_target(&"About".to_variant())
            .build();
        let this = Rc::new(Self {
            widget,
            canvas,
            state,
        });
        wait(Rc::downgrade(&this), 4000);
        this
    }

    pub fn set_asleep(&self, asleep: bool) {
        if self.state.asleep.replace(asleep) != asleep {
            self.state.other_picture.set(false);
            if asleep {
                self.widget.add_css_class("asleep");
            } else {
                self.widget.remove_css_class("asleep");
            }
            self.canvas.queue_draw();
        }
    }

    /// Show the other picture, if anyone can see it. Returns for how long.
    fn next(&self) -> u64 {
        let window = self.widget.root().and_downcast::<gtk::Window>();
        let visible = self.widget.is_mapped() && window.is_some_and(|w| w.is_active());
        let other = &self.state.other_picture;
        // Always end with the main picture, never with closed eyes.
        let show = visible && self.widget.settings().is_gtk_enable_animations() && !other.get();
        if other.replace(show) != show {
            self.canvas.queue_draw();
        }
        match (self.state.asleep.get(), show) {
            (true, _) => 1200,
            (false, true) => 150,
            (false, false) => 4000,
        }
    }
}

/// Like `await Task.Delay(...)` in a loop that ends with the scorpion.
fn wait(scorpion: Weak<Scorpion>, milliseconds: u64) {
    glib::timeout_add_local_once(Duration::from_millis(milliseconds), move || {
        if let Some(this) = scorpion.upgrade() {
            wait(scorpion, this.next());
        }
    });
}

fn draw(snapshot: &gtk::Snapshot, state: &State) {
    let (asleep, other) = (state.asleep.get(), state.other_picture.get());
    let picture = if asleep { ASLEEP } else { AWAKE };
    for (y, line) in picture.iter().enumerate() {
        for (x, letter) in line.chars().enumerate() {
            let letter = match letter {
                'z' if other => '.',
                // Closed: only the lower half of the eye is left.
                'e' if other && picture[y + 1].as_bytes()[x] == b'e' => 'c',
                letter => letter,
            };
            if let Some(color) = color(letter) {
                let (x, y) = (x as f32 * PIXEL, y as f32 * PIXEL);
                snapshot.append_color(&color, &graphene::Rect::new(x, y, PIXEL, PIXEL));
            }
        }
    }
}

fn color(letter: char) -> Option<gdk::RGBA> {
    let hex = match letter {
        'c' => "#c98552",
        'd' => "#985733",
        'e' | 'm' => "#2b1620",
        'p' => "#e8786c",
        's' => "#f6bd55",
        'z' => "#8fc1e3",
        _ => return None,
    };
    gdk::RGBA::parse(hex).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawings_are_square_and_use_known_colors() {
        for picture in [AWAKE, ASLEEP] {
            for line in picture {
                assert_eq!(line.len(), picture.len(), "{line}");
                assert!(line.chars().all(|c| c == '.' || color(c).is_some()));
            }
        }
    }
}
