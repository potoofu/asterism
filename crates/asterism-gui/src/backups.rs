//! The tab with a game's saves and their backups.

use crate::game_page::day;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::Result;
use asterism_core::backup::{self, Backup, Found, Outcome, Place};
use asterism_core::config::{Game, Runner};
use asterism_core::library::Library;
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::{Rc, Weak};

pub struct Backups {
    owner: Weak<Window>,
    id: String,
    /// It is a Windows game.
    windows: bool,
    places: adw::PreferencesGroup,
    backups: adw::PreferencesGroup,
    now: gtk::Button,
    add: gtk::Button,
    /// Each with the group that it is in.
    rows: RefCell<Vec<(adw::PreferencesGroup, adw::ActionRow)>>,
    /// What `rows` show now, and whether the game was busy.
    shown: RefCell<Option<(State, bool)>>,
    /// Counts the times this was read, so that late answers are ignored.
    reading: Cell<usize>,
}

type State = Result<(Vec<Found>, Vec<Backup>), String>;

impl Backups {
    pub fn new(owner: &Rc<Window>, game: &Game, page: &adw::PreferencesPage) -> Rc<Self> {
        let add = icon_button("list-add-symbolic", "Add a folder");
        let places = adw::PreferencesGroup::builder()
            .title("Saves")
            .header_suffix(&add)
            .build();
        let now = gtk::Button::builder()
            .label("Back Up Now")
            .valign(gtk::Align::Center)
            .build();
        let backups = adw::PreferencesGroup::builder()
            .title("Backups")
            .header_suffix(&now)
            .build();
        page.add(&places);
        page.add(&backups);
        let this = Rc::new(Self {
            owner: Rc::downgrade(owner),
            id: game.id.clone(),
            windows: matches!(game.runner, Runner::Wine | Runner::Proton),
            places,
            backups,
            now,
            add,
            rows: RefCell::default(),
            shown: RefCell::default(),
            reading: Cell::default(),
        });
        let weak = Rc::downgrade(&this);
        this.now.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.create();
            }
        });
        let weak = Rc::downgrade(&this);
        this.add.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.add_folder();
            }
        });
        this
    }

    /// Look for the saves in the background, which can take a moment.
    pub fn refresh(self: &Rc<Self>, busy: bool) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        self.now.set_sensitive(!busy);
        let number = self.reading.get() + 1;
        self.reading.set(number);
        let (host, id) = (owner.host().clone(), self.id.clone());
        let state = gio::spawn_blocking(move || -> Result<_> {
            let game = Library::new(&host).get(&id)?;
            Ok((backup::found(&host, &game)?, backup::all(&host, &id)?))
        });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok(state) = state.await else {
                return;
            };
            if let Some(this) = weak.upgrade().filter(|t| t.reading.get() == number) {
                this.show(state.map_err(|e| format!("{e:#}")), busy);
            }
        });
    }

    fn show(self: &Rc<Self>, state: State, busy: bool) {
        let new = Some((state, busy));
        if *self.shown.borrow() == new {
            return;
        }
        for (group, row) in self.rows.take() {
            group.remove(&row);
        }
        match new.as_ref().map(|(state, _)| state) {
            Some(Ok((places, backups))) => {
                let used: Vec<_> = places
                    .iter()
                    .filter(|p| p.files > 0 || p.added.is_some())
                    .collect();
                let mut text = String::from(match used.is_empty() {
                    true => {
                        "None found yet. If the game keeps them in a folder that Asterism doesn't \
                         find, add it"
                    }
                    false => {
                        "This is what a backup contains, also some settings of the game. If its \
                         saves are somewhere else, add that folder"
                    }
                });
                if self.windows {
                    text += ". Those in the Windows registry can't be backed up";
                }
                self.places.set_description(Some(&text));
                for place in used {
                    self.insert(&self.places, self.place_row(place));
                }
                self.backups.set_description(Some(match backups.is_empty() {
                    true => "None yet",
                    false => "Those that you make yourself stay until you delete them",
                }));
                for backup in backups {
                    self.insert(&self.backups, self.backup_row(backup, busy));
                }
            }
            Some(Err(e)) => self
                .places
                .set_description(Some(&glib::markup_escape_text(&format!(
                    "Asterism can't read all of them, so there is no backup either: {e}"
                )))),
            None => {}
        }
        self.shown.replace(new);
    }

    fn insert(&self, group: &adw::PreferencesGroup, row: adw::ActionRow) {
        group.add(&row);
        self.rows.borrow_mut().push((group.clone(), row));
    }

    fn place_row(self: &Rc<Self>, found: &Found) -> adw::ActionRow {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&match &found.place {
            Place::Prefix => "In the prefix".into(),
            Place::Home => "In the private home".into(),
            Place::Game(path) => format!("In the game: {}", path.display()),
            Place::Folder(_) => "Other folder".into(),
        });
        row.set_subtitle(&format!(
            "{}\n{}, {}",
            found.path.display(),
            count(found.files),
            glib::format_size(found.size)
        ));
        if let Some(added) = found.added.clone() {
            let remove = icon_button("list-remove-symbolic", "Leave it out of backups");
            let this = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.change(|owner| backup::remove_folder(owner.host(), &this.id, &added));
                }
            });
            row.add_suffix(&remove);
        }
        row.add_suffix(&self.open_button(&found.path));
        row
    }

    fn backup_row(self: &Rc<Self>, backup: &Backup, busy: bool) -> adw::ActionRow {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&moment(backup.time));
        let mut reason = backup.reason.text().to_string();
        if let Some(first) = reason.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        row.set_subtitle(&format!(
            "{reason}\n{}, {}",
            count(backup.files),
            glib::format_size(backup.size)
        ));
        let restore = icon_button("edit-undo-symbolic", "Restore");
        let delete = icon_button("user-trash-symbolic", "Delete");
        for (button, action) in [
            (&restore, Self::ask_restore as fn(&Rc<Self>, &Backup)),
            (&delete, Self::ask_delete),
        ] {
            button.set_sensitive(!busy);
            let (this, backup) = (Rc::downgrade(self), backup.clone());
            button.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    action(&this, &backup);
                }
            });
        }
        row.add_suffix(&restore);
        row.add_suffix(&self.open_button(&backup.path));
        row.add_suffix(&delete);
        row
    }

    fn open_button(&self, path: &Path) -> gtk::Button {
        let button = icon_button("document-open-symbolic", "Open the folder");
        let (owner, path) = (self.owner.clone(), path.to_path_buf());
        button.connect_clicked(move |_| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
            let window = owner.gtk_window().clone();
            launcher.launch(Some(&window), gio::Cancellable::NONE, move |result| {
                if let Err(e) = result {
                    owner.show_error("Couldn't Open It", &e.to_string());
                }
            });
        });
        button
    }

    fn change(&self, change: impl FnOnce(&Rc<Window>) -> Result<()>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if let Err(e) = change(&owner) {
            owner.show_error("Couldn't Change the Folders", &format!("{e:#}"));
        }
        // Not now: this removes the button that was clicked.
        glib::idle_add_local_once(move || owner.changed());
    }

    fn add_folder(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let picker = gtk::FileDialog::builder()
            .title("Folder With Saves")
            .build();
        let shown = self.shown.borrow();
        if let Some((Ok((places, _)), _)) = shown.as_ref()
            && let Some(first) = places.first()
        {
            // Likely near the others.
            let near = first.path.ancestors().find(|p| p.is_dir());
            picker.set_initial_folder(near.map(gio::File::for_path).as_ref());
        }
        drop(shown);
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(chosen) = picker.select_folder_future(Some(owner.gtk_window())).await
                && let (Some(path), Some(this)) = (chosen.path(), this.upgrade())
            {
                this.change(|owner| backup::add_folder(owner.host(), &this.id, &path));
            }
        });
    }

    /// Do something in the background, which also reads everything again.
    fn work<T: Send + 'static>(
        &self,
        problem: &'static str,
        job: impl FnOnce(&asterism_core::host::Host, &str) -> Result<T> + Send + 'static,
        done: impl FnOnce(&Rc<Window>, T) + 'static,
    ) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if owner.is_busy(&self.id) {
            return owner.show_error(problem, "Not possible while the game is running.");
        }
        let (host, id) = (owner.host().clone(), self.id.clone());
        let result = owner.work(&self.id, move || job(&host, &id));
        glib::spawn_future_local(async move {
            match result.await {
                Ok(result) => done(&owner, result),
                Err(e) => owner.show_error(problem, &format!("{e:#}")),
            }
            owner.quit_if_done();
        });
    }

    fn create(&self) {
        self.work(
            "Couldn't Back Up the Saves",
            backup::create,
            |owner, outcome| match outcome {
                Outcome::Created(_) => owner.toast("The saves are backed up"),
                Outcome::Unchanged(old) => {
                    let time = moment(old.time);
                    owner.toast(&format!(
                        "Nothing has changed since the last backup ({time})"
                    ));
                }
                Outcome::NoSaves => owner.show_error(
                    "No Saves Found",
                    "If you know the folder that they are in, add it with the plus sign.",
                ),
            },
        );
    }

    fn ask_restore(self: &Rc<Self>, backup: &Backup) {
        let text = format!(
            "The saves will be as they were: {}. Newer ones are replaced, but they get a backup \
             first, so you can undo this.",
            moment(backup.time)
        );
        let (this, name) = (self.clone(), backup.name.clone());
        self.ask("Restore This Backup?", &text, "Restore", move || {
            let name = name.clone();
            this.work(
                "Couldn't Restore the Backup",
                move |host, id| backup::restore(host, id, &name),
                |owner, ()| owner.toast("The saves are restored"),
            );
        });
    }

    fn ask_delete(self: &Rc<Self>, backup: &Backup) {
        let text = format!(
            "{}. It is deleted permanently. The game's own saves stay.",
            moment(backup.time)
        );
        let (this, name) = (self.clone(), backup.name.clone());
        self.ask("Delete This Backup?", &text, "Delete", move || {
            let name = name.clone();
            this.work(
                "Couldn't Delete the Backup",
                move |host, id| backup::delete(host, id, &name),
                |owner, ()| owner.toast("The backup is deleted"),
            );
        });
    }

    fn ask(&self, title: &str, text: &str, action: &str, then: impl Fn() + 'static) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let dialog = adw::AlertDialog::new(Some(title), Some(text));
        dialog.add_responses(&[("cancel", "Cancel"), ("go", action)]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("go", adw::ResponseAppearance::Destructive);
        dialog.connect_response(Some("go"), move |_, _| then());
        dialog.present(Some(owner.gtk_window()));
    }
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build()
}

fn count(files: usize) -> String {
    match files {
        1 => "1 file".into(),
        n => format!("{n} files"),
    }
}

/// "Yesterday, 14:05"
fn moment(seconds: u64) -> String {
    let time = glib::DateTime::from_unix_local(seconds as i64).and_then(|t| t.format("%H:%M"));
    format!("{}, {}", day(seconds), time.unwrap_or_default())
}
