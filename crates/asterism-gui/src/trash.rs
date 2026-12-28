//! Moving files to the trash, and what to do if a drive has none that works.

use crate::window::Window;
use adw::gio;
use adw::prelude::*;
use anyhow::{Error, Result};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The trash didn't take this. Its own type, so that callers can tell it from
/// other errors, like a specific exception class in C#.
#[derive(Debug)]
pub struct NoTrash {
    path: PathBuf,
    reason: String,
}

impl fmt::Display for NoTrash {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for NoTrash {}

pub fn trash(path: &Path) -> Result<()> {
    let result = gio::File::for_path(path).trash(gio::Cancellable::NONE);
    result.map_err(|e| {
        Error::new(NoTrash {
            path: path.to_path_buf(),
            reason: e.to_string(),
        })
    })
}

/// Ask whether to delete these files for good instead. `note` says what is
/// kept, and may be empty.
pub fn ask_delete(
    owner: &Rc<Window>,
    failed: &[NoTrash],
    note: &str,
    delete: impl FnOnce() + 'static,
) {
    let Some(first) = failed.first() else {
        return;
    };
    let paths: Vec<_> = failed
        .iter()
        .map(|f| f.path.display().to_string())
        .collect();
    let mut text = format!(
        "The trash didn't accept:\n{}\n\n{}\n\nThe drive may have no trash, or its trash folder \
         belongs to another user. You can delete the files permanently instead. This can't be \
         undone.",
        paths.join("\n"),
        first.reason
    );
    if !note.is_empty() {
        text += &format!("\n\n{note}");
    }
    let dialog = adw::AlertDialog::new(Some("Delete Permanently?"), Some(&text));
    dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete Permanently")]);
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    // GTK could call this more than once, but `delete` works only once.
    let delete = std::cell::Cell::new(Some(delete));
    dialog.connect_response(Some("delete"), move |_, _| {
        if let Some(delete) = delete.take() {
            delete();
        }
    });
    dialog.present(Some(owner.gtk_window()));
}
