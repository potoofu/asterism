//! Selecting several games, and the bar on top that changes all of them.

use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib, gtk};
use asterism_core::gather;
use asterism_core::library::{Library, Overview, same_tag};
use asterism_core::steam;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};

pub struct Selection {
    pub bar: gtk::Box,
    label: gtk::Label,
    all: gtk::Button,
    tags: gtk::MenuButton,
    remove: gtk::Button,
    /// `None` while nothing is being selected, and a click opens a game. Taking
    /// back the last one doesn't end it: the next click would open or even start
    /// a game that the user wants to select.
    ids: RefCell<Option<BTreeSet<String>>>,
}

impl Selection {
    pub fn new() -> Self {
        let cancel = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Stop selecting")
            .action_name("win.select-none")
            .build();
        let label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .margin_start(6)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let tags = gtk::MenuButton::builder()
            .label("Tags")
            .css_classes(["raised"])
            .build();
        let bar = gtk::Box::builder()
            .spacing(6)
            .visible(false)
            .css_classes(["toolbar"])
            .build();
        bar.append(&cancel);
        bar.append(&label);
        let all = gtk::Button::builder()
            .action_name("win.select-shown")
            .build();
        bar.append(&all);
        bar.append(&tags);
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove from the library")
            .css_classes(["raised"])
            .action_name("win.remove-selected")
            .build();
        bar.append(&remove);
        Self {
            bar,
            label,
            all,
            tags,
            remove,
            ids: RefCell::default(),
        }
    }

    /// The list of tags is made when it is opened, for what is selected then.
    pub fn connect(&self, owner: &Weak<Window>) {
        let owner = owner.clone();
        self.tags.set_create_popup_func(move |button| {
            if let Some(owner) = owner.upgrade() {
                button.set_popover(Some(&tag_list(&owner)));
            }
        });
    }

    pub fn is_active(&self) -> bool {
        self.ids.borrow().is_some()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.borrow().as_ref().is_some_and(|i| i.contains(id))
    }

    pub fn toggle(&self, id: &str) {
        let mut ids = self.ids.borrow_mut();
        let ids = ids.get_or_insert_default();
        if !ids.remove(id) {
            ids.insert(id.to_string());
        }
    }

    pub fn add(&self, id: &str) {
        let mut ids = self.ids.borrow_mut();
        ids.get_or_insert_default().insert(id.to_string());
    }

    /// Take one back. Like in `toggle`, this doesn't end selecting.
    pub fn remove(&self, id: &str) {
        if let Some(ids) = self.ids.borrow_mut().as_mut() {
            ids.remove(id);
        }
    }

    pub fn clear(&self) {
        self.ids.take();
    }

    /// Forget games that are gone, or that can't be changed anymore.
    pub fn check(&self, games: &[Overview]) {
        let usable = games.iter().filter(|g| g.detail.is_ok());
        let usable: BTreeSet<&String> = usable.map(|g| &g.id).collect();
        if let Some(ids) = self.ids.borrow_mut().as_mut() {
            ids.retain(|id| usable.contains(id));
        }
    }

    /// Say how many there are. `shown` is how many of them are in view, as the
    /// search and the sidebar don't change what is selected. `all` tells if that
    /// is everything in view, or is `None` if there is another button for it.
    pub fn refresh(&self, shown: usize, all: Option<bool>) {
        self.all.set_visible(all.is_some());
        self.all.set_label(match all {
            Some(true) => "Deselect All",
            _ => "Select All",
        });
        let count = self.ids.borrow().as_ref().map(|ids| ids.len());
        self.bar.set_visible(count.is_some());
        let count = count.unwrap_or_default();
        self.label.set_label(&count_text(count, shown));
        self.tags.set_sensitive(count > 0);
        self.remove.set_sensitive(count > 0);
    }
}

fn count_text(count: usize, shown: usize) -> String {
    match count - shown {
        0 => format!("{count} selected"),
        hidden => format!("{count} selected, {hidden} not shown"),
    }
}

fn games_text(count: usize) -> String {
    match count {
        1 => "1 game".into(),
        _ => format!("{count} games"),
    }
}

