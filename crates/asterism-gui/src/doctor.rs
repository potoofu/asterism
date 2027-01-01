//! Shows what could keep a game from starting, and offers to repair it.

use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::doctor::{self, Check, Repair, State};
use asterism_core::library::{Library, Scope};
use std::rc::Rc;

pub fn show(owner: &Rc<Window>, id: String) {
    let (host, owner, game) = (owner.host().clone(), owner.clone(), id.clone());
    // This starts some programs to see whether they work.
    let checks = gio::spawn_blocking(move || {
        let game = Library::new(&host).get(&id)?;
        anyhow::Ok(doctor::game(&host, &game))
    });
    glib::spawn_future_local(async move {
        match checks.await {
            Ok(Ok(checks)) => present(&owner, &game, &checks),
            Ok(Err(e)) => owner.show_error("Can't Read the Game", &format!("{e:#}")),
            Err(_) => owner.show_error("Can't Check the Game", "Asterism hit a bug"),
        }
    });
}

fn present(owner: &Rc<Window>, id: &str, checks: &[Check]) {
    let count = |state| checks.iter().filter(|c| c.state == state).count();
    let title = match (count(State::Problem), count(State::Warning)) {
        (0, 0) => "No Problems Found",
        (0, _) => "It Should Start",
        _ => "This Keeps It From Starting",
    };
    let dialog = adw::AlertDialog::new(Some(title), None);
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
            if let Some(repair) = &check.repair {
                row.add_suffix(&button(owner, id, repair, &dialog));
            }
            group.add(&row);
        }
    }
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(400)
        .child(&group)
        .build();
    dialog.set_extra_child(Some(&scrolled));
    dialog.add_response("close", "Close");
    dialog.present(Some(owner.gtk_window()));
}

fn button(owner: &Rc<Window>, id: &str, repair: &Repair, dialog: &adw::AlertDialog) -> gtk::Button {
    let button = gtk::Button::builder()
        .label(match repair {
            Repair::FinishMove(_) => "Finish",
            Repair::ChooseProgram(_) | Repair::ChooseProton(_) => "Choose",
            Repair::DownloadProton(_) => "Download",
            Repair::SetUpRuntime(_) => "Set Up",
        })
        .valign(gtk::Align::Center)
        .build();
    // Weak, because the dialog owns this button, which owns this callback.
    let (owner, dialog) = (Rc::downgrade(owner), dialog.downgrade());
    let (id, repair) = (id.to_string(), repair.clone());
    button.connect_clicked(move |_| {
        if let Some(dialog) = dialog.upgrade() {
            dialog.close();
        }
        if let Some(owner) = owner.upgrade() {
            start(&owner, &id, repair.clone());
        }
    });
    button
}

/// Most of these ask something first.
fn start(owner: &Rc<Window>, id: &str, repair: Repair) {
    match repair {
        Repair::FinishMove(id) => crate::gather::ask(owner, &id),
        Repair::ChooseProgram(id) => choose_program(owner, id),
        Repair::DownloadProton(Some(family)) => {
            crate::proton::choose_version(owner, family, Some(id.into()));
        }
        Repair::DownloadProton(None) => crate::proton::choose_family(owner, Some(id.into())),
        Repair::ChooseProton(Scope::Game(id)) => {
            owner.show_details(id);
            owner.show_tab("Proton");
        }
        Repair::ChooseProton(_) => crate::preferences::show_default_proton(owner),
        Repair::SetUpRuntime(build) => crate::proton::set_up(owner, build),
    }
}

fn choose_program(owner: &Rc<Window>, id: String) {
    // It can have changed since the check.
    match Library::new(owner.host()).get(&id) {
        Ok(game) => {
            let exe = game.exe.map(|exe| owner.host().expand(&exe));
            crate::program::find(owner, id, exe.unwrap_or_default());
        }
        Err(e) => owner.show_error("Can't Read the Game", &format!("{e:#}")),
    }
}
