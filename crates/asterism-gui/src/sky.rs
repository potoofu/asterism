//! The night sky behind every page. It is drawn instead of being an image, so
//! that it fits any window. Which background is shown is up to the CSS, see
//! `look.rs`.

use adw::gtk::graphene;
use adw::prelude::*;
use adw::subclass::prelude::ObjectSubclassIsExt;
use adw::{gdk, glib, gtk};
use asterism_core::view::Constellation;
use std::cell::Cell;
use std::f64::consts::TAU;
use std::time::{Duration, Instant};

/// The sky is made of squares of this size.
const PIXEL: i32 = 2;

thread_local! {
    /// A static variable, but one per thread, so it needs no lock.
    static TWINKLING: Cell<bool> = const { Cell::new(false) };
}

/// Settings are about 600 wide and in the middle. In a smaller window the
/// constellation beside them would end up behind the text.
const CONSTELLATION_NEEDS: (i32, i32) = (980, 480);

/// The area for a constellation, in the lower right corner of the window. On
/// the left it would be below the sidebar.
const SHAPE_WIDTH: i32 = 200;

struct Shape {
    /// Measured from the lower left corner of an area that is `SHAPE_WIDTH` wide.
    stars: &'static [(i32, i32)],
    /// Which stars are connected, by their place in `stars`.
    lines: &'static [(usize, usize)],
}

/// Calculated from the positions of the real stars.
fn shape(constellation: Constellation) -> Shape {
    match constellation {
        Constellation::BigDipper => Shape {
            stars: &[
                (28, 90),
                (56, 84),
                (82, 68),
                (110, 60),
                (116, 32),
                (162, 28),
                (172, 58),
            ],
            lines: &[(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6), (6, 3)],
        },
        Constellation::Orion => Shape {
            stars: &[
                (68, 138),
                (116, 130),
                (90, 78),
                (98, 82),
                (104, 88),
                (80, 28),
                (132, 38),
                (100, 154),
            ],
            lines: &[
                (7, 0),
                (7, 1),
                (0, 2),
                (1, 4),
                (2, 3),
                (3, 4),
                (2, 5),
                (4, 6),
                (5, 6),
            ],
        },
        Constellation::Cassiopeia => Shape {
            stars: &[(172, 64), (128, 28), (102, 74), (60, 70), (28, 116)],
            lines: &[(0, 1), (1, 2), (2, 3), (3, 4)],
        },
        Constellation::Cygnus => Shape {
            stars: &[
                (54, 154),
                (78, 116),
                (116, 78),
                (160, 28),
                (40, 72),
                (128, 152),
            ],
            lines: &[(0, 1), (1, 2), (2, 3), (4, 1), (1, 5)],
        },
        Constellation::Lyra => Shape {
            stars: &[
                (128, 106),
                (110, 118),
                (110, 92),
                (84, 82),
                (72, 28),
                (96, 36),
            ],
            lines: &[(0, 1), (1, 2), (2, 0), (2, 3), (3, 4), (4, 5), (5, 2)],
        },
        Constellation::Leo => Shape {
            stars: &[
                (172, 86),
                (164, 96),
                (138, 82),
                (134, 66),
                (150, 52),
                (148, 28),
                (72, 46),
                (28, 44),
                (74, 70),
            ],
            lines: &[
                (0, 1),
                (1, 2),
                (2, 3),
                (3, 4),
                (4, 5),
                (5, 6),
                (6, 7),
                (7, 8),
                (8, 3),
                (6, 8),
            ],
        },
        Constellation::Scorpius => Shape {
            stars: &[
                (156, 154),
                (160, 138),
                (160, 118),
                (124, 120),
                (114, 110),
                (98, 78),
                (96, 58),
                (94, 34),
                (76, 30),
                (52, 28),
                (40, 42),
                (52, 60),
            ],
            lines: &[
                (0, 1),
                (1, 2),
                (1, 3),
                (3, 4),
                (4, 5),
                (5, 6),
                (6, 7),
                (7, 8),
                (8, 9),
                (9, 10),
                (10, 11),
            ],
        },
        Constellation::SouthernCross => Shape {
            stars: &[(108, 28), (100, 118), (68, 78), (132, 92)],
            lines: &[(0, 1), (2, 3)],
        },
        Constellation::SummerTriangle => Shape {
            stars: &[(138, 132), (62, 154), (90, 28)],
            lines: &[(0, 1), (1, 2), (2, 0)],
        },
    }
}

/// The CSS class of the widget that draws it.
pub fn class(constellation: Constellation) -> String {
    format!("asterism-{}", constellation.key())
}

/// Put the sky behind a page.
pub fn behind(page: &impl IsA<gtk::Widget>) -> gtk::Overlay {
    let start = Instant::now();
    let stars = Canvas::new("asterism-stars", move |canvas, snapshot| {
        // Without a time the stars stand still.
        let time = twinkles(canvas).then(|| start.elapsed().as_secs_f64());
        draw_stars(canvas, snapshot, time);
    });
    redraw_regularly(&stars);
    let sky = gtk::Overlay::builder().child(&stars).build();
    for constellation in Constellation::ALL {
        let canvas = Canvas::new(&class(constellation), move |canvas, snapshot| {
            let (width, height) = CONSTELLATION_NEEDS;
            if canvas.width() >= width && canvas.height() >= height {
                draw_constellation(canvas, snapshot, &shape(constellation));
            }
        });
        canvas.add_css_class("asterism-constellation");
        sky.add_overlay(&canvas);
    }
    sky.add_overlay(page);
    // Otherwise the page could be squeezed smaller than it can be.
    sky.set_measure_overlay(page, true);
    sky
}