/// Whether all of them have the tag, or `None` if only some do.
fn have_tag(games: &[Overview], tag: &str) -> Option<bool> {
    let count = games.iter().filter(|g| has_tag(g, tag)).count();
    match count {
        0 => Some(false),
        _ if count == games.len() => Some(true),
        _ => None,
    }
}

fn has_tag(game: &Overview, tag: &str) -> bool {
    game.tags.iter().any(|t| same_tag(t, tag))
}

fn tag_list(owner: &Rc<Window>) -> gtk::Popover {
    let new = gtk::Entry::builder().placeholder_text("New tag").build();
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(320)
        .child(&list)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.append(&scroller);
    content.append(&new);
    fill_tags(owner, &list);
    let owner = Rc::downgrade(owner);
    new.connect_activate(move |new| {
        let text = new.text().trim().to_string();
        if let Some(owner) = owner.upgrade()
            && !text.is_empty()
            && change_tag(&owner, &text, true)
        {
            new.set_text("");
            fill_tags(&owner, &list);
        }
    });
    gtk::Popover::builder().child(&content).build()
}

fn fill_tags(owner: &Rc<Window>, list: &gtk::Box) {
    while let Some(row) = list.first_child() {
        list.remove(&row);
    }
    let games = owner.selected();
    let groups = Library::new(owner.host()).tag_groups().unwrap_or_default();
    for group in groups {
        if let Some(category) = &group.category {
            let heading = gtk::Label::builder()
                .label(category)
                .xalign(0.0)
                .margin_top(6)
                .css_classes(["heading", "dim-label"])
                .build();
            list.append(&heading);
        }
        for tag in group.tags {
            list.append(&tag_check(owner, &games, tag));
        }
    }
}

fn tag_check(owner: &Rc<Window>, games: &[Overview], tag: String) -> gtk::CheckButton {
    let state = have_tag(games, &tag);
    let check = gtk::CheckButton::builder()
        .label(&tag)
        .active(state == Some(true))
        .inconsistent(state.is_none())
        .build();
    if state.is_none() {
        check.set_tooltip_text(Some("Only some of them have this tag"));
    }
    let owner = Rc::downgrade(owner);
    check.connect_toggled(move |check| {
        // The first click on a tag that some have gives it to all.
        check.set_inconsistent(false);
        check.set_tooltip_text(None);
        if let Some(owner) = owner.upgrade()
            && !change_tag(&owner, &tag, check.is_active())
            && let Some(popover) = check.ancestor(gtk::Popover::static_type())
            && let Ok(popover) = popover.downcast::<gtk::Popover>()
        {
            // Some may have changed. The next time it opens, it shows which.
            popover.popdown();
        }
    });
    check
}

/// True if it worked for all that are selected.
fn change_tag(owner: &Rc<Window>, tag: &str, on: bool) -> bool {
    let selected: Vec<String> = owner.selected().into_iter().map(|g| g.id).collect();
    let result = Library::new(owner.host()).tag_all(&selected, tag, on);
    owner.changed();
    // Only those that changed, so that undoing it leaves the others alone.
    let ids = match result {
        Ok(ids) => ids,
        Err(e) => {
            owner.show_error("Couldn't Change the Tag", &format!("{e:#}"));
            return false;
        }
    };
    let tag = tag.to_string();
    if !ids.is_empty() {
        let text = match on {
            true => format!("Added “{tag}” to {}", games_text(ids.len())),
            false => format!("Took “{tag}” off {}", games_text(ids.len())),
        };
        owner.toast_undo(&text, move |owner| {
            if let Err(e) = Library::new(owner.host()).tag_all(&ids, &tag, !on) {
                owner.show_error("Couldn't Undo It for All of Them", &format!("{e:#}"));
            }
            owner.changed();
        });
    }
    true
}

