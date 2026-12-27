//! The Performance tab: GameMode, MangoHud and gamescope.

use crate::settings::{Editor, entry_row, join_args, split_args, with};
use adw::prelude::*;
use adw::{glib, gtk};
use anyhow::{Result, anyhow};
use asterism_core::host::Host;
use asterism_core::library::New;
use asterism_core::tools::{self, Size, Tools};
use std::cell::RefCell;
use std::rc::Rc;

/// Reads an option as text; `None` if it isn't set.
type Get = fn(&Tools) -> Option<String>;

type Needs = fn(&Tools) -> bool;

/// A value and what to call it. The first one of a list is the default.
type Choices = &'static [(&'static str, &'static str)];

const PRESETS: Choices = &[
    ("", "MangoHud's settings"),
    ("1", "Only frames per second"),
    ("2", "One line at the top"),
    ("3", "Detailed"),
    ("4", "Everything"),
];
const WINDOWS: Choices = &[
    ("fullscreen", "Fullscreen"),
    ("borderless", "Borderless window"),
    ("window", "Window"),
];
const FILTERS: Choices = &[
    ("linear", "Smooth"),
    ("fsr", "AMD FSR"),
    ("nis", "NVIDIA Image Scaling"),
    ("sgsr", "Snapdragon GSR"),
    ("pixel", "Pixel art"),
    ("nearest", "Hard pixels"),
];
const SCALERS: Choices = &[
    ("auto", "Automatic"),
    ("fit", "Fit, with black bars"),
    ("fill", "Fill, cutting off edges"),
    ("stretch", "Stretch"),
    ("integer", "Whole steps only"),
];

pub struct ToolRows {
    pub groups: Vec<adw::PreferencesGroup>,
    rows: Vec<Row>,
}

struct Row {
    /// Its name in the settings file.
    option: &'static str,
    get: Get,
    kind: Kind,
    /// The tool that has to be on for this row to matter.
    needs: Option<Needs>,
}

enum Kind {
    Switch {
        row: adw::SwitchRow,
        subtitle: &'static str,
        /// What has to be installed: the program, and its usual package.
        program: Option<(&'static str, &'static str)>,
    },
    Choice {
        row: adw::ComboRow,
        choices: Choices,
        /// How a choice is saved.
        save: fn(&str) -> New,
    },
    Text {
        row: adw::EntryRow,
        title: &'static str,
        default: String,
        /// What the row was last filled with, so that a refresh does not wipe
        /// text that is being typed.
        loaded: RefCell<Option<String>>,
        save: fn(&str) -> Result<New>,
    },
}

impl Kind {
    fn widget(&self) -> &adw::PreferencesRow {
        match self {
            Kind::Switch { row, .. } => row.upcast_ref(),
            Kind::Choice { row, .. } => row.upcast_ref(),
            Kind::Text { row, .. } => row.upcast_ref(),
        }
    }
}

fn row(option: &'static str, get: Get, kind: Kind, needs: Option<Needs>) -> Row {
    Row {
        option,
        get,
        kind,
        needs,
    }
}

fn switch(
    title: &str,
    subtitle: &'static str,
    program: Option<(&'static str, &'static str)>,
) -> Kind {
    let row = adw::SwitchRow::builder().title(title).build();
    Kind::Switch {
        row,
        subtitle,
        program,
    }
}

fn choice(title: &str, choices: Choices, save: fn(&str) -> New) -> Kind {
    let row = adw::ComboRow::builder().title(title).build();
    Kind::Choice { row, choices, save }
}

fn text(title: &'static str, default: String, save: fn(&str) -> Result<New>) -> Kind {
    Kind::Text {
        row: entry_row(title),
        title,
        default,
        loaded: RefCell::default(),
        save,
    }
}

fn shown<T: ToString>(value: Option<T>) -> Option<String> {
    value.map(|v| v.to_string())
}

fn save_text(text: &str) -> New {
    New::Text(text.into())
}

