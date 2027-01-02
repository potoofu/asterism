//! For tests that need a display.

use adw::prelude::*;
use adw::{glib, gtk};
use std::cell::Cell;
use std::fmt::Debug;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Wait until something is as wanted, and check that it stays like that. GTK
/// scrolls and moves the focus with one of the next frames, and some displays only
/// draw one per second. Fails after ten seconds.
pub fn wait_for<T: PartialEq + Debug>(
    widget: &impl IsA<gtk::Widget>,
    wanted: T,
    now: impl Fn() -> T,
) {
    let frames = Rc::new(Cell::new(0));
    let count = frames.clone();
    let tick = widget.add_tick_callback(move |_, _| {
        count.set(count.get() + 1);
        glib::ControlFlow::Continue
    });
    // Otherwise this would wait forever if nothing is drawn at all.
    let wake = glib::timeout_add_local(Duration::from_millis(100), || glib::ControlFlow::Continue);
    let start = Instant::now();
    let mut since = 0;
    while frames.get() < since + 3 && start.elapsed().as_secs() < 10 {
        glib::MainContext::default().iteration(true);
        if now() != wanted {
            since = frames.get();
        }
    }
    tick.remove();
    wake.remove();
    assert_eq!(now(), wanted);
    assert!(frames.get() >= since + 3, "only {} frames", frames.get());
}
