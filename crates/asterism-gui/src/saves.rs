//! The save folders of native games from Steam, and the question whether to
//! share them when the sandbox is turned on.

use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use anyhow::Result;
use asterism_core::config::Game;
use asterism_core::host::Host;
use asterism_core::library::{Library, Scope};
use asterism_core::sandbox::{Mode, Policy};
use asterism_core::saves::{self, Folder};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

pub struct Saves {
    owner: Weak<Window>,
    id: String,
    pub group: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
    /// What `rows` show now.
    shown: RefCell<Option<Vec<Folder>>>,
    /// Whether the game had a sandbox the last time, once that is known.
    sandboxed: Cell<Option<bool>>,
}

impl Saves {
    /// Only for games whose saves the sandbox can hide.
    pub fn new(owner: &Rc<Window>, game: &Game) -> Option<Self> {
        saves::applies(owner.host(), game).then(|| Self {
            owner: Rc::downgrade(owner),
            id: game.id.clone(),
            group: adw::PreferencesGroup::builder().title("Saves").build(),
            rows: RefCell::default(),
            shown: RefCell::default(),
            sandboxed: Cell::new(None),
        })
    }

    pub fn refresh(&self, host: &Host) -> Result<()> {
        let library = Library::new(host);
        let game = library.get(&self.id)?;
        let scoped = library.scoped(&Scope::Game(self.id.clone()))?;
        let policy = Policy::resolve(&scoped.effective.sandbox)?;
        let sandboxed = policy.mode != Mode::Off;
        self.group.set_visible(sandboxed);
        let before = self.sandboxed.replace(Some(sandboxed));
        if !sandboxed {
            return Ok(());
        }
        let folders = saves::folders(host, &game)?;
        // Without a folder to offer, one that was added by hand is probably it.
        let settled = folders.is_empty() && !policy.write.is_empty();
        if before == Some(false)
            && !settled
            && let Some(owner) = self.owner.upgrade()
        {
            ask(&owner, &self.id, &folders);
        }
        self.fill(folders);
        Ok(())
    }

    fn fill(&self, folders: Vec<Folder>) {
        if self.shown.borrow().as_ref() == Some(&folders) {
            return;
        }
        for row in self.rows.take() {
            self.group.remove(&row);
        }
        self.group.set_description(Some(match folders.is_empty() {
            true => {
                "Asterism found no folder with saves of this game. It may save in its own folder \
                 or through Steam. If its saves are missing, add their folder below and allow \
                 writing"
            }
            false => {
                "In the sandbox, the game only sees folders that you share. It then uses the \
                 same saves as without the sandbox, and Steam Cloud finds them"
            }
        }));
        let rows: Vec<_> = folders.iter().map(|folder| self.row(folder)).collect();
        for row in &rows {
            self.group.add(row);
        }
        self.rows.replace(rows);
        self.shown.replace(Some(folders));
    }

    fn row(&self, folder: &Folder) -> adw::ActionRow {
        let row = adw::ActionRow::new();
        row.set_use_markup(false);
        row.set_title(&folder.path.display().to_string());
        row.set_subtitle(match folder {
            Folder { shared: true, .. } => "Shared with the game",
            Folder {
                used: true,
                private: true,
                ..
            } => "Not shared. There are other saves of it in the private home",
            Folder { private: true, .. } => "Only in the private home. Sharing moves it here",
            Folder { used: true, .. } => "Not shared, so the game doesn't see these files",
            _ => "Not shared. Doesn't exist yet",
        });
        if !folder.shared {
            let button = gtk::Button::builder()
                .label("Share")
                .valign(gtk::Align::Center)
                .build();
            let (owner, id, path) = (self.owner.clone(), self.id.clone(), folder.path.clone());
            button.connect_clicked(move |_| {
                if let Some(owner) = owner.upgrade() {
                    // Not now: this may remove the button.
                    let (id, path) = (id.clone(), path.clone());
                    glib::idle_add_local_once(move || share(&owner, &id, &[path]));
                }
            });
            row.add_suffix(&button);
        }
        row
    }
}

fn share(owner: &Rc<Window>, id: &str, paths: &[PathBuf]) {
    let result: Result<()> = paths
        .iter()
        .try_for_each(|path| saves::share(owner.host(), id, path));
    owner.changed();
    match result {
        Ok(()) => owner.toast("The game can use its saves in the sandbox"),
        Err(e) => owner.show_error("Couldn't Share the Saves", &format!("{e:#}")),
    }
}

/// Before the game first runs in the sandbox and seems to have lost everything.
fn ask(owner: &Rc<Window>, id: &str, folders: &[Folder]) {
    let open: Vec<PathBuf> = folders
        .iter()
        .filter(|f| f.can_share())
        .map(|f| f.path.clone())
        .collect();
    if open.is_empty() && !folders.is_empty() {
        return;
    }
    let dialog = match open.is_empty() {
        true => adw::AlertDialog::new(
            Some("No Save Folder Found"),
            Some(
                "The sandbox hides your home folder. If the game keeps its saves there, it starts \
                 without them, and Steam Cloud won't find new ones.\n\nIf you know the folder, \
                 add it under Extra Folders and allow writing.",
            ),
        ),
        false => adw::AlertDialog::new(
            Some("Share the Game's Saves?"),
            Some(&format!(
                "The sandbox hides your home folder. These folders seem to have this game's \
                 saves:\n\n{}\n\nIf you share them, the game keeps using them. Otherwise it \
                 starts without them, and Steam Cloud won't find new saves.",
                list(&open)
            )),
        ),
    };
    if open.is_empty() {
        dialog.add_response("close", "Close");
    } else {
        dialog.add_responses(&[("close", "Don't Share"), ("share", "Share")]);
        dialog.set_response_appearance("share", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("share"));
    }
    dialog.set_close_response("close");
    let (weak, id) = (Rc::downgrade(owner), id.to_string());
    dialog.connect_response(Some("share"), move |_, _| {
        if let Some(owner) = weak.upgrade() {
            share(&owner, &id, &open);
        }
    });
    dialog.present(Some(owner.gtk_window()));
}

fn list(paths: &[PathBuf]) -> String {
    let lines = paths.iter().map(|p: &PathBuf| Path::display(p).to_string());
    lines.collect::<Vec<_>>().join("\n")
}