fn save_size(text: &str) -> Result<New> {
    let size: Size = text.parse().map_err(|e: String| anyhow!(e))?;
    Ok(New::Text(size.to_string()))
}

fn save_number(text: &str) -> Result<New> {
    let number = text.parse();
    number
        .map(New::Number)
        .map_err(|_| anyhow!("'{text}' is not a whole number"))
}

impl ToolRows {
    pub fn new() -> Self {
        let screen = tools::screen().map_or("your screen".into(), |s| s.to_string());
        let hud: Needs = Tools::uses_mangohud;
        let scope: Needs = Tools::uses_gamescope;
        let general: Vec<Row> = vec![
            row(
                "gamemode",
                |t| shown(t.gamemode),
                switch(
                    "GameMode",
                    "Tunes the system for speed while the game runs",
                    Some(("gamemoded", "gamemode")),
                ),
                None,
            ),
            row(
                "mangohud.enabled",
                |t| shown(t.mangohud.enabled),
                switch(
                    "MangoHud",
                    "Shows frames per second and load on top of the game",
                    Some(("mangohud", "mangohud")),
                ),
                None,
            ),
            row(
                "mangohud.preset",
                |t| shown(t.mangohud.preset),
                choice("Overlay", PRESETS, |text| {
                    text.parse().map_or(New::Inherit, New::Number)
                }),
                Some(hud),
            ),
        ];
        let gamescope: Vec<Row> = vec![
            row(
                "gamescope.enabled",
                |t| shown(t.gamescope.enabled),
                switch(
                    "Use gamescope",
                    "Can enlarge the picture and limit frames",
                    Some(("gamescope", "gamescope")),
                ),
                None,
            ),
            row(
                "gamescope.window",
                |t| shown(t.gamescope.window),
                choice("Window", WINDOWS, save_text),
                Some(scope),
            ),
            row(
                "gamescope.output",
                |t| shown(t.gamescope.output),
                text("Output resolution", screen, save_size),
                Some(scope),
            ),
            row(
                "gamescope.game",
                |t| shown(t.gamescope.game),
                text("Game resolution", "same as output".into(), save_size),
                Some(scope),
            ),
            row(
                "gamescope.filter",
                |t| shown(t.gamescope.filter),
                choice("Upscaling", FILTERS, save_text),
                Some(scope),
            ),
            row(
                "gamescope.sharpness",
                |t| shown(t.gamescope.sharpness),
                text(
                    "Sharpness, 0 (strongest) to 20 (weakest)",
                    // What gamescope itself uses.
                    "2".into(),
                    save_number,
                ),
                Some(Tools::sharpens),
            ),
            row(
                "gamescope.scaler",
                |t| shown(t.gamescope.scaler),
                choice("Picture size", SCALERS, save_text),
                Some(scope),
            ),
            row(
                "gamescope.fps",
                |t| shown(t.gamescope.fps),
                text("Frames per second, 0 for no limit", "0".into(), save_number),
                Some(scope),
            ),
            row(
                "gamescope.vrr",
                |t| shown(t.gamescope.vrr),
                switch("Variable refresh rate", "If the screen supports it", None),
                Some(scope),
            ),
            row(
                "gamescope.hdr",
                |t| shown(t.gamescope.hdr),
                switch("HDR", "If the screen and the game support it", None),
                Some(scope),
            ),
            row(
                "gamescope.args",
                |t| t.gamescope.args.as_deref().map(join_args),
                text("More arguments", "none".into(), |text| {
                    Ok(New::List(split_args(text)?))
                }),
                Some(scope),
            ),
        ];
        let mut groups = Vec::new();
        let mut rows = Vec::new();
        for (title, description, list) in [
            ("", "", general),
            (
                "Gamescope",
                "Runs the game on a virtual screen of its own",
                gamescope,
            ),
        ] {
            let group = adw::PreferencesGroup::builder()
                .title(title)
                .description(description)
                .build();
            for row in list {
                group.add(row.kind.widget());
                rows.push(row);
            }
            groups.push(group);
        }
        Self { groups, rows }
    }

