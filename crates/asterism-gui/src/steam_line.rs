//! The line that makes Steam start a game through Asterism. It is only shown:
//! putting it into Steam is up to the user.

use crate::window::Window;
use adw::gtk;
use adw::prelude::*;
use asterism_core::host::Host;
use asterism_core::steam;
use std::rc::Rc;

pub struct SteamLine {
    appid: u32,
    pub group: adw::PreferencesGroup,
    /// Has the line as its title, and below it whether Steam has it.
    row: adw::ActionRow,
}

impl SteamLine {
    pub fn new(owner: &Rc<Window>, appid: u32) -> Self {
        let group = adw::PreferencesGroup::builder()
            .title("Steam Launch Options")
            .description(
                "Steam only uses the settings here and under Performance with this line. Paste it \
                 in Steam, in the game's Properties under General.",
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
        Self { appid, group, row }
    }

    pub fn refresh(&self, host: &Host) {
        let options = steam::launch_options(host, self.appid);
        let current = options.as_deref().unwrap_or_default();
        self.row.set_title(&steam::launch_line(host, current));
        self.row.set_subtitle(match &options {
            None => "Couldn't find out whether it is set",
            Some(o) if steam::uses_asterism(o) => "Set in Steam",
            Some(o) if o.trim().is_empty() => {
                "Not set yet. Steam may take until it closes to save a change"
            }
            Some(_) => {
                "Not set yet. Includes your current launch options. Steam may take until it \
                 closes to save a change"
            }
        });
    }
}