/// Ask, then remove what is selected from the library, but never their files.
pub fn confirm_remove(owner: &Rc<Window>) {
    let host = owner.host().clone();
    let (go, stay): (Vec<Overview>, Vec<Overview>) = owner
        .selected()
        .into_iter()
        .partition(|g| !owner.is_busy(&g.id) && !gather::is_interrupted(&host, &g.id));
    if go.is_empty() {
        return owner.show_error("Can't Remove Them Now", &stay_text(&names(&stay)));
    }
    let owner = owner.clone();
    glib::spawn_future_local(async move {
        // Steam's file with the launch options is read once for each game.
        let found = gio::spawn_blocking(move || {
            let uses_asterism = |game: &&Overview| {
                let appid = game.steam_app;
                let options = appid.and_then(|appid| steam::launch_options(&host, appid));
                options.is_some_and(|o| steam::uses_asterism(&o))
            };
            let in_steam: Vec<Overview> = go.iter().filter(uses_asterism).cloned().collect();
            (go, in_steam)
        });
        let Ok((go, in_steam)) = found.await else {
            return owner.show_error("Can't Read the Games", "Asterism hit a bug");
        };
        let heading = match go.as_slice() {
            [game] => format!("Remove {}?", game.name),
            _ => format!("Remove {} Games?", go.len()),
        };
        let text = remove_text(&names(&go), &names(&stay), &names(&in_steam));
        let dialog = adw::AlertDialog::new(Some(&heading), Some(&text));
        dialog.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        let window = owner.gtk_window().clone();
        dialog.connect_response(Some("remove"), move |_, _| {
            // One may have been started while the question was open.
            let ids = go.iter().map(|g| g.id.clone());
            let ids: Vec<String> = ids.filter(|id| !owner.is_busy(id)).collect();
            let result = Library::new(owner.host()).remove_all(&ids);
            if result.is_ok() {
                owner.select_none();
            }
            owner.changed();
            match result {
                Ok(()) => owner.toast(&format!("Removed {}", games_text(ids.len()))),
                Err(e) => owner.show_error("Couldn't Remove All of Them", &format!("{e:#}")),
            }
        });
        dialog.present(Some(&window));
    });
}

fn names(games: &[Overview]) -> String {
    let names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
    names.join(", ")
}

/// Each of these is a list of names, and may be empty.
fn remove_text(go: &str, stay: &str, in_steam: &str) -> String {
    let mut text = format!(
        "{go}\n\nTheir settings are deleted. All other files stay, also the saves. If you want to \
         delete files of a game as well, remove it on its own page instead, which shows where \
         they are."
    );
    if !stay.is_empty() {
        text += &format!("\n\n{}", stay_text(stay));
    }
    if !in_steam.is_empty() {
        text += &format!(
            "\n\nThe launch options in Steam still contain Asterism for: {in_steam}. They start \
             anyway, but take that out before you uninstall Asterism."
        );
    }
    text
}

fn stay_text(names: &str) -> String {
    format!("These stay, because they are in use, or moving them was interrupted: {names}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_selected_but_not_shown() {
        assert_eq!(count_text(3, 3), "3 selected");
        assert_eq!(count_text(3, 1), "3 selected, 2 not shown");
    }

    #[test]
    #[ignore = "needs a display"]
    fn taking_back_the_last_one_does_not_end_it() {
        gtk::init().unwrap();
        let selection = Selection::new();
        assert!(!selection.is_active());
        selection.toggle("a");
        selection.toggle("a");
        assert!(selection.is_active() && !selection.contains("a"));
        selection.refresh(0, None);
        assert!(selection.bar.is_visible() && !selection.remove.is_sensitive());
        // One that is gone isn't changed.
        selection.add("b");
        selection.check(&[]);
        assert!(!selection.contains("b"));
        selection.clear();
        selection.refresh(0, None);
        assert!(!selection.is_active() && !selection.bar.is_visible());
    }

    #[test]
    fn only_mentions_what_there_is() {
        let text = remove_text("A, B", "", "");
        assert!(text.starts_with("A, B\n"), "{text}");
        assert!(!text.contains("These stay") && !text.contains("Steam"));
        let text = remove_text("A", "C", "A");
        assert!(text.contains("interrupted: C.") && text.contains("Asterism for: A."));
    }
}
