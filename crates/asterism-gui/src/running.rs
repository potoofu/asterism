//! The button in the header that shows what is running right now.

use crate::art;
use crate::card::keep_inside;
use crate::window::Window;
use adw::prelude::*;
use adw::{glib, gtk};
use asterism_core::library::Overview;
use asterism_core::play::Play;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

/// A game that was started, or whose components are being installed.
#[derive(Clone)]
pub struct Session {
    /// Doesn't advance while the computer sleeps, just like the play time.
    since: Instant,
    /// The play time before this, or `None` if this isn't playing.
    before: Option<Play>,
}

impl Session {
    pub fn start(before: Option<Play>) -> Self {
        Self {
            since: Instant::now(),
            before,
        }
    }

    /// For a game that has been running for a while already.
    pub fn since(age: Duration, before: Play) -> Self {
        let now = Instant::now();
        Self {
            since: now.checked_sub(age).unwrap_or(now),
            before: Some(before),
        }
    }

    /// How long it has been running, and on a second line the total play time.
    fn describe(&self) -> String {
        describe(self.since.elapsed(), self.before)
    }
}

fn describe(elapsed: Duration, before: Option<Play>) -> String {
    let time = |seconds| {
        let play = Play {
            seconds,
            ..Default::default()
        };
        play.total().unwrap_or("less than a minute".into())
    };
    let now = elapsed.as_secs();
    match before {
        // The total would be the same.
        Some(before) if before.seconds == 0 => format!("Playing for {}", time(now)),
        Some(before) => format!(
            "Playing for {}\nTotal: {}",
            time(now),
            time(before.seconds + now)
        ),
        None => format!("Installing components for {}", time(now)),
    }
}

pub struct Running {
    /// Only visible while something runs.
    pub button: gtk::MenuButton,
    popover: gtk::Popover,
    count: gtk::Label,
    list: gtk::ListBox,
    /// The label to keep up to date for each row.
    times: Rc<RefCell<Vec<(Session, gtk::Label)>>>,
}

impl Running {
    pub fn new() -> Self {
        let count = gtk::Label::new(None);
        let content = gtk::Box::builder().spacing(6).build();
        content.append(&gtk::Image::from_icon_name("applications-games-symbolic"));
        content.append(&count);

        let title = gtk::Label::builder()
            .label("Running Now")
            .halign(gtk::Align::Start)
            .margin_start(6)
            .css_classes(["title-4"])
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        // Grows with the games, and scrolls once there are many.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .width_request(crate::scale::scaled(320))
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        card.append(&title);
        card.append(&scroller);
        let popover = gtk::Popover::builder()
            .child(&card)
            .css_classes(["asterism-running"])
            .build();
        let button = gtk::MenuButton::builder()
            .child(&content)
            .tooltip_text("Running games")
            .popover(&popover)
            .visible(false)
            .build();
        keep_inside(&button, &scroller);

        // The row carries the game's ID as its widget name.
        list.connect_row_activated({
            let popover = popover.downgrade();
            move |list, row| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                let _ = list.activate_action("app.details", Some(&row.widget_name().to_variant()));
            }
        });
        let times: Rc<RefCell<Vec<(Session, gtk::Label)>>> = Rc::default();
        // Only count while someone is looking.
        popover.connect_map({
            let times = times.clone();
            move |popover| {
                update(&times);
                let (popover, times) = (popover.downgrade(), times.clone());
                glib::timeout_add_seconds_local(1, move || {
                    if !popover.upgrade().is_some_and(|p| p.is_mapped()) {
                        return glib::ControlFlow::Break;
                    }
                    update(&times);
                    glib::ControlFlow::Continue
                });
            }
        });
        Self {
            button,
            popover,
            count,
            list,
            times,
        }
    }

    /// Show these games, the one that was started last on top.
    pub fn fill(&self, owner: &Weak<Window>, mut running: Vec<(Overview, Session)>) {
        running.sort_by_key(|(_, session)| std::cmp::Reverse(session.since));
        if running.is_empty() {
            self.popover.popdown();
        }
        self.button.set_visible(!running.is_empty());
        self.count.set_label(&running.len().to_string());
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let mut times = Vec::new();
        for (game, session) in running {
            let (row, time) = self.row(owner, &game);
            self.list.append(&row);
            times.push((session, time));
        }
        self.times.replace(times);
        update(&self.times);
    }

    fn row(&self, owner: &Weak<Window>, game: &Overview) -> (gtk::ListBoxRow, gtk::Label) {
        let cover = art::frame(48, 72);
        cover.set_valign(gtk::Align::Center);
        match (&game.cover, owner.upgrade()) {
            (Some(path), Some(owner)) => owner.images().show_cover(&cover, path),
            _ => {
                let icon = gtk::Image::from_icon_name("applications-games-symbolic");
                icon.add_css_class("dim-label");
                cover.add_overlay(&icon);
            }
        }
        let name = gtk::Label::builder()
            .label(&game.name)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        let time = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label", "caption"])
            .build();
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text.append(&name);
        text.append(&time);
        let stop = gtk::Button::builder()
            .icon_name("media-playback-stop-symbolic")
            .tooltip_text("Stop")
            .valign(gtk::Align::Center)
            .build();
        // Not with `action_name`: the card has to close before the question.
        stop.connect_clicked({
            let (owner, id) = (owner.clone(), game.id.clone());
            let popover = self.popover.downgrade();
            move |_| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                if let Some(owner) = owner.upgrade() {
                    owner.stop(&id);
                }
            }
        });
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        content.append(&cover);
        content.append(&text);
        content.append(&stop);
        let row = gtk::ListBoxRow::builder()
            .child(&content)
            .tooltip_text(&game.name)
            .build();
        row.set_widget_name(&game.id);
        (row, time)
    }
}

fn update(times: &RefCell<Vec<(Session, gtk::Label)>>) {
    for (session, label) in times.borrow().iter() {
        label.set_label(&session.describe());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_this_session_to_the_total() {
        let before = Play {
            seconds: 3600,
            ..Default::default()
        };
        assert_eq!(
            describe(Duration::from_secs(150), Some(before)),
            "Playing for 2 min\nTotal: 1 h 2 min"
        );
        assert_eq!(
            describe(Duration::ZERO, Some(Play::default())),
            "Playing for less than a minute"
        );
        assert_eq!(
            describe(Duration::from_secs(60), None),
            "Installing components for 1 min"
        );
    }
}
