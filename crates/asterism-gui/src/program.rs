//! Choosing the program that starts a game, from those in its folder.

use crate::add::{close, form};
use crate::game_page::info_row;
use crate::gather;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::library::Library;
use asterism_core::programs;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Long enough for any game; the likely ones are at the top.
pub const MOST: usize = 30;

/// One of the programs to choose from.
pub struct Choice {
    pub program: PathBuf,
    pub title: String,
    pub subtitle: String,
}

/// A row for each program, of which one can be active. The first one is at the
/// start; `choose` hears about every other choice.
pub fn list(group: &adw::PreferencesGroup, choices: Vec<Choice>, choose: impl Fn(&Path) + 'static) {
    let choose = Rc::new(choose);
    let mut first: Option<gtk::CheckButton> = None;
    for choice in choices {
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        // Buttons in a group turn each other off.
        check.set_group(first.as_ref());
        check.set_active(first.is_none());
        first.get_or_insert(check.clone());
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&choice.title);
        row.set_subtitle(&choice.subtitle);
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        group.add(&row);
        let choose = choose.clone();
        check.connect_toggled(move |check| {
            if check.is_active() {
                choose(&choice.program);
            }
        });
    }
}

/// A button below the list, for a program that isn't in it.
pub fn other_button(
    owner: &Rc<Window>,
    folder: PathBuf,
    choose: impl Fn(PathBuf) + 'static,
) -> gtk::Button {
    let button = gtk::Button::builder()
        .label("Another Program")
        .halign(gtk::Align::Center)
        .margin_top(12)
        .build();
    let (owner, choose) = (owner.clone(), Rc::new(choose));
    button.connect_clicked(move |_| {
        let (owner, choose, folder) = (owner.clone(), choose.clone(), folder.clone());
        glib::spawn_future_local(async move {
            let picker = gtk::FileDialog::builder()
                .title("Choose the Game's Program")
                .initial_folder(&gio::File::for_path(folder))
                .build();
            // An error here only means that the dialog was cancelled.
            if let Ok(file) = picker.open_future(Some(owner.gtk_window())).await
                && let Some(path) = file.path()
            {
                choose(path);
            }
        });
    });
    button
}

/// The program that starts the game, with a button to choose another one.
pub fn row(owner: &Rc<Window>, id: &str, exe: &Path) -> adw::ActionRow {
    let row = info_row("Program", &exe.display().to_string());
    let change = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
        .tooltip_text("Choose another program")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    row.add_suffix(&change);
    // Weak, because the window owns this page.
    let (owner, id, exe) = (Rc::downgrade(owner), id.to_string(), exe.to_path_buf());
    change.connect_clicked(move |_| {
        if let Some(owner) = owner.upgrade() {
            find(&owner, id.clone(), exe.clone());
        }
    });
    row
}

/// Look for the programs again, as after installing the game. `current` may be
/// missing.
pub fn find(owner: &Rc<Window>, id: String, current: PathBuf) {
    if owner.is_busy(&id) {
        let text = "Not possible while the game is running.";
        return owner.show_error("Can't Change This Now", text);
    }
    let progress = gather::progress("Looking for the Game's Programs", "");
    progress.present(Some(owner.gtk_window()));
    // Large games have many files, maybe on a slow drive.
    let found = gio::spawn_blocking({
        let (host, id, current) = (owner.host().clone(), id.clone(), current.clone());
        move || {
            let game = Library::new(&host).get(&id)?;
            let mut found = programs::of_game(&host, &game)?;
            // The one in use comes first, even if it wouldn't be found.
            let real = current.canonicalize().ok();
            found.retain(|p| *p != current && (real.is_none() || p.canonicalize().ok() != real));
            found.insert(0, current);
            found.truncate(MOST);
            anyhow::Ok(found)
        }
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let found = found.await;
        progress.force_close();
        match found {
            Ok(Ok(programs)) => choose(&owner, id, current, programs),
            Ok(Err(e)) => owner.show_error("Can't Change the Program", &format!("{e:#}")),
            Err(_) => owner.show_error("Can't Change the Program", "Asterism hit a bug"),
        }
    });
}

fn choose(owner: &Rc<Window>, id: String, current: PathBuf, programs: Vec<PathBuf>) {
    let group = adw::PreferencesGroup::builder()
        .description(match programs.len() {
            1 => "No other program was found in the game's folder.",
            _ => "Which of these programs starts the game? The likely ones are at the top.",
        })
        .build();
    let (dialog, confirm) = form("Choose the Program", "Use", &[&group]);
    confirm.set_sensitive(false);
    let folder = common_folder(&programs);
    let state = match current.is_file() {
        true => "in use now",
        false => "chosen now, but not there",
    };
    let choices = programs.into_iter().map(|program| Choice {
        title: name(&program),
        subtitle: {
            let place = program.parent().unwrap_or(&program);
            let place = place.strip_prefix(&folder).unwrap_or(place);
            match (program == current, place.display().to_string()) {
                (true, place) if place.is_empty() => sentence(state),
                (true, place) => format!("{place} · {state}"),
                (false, place) => place,
            }
        },
        program,
    });
    let chosen = Rc::new(RefCell::new(current.clone()));
    list(&group, choices.collect(), {
        let (chosen, confirm, current) = (chosen.clone(), confirm.downgrade(), current.clone());
        move |program| {
            chosen.replace(program.into());
            if let Some(confirm) = confirm.upgrade() {
                confirm.set_sensitive(program != current);
            }
        }
    });
    let save = {
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |program: &Path| match Library::new(owner.host()).set_exe(&id, program) {
            Ok(()) => {
                close(&dialog);
                // Other tabs show the program and its folder, too.
                owner.changed();
                owner.show_details(id.clone());
                owner.show_tab("Launch");
                owner.toast("Program changed");
            }
            Err(e) => owner.show_error("Couldn't Change the Program", &format!("{e:#}")),
        }
    };
    let start = current.parent().unwrap_or(&current).to_path_buf();
    group.add(&other_button(owner, start, {
        let save = save.clone();
        move |program| save(&program)
    }));
    confirm.connect_clicked(move |_| {
        let program = chosen.borrow().clone();
        save(&program);
    });
    dialog.present(Some(owner.gtk_window()));
}

/// With a capital letter at the start.
fn sentence(text: &str) -> String {
    text[..1].to_uppercase() + &text[1..]
}

pub fn name(program: &Path) -> String {
    let name = program.file_name().unwrap_or_default();
    name.to_string_lossy().into()
}

/// The deepest folder that holds all of them.
pub fn common_folder(programs: &[PathBuf]) -> PathBuf {
    let holds_all = |folder: &&Path| programs.iter().all(|p| p.starts_with(folder));
    let mut folders = programs.iter().flat_map(|p| p.ancestors().skip(1));
    folders.find(holds_all).unwrap_or(Path::new("/")).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_relative_to_the_common_folder() {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            common_folder(&paths(&["/g/bin/a", "/g/b"])),
            Path::new("/g")
        );
        assert_eq!(common_folder(&paths(&["/g/bin/a"])), Path::new("/g/bin"));
    }
}