/// Called when the settings change.
pub fn set_twinkling(on: bool) {
    TWINKLING.set(on);
}

fn twinkles(canvas: &Canvas) -> bool {
    TWINKLING.get() && canvas.settings().is_gtk_enable_animations()
}

/// Ten times a second, but only while the window is in use, so that it takes
/// nothing away from a running game.
fn redraw_regularly(canvas: &Canvas) {
    let canvas = canvas.downgrade();
    let mut twinkled = false;
    glib::timeout_add_local(Duration::from_millis(100), move || {
        // The page was closed.
        let Some(canvas) = canvas.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let twinkle = twinkles(&canvas);
        let window = canvas.root().and_downcast::<gtk::Window>();
        let used = canvas.is_mapped() && window.is_some_and(|w| w.is_active());
        // Once more after switching it off, to draw them standing still.
        if (twinkle && used) || twinkled != twinkle {
            canvas.queue_draw();
        }
        twinkled = twinkle;
        glib::ControlFlow::Continue
    });
}

/// Every cell of a grid may have one star. Its place only depends on the cell,
/// so the stars stay where they are while the window is resized.
fn draw_stars(canvas: &Canvas, snapshot: &gtk::Snapshot, time: Option<f64>) {
    const CELL: i32 = 64;
    let (width, height) = (canvas.width(), canvas.height());
    let color = canvas.color();
    // Many stars at the top and none further down, where they would be too busy.
    let end = f64::from(height) * 0.4;
    for row in 0..=height / CELL {
        let share = 0.95 * (1.0 - f64::from(row * CELL) / end);
        for column in 0..=width / CELL {
            let [exists, x, y, brightness, pace] = random(column, row);
            if exists > share {
                continue;
            }
            let x = column * CELL + (x * f64::from(CELL)) as i32;
            let y = row * CELL + (y * f64::from(CELL)) as i32;
            let light = time.map_or(1.0, |time| {
                // Each star fades at its own pace, between 0.3 and 1.
                let seconds_per_round = 3.0 + 6.0 * pace;
                let start = 100.0 * pace;
                0.65 + 0.35 * ((time + start) / seconds_per_round * TAU).cos()
            });
            let color = faded(color, (0.12 + 0.33 * brightness) * light);
            square(snapshot, &color, x, y);
        }
    }
}

fn draw_constellation(canvas: &Canvas, snapshot: &gtk::Snapshot, shape: &Shape) {
    let (left, bottom) = (canvas.width() - SHAPE_WIDTH, canvas.height());
    let star = |i: usize| (left + shape.stars[i].0, bottom - shape.stars[i].1);
    let color = faded(canvas.color(), 0.4);
    for (from, to) in shape.lines {
        let (from, to) = (star(*from), star(*to));
        let (dx, dy) = (f64::from(to.0 - from.0), f64::from(to.1 - from.1));
        let dots = (dx.hypot(dy) / 8.0) as i32;
        for dot in 1..dots {
            let part = f64::from(dot) / f64::from(dots);
            let (x, y) = ((dx * part) as i32, (dy * part) as i32);
            square(snapshot, &color, from.0 + x, from.1 + y);
        }
    }
    let color = faded(canvas.color(), 0.9);
    for (x, y) in (0..shape.stars.len()).map(star) {
        for (dx, dy) in [(0, 0), (-PIXEL, 0), (PIXEL, 0), (0, -PIXEL), (0, PIXEL)] {
            square(snapshot, &color, x + dx, y + dy);
        }
    }
}

/// Always on the same grid, so that all pixels look equally large.
fn square(snapshot: &gtk::Snapshot, color: &gdk::RGBA, x: i32, y: i32) {
    let snap = |n: i32| (n / PIXEL * PIXEL) as f32;
    let size = PIXEL as f32;
    snapshot.append_color(color, &graphene::Rect::new(snap(x), snap(y), size, size));
}

fn faded(color: gdk::RGBA, opacity: f64) -> gdk::RGBA {
    color.with_alpha(color.alpha() * opacity as f32)
}

/// Five numbers from 0 to 1 that look random but are always the same for a
/// cell. This is the "splitmix64" generator with the cell as its seed.
fn random(column: i32, row: i32) -> [f64; 5] {
    let mut state = (column as u64) << 32 | row as u64;
    [(); 5].map(|()| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        z as f64 / u64::MAX as f64
    })
}

type Draw = Box<dyn Fn(&Canvas, &gtk::Snapshot)>;

glib::wrapper! {
    /// A widget that only draws. GTK's `DrawingArea` makes an image of its
    /// whole size, which is slow to send to the graphics card again and again.
    pub struct Canvas(ObjectSubclass<imp::Canvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Canvas {
    pub fn new(class: &str, draw: impl Fn(&Canvas, &gtk::Snapshot) + 'static) -> Self {
        let canvas: Self = glib::Object::new();
        canvas.imp().draw.replace(Some(Box::new(draw)));
        canvas.add_css_class(class);
        canvas.set_can_target(false);
        canvas
    }
}

/// What GTK needs for a class of our own. In C# this would be
/// `class Canvas : Widget` with `override void Snapshot(...)`.
mod imp {
    use adw::subclass::prelude::*;
    use adw::{glib, gtk};
    use std::cell::RefCell;

    #[derive(Default)]
    pub struct Canvas {
        pub draw: RefCell<Option<super::Draw>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Canvas {
        const NAME: &'static str = "AsterismCanvas";
        type Type = super::Canvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Canvas {}

    impl WidgetImpl for Canvas {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(draw) = &*self.draw.borrow() {
                draw(&self.obj(), snapshot);
            }
        }
    }
}
