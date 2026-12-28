//! The line that makes Steam start a game through Asterism. It is only shown:
//! putting it into Steam is up to the user.

use crate::settings::{Tabs, opening_row};
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use asterism_core::host::Host;
use asterism_core::launch_options::{self, Kind, Part};
use asterism_core::library::{Library, Scope};
use asterism_core::steam;
use std::cell::RefCell;
use std::rc::Rc;

/// The tab with everything about Steam.
pub const TAB: &str = "Steam";

pub struct SteamLine {
    appid: u32,
    pub group: adw::PreferencesGroup,
    /// Has the line as its title, and below it whether Steam has it.
    row: adw::ActionRow,
    /// For the tabs whose settings need the line; shown while it is missing.
    pub warnings: [adw::PreferencesGroup; 2],
    /// The launch options that Asterism has settings for.
    pub own: adw::PreferencesGroup,
    /// What `own` shows now.
    parts: RefCell<Vec<(Part, adw::ActionRow)>>,
    stack: glib::WeakRef<adw::ViewStack>,
}

impl SteamLine {
    pub fn new(owner: &Rc<Window>, tabs: &Tabs, appid: u32) -> Self {
        let group = adw::PreferencesGroup::builder()
            .title("Launch Options")
            .description(
                "Steam only uses the settings under Launch and Performance with this line. Paste \
                 it in Steam, in the game's Properties under General.",
            )
            .build();
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title_selectable(true)
            .build();
        let copy = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text("Copy")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        // `Weak`, because the window owns the page that this is on.
        let (owner, line) = (Rc::downgrade(owner), row.downgrade());
        copy.connect_clicked(move |button| {
            if let (Some(owner), Some(line)) = (owner.upgrade(), line.upgrade()) {
                button.clipboard().set_text(&line.title());
                owner.toast("Copied");
            }
        });
        row.add_suffix(&copy);
        group.add(&row);
        Self {
            appid,
            group,
            row,
            warnings: [warning(tabs), warning(tabs)],
            own: adw::PreferencesGroup::builder()
                .title("Already in Your Launch Options")
                .description(
                    "Asterism has settings for these, too. Set them here, and the line above \
                     leaves them out. Or keep them in Steam.",
                )
                .build(),
            parts: RefCell::default(),
            stack: tabs.stack.downgrade(),
        }
    }

    pub fn refresh(&self, host: &Host, id: &str) {
        let options = steam::launch_options(host, self.appid);
        let current = options.as_deref().unwrap_or_default();
        let settings = Library::new(host).scoped(&Scope::Game(id.into()));
        let settings = settings.map(|s| s.effective).unwrap_or_default();
        let parts = launch_options::parts(current, &settings);
        let shorter = launch_options::without_covered(current, &parts);
        self.row.set_title(&steam::launch_line(host, &shorter));
        let (done, open): (Vec<Part>, Vec<Part>) = parts.into_iter().partition(|p| p.covered);
        self.fill_own(open);
        let done: Vec<&str> = done.iter().map(|part| setting(&part.kind).1).collect();
        self.row.set_subtitle(&match &options {
            None => "Couldn't find out whether it is set".into(),
            Some(o) => status(o, &shorter, &done.join(", ")),
        });
        let missing = options.is_some_and(|o| !steam::uses_asterism(&o));
        for warning in &self.warnings {
            warning.set_visible(missing);
        }
    }

    fn fill_own(&self, parts: Vec<Part>) {
        self.own.set_visible(!parts.is_empty());
        if self.parts.borrow().iter().map(|(part, _)| part).eq(&parts) {
            return;
        }
        for (_, row) in self.parts.take() {
            self.own.remove(&row);
        }
        let mut rows = Vec::new();
        for part in parts {
            let (tab, name) = setting(&part.kind);
            let row = opening_row("", "");
            row.set_use_markup(false);
            row.set_title(&part.text);
            row.set_subtitle(&match &part.kind {
                // Its name is in the title.
                Kind::Variable(variable) if variable == name => format!("Can be set under {tab}"),
                _ => format!("Can be set under {tab}: {name}"),
            });
            let stack = self.stack.clone();
            row.connect_activated(move |_| {
                if let Some(stack) = stack.upgrade() {
                    stack.set_visible_child_name(tab);
                }
            });
            self.own.add(&row);
            rows.push((part, row));
        }
        self.parts.replace(rows);
    }
}

/// Whether Steam has the line. `shorter` are the launch options without `done`,
/// which is set in Asterism.
fn status(options: &str, shorter: &str, done: &str) -> String {
    let mut text = String::from(match steam::uses_asterism(options) {
        true if done.is_empty() => return "Set in Steam".into(),
        true => "Set in Steam, but it can be shorter now. Copy it again.",
        false => "Not set yet.",
    });
    if !done.is_empty() {
        text += &format!(" Leaves out what is set in Asterism: {done}.");
    }
    if !steam::uses_asterism(options) && !["", "%command%"].contains(&shorter.trim()) {
        text += " Includes your current launch options.";
    }
    text + " Steam may take until it closes to save a change"
}

/// The tab that has the setting, and what the setting is called.
fn setting(kind: &Kind) -> (&'static str, &str) {
    match kind {
        Kind::GameMode => ("Performance", "GameMode"),
        Kind::MangoHud => ("Performance", "MangoHud"),
        Kind::Gamescope => ("Performance", "Gamescope"),
        Kind::Wrapper => ("Launch", "Wrapper programs"),
        Kind::Variable(name) => match name.as_str() {
            "LANG" | "LC_ALL" => ("Launch", "Language and region"),
            "TZ" => ("Launch", "Time zone"),
            _ => ("Launch", name),
        },
    }
}

fn warning(tabs: &Tabs) -> adw::PreferencesGroup {
    let row = opening_row(
        "Steam doesn't use these settings yet",
        "It needs a line in the game's launch options",
    );
    let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
    icon.add_css_class("warning");
    row.add_prefix(&icon);
    // `Weak`, because the stack holds the page that this is on.
    let stack = tabs.stack.downgrade();
    row.connect_activated(move |_| {
        if let Some(stack) = stack.upgrade() {
            stack.set_visible_child_name(TAB);
        }
    });
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    group
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_the_line_is_good_for() {
        let ours = "asterism steam-run %command%";
        assert_eq!(status(ours, ours, ""), "Set in Steam");
        let old = "gamemoderun asterism steam-run %command%";
        let text = status(old, ours, "GameMode");
        assert!(text.starts_with("Set in Steam, but") && text.contains("Asterism: GameMode."));
        let text = status("A=1 %command%", "%command%", "A");
        assert!(
            text.contains("Asterism: A.") && !text.contains("Includes"),
            "{text}"
        );
        assert!(status("-novid", "-novid", "").contains("Includes"));
        assert!(!status("", "", "").contains("Includes"));
    }
}
