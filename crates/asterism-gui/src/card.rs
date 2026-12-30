//! Cards that open below a button in the header, and stay within the window.

use crate::scale::scaled;
use adw::prelude::*;
use adw::{glib, gtk};
use std::time::Duration;

/// Between a card and the edge of the window.
const GAP: i32 = 6;

/// The little arrow between a button and its card.
const ARROW: i32 = 12;

/// While a card is open.
const INTERVAL: Duration = Duration::from_millis(200);

/// A card would be centered below its button and as high as it wants, which can
/// be outside of the window. So move it to the side as far as necessary, and let
/// its list scroll if there is little space.
pub fn keep_inside(button: &gtk::MenuButton, list: &gtk::ScrolledWindow) {
    list.set_max_content_height(scaled(400));
    let list = list.downgrade();
    let place = move |button: &gtk::MenuButton| {
        if let (Some(card), Some(list), Some(window)) =
            (button.popover(), list.upgrade(), button.root())
        {
            fit(button, &card, &list, &window);
        }
    };
    // Before it opens, so that it doesn't jump.
    button.set_create_popup_func(place.clone());
    // The window can change its size, and the button its place.
    let weak = button.downgrade();
    if let Some(card) = button.popover() {
        card.connect_map(move |_| {
            let (weak, place) = (weak.clone(), place.clone());
            glib::timeout_add_local(INTERVAL, move || {
                let button = weak.upgrade().filter(|button| {
                    let card = button.popover();
                    card.is_some_and(|card| card.is_mapped())
                });
                let Some(button) = button else {
                    return glib::ControlFlow::Break;
                };
                place(&button);
                glib::ControlFlow::Continue
            });
        });
    }
}

fn fit(
    button: &gtk::MenuButton,
    card: &gtk::Popover,
    list: &gtk::ScrolledWindow,
    window: &gtk::Root,
) {
    let Some(place) = button.compute_bounds(window) else {
        return;
    };
    // A hidden card has no size, but what is in it does. The parent of the
    // child is the visible box of the card, with its padding.
    let Some(content) = card.child().and_then(|child| child.parent()) else {
        return;
    };
    let (_, width, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
    let (_, height, _, _) = content.measure(gtk::Orientation::Vertical, -1);
    let (_, list_height, _, _) = list.measure(gtk::Orientation::Vertical, -1);

    let center = (place.x() + place.width() / 2.0) as i32;
    card.set_offset(shift(center, width, window.width()), 0);

    let bottom = (place.y() + place.height()) as i32;
    let space = window.height() - bottom - ARROW - GAP - (height - list_height);
    // One entry has to be visible in any case.
    list.set_max_content_height(space.clamp(scaled(80), scaled(400)));
}

/// How far to move a card, so that it is not outside of the window.
fn shift(center: i32, width: i32, window: i32) -> i32 {
    let left = center - width / 2;
    // The left edge is more important if there is no space for both.
    left.min(window - GAP - width).max(GAP) - left
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_stay_in_the_window() {
        assert_eq!(shift(500, 300, 1000), 0);
        assert_eq!(shift(900, 300, 1000), -56);
        assert_eq!(shift(50, 300, 1000), 106);
        assert_eq!(shift(100, 300, 200), 56);
    }
}