    pub fn connect(&self, editor: &Rc<Editor>) {
        for row in &self.rows {
            let (weak, option, get) = (Rc::downgrade(editor), row.option, row.get);
            match &row.kind {
                Kind::Switch { row, .. } => {
                    row.connect_active_notify(move |row| {
                        with(&weak, |editor| {
                            editor.save_switch(option, get, row.is_active())
                        });
                    });
                }
                Kind::Choice { row, choices, save } => {
                    let (choices, save) = (*choices, *save);
                    row.connect_selected_notify(move |row| {
                        // The first entry follows the defaults.
                        let chosen = (row.selected() as usize).checked_sub(1);
                        let new = chosen.and_then(|i| choices.get(i));
                        let new = new.map_or(New::Inherit, |(value, _)| save(value));
                        with(&weak, |editor| {
                            editor.save(|l| l.set_tool(editor.scope(), option, new));
                        });
                    });
                }
                Kind::Text { row, save, .. } => {
                    let save = *save;
                    row.connect_apply(move |row| {
                        let text = row.text();
                        with(&weak, |editor| {
                            editor.save(|l| {
                                let new = match text.trim() {
                                    "" => New::Inherit,
                                    text => save(text)?,
                                };
                                l.set_tool(editor.scope(), option, new)
                            });
                        });
                    });
                }
            }
        }
    }

    pub fn fill(&self, host: &Host, own: &Tools, inherited: &Tools, effective: &Tools) {
        for row in &self.rows {
            let visible = row.needs.is_none_or(|needs| needs(effective));
            row.kind.widget().set_visible(visible);
            let (own, above) = ((row.get)(own), (row.get)(inherited));
            match &row.kind {
                Kind::Switch {
                    row: widget,
                    subtitle,
                    program,
                } => {
                    let on = (row.get)(effective).as_deref() == Some("true");
                    widget.set_active(on);
                    let missing = program.filter(|(p, _)| host.find_program(p).is_none());
                    // Still possible to switch off.
                    widget.set_sensitive(on || missing.is_none());
                    widget.set_subtitle(&match missing {
                        Some((_, package)) if on => format!(
                            "Not installed, so games won't start. Install the package \
                             “{package}”, or switch this off"
                        ),
                        Some((_, package)) => {
                            format!("Not installed. Install the package “{package}” to use this")
                        }
                        None => subtitle.to_string(),
                    });
                }
                Kind::Choice {
                    row: widget,
                    choices,
                    ..
                } => fill_choice(widget, choices, own, above),
                Kind::Text {
                    row: widget,
                    title,
                    default,
                    loaded,
                    ..
                } => {
                    let default = above.unwrap_or_else(|| default.clone());
                    let title = format!("{title} (default: {default})");
                    widget.set_title(&glib::markup_escape_text(&title));
                    let own = own.unwrap_or_default();
                    if loaded.borrow().as_ref() != Some(&own) {
                        widget.set_text(&own);
                        loaded.replace(Some(own));
                    }
                }
            }
        }
    }
}

fn fill_choice(row: &adw::ComboRow, choices: Choices, own: Option<String>, above: Option<String>) {
    let find = |value: &str| choices.iter().position(|(v, _)| *v == value);
    let default = above.as_deref().and_then(find).unwrap_or(0);
    let mut names = vec![format!("Default ({})", choices[default].1)];
    names.extend(choices.iter().map(|(_, name)| name.to_string()));
    let current = row.model().and_downcast::<gtk::StringList>();
    if current.and_then(|list| list.string(0)).as_deref() != Some(names[0].as_str()) {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        row.set_model(Some(&gtk::StringList::new(&names)));
    }
    let selected = own.as_deref().and_then(find).map_or(0, |i| i + 1);
    row.set_selected(selected as u32);
}
