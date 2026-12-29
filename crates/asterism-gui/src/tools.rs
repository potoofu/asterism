//! The Performance tab: GameMode, MangoHud and gamescope.

use crate::settings::{Editor, fill_text, join_args, save_when_done, split_args, with};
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
    ("", "your own"),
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
    pub sections: Vec<Section>,
}

pub struct Section {
    pub group: adw::PreferencesGroup,
    rows: Vec<Row>,
}

struct Row {
    /// Its name in the settings file.
    option: &'static str,
    get: Get,
    kind: Kind,
    /// What has to be on for this row to matter; greyed out otherwise.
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

fn section(title: &str, description: &str, rows: Vec<Row>) -> Section {
    let group = adw::PreferencesGroup::builder()
        .title(title)
        .description(description)
        .build();
    for row in &rows {
        group.add(row.kind.widget());
    }
    Section { group, rows }
}

impl Section {
    /// More rows in a block of their own, below a small heading.
    fn topic(mut self, title: &str, description: &str, rows: Vec<Row>) -> Self {
        let block = gtk::Box::new(gtk::Orientation::Vertical, 0);
        block.add_css_class("asterism-topic");
        for (text, class) in [(title, "caption-heading"), (description, "caption")] {
            if !text.is_empty() {
                let label = gtk::Label::builder()
                    .label(text)
                    .xalign(0.0)
                    .wrap(true)
                    .css_classes([class, "dim-label"])
                    .build();
                block.append(&label);
            }
        }
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        for row in &rows {
            list.append(row.kind.widget());
        }
        block.append(&list);
        // A group puts whatever isn't a row below its own rows.
        self.group.add(&block);
        self.rows.extend(rows);
        self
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
        row: adw::EntryRow::builder().title(title).build(),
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
        let sections = vec![
            section(
                "GameMode",
                "Tunes the system for speed while the game runs",
                vec![row(
                    "gamemode",
                    |t| shown(t.gamemode),
                    switch("Use GameMode", "", Some(("gamemoded", "gamemode"))),
                    None,
                )],
            ),
            section(
                "MangoHud",
                "Shows frames per second and load on top of the game",
                vec![
                    row(
                        "mangohud.enabled",
                        |t| shown(t.mangohud.enabled),
                        switch("Use MangoHud", "", Some(("mangohud", "mangohud"))),
                        None,
                    ),
                    row(
                        "mangohud.preset",
                        |t| shown(t.mangohud.preset),
                        choice("Layout", PRESETS, |text| {
                            text.parse().map_or(New::Inherit, New::Number)
                        }),
                        Some(hud),
                    ),
                ],
            ),
            section(
                "Gamescope",
                "Runs the game on a virtual screen of its own, which can enlarge the picture \
                 and limit frames",
                vec![row(
                    "gamescope.enabled",
                    |t| shown(t.gamescope.enabled),
                    switch("Use gamescope", "", Some(("gamescope", "gamescope"))),
                    None,
                )],
            )
            .topic(
                "Window, resolution and mouse",
                "",
                vec![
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
                        "gamescope.lock_cursor",
                        |t| shown(t.gamescope.lock_cursor),
                        switch(
                            "Lock the mouse to the game",
                            "If the cursor leaves the game while you move the camera. \
                             Also applies in menus.",
                            None,
                        ),
                        Some(scope),
                    ),
                ],
            )
            .topic(
                "Upscaling",
                "Used if the game's resolution is lower than the output. Sharpness only works \
                 with FSR, NVIDIA Image Scaling and Snapdragon GSR.",
                vec![
                    row(
                        "gamescope.filter",
                        |t| shown(t.gamescope.filter),
                        choice("Method", FILTERS, save_text),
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
                ],
            )
            .topic(
                "Frames and colors",
                "",
                vec![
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
                ],
            )
            .topic(
                "Advanced",
                "",
                vec![row(
                    "gamescope.args",
                    |t| t.gamescope.args.as_deref().map(join_args),
                    text("More arguments", "none".into(), |text| {
                        Ok(New::List(split_args(text)?))
                    }),
                    Some(scope),
                )],
            ),
        ];
        Self { sections }
    }

    fn rows(&self) -> impl Iterator<Item = &Row> {
        self.sections.iter().flat_map(|section| &section.rows)
    }

    pub fn connect(&self, editor: &Rc<Editor>) {
        for row in self.rows() {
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
                    save_when_done(row, move |row| {
                        let text = row.text();
                        weak.upgrade().is_some_and(|editor| {
                            editor.save(|l| {
                                let new = match text.trim() {
                                    "" => New::Inherit,
                                    text => save(text)?,
                                };
                                l.set_tool(editor.scope(), option, new)
                            })
                        })
                    });
                }
            }
        }
    }

    pub fn fill(&self, host: &Host, own: &Tools, inherited: &Tools, effective: &Tools) {
        for row in self.rows() {
            // Greyed out rather than hidden, so that nothing jumps around and
            // one can see what there is.
            let usable = row.needs.is_none_or(|needs| needs(effective));
            row.kind.widget().set_sensitive(usable);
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
                    widget.set_sensitive(usable && (on || missing.is_none()));
                    widget.set_subtitle(&match missing {
                        Some((_, package)) if on => format!(
                            "Not installed, so games won't start. Install “{package}”, or switch \
                             this off"
                        ),
                        Some((_, package)) => {
                            format!("Not installed. Install “{package}” to use this")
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
                        fill_text(widget, &own);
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
