//! Moving a game, its prefix and its saves into one folder.

use crate::add::path_row;
use crate::downloads::{self, Download, Kind};
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use asterism_core::gather;
use asterism_core::library::Library;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// Ask where to, then move.
pub fn ask(owner: &Rc<Window>, id: &str) {
    let parent = match gather::suggest_parent(owner.host(), id) {
        Ok(parent) => parent,
        Err(e) => return owner.show_error("Can't Move This Game", &format!("{e:#}")),
    };
    let row = path_row("New folder", &parent.join(id));
    let change = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
        .tooltip_text("Choose another place")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    row.add_suffix(&change);
    let group = adw::PreferencesGroup::new();
    group.add(&row);

    let dialog = adw::AlertDialog::new(
        Some("Keep Everything Together?"),
        Some(
            "The game, its prefix and its saves are moved into subfolders of this folder. A \
             game that was installed on drive C of its prefix stays in there. If they are on \
             different drives, they have to be copied, which can take a while.",
        ),
    );
    dialog.set_extra_child(Some(&group));
    dialog.add_responses(&[("cancel", "Cancel"), ("move", "Move")]);
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("move", adw::ResponseAppearance::Suggested);

    let parent = Rc::new(RefCell::new(parent));
    change.connect_clicked({
        // Weak, because the row owns this button, which owns this callback.
        let (owner, parent, row) = (owner.clone(), parent.clone(), row.downgrade());
        let id = id.to_string();
        move |_| {
            let (owner, parent, row) = (owner.clone(), parent.clone(), row.clone());
            let id = id.clone();
            glib::spawn_future_local(async move {
                let picker = gtk::FileDialog::builder().title("Move To").build();
                if let Ok(chosen) = picker.select_folder_future(Some(owner.gtk_window())).await
                    && let Some(path) = chosen.path()
                    && let Some(row) = row.upgrade()
                {
                    row.set_subtitle(&path.join(&id).display().to_string());
                    parent.replace(path);
                }
            });
        }
    });
    let window = owner.gtk_window().clone();
    let (owner, id) = (owner.clone(), id.to_string());
    dialog.connect_response(Some("move"), move |_, _| {
        run(&owner, id.clone(), parent.borrow().clone());
    });
    dialog.present(Some(&window));
}

/// Ask, then put a game back on drive C, in the same common folder.
pub fn ask_put_back(owner: &Rc<Window>, id: &str) {
    let parent = match gather::suggest_parent(owner.host(), id) {
        Ok(parent) => parent,
        Err(e) => return owner.show_error("Can't Move This Game", &format!("{e:#}")),
    };
    let dialog = adw::AlertDialog::new(
        Some("Put the Game Back?"),
        Some(
            "The game moves back to where its setup program put it, inside its prefix. If it \
             can't update itself, this may help.\n\nAfter that you can't reset the prefix \
             anymore, because the game would be deleted, too.",
        ),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("move", "Move")]);
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("move", adw::ResponseAppearance::Suggested);
    let window = owner.gtk_window().clone();
    let (owner, id) = (owner.clone(), id.to_string());
    dialog.connect_response(Some("move"), move |_, _| {
        run(&owner, id.clone(), parent.clone());
    });
    dialog.present(Some(&window));
}

/// Move into `<parent>/<id>` in the background.
pub fn run(owner: &Rc<Window>, id: String, parent: PathBuf) {
    move_game(owner, id, parent, false);
}

/// The same for a game that was just installed, and that is what it says then.
pub fn run_for_new(owner: &Rc<Window>, id: String, parent: PathBuf) {
    move_game(owner, id, parent, true);
}

fn move_game(owner: &Rc<Window>, id: String, parent: PathBuf, new: bool) {
    if owner.is_busy(&id) {
        let text = "Not possible while the game is running or being changed.";
        return owner.show_error("Can't Move This Game", text);
    }
    let game = Library::new(owner.host()).get(&id);
    let name = game.map_or_else(|_| id.clone(), |game| game.name);
    let task = Download::of_kind(Kind::Move, &id, &name, Vec::new());
    downloads::start(owner, &task);
    let done = owner.work(&id, {
        let (host, id) = (owner.host().clone(), id.clone());
        move || gather::gather(&host, &id, &parent)
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        owner.changed();
        owner.reopen(&id);
        if let Ok(moved) = &result
            && let Some(folder) = &moved.copy_in
        {
            let text = format!("{}.", gather::copy_text(folder));
            owner.show_error("A Copy May Be Left", &text);
        }
        match result {
            Ok(_) if new => owner.toast_new_game(&name, &id),
            Ok(moved) => owner.toast(&format!("{name} is in {}", moved.folder.display())),
            Err(e) => owner.show_error(&format!("Couldn't Move {name}"), &format!("{e:#}")),
        }
        downloads::end(&owner, &task);
    });
}

/// A dialog that stays until `force_close`, so that Escape can't interrupt.
pub fn progress(title: &str, text: &str) -> adw::AlertDialog {
    let spinner = gtk::Spinner::builder()
        .spinning(true)
        .width_request(32)
        .height_request(32)
        .build();
    let dialog = adw::AlertDialog::new(Some(title), Some(text));
    dialog.set_extra_child(Some(&spinner));
    dialog.set_can_close(false);
    dialog
}
