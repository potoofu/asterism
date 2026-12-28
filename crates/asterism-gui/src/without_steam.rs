//! The switch that starts a Steam game without Steam, and the question which
//! program to start then.

use crate::add::{close, form};
use crate::gather;
use crate::steam_line::TAB;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::config::{Game, Runner};
use asterism_core::library::{Library, guess_runner};
use asterism_core::{exe, without_steam};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Long enough for any game; the likely ones are at the top.
const MOST: usize = 30;

/// A program, and whether it has Steam's copy protection.
type Program = (PathBuf, bool);

/// Only for games from Steam.
pub fn group(owner: &Rc<Window>, game: &Game) -> Option<adw::PreferencesGroup> {
    if !without_steam::applies(game) {
        return None;
    }
    let on = without_steam::is_on(game);
    let switch = adw::SwitchRow::builder()
        .title("Start without Steam")
        .subtitle(match on {
            true => "It can't use Steam's features. Its permissions are under Sandbox",
            false => "In the sandbox. Not every game works without Steam",
        })
        .active(on)
        .build();
    let (owner, id) = (Rc::downgrade(owner), game.id.clone());
    switch.connect_active_notify(move |switch| {
        // Also called when it is set back below.
        if switch.is_active() == on {
            return;
        }
        let (owner, id, switch) = (owner.clone(), id.clone(), switch.downgrade());
        // Not right now: this opens the page again, and the switch aborts the
        // app if it goes away while it still handles the click.
        glib::idle_add_local_once(move || {
            if let Some(switch) = switch.upgrade() {
                switch.set_active(on);
            }
            if let Some(owner) = owner.upgrade() {
                change(&owner, &id, on);
            }
        });
    });
    let group = adw::PreferencesGroup::builder().title("Launching").build();
    group.add(&switch);
    Some(group)
}

/// `on` is how it was until now.
fn change(owner: &Rc<Window>, id: &str, on: bool) {
    if owner.is_busy(id) {
        let text = "Not possible while the game is running.";
        return owner.show_error("Can't Change This Now", text);
    }
    match on {
        true => turn_off(owner, id),
        false => choose(owner, id),
    }
}

/// The page has other tabs and settings now, so open it again.
fn show(owner: &Rc<Window>, id: &str, message: &str) {
    owner.changed();
    owner.show_details(id.into());
    owner.show_tab(TAB);
    owner.toast(message);
}

fn turn_off(owner: &Rc<Window>, id: &str) {
    match without_steam::turn_off(owner.host(), id) {
        Ok(()) => show(owner, id, "Steam starts it again, without a sandbox"),
        Err(e) => owner.show_error("Couldn't Change It", &format!("{e:#}")),
    }
}

fn choose(owner: &Rc<Window>, id: &str) {
    let progress = gather::progress("Looking for the Game's Program", "");
    progress.present(Some(owner.gtk_window()));
    let (host, id) = (owner.host().clone(), id.to_string());
    // Large games have many files, maybe on a slow drive.
    let found = gio::spawn_blocking(move || {
        let game = Library::new(&host).get(&id)?;
        let programs = without_steam::programs(&host, &game)?;
        let check = |program: PathBuf| {
            let protected = exe::is_steam_protected(&program);
            (program, protected)
        };
        let programs: Vec<Program> = programs.into_iter().take(MOST).map(check).collect();
        anyhow::Ok((game, programs))
    });
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let found = found.await;
        progress.force_close();
        match found {
            Ok(Ok((game, programs))) => choose_program(&owner, game, programs),
            Ok(Err(e)) => owner.show_error("Can't Start It without Steam", &format!("{e:#}")),
            Err(_) => owner.show_error("Can't Start It without Steam", "Asterism hit a bug"),
        }
    });
}

fn choose_program(owner: &Rc<Window>, game: Game, programs: Vec<Program>) {
    if programs.is_empty() {
        let text = "Found no program in the game's folder.";
        return owner.show_error("Can't Start It without Steam", text);
    }
    let about = adw::PreferencesGroup::builder()
        .description(
            "The game gets a sandbox like any other game, without network at first. Steam still \
             installs its updates.\n\nWithout Steam, there are no achievements, overlay, cloud \
             saves, Workshop or Steam Input. Games with Steam's copy protection or multiplayer \
             won't work.\n\nThe game won't see its current saves. They stay where they are, for \
             when Steam starts it again. Native games can share them, under Sandbox.",
        )
        .build();
    let list = adw::PreferencesGroup::builder().title("Program").build();
    let chosen = Rc::new(RefCell::new(programs[0].0.clone()));
    let warning = protection_warning();
    warning.set_visible(programs[0].1);
    let mut first: Option<gtk::CheckButton> = None;
    let folder = common_folder(&programs);
    for (program, protected) in programs {
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        // Buttons in a group turn each other off.
        check.set_group(first.as_ref());
        check.set_active(first.is_none());
        first.get_or_insert(check.clone());
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        let short = program.strip_prefix(&folder).unwrap_or(&program);
        row.set_title(&short.display().to_string());
        row.set_subtitle(match is_windows(&program) {
            true => "Windows, with Proton",
            false => "Linux",
        });
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        list.add(&row);
        let (chosen, warning) = (chosen.clone(), warning.clone());
        check.connect_toggled(move |check| {
            if check.is_active() {
                chosen.replace(program.clone());
                warning.set_visible(protected);
            }
        });
    }
    let (dialog, confirm) = form("Start without Steam", "Turn On", &[&warning, &about, &list]);
    confirm.connect_clicked({
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |_| {
            let program = chosen.borrow().clone();
            match without_steam::turn_on(owner.host(), &game.id, &program) {
                Ok(()) => {
                    close(&dialog);
                    show(&owner, &game.id, "Starts without Steam from now on");
                }
                Err(e) => owner.show_error("Couldn't Change It", &format!("{e:#}")),
            }
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

/// Shown while a program with Steam's copy protection is chosen.
fn protection_warning() -> adw::PreferencesGroup {
    let row = adw::ActionRow::builder()
        .title("This program probably won't start")
        .subtitle("It has Steam's copy protection, which needs Steam. You can still try it")
        .build();
    let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
    icon.add_css_class("warning");
    row.add_prefix(&icon);
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    group
}

fn is_windows(program: &Path) -> bool {
    guess_runner(program) != Runner::Native
}

/// The folder that all of them are in.
fn common_folder(programs: &[Program]) -> PathBuf {
    let holds_all = |folder: &&Path| programs.iter().all(|(p, _)| p.starts_with(folder));
    let mut folders = programs[0].0.ancestors().skip(1);
    folders.find(holds_all).unwrap_or(Path::new("/")).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_relative_to_the_common_folder() {
        let paths = |list: &[&str]| list.iter().map(|p| (p.into(), false)).collect::<Vec<_>>();
        assert_eq!(
            common_folder(&paths(&["/g/bin/a", "/g/b"])),
            Path::new("/g")
        );
        assert_eq!(common_folder(&paths(&["/g/bin/a"])), Path::new("/g/bin"));
    }
}
