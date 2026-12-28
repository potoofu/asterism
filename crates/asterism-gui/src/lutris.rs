//! Choosing which games to import from Lutris.

use crate::add::{close, form, path_row};
use crate::gather;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::{Result, anyhow};
use asterism_core::gather as core_gather;
use asterism_core::library::Library;
use asterism_core::lutris::{self, Found};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub fn open(owner: &Rc<Window>) {
    let host = owner.host().clone();
    let games = gio::spawn_blocking(move || {
        let library = Library::new(&host).all()?;
        let names = library.values().flatten().map(|g| g.name.to_lowercase());
        let names: BTreeSet<String> = names.collect();
        Ok((lutris::games(&host)?, names))
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result: Result<_> = games
            .await
            .unwrap_or_else(|_| Err(anyhow!("Asterism hit a bug")));
        match result {
            Ok((games, _)) if games.is_empty() => owner.toast("No new games in Lutris"),
            Ok((games, names)) => choose(&owner, games, &names),
            Err(e) => owner.show_error("Couldn't Read Lutris' Library", &format!("{e:#}")),
        }
    });
}

fn choose(owner: &Rc<Window>, games: Vec<Found>, names: &BTreeSet<String>) {
    let place = Place::new(owner);
    let group = adw::PreferencesGroup::builder()
        .description(
            "Play time, categories, covers and most settings come along. The games run in \
             Asterism's sandbox. Import Steam games from Steam instead.",
        )
        .build();
    let every = gtk::CheckButton::builder()
        .valign(gtk::Align::Center)
        .build();
    let every_row = adw::ActionRow::builder()
        .title("All games")
        .activatable_widget(&every)
        .build();
    every_row.add_prefix(&every);
    group.add(&every_row);

    let mut choices = Vec::new();
    for game in games {
        let known = names.contains(&game.name.to_lowercase());
        let check = gtk::CheckButton::builder()
            .active(!known && game.problem.is_none())
            .valign(gtk::Align::Center)
            .build();
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&game.name);
        let left_out = match game.left_out.is_empty() {
            true => String::new(),
            false => format!("Without: {}", game.left_out.join("; ")),
        };
        match &game.problem {
            Some(problem) => {
                row.set_subtitle(problem);
                row.set_sensitive(false);
            }
            None if known => row.set_subtitle("There already is a game with this name"),
            None => row.set_subtitle(&left_out),
        }
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        group.add(&row);
        choices.push((check, game));
    }
    let (dialog, import) = form("Import from Lutris", "Import", &[&place.group, &group]);

    // Keep "All games" and the single ones in line with each other.
    let choices = Rc::new(choices);
    let updating = Rc::new(Cell::new(false));
    let refresh = {
        let (choices, every) = (Rc::downgrade(&choices), every.downgrade());
        let (import, updating) = (import.downgrade(), updating.clone());
        move || {
            let (Some(choices), Some(every), Some(import)) =
                (choices.upgrade(), every.upgrade(), import.upgrade())
            else {
                return;
            };
            let possible = choices.iter().filter(|(_, g)| g.problem.is_none());
            let chosen = possible.clone().filter(|(c, _)| c.is_active()).count();
            updating.set(true);
            every.set_active(chosen > 0 && chosen == possible.count());
            every.set_inconsistent(chosen > 0 && !every.is_active());
            updating.set(false);
            import.set_sensitive(chosen > 0);
            import.set_label(&match chosen {
                0 => "Import".into(),
                n => format!("Import {n}"),
            });
        }
    };
    for (check, _) in choices.iter() {
        let (refresh, updating) = (refresh.clone(), updating.clone());
        check.connect_toggled(move |_| {
            if !updating.get() {
                refresh();
            }
        });
    }
    every.connect_toggled({
        let (choices, refresh) = (Rc::downgrade(&choices), refresh.clone());
        let updating = updating.clone();
        move |every| {
            let Some(choices) = choices.upgrade().filter(|_| !updating.get()) else {
                return;
            };
            updating.set(true);
            for (check, game) in choices.iter() {
                check.set_active(every.is_active() && game.problem.is_none());
            }
            updating.set(false);
            refresh();
        }
    });
    refresh();

    import.connect_clicked({
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |_| {
            let chosen = choices.iter().filter(|(check, _)| check.is_active());
            let games: Vec<Found> = chosen.map(|(_, game)| game.clone()).collect();
            close(&dialog);
            start(&owner, games, place.chosen(), place.shortcuts.is_active());
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

/// The part of the dialog about what else to do with the games.
struct Place {
    group: adw::PreferencesGroup,
    on: adw::ExpanderRow,
    parent: Rc<RefCell<PathBuf>>,
    split: adw::SwitchRow,
    shortcuts: adw::SwitchRow,
}

impl Place {
    fn new(owner: &Rc<Window>) -> Self {
        let on = adw::ExpanderRow::builder()
            .title("Move the games")
            .subtitle("Lutris won't find them anymore. Otherwise everything stays where it is")
            .show_enable_switch(true)
            .enable_expansion(false)
            .build();
        let parent = Library::new(owner.host()).games_folder();
        let parent = parent.unwrap_or_else(|_| owner.host().home.join("Games"));
        let folder = path_row("Into", &parent);
        let change = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("Choose another folder")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        folder.add_suffix(&change);
        let split = adw::SwitchRow::builder()
            .title("Keep everything together")
            .subtitle("Each game gets a folder with game, prefix, home and extras in it")
            .active(true)
            .build();
        on.add_row(&folder);
        on.add_row(&split);
        let group = adw::PreferencesGroup::new();
        group.add(&on);
        let shortcuts = adw::SwitchRow::builder()
            .title("Replace Lutris' shortcuts")
            .subtitle(
                "Those in the app menu and on the desktop start the games in Asterism then. \
                 Otherwise they stay as they are",
            )
            .build();
        group.add(&shortcuts);

        let parent = Rc::new(RefCell::new(parent));
        change.connect_clicked({
            // Weak, because the row owns this button, which owns this callback.
            let (owner, parent, row) = (owner.clone(), parent.clone(), folder.downgrade());
            move |_| {
                let (owner, parent, row) = (owner.clone(), parent.clone(), row.clone());
                glib::spawn_future_local(async move {
                    let picker = gtk::FileDialog::builder().title("Move Into").build();
                    let window = Some(owner.gtk_window());
                    if let Ok(chosen) = picker.select_folder_future(window).await
                        && let (Some(path), Some(row)) = (chosen.path(), row.upgrade())
                    {
                        row.set_subtitle(&path.display().to_string());
                        parent.replace(path);
                    }
                });
            }
        });
        Self {
            group,
            on,
            parent,
            split,
            shortcuts,
        }
    }

    /// Where to move the games, if they should move, and whether to split them.
    fn chosen(&self) -> Option<(PathBuf, bool)> {
        let split = self.split.is_active();
        let on = self.on.enables_expansion();
        on.then(|| (self.parent.borrow().clone(), split))
    }
}

fn start(owner: &Rc<Window>, games: Vec<Found>, place: Option<(PathBuf, bool)>, shortcuts: bool) {
    let progress = gather::progress("Importing Games", "");
    progress.present(Some(owner.gtk_window()));
    let host = owner.host().clone();
    let done = gio::spawn_blocking(move || {
        let mut added = Vec::new();
        let mut errors = Vec::new();
        for game in games {
            match lutris::import(&host, &game) {
                Ok(id) => {
                    if shortcuts && let Err(e) = lutris::replace_shortcuts(&host, &game, &id) {
                        errors.push(format!("Shortcuts of {}: {e:#}", game.name));
                    }
                    added.push((id, game.name));
                }
                Err(e) => errors.push(format!("{}: {e:#}", game.name)),
            }
        }
        (added, errors)
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        progress.force_close();
        owner.changed();
        let Ok((added, mut errors)) = result else {
            return owner.show_error("Couldn't Import the Games", "Asterism hit a bug");
        };
        let ids: Vec<String> = added.iter().map(|(id, _)| id.clone()).collect();
        let many = |n: usize| format!("{n} {}", if n == 1 { "game" } else { "games" });
        let mut text = format!("Imported {}", many(ids.len()));
        if let Some((parent, split)) = place {
            let moved = move_all(&owner, added, &parent, split, &mut errors).await;
            text += &format!(", and moved {}", many(moved));
        }
        crate::art::find_for_new(&owner, ids);
        if errors.is_empty() {
            owner.toast(&text);
        } else {
            let text = format!("{text}. These had problems:\n\n{}", errors.join("\n"));
            owner.show_error("Not Everything Worked", &text);
        }
    });
}

/// One after the other, because they may share a drive. Returns how many moved.
async fn move_all(
    owner: &Rc<Window>,
    games: Vec<(String, String)>,
    parent: &Path,
    split: bool,
    errors: &mut Vec<String>,
) -> usize {
    let bar = gtk::ProgressBar::new();
    let stop = gtk::Button::builder()
        .label("Stop After This Game")
        .halign(gtk::Align::Center)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build();
    content.append(&bar);
    content.append(&stop);
    let progress = adw::AlertDialog::new(Some("Moving Games"), None);
    progress.set_extra_child(Some(&content));
    progress.set_can_close(false);
    progress.present(Some(owner.gtk_window()));
    let stopped = Rc::new(Cell::new(false));
    stop.connect_clicked({
        let stopped = stopped.clone();
        move |button| {
            stopped.set(true);
            button.set_sensitive(false);
        }
    });

    let count = games.len();
    let mut moved = 0;
    for (i, (id, name)) in games.into_iter().enumerate() {
        if stopped.get() {
            errors.push("You stopped it. The other games stay where they were.".into());
            break;
        }
        progress.set_body(&format!("{} of {count}: {name}", i + 1));
        bar.set_fraction(i as f64 / count as f64);
        let result = owner.work(&id, {
            let (host, id, parent) = (owner.host().clone(), id.clone(), parent.to_path_buf());
            move || core_gather::move_game(&host, &id, &parent, split)
        });
        match result.await {
            Ok(_) => moved += 1,
            Err(e) => errors.push(format!("{name}: {e:#}")),
        }
    }
    progress.force_close();
    owner.changed();
    moved
}
