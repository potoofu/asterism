//! Moving a game, its prefix and its saves into one folder.

use crate::add::path_row;
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use asterism_core::gather;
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
            "The game, its prefix and its saves are moved into subfolders of this folder. If \
             they are on different drives, they have to be copied, which can take a while.",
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

/// Move into `<parent>/<id>`, then show the game's page.
pub fn run(owner: &Rc<Window>, id: String, parent: PathBuf) {
    let progress = progress("Moving Files", "Please wait until this is done.");
    progress.present(Some(owner.gtk_window()));
    let done = owner.work(&id, {
        let (host, id) = (owner.host().clone(), id.clone());
        move || gather::gather(&host, &id, &parent)
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        progress.force_close();
        owner.changed();
        owner.show_details(id);
        match result {
            Ok(folder) => owner.toast(&format!("Everything is in {}", folder.display())),
            Err(e) => owner.show_error("Couldn't Move the Files", &format!("{e:#}")),
        }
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
