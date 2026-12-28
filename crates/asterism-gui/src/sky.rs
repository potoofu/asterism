//! The night sky behind every page. It is drawn instead of being an image, so
//! that it fits any window. Which background is shown is up to the CSS, see
//! `look.rs`.

use adw::gtk;
use adw::gtk::cairo::Context;
use adw::prelude::*;

/// The sky is made of squares of this size.
const PIXEL: i32 = 2;

/// Settings are about 600 wide and in the middle. In a smaller window the
/// constellation beside them would end up behind the text.
const DIPPER_NEEDS: (i32, i32) = (980, 480);

/// The Big Dipper, seen from the lower left corner of the window.
const DIPPER: [(i32, i32); 7] = [
    (28, 90),
    (56, 84),
    (82, 68),
    (110, 60),
    (116, 32),
    (162, 28),
    (172, 58),
];

/// Put the sky behind a page.
pub fn behind(page: &impl IsA<gtk::Widget>) -> gtk::Overlay {
    let stars = gtk::DrawingArea::builder()
        .css_classes(["asterism-stars"])
        .build();
    stars.set_draw_func(|area, cr, width, height| {
        draw_stars(cr, area.color(), width, height);
    });
    let dipper = gtk::DrawingArea::builder()
        .css_classes(["asterism-dipper"])
        .can_target(false)
        .build();
    dipper.set_draw_func(|area, cr, width, height| {
        if width >= DIPPER_NEEDS.0 && height >= DIPPER_NEEDS.1 {
            draw_dipper(cr, area.color(), height);
        }
    });
    let sky = gtk::Overlay::builder().child(&stars).build();
    sky.add_overlay(&dipper);
    sky.add_overlay(page);
    // Otherwise the page could be squeezed smaller than it can be.
    sky.set_measure_overlay(page, true);
    sky
}

/// Every cell of a grid may have one star. Its place only depends on the cell,
/// so the stars stay where they are while the window is resized.
fn draw_stars(cr: &Context, color: gtk::gdk::RGBA, width: i32, height: i32) {
    const CELL: i32 = 64;
    for row in 0..=height / CELL {
        // Many stars at the top, few at the bottom.
        let share = 0.95 - 0.8 * f64::from(row * CELL) / f64::from(height.max(1));
        for column in 0..=width / CELL {
            let [exists, x, y, brightness] = random(column, row);
            if exists > share {
                continue;
            }
            let x = column * CELL + (x * f64::from(CELL)) as i32;
            let y = row * CELL + (y * f64::from(CELL)) as i32;
            set_color(cr, color, 0.12 + 0.33 * brightness);
            square(cr, x, y);
            let _ = cr.fill();
        }
    }
}

fn draw_dipper(cr: &Context, color: gtk::gdk::RGBA, height: i32) {
    let stars = DIPPER.map(|(x, y)| (x, height - y));
    set_color(cr, color, 0.4);
    // From star to star, and from the last one back to where the bowl starts.
    for (from, to) in stars.iter().zip(stars[1..].iter().chain([&stars[3]])) {
        let (dx, dy) = (f64::from(to.0 - from.0), f64::from(to.1 - from.1));
        let dots = (dx.hypot(dy) / 8.0) as i32;
        for dot in 1..dots {
            let part = f64::from(dot) / f64::from(dots);
            square(cr, from.0 + (dx * part) as i32, from.1 + (dy * part) as i32);
        }
    }
    let _ = cr.fill();
    set_color(cr, color, 0.9);
    for (x, y) in stars {
        for (dx, dy) in [(0, 0), (-PIXEL, 0), (PIXEL, 0), (0, -PIXEL), (0, PIXEL)] {
            square(cr, x + dx, y + dy);
        }
    }
    let _ = cr.fill();
}

/// Always on the same grid, so that all pixels look equally large.
fn square(cr: &Context, x: i32, y: i32) {
    let snap = |n: i32| f64::from(n / PIXEL * PIXEL);
    let size = f64::from(PIXEL);
    cr.rectangle(snap(x), snap(y), size, size);
}

fn set_color(cr: &Context, color: gtk::gdk::RGBA, opacity: f64) {
    let [red, green, blue] = [color.red(), color.green(), color.blue()].map(f64::from);
    cr.set_source_rgba(red, green, blue, f64::from(color.alpha()) * opacity);
}

/// Four numbers from 0 to 1 that look random but are always the same for a
/// cell. This is the "splitmix64" generator with the cell as its seed.
fn random(column: i32, row: i32) -> [f64; 4] {
    let mut state = (column as u64) << 32 | row as u64;
    [(); 4].map(|()| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        z as f64 / u64::MAX as f64
    })
}
