//! Choosing which games to import from Lutris.

use crate::add::{close, form};
use crate::gather;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::{Result, anyhow};
use asterism_core::library::Library;
use asterism_core::lutris::{self, Found};
use std::cell::Cell;
use std::collections::BTreeSet;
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
    let group = adw::PreferencesGroup::builder()
        .description(
            "Everything stays where it is, and Lutris still works. Play time, categories, covers \
             and most settings come along. The games run in Asterism's sandbox. Import Steam games from Steam instead.",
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
    let (dialog, import) = form("Import from Lutris", "Import", &group);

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
            start(&owner, games);
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

fn start(owner: &Rc<Window>, games: Vec<Found>) {
    let progress = gather::progress("Importing Games", "");
    progress.present(Some(owner.gtk_window()));
    let host = owner.host().clone();
    let done = gio::spawn_blocking(move || {
        let mut added = Vec::new();
        let mut errors = Vec::new();
        for game in games {
            match lutris::import(&host, &game) {
                Ok(id) => added.push(id),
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
        let Ok((added, errors)) = result else {
            return owner.show_error("Couldn't Import the Games", "Asterism hit a bug");
        };
        let count = added.len();
        let games = if count == 1 { "game" } else { "games" };
        let text = format!("Imported {count} {games}");
        crate::art::find_for_new(&owner, added);
        if errors.is_empty() {
            owner.toast(&text);
        } else {
            let text = format!("{text}. These had problems:\n\n{}", errors.join("\n"));
            owner.show_error("Not Everything Worked", &text);
        }
    });
}
