//! The scorpion at the bottom of the sidebar. It blinks, hops when the mouse is
//! on it (see hover.css), and sleeps while a game runs.

use crate::sky::Canvas;
use adw::prelude::*;
use adw::{gdk, glib, gtk};
use gtk::{graphene, gsk};
use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::time::Duration;

/// How large the scorpion is on screen. This makes one letter of the first two
/// drawings 4 large. Four times a screen scale of 1.25, 1.5 or 1.75 is a whole
/// number, so all pixels look equally large.
const SIZE: usize = 64;

/// The icon, see data/io.github.potoofu.Asterism.svg. Letters are colors, see `color`.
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

/// The scorpion of artwork/night-light-icon.svg, without the sky behind it. Its
/// eyes are always closed; the "z" is only there while a game runs.
const SLEEPY: [&str; 32] = [
    "................................",
    "................................",
    "..zzzzzzzz......m...............",
    "..zzzzzzzz.....mym..............",
    "......zz.......mym..............",
    "......zz....mmmyyymmm...........",
    "....zz......myywwyysm...........",
    "....zz.......mywyysm.mmm........",
    "..zzzzzzzz....myyym.mlllm.......",
    "..zzzzzzzz...myymysmlcccdm......",
    ".............msm.msmccccdm......",
    "..............m...mmdcccdmmm....",
    "....................mdddmlldm...",
    ".....................mmmcccdm...",
    ".........mmmmmmmm.....mccccdm...",
    ".......mmllllllllmm...mdddddm...",
    "......mllccccccccllm...mmmmmm...",
    ".....mlcccccccccccclm..mlcccdm..",
    "....mlcccccccccccccclm.mccccdm..",
    "...mlcmcccmccccmcccmcdmmccccdm..",
    "...mcccmmmccccccmmmccdmmmcccdm..",
    "...mcccccccccccccccccdmllmddm...",
    "...mppccccccmcmcccccppmccdmmm...",
    "...mdccccccccmcccccccdmccdmdm...",
    "....mdmmcmccccccmcmmdmcccdmdm...",
    ".....mldmlmccccmdmdlmccccdmdm...",
    "....mldmmcdmccmldmmcdmcccdmm....",
    "....mccmmcdmddmccmmcdmcddmm.....",
    "....mccllcdmmmmccllcdmdmm.......",
    "....mdccccdmmmmdccccdmm.........",
    ".....mddddm....mddddm...........",
    "......mmmm......mmmm............",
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
    /// Use the drawing that always has its eyes closed.
    sleepy: Cell<bool>,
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
        canvas.set_size_request(SIZE as i32, SIZE as i32);
        let widget = gtk::Button::builder()
            .child(&canvas)
            // Otherwise it would get a frame when coming back from the page it opens.
            .can_focus(false)
            .halign(gtk::Align::Start)
            .margin_start(10)
            .margin_top(8)
            .margin_bottom(8)
            .css_classes(["flat", "asterism-pet"])
            .action_name("app.preferences")
            .action_target(&"About".to_variant())
            .build();
        // Without a text or tooltip, screen readers would have no name for it.
        widget.update_property(&[gtk::accessible::Property::Label("About Asterism")]);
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

    pub fn set_sleepy(&self, sleepy: bool) {
        if self.state.sleepy.replace(sleepy) != sleepy {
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

/// As one enlarged image: between single squares, gaps would show on a scaled screen.
fn draw(snapshot: &gtk::Snapshot, state: &State) {
    let (asleep, other) = (state.asleep.get(), state.other_picture.get());
    let picture: &[&str] = match (state.sleepy.get(), asleep) {
        (true, _) => &SLEEPY,
        (false, true) => &ASLEEP,
        (false, false) => &AWAKE,
    };
    let mut bytes = Vec::new();
    for (y, line) in picture.iter().enumerate() {
        for (x, letter) in line.chars().enumerate() {
            let letter = match letter {
                'z' if other || !asleep => '.',
                // Closed: only the lower half of the eye is left.
                'e' if other && picture[y + 1].as_bytes()[x] == b'e' => 'c',
                letter => letter,
            };
            bytes.extend(color(letter).unwrap_or([0; 4]));
        }
    }
    let size = picture.len();
    let image = gdk::MemoryTexture::new(
        size as i32,
        size as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(bytes),
        size * 4,
    );
    let side = SIZE as f32;
    let area = graphene::Rect::new(0.0, 0.0, side, side);
    // "Nearest" keeps the edges of the pixels sharp.
    snapshot.append_scaled_texture(&image, gsk::ScalingFilter::Nearest, &area);
}

/// Red, green, blue and opacity.
fn color(letter: char) -> Option<[u8; 4]> {
    let [red, green, blue] = match letter {
        'c' => [0xc9, 0x85, 0x52],
        'd' => [0x98, 0x57, 0x33],
        'e' | 'm' => [0x2b, 0x16, 0x20],
        'l' => [0xea, 0xb0, 0x7c],
        'p' => [0xe8, 0x78, 0x6c],
        's' => [0xf6, 0xbd, 0x55],
        'w' => [0xff, 0xff, 0xff],
        'y' => [0xff, 0xe7, 0xa3],
        'z' => [0x8f, 0xc1, 0xe3],
        _ => return None,
    };
    Some([red, green, blue, 0xff])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawings_are_square_and_use_known_colors() {
        for picture in [&AWAKE[..], &ASLEEP, &SLEEPY] {
            assert_eq!(SIZE % picture.len(), 0);
            for line in picture {
                assert_eq!(line.len(), picture.len(), "{line}");
                assert!(line.chars().all(|c| c == '.' || color(c).is_some()));
            }
        }
    }
}
