//! Choosing which games to import from Lutris.

use crate::add::{all_games, close, form, link_checks, path_row};
use crate::downloads::{self, Download, Kind, Part};
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::{Result, anyhow};
use asterism_core::gather as core_gather;
use asterism_core::library::Library;
use asterism_core::lutris::{self, Found};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;

/// What the whole import is called while it runs. No game can have this ID.
const KEY: &str = "import from lutris";

pub fn open(owner: &Rc<Window>) {
    if owner.downloads().has(KEY) {
        return owner.toast("Games from Lutris are still being imported");
    }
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
    let every = all_games(&group);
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

    let possible = choices.iter().filter(|(_, game)| game.problem.is_none());
    link_checks(
        &every,
        possible.map(|(check, _)| check.clone()).collect(),
        &import,
    );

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
            .icon_name("document-edit-symbolic")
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

/// What the header shows for these games.
fn task<'a>(kind: Kind, names: impl Iterator<Item = &'a String>) -> Rc<Download> {
    let parts = names.map(|name| Part {
        name: name.clone(),
        size: 0,
    });
    Download::of_kind(kind, KEY, "Games from Lutris", parts.collect())
}

fn start(owner: &Rc<Window>, games: Vec<Found>, place: Option<(PathBuf, bool)>, shortcuts: bool) {
    let importing = task(Kind::Import, games.iter().map(|g| &g.name));
    downloads::start(owner, &importing);
    let done = owner.work(KEY, {
        let (host, progress) = (owner.host().clone(), importing.progress.clone());
        move || {
            let mut added = Vec::new();
            let mut errors = Vec::new();
            for (i, game) in games.into_iter().enumerate() {
                if progress.transfer.stop.load(Ordering::Relaxed) {
                    errors.push("You stopped it. The other games were not imported.".into());
                    break;
                }
                progress.job.store(i, Ordering::Relaxed);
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
            Ok((added, errors))
        }
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let result = done.await;
        owner.changed();
        let (added, mut errors) = match result {
            Ok(result) => result,
            Err(e) => {
                owner.show_error("Couldn't Import the Games", &format!("{e:#}"));
                return downloads::end(&owner, &importing);
            }
        };
        let ids: Vec<String> = added.iter().map(|(id, _)| id.clone()).collect();
        let many = |n: usize| format!("{n} {}", if n == 1 { "game" } else { "games" });
        let mut text = format!("Imported {}", many(ids.len()));
        let mut last = importing;
        if let Some((parent, split)) = place
            && !last.is_stopped()
        {
            let moving = task(Kind::MoveMany, added.iter().map(|(_, name)| name));
            // In this order, so that there is always something left to wait for.
            downloads::start(&owner, &moving);
            downloads::end(&owner, &last);
            let moved = move_all(&owner, &moving, added, &parent, split, &mut errors).await;
            text += &format!(", and moved {}", many(moved));
            last = moving;
        }
        crate::art::find_for_new(&owner, ids);
        if errors.is_empty() {
            owner.toast(&text);
        } else if !last.is_kept() {
            // Otherwise Asterism is quitting.
            let text = format!("{text}. These had problems:\n\n{}", errors.join("\n"));
            owner.show_error("Not Everything Worked", &text);
        }
        downloads::end(&owner, &last);
    });
}

/// One after the other, because they may share a drive. Returns how many moved.
async fn move_all(
    owner: &Rc<Window>,
    task: &Rc<Download>,
    games: Vec<(String, String)>,
    parent: &Path,
    split: bool,
    errors: &mut Vec<String>,
) -> usize {
    let mut moved = 0;
    for (i, (id, name)) in games.into_iter().enumerate() {
        if task.is_stopped() {
            errors.push("You stopped it. The other games stay where they were.".into());
            break;
        }
        // It could be started since it was imported.
        if owner.is_busy(&id) {
            errors.push(format!("{name}: it was running, so it stays where it was"));
            continue;
        }
        task.go_on(i, &id);
        let result = owner.work(&id, {
            let (host, id, parent) = (owner.host().clone(), id.clone(), parent.to_path_buf());
            move || core_gather::move_game(&host, &id, &parent, split)
        });
        match result.await {
            Ok(_) => moved += 1,
            Err(e) => errors.push(format!("{name}: {e:#}")),
        }
        owner.reopen(&id);
    }
    owner.changed();
    moved
}
