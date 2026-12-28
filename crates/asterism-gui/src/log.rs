//! Shows what a game printed the last time it ran.

use crate::sky;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::library::Library;
use asterism_core::log;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

/// Showing more would make GTK slow. The button for the file leads to the rest.
const SHOWN: u64 = 1_000_000;

pub fn show(owner: &Rc<Window>, id: String) {
    let path = log::path(owner.host(), &id);
    if !path.is_file() {
        return owner.toast("There is no log yet. It is written when the game runs");
    }
    let name = Library::new(owner.host()).get(&id).map(|g| g.name);

    let text = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    let scroller = gtk::ScrolledWindow::builder().child(&text).build();
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy all. It contains file paths, and so maybe your name")
        .build();
    let file = gtk::Button::builder()
        .icon_name("document-open-symbolic")
        .tooltip_text("Open the file")
        .build();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new("Log", &name.unwrap_or(id))));
    header.pack_end(&file);
    header.pack_end(&copy);
    let view = adw::ToolbarView::builder().content(&scroller).build();
    view.add_top_bar(&header);
    let page = adw::NavigationPage::new(&sky::behind(&view), "Log");

    copy.connect_clicked({
        let (owner, buffer) = (Rc::downgrade(owner), text.buffer());
        move |button| {
            let (start, end) = buffer.bounds();
            button
                .clipboard()
                .set_text(&buffer.text(&start, &end, false));
            if let Some(owner) = owner.upgrade() {
                owner.toast("Copied");
            }
        }
    });
    file.connect_clicked({
        let (owner, path) = (Rc::downgrade(owner), path.clone());
        move |_| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
            let window = owner.gtk_window().clone();
            launcher.launch(Some(&window), gio::Cancellable::NONE, move |result| {
                if let Err(e) = result {
                    owner.show_error("Couldn't Open It", &e.to_string());
                }
            });
        }
    });

    // Follow a game that is running. Ends together with the page.
    let shown = Cell::new(None);
    let refresh = {
        let (text, scroller) = (text.downgrade(), scroller.downgrade());
        move || {
            let (Some(text), Some(scroller)) = (text.upgrade(), scroller.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let state = path.metadata().ok();
            let state = state.map(|m| (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
            if state == shown.get() {
                return glib::ControlFlow::Continue;
            }
            let bar = scroller.vadjustment();
            // Stay where the user has scrolled to, or else at the end.
            let at_end =
                shown.get().is_none() || bar.value() + bar.page_size() >= bar.upper() - 40.0;
            let before = bar.value();
            shown.set(state);
            text.buffer()
                .set_text(&log::end(&path, SHOWN).unwrap_or_else(|e| format!("{e:#}")));
            if at_end {
                // Unlike a position in pixels, this waits until GTK knows the
                // height of the text.
                let buffer = text.buffer();
                let end = buffer.create_mark(None, &buffer.end_iter(), false);
                text.scroll_to_mark(&end, 0.0, true, 0.0, 1.0);
            } else {
                // GTK only knows the new height a moment later.
                glib::timeout_add_local_once(Duration::from_millis(50), move || {
                    bar.set_value(before);
                });
            }
            glib::ControlFlow::Continue
        }
    };
    refresh();
    glib::timeout_add_local(Duration::from_secs(1), refresh);
    owner.show_page(&page);
}
