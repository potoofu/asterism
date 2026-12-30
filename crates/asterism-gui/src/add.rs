//! Dialogs for adding games that are already installed.

use crate::scale::scaled;
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use asterism_core::config::Runner;
use asterism_core::gather;
use asterism_core::library::{Library, NewGame, guess_name, guess_runner};
use asterism_core::source::Store;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const RUNNERS: [Runner; 3] = [Runner::Proton, Runner::Wine, Runner::Native];

/// Let the user choose a file, then confirm the details.
pub fn pick_game(owner: &Rc<Window>) {
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        let dialog = gtk::FileDialog::builder()
            .title("Choose the Game's Program")
            .build();
        // An error here only means that the dialog was cancelled.
        if let Ok(file) = dialog.open_future(Some(owner.gtk_window())).await
            && let Some(exe) = file.path()
        {
            add_game(&owner, exe);
        }
    });
}

pub fn add_game(owner: &Rc<Window>, exe: PathBuf) {
    let name = adw::EntryRow::builder()
        .title("Name")
        .text(guess_name(&exe))
        .build();
    let runner = adw::ComboRow::builder()
        .title("Run with")
        .model(&gtk::StringList::new(&[
            "Proton",
            "Wine",
            "Nothing (native)",
        ]))
        .build();
    let guess = guess_runner(&exe);
    let selected = RUNNERS.iter().position(|r| *r == guess).unwrap_or(0);
    runner.set_selected(selected as u32);
    let program = path_row("Program", &exe);

    let parent = exe.parent().unwrap_or(Path::new("/")).to_path_buf();
    let folder_row = path_row("Game folder", &parent);
    let change = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
        .tooltip_text("Choose another folder")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    folder_row.add_suffix(&change);
    let together = adw::SwitchRow::builder()
        .title("Keep everything in one folder")
        .build();
    let explain = {
        let (owner, together) = (owner.clone(), together.downgrade());
        move |folder: &Path| {
            if let Some(together) = together.upgrade()
                && let Ok(parent) = gather::parent_for(owner.host(), Some(folder))
            {
                together.set_subtitle(&glib::markup_escape_text(&format!(
                    "Moves the game into its own folder in {}, next to its prefix and saves",
                    parent.display()
                )));
            }
        }
    };
    explain(&parent);
    let folder = Rc::new(RefCell::new(parent));

    let group = adw::PreferencesGroup::builder()
        .description(
            "The game can only see its own folder. If the program is in a subfolder such as \
             bin, choose the folder that holds the whole game.",
        )
        .build();
    group.add(&name);
    group.add(&runner);
    group.add(&program);
    group.add(&folder_row);
    group.add(&together);
    let program = adw::SwitchRow::builder()
        .title("This is a program, not a game")
        .subtitle("Listed under Programs instead")
        .build();
    group.add(&program);
    let (dialog, add) = form("Add Game", "Add", &[&group]);

    change.connect_clicked({
        // Weak, because the row owns this button, which owns this callback.
        let (owner, folder, row) = (owner.clone(), folder.clone(), folder_row.downgrade());
        move |_| {
            let (owner, folder, row) = (owner.clone(), folder.clone(), row.clone());
            let explain = explain.clone();
            glib::spawn_future_local(async move {
                let start = adw::gio::File::for_path(&*folder.borrow());
                let picker = gtk::FileDialog::builder()
                    .title("Choose the Game's Folder")
                    .initial_folder(&start)
                    .build();
                if let Ok(chosen) = picker.select_folder_future(Some(owner.gtk_window())).await
                    && let Some(path) = chosen.path()
                    && let Some(row) = row.upgrade()
                {
                    row.set_subtitle(&path.display().to_string());
                    explain(&path);
                    folder.replace(path);
                }
            });
        }
    });
    name.connect_changed({
        let add = add.clone();
        move |name| add.set_sensitive(!name.text().trim().is_empty())
    });
    add.connect_clicked({
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |_| {
            let result = Library::new(owner.host()).add(NewGame {
                exe: exe.clone(),
                name: Some(name.text().into()),
                runner: RUNNERS.get(runner.selected() as usize).copied(),
                dir: Some(folder.borrow().clone()),
                program: program.is_active(),
                ..Default::default()
            });
            match result {
                Ok(id) => {
                    close(&dialog);
                    owner.changed();
                    crate::art::find_for_new(&owner, vec![id.clone()]);
                    let parent = gather::parent_for(owner.host(), Some(&folder.borrow()));
                    match parent {
                        Ok(parent) if together.is_active() => {
                            owner.show_details(id.clone());
                            crate::gather::run(&owner, id, parent);
                        }
                        _ => owner.show_details(id),
                    }
                }
                // The form stays open, so that the problem can be fixed.
                Err(e) => owner.show_error("Couldn't Add the Game", &format!("{e:#}")),
            }
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

/// Choose which games of a store to add.
pub fn import(owner: &Rc<Window>, store: String) {
    let Some(store) = Store::from_key(&store) else {
        return;
    };
    let source = store.source();
    if let Some(account) = source.account() {
        return crate::store::open(owner, store, account);
    }
    if let Some(problem) = source.problem(owner.host()) {
        return owner.toast(&problem);
    }
    let games = match Library::new(owner.host()).new_games(store) {
        Ok(games) => games,
        Err(e) => return owner.show_error("Couldn't Look for Games", &format!("{e:#}")),
    };
    if games.is_empty() {
        return owner.toast(&format!("No new {} games found", source.name()));
    }
    let group = adw::PreferencesGroup::new();
    group.set_description(source.note());
    let every = all_games(&group);
    let mut choices = Vec::new();
    for (id, game) in games {
        let check = gtk::CheckButton::builder()
            .active(true)
            .valign(gtk::Align::Center)
            .build();
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&game.name);
        row.add_prefix(&check);
        // Clicking anywhere on the row toggles the check mark.
        row.set_activatable_widget(Some(&check));
        group.add(&row);
        choices.push((check, id, game));
    }
    let (dialog, import) = form(&import_title(store), "Import", &[&group]);
    let checks = choices.iter().map(|(check, ..)| check.clone()).collect();
    link_checks(&every, checks, &import);
    import.connect_clicked({
        let (owner, dialog) = (owner.clone(), dialog.downgrade());
        move |_| {
            let library = Library::new(owner.host());
            let mut added = Vec::new();
            let mut errors = Vec::new();
            for (_, id, game) in choices.iter().filter(|(check, ..)| check.is_active()) {
                match library.import(id, game) {
                    Ok(_) => added.push(id.clone()),
                    Err(e) => errors.push(format!("{}: {e:#}", game.name)),
                }
            }
            close(&dialog);
            owner.changed();
            let count = added.len();
            crate::art::find_for_new(&owner, added);
            if errors.is_empty() {
                let games = if count == 1 { "game" } else { "games" };
                owner.toast(&format!("Imported {count} {games}"));
            } else {
                owner.show_error("Some Games Weren't Imported", &errors.join("\n"));
            }
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

/// Add a row to `group` that checks all games, or none.
pub fn all_games(group: &adw::PreferencesGroup) -> gtk::CheckButton {
    let every = gtk::CheckButton::builder()
        .valign(gtk::Align::Center)
        .build();
    let row = adw::ActionRow::builder()
        .title("All games")
        .activatable_widget(&every)
        .build();
    row.add_prefix(&every);
    group.add(&row);
    every
}

/// Keep "All games" and the single ones in line with each other, and show on
/// the button how many are chosen.
pub fn link_checks(every: &gtk::CheckButton, checks: Vec<gtk::CheckButton>, import: &gtk::Button) {
    let checks = Rc::new(checks);
    let updating = Rc::new(Cell::new(false));
    let refresh = {
        // Weak, because the check buttons own this callback.
        let (checks, every) = (Rc::downgrade(&checks), every.downgrade());
        let (import, updating) = (import.downgrade(), updating.clone());
        move || {
            let (Some(checks), Some(every), Some(import)) =
                (checks.upgrade(), every.upgrade(), import.upgrade())
            else {
                return;
            };
            let chosen = checks.iter().filter(|c| c.is_active()).count();
            updating.set(true);
            every.set_active(chosen > 0 && chosen == checks.len());
            every.set_inconsistent(chosen > 0 && !every.is_active());
            updating.set(false);
            import.set_sensitive(chosen > 0);
            import.set_label(&match chosen {
                0 => "Import".into(),
                n => format!("Import {n}"),
            });
        }
    };
    for check in checks.iter() {
        let (refresh, updating) = (refresh.clone(), updating.clone());
        check.connect_toggled(move |_| {
            if !updating.get() {
                refresh();
            }
        });
    }
    refresh();
    every.connect_toggled(move |every| {
        if updating.get() {
            return;
        }
        updating.set(true);
        for check in checks.iter() {
            check.set_active(every.is_active());
        }
        updating.set(false);
        refresh();
    });
}

pub fn import_title(store: Store) -> String {
    let source = store.source();
    let verb = match source.account() {
        Some(_) => "Install",
        None => "Import",
    };
    format!("{verb} from {}", source.name())
}

/// A dialog with Cancel and one confirming button in its header.
pub fn form(
    title: &str,
    confirm: &str,
    groups: &[&adw::PreferencesGroup],
) -> (adw::Dialog, gtk::Button) {
    let (dialog, _, confirm) = form_with_cancel(title, confirm, groups);
    (dialog, confirm)
}

/// The same, for changing the Cancel button later. It is the first one.
pub fn form_with_cancel(
    title: &str,
    confirm: &str,
    groups: &[&adw::PreferencesGroup],
) -> (adw::Dialog, gtk::Button, gtk::Button) {
    let page = adw::PreferencesPage::new();
    for group in groups {
        page.add(*group);
    }
    let cancel = gtk::Button::with_label("Cancel");
    let confirm = gtk::Button::builder()
        .label(confirm)
        .css_classes(["suggested-action"])
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&confirm);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&page));
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(scaled(520))
        .content_height(scaled(480))
        .child(&view)
        .build();
    dialog.set_default_widget(Some(&confirm));
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| close(&weak));
    (dialog, cancel, confirm)
}

pub fn close(dialog: &glib::WeakRef<adw::Dialog>) {
    if let Some(dialog) = dialog.upgrade() {
        dialog.close();
    }
}

pub fn path_row(title: &str, path: &Path) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(&path.display().to_string());
    row
}
