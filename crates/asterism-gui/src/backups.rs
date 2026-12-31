//! The tab with a game's backups, and what they contain.

use crate::add::{close, form};
use crate::game_page::day;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use anyhow::Result;
use asterism_core::backup::{self, Backup, Found, Outcome, Place, WouldEmpty};
use asterism_core::config::Game;
use asterism_core::library::Library;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

pub struct Backups {
    owner: Weak<Window>,
    id: String,
    places: adw::PreferencesGroup,
    backups: adw::PreferencesGroup,
    now: gtk::Button,
    add: gtk::Button,
    find: gtk::Button,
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
        let find = icon_button("system-search-symbolic", "Suggest folders with saves");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.append(&find);
        buttons.append(&add);
        let places = adw::PreferencesGroup::builder()
            .title("What Is Backed Up")
            .description(
                "Some older games save in their own folder. Look for it with the magnifying \
                 glass, or add any folder with the plus sign",
            )
            .header_suffix(&buttons)
            .build();
        let now = gtk::Button::builder()
            .label("Back Up Now")
            .valign(gtk::Align::Center)
            .build();
        let backups = adw::PreferencesGroup::builder()
            .title("Backups")
            .header_suffix(&now)
            .build();
        page.add(&backups);
        page.add(&places);
        let this = Rc::new(Self {
            owner: Rc::downgrade(owner),
            id: game.id.clone(),
            places,
            backups,
            now,
            add,
            find,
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
        let weak = Rc::downgrade(&this);
        this.find.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.find_folders();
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
                for place in places {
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
            Some(Err(e)) => {
                let text = format!("Asterism can't read everything, so there is no backup: {e}");
                let text = glib::markup_escape_text(&text);
                self.backups.set_description(Some(&text));
            }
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
        let (title, about) = match &found.place {
            Place::Prefix => (
                "Windows user files".into(),
                "Documents, AppData, Saved Games and the like",
            ),
            Place::Home => (
                "Private home".into(),
                "What the game stores in its own home folder",
            ),
            Place::Game(path) => (path.display().to_string(), "In the game's folder"),
            Place::InPrefix(path) => (path.display().to_string(), "Added by you, in the prefix"),
            Place::Folder(path) => (
                path.display().to_string(),
                match found.added {
                    Some(_) => "Added by you",
                    None => "Shared with the game",
                },
            ),
        };
        row.set_title(&title);
        row.set_subtitle(&format!("{about}\n{}", amount(found)));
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
        let open = self.open_button(&found.path);
        // The game may not have made it yet.
        open.set_sensitive(found.path.is_dir());
        row.add_suffix(&open);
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
            .title("Folder to Back Up")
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

    /// Look for folders that may have saves, and ask which ones to add.
    fn find_folders(self: &Rc<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        self.find.set_sensitive(false);
        let (host, id) = (owner.host().clone(), self.id.clone());
        let found = gio::spawn_blocking(move || backup::suggestions(&host, &id));
        let this = self.clone();
        glib::spawn_future_local(async move {
            let found = found.await;
            this.find.set_sensitive(true);
            match found {
                Ok(Ok(found)) if found.is_empty() => owner.toast("Found no other folders"),
                Ok(Ok(found)) => this.suggest(&owner, found),
                Ok(Err(e)) => owner.show_error("Couldn't Look for Folders", &format!("{e:#}")),
                Err(_) => owner.show_error("Couldn't Look for Folders", "Asterism hit a bug"),
            }
        });
    }

    fn suggest(self: &Rc<Self>, owner: &Rc<Window>, found: Vec<Found>) {
        let group = adw::PreferencesGroup::builder()
            .description("By their names, these folders of the game may have saves in them.")
            .build();
        let mut choices = Vec::new();
        for found in found {
            let check = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            if let Place::Game(path) = &found.place {
                row.set_title(&path.display().to_string());
            }
            row.set_subtitle(&amount(&found));
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            row.add_suffix(&self.open_button(&found.path));
            group.add(&row);
            choices.push((check, found.path));
        }
        let (dialog, add) = form("Add Folders", "Add", &[&group]);
        add.set_sensitive(false);
        let checks: Rc<Vec<_>> = Rc::new(choices.iter().map(|(c, _)| c.downgrade()).collect());
        for (check, _) in &choices {
            let (add, checks) = (add.downgrade(), checks.clone());
            check.connect_toggled(move |_| {
                let mut checks = checks.iter().filter_map(|c| c.upgrade());
                if let Some(add) = add.upgrade() {
                    add.set_sensitive(checks.any(|c| c.is_active()));
                }
            });
        }
        let (this, closing) = (Rc::downgrade(self), dialog.downgrade());
        add.connect_clicked(move |_| {
            close(&closing);
            if let Some(this) = this.upgrade() {
                this.change(|owner| {
                    let mut chosen = choices.iter().filter(|(check, _)| check.is_active());
                    chosen
                        .try_for_each(|(_, path)| backup::add_folder(owner.host(), &this.id, path))
                });
            }
        });
        dialog.present(Some(owner.gtk_window()));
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
            "Couldn't Make a Backup",
            backup::create,
            |owner, outcome| match outcome {
                Outcome::Created(_) => owner.toast("Backed up"),
                Outcome::Unchanged(old) => {
                    let time = moment(old.time);
                    owner.toast(&format!(
                        "Nothing has changed since the last backup ({time})"
                    ));
                }
                Outcome::NoSaves => owner.show_error(
                    "Nothing to Back Up Yet",
                    "The game hasn't saved anything in these folders. If it saves somewhere else, add \
                     that folder.",
                ),
            },
        );
    }

    fn ask_restore(self: &Rc<Self>, backup: &Backup) {
        let text = format!(
            "Everything under “What Is Backed Up” will be as it was: {}. What is there now gets a \
             backup first, so you can undo this.",
            moment(backup.time)
        );
        let (this, name) = (self.clone(), backup.name.clone());
        self.ask("Restore This Backup?", &text, "Restore", move || {
            this.restore(name.clone(), false);
        });
    }

    /// If this would empty folders, it asks and then runs again with `may_empty`.
    fn restore(self: &Rc<Self>, name: String, may_empty: bool) {
        let (this, again) = (self.clone(), name.clone());
        self.work(
            "Couldn't Restore the Backup",
            move |host, id| match backup::restore(host, id, &name, may_empty) {
                Ok(()) => Ok(None),
                Err(e) => e.downcast::<WouldEmpty>().map(Some),
            },
            move |owner, would_empty| match would_empty {
                None => owner.toast("Restored"),
                Some(WouldEmpty(folders)) => this.ask_empty(again, &folders),
            },
        );
    }

    fn ask_empty(self: &Rc<Self>, name: String, folders: &[PathBuf]) {
        let folders: Vec<_> = folders.iter().map(|f| f.display().to_string()).collect();
        let text = format!(
            "The backup has no files for:\n\n{}\n\nRestoring it deletes what is in there now. If \
             this is on a drive that wasn't connected when the backup was made, choose another \
             backup. What is there now gets a backup first.",
            folders.join("\n")
        );
        let this = self.clone();
        self.ask(
            "Empty These Folders?",
            &text,
            "Empty and Restore",
            move || {
                this.restore(name.clone(), true);
            },
        );
    }

    fn ask_delete(self: &Rc<Self>, backup: &Backup) {
        let text = format!(
            "{}. It is deleted permanently. The game's own files stay.",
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

/// The backup before something else has failed, so ask whether to do that
/// anyway. `error` says why.
pub fn ask_without(owner: &Rc<Window>, error: &anyhow::Error, go_on: impl FnOnce() + 'static) {
    let dialog = adw::AlertDialog::new(
        Some("Continue Without a Backup?"),
        Some(&format!(
            "{error:#}.\n\nYou can fix this first and then try again. If you continue, you may not \
             be able to go back to the saves as they are now."
        )),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("go", "Continue Without Backup")]);
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("go", adw::ResponseAppearance::Destructive);
    // GTK could call this more than once, but `go_on` works only once.
    let go_on = Cell::new(Some(go_on));
    dialog.connect_response(Some("go"), move |_, _| {
        if let Some(go_on) = go_on.take() {
            go_on();
        }
    });
    // It may be hidden.
    owner.present();
    dialog.present(Some(owner.gtk_window()));
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build()
}

fn amount(found: &Found) -> String {
    match found.files {
        0 => "Empty".into(),
        n => format!("{}, {}", count(n), glib::format_size(found.size)),
    }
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
