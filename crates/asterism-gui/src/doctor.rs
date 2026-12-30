//! Shows what could keep a game from starting.

use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::doctor::{self, Check, State};
use asterism_core::library::Library;
use std::rc::Rc;

pub fn show(owner: &Rc<Window>, id: String) {
    let (host, owner) = (owner.host().clone(), owner.clone());
    // This starts some programs to see whether they work.
    let checks = gio::spawn_blocking(move || {
        let game = Library::new(&host).get(&id)?;
        anyhow::Ok(doctor::game(&host, &game))
    });
    glib::spawn_future_local(async move {
        match checks.await {
            Ok(Ok(checks)) => present(&owner, &checks),
            Ok(Err(e)) => owner.show_error("Can't Read the Game", &format!("{e:#}")),
            Err(_) => owner.show_error("Can't Check the Game", "Asterism hit a bug"),
        }
    });
}

fn present(owner: &Rc<Window>, checks: &[Check]) {
    let count = |state| checks.iter().filter(|c| c.state == state).count();
    let title = match (count(State::Problem), count(State::Warning)) {
        (0, 0) => "No Problems Found",
        (0, _) => "It Should Start",
        _ => "This Keeps It From Starting",
    };
    let group = adw::PreferencesGroup::new();
    // The most important ones first.
    for state in [State::Problem, State::Warning, State::Good] {
        for check in checks.iter().filter(|c| c.state == state) {
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(&check.title)
                .subtitle(&check.detail)
                .build();
            let (icon, text) = match state {
                State::Good => ("object-select-symbolic", "Good"),
                State::Warning => ("dialog-warning-symbolic", "Warning"),
                State::Problem => ("dialog-error-symbolic", "Problem"),
            };
            let icon = gtk::Image::builder()
                .icon_name(icon)
                .tooltip_text(text)
                .build();
            row.add_prefix(&icon);
            group.add(&row);
        }
    }
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(400)
        .child(&group)
        .build();
    let dialog = adw::AlertDialog::new(Some(title), None);
    dialog.set_extra_child(Some(&scrolled));
    dialog.add_response("close", "Close");
    dialog.present(Some(owner.gtk_window()));
}
