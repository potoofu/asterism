//! Game files and the layered settings: global -> runner -> game -> one-off.

use crate::app_icon::AppIcon;
use crate::sandbox::SandboxLayer;
use crate::source::{Origin, Store};
use crate::tools::{Gamescope, Mangohud, Tools};
use crate::view::{Background, Column, Constellation, Sort};
use anyhow::{Context, Result, bail};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::ops::RangeInclusive;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Runner {
    Native,
    Wine,
    Proton,
    Steam,
}

impl fmt::Display for Runner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Runner::Native => "native",
            Runner::Wine => "wine",
            Runner::Proton => "proton",
            Runner::Steam => "steam",
        })
    }
}

/// Settings that may appear in any layer.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub env: BTreeMap<String, String>,
    /// Programs put in front of the game, e.g. `["strace"]`. Replaces the
    /// list of the layer below, so `[]` switches wrappers off.
    pub wrappers: Option<Vec<String>>,
    pub gamemode: Option<bool>,
    pub mangohud: Mangohud,
    pub gamescope: Gamescope,
    pub dll_overrides: BTreeMap<String, String>,
    /// Name or path of a Proton build.
    pub proton: Option<String>,
    /// Language and region for the game, for example `ja_JP.UTF-8`.
    pub locale: Option<String>,
    /// For example `Asia/Tokyo`.
    pub timezone: Option<String>,
    pub hooks: Hooks,
    pub sandbox: SandboxLayer,
}

impl Settings {
    pub fn tools(&self) -> Tools {
        Tools {
            gamemode: self.gamemode,
            mangohud: self.mangohud.clone(),
            gamescope: self.gamescope.clone(),
        }
    }
}

/// Shell commands run on the host, outside the sandbox.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Hooks {
    pub pre: Vec<String>,
    pub post: Vec<String>,
}

/// `config.toml`
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Global {
    /// Where new games get their own folder.
    pub folder: Option<PathBuf>,
    /// Where to download games and updates to, instead of next to the game.
    pub download_folder: Option<PathBuf>,
    /// Show the library as a table instead of covers.
    pub list_view: bool,
    /// Leave out the sidebar with the tags.
    pub hide_sidebar: bool,
    pub sort: Sort,
    /// Columns of the list view, besides the name.
    pub columns: Option<Vec<Column>>,
    /// Tags to choose from, besides those that games already have.
    pub tags: Vec<String>,
    /// Games with one of these tags are only shown when asking for the tag.
    pub hidden_tags: Vec<String>,
    /// How tags without a category are arranged. Those not in here follow by name.
    pub tag_order: Vec<String>,
    /// Headings for tags, in the order in which they are shown.
    pub tag_categories: Vec<TagCategory>,
    /// The icon of a tag, see `tags::IconSource`.
    pub tag_icons: BTreeMap<String, String>,
    /// Look for artwork online whenever a game is added.
    pub find_artwork: bool,
    /// The icon of Asterism itself, see app_icon.rs.
    pub app_icon: AppIcon,
    pub background: Background,
    /// Part of the night sky.
    pub constellation: Constellation,
    /// Let the stars fade in and out.
    pub twinkling_stars: bool,
    /// Use the desktop's font for headings too, instead of the pixel font.
    pub system_font: bool,
    /// Use the desktop's icons instead of the pixel icons.
    pub system_icons: bool,
    /// Turn the covers in the library into pixel art.
    pub pixel_covers: bool,
    /// Only highlight what the mouse is on, instead of raising it.
    pub basic_hover: bool,
    /// The size of everything in the window, in percent.
    pub ui_scale: Option<u32>,
    /// Leave out the scorpion at the bottom of the sidebar.
    pub hide_scorpion: bool,
    /// Keep running in the tray when the window is closed.
    pub close_to_tray: bool,
    /// Get the window out of the way when a game starts.
    pub minimize_on_launch: bool,
    /// Stores that aren't offered. Games from them stay in the library.
    pub disabled_stores: Vec<Store>,
    pub backups: Backups,
    pub defaults: Settings,
    pub runner: BTreeMap<Runner, Settings>,
    /// Asterism 0.4 and 0.5 had this setting. It does nothing anymore, but files
    /// that still have it must not become invalid.
    #[serde(rename = "sleepy_scorpion")]
    _sleepy_scorpion: IgnoredAny,
}

/// `[[tag_categories]]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagCategory {
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Selecting one of its tags in the sidebar deselects the others.
    #[serde(default)]
    pub single: bool,
}

/// `[backups]` in `config.toml`: about those of saves.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Backups {
    /// Make them after playing, and before anything that can go wrong.
    pub automatic: bool,
    /// How many of the automatic ones to keep for each game.
    pub keep: u32,
    /// Where they go, instead of Asterism's own data folder.
    pub folder: Option<PathBuf>,
}

impl Default for Backups {
    fn default() -> Self {
        Self {
            automatic: true,
            keep: 5,
            folder: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    runner: Runner,
    exe: Option<PathBuf>,
    #[serde(default)]
    args: Vec<String>,
    dir: Option<PathBuf>,
    prefix: Option<PathBuf>,
    folder: Option<PathBuf>,
    appid: Option<u32>,
    umu_id: Option<String>,
    source: Option<Origin>,
    #[serde(default)]
    installed: Installed,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    program: bool,
    #[serde(default)]
    save_folders: Vec<PathBuf>,
}

/// `[installed]` in a game file: what was downloaded from the store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Installed {
    pub language: Option<String>,
    /// Of the game and its add-ons, by the ID that the store uses.
    pub versions: BTreeMap<String, String>,
}

const ENTRY_KEYS: &[&str] = &[
    "name",
    "runner",
    "exe",
    "args",
    "dir",
    "prefix",
    "folder",
    "appid",
    "umu_id",
    "source",
    "installed",
    "tags",
    "program",
    "save_folders",
];

/// `games/<id>.toml`
#[derive(Debug, Clone)]
pub struct Game {
    pub id: String,
    pub name: String,
    pub runner: Runner,
    pub exe: Option<PathBuf>,
    pub args: Vec<String>,
    /// Install directory; defaults to the directory holding `exe`.
    pub dir: Option<PathBuf>,
    pub prefix: Option<PathBuf>,
    /// Holds the private home, the prefix and possibly the game itself.
    /// Defaults to a folder in Asterism's own data directory.
    pub folder: Option<PathBuf>,
    /// Steam app ID, for the steam runner.
    pub appid: Option<u32>,
    /// umu database ID, which selects protonfixes.
    pub umu_id: Option<String>,
    /// The store it was imported from.
    pub source: Option<Origin>,
    pub installed: Installed,
    pub tags: Vec<String>,
    /// A program rather than a game; listed separately.
    pub program: bool,
    /// Folders to back up, besides those that Asterism finds. A relative one is
    /// in the folder of the game.
    pub save_folders: Vec<PathBuf>,
    pub settings: Settings,
}

impl Game {
    /// The store it is from, if that is known.
    pub fn origin(&self) -> Option<Origin> {
        let by_appid = || {
            Some(Origin {
                store: Store::Steam,
                id: self.appid?.to_string(),
            })
        };
        self.source.clone().or_else(by_appid)
    }

    /// The app ID, if Steam starts it.
    pub fn steam_app(&self) -> Option<u32> {
        self.appid.filter(|_| self.runner == Runner::Steam)
    }

    pub fn is_from(&self, origin: &Origin) -> bool {
        // Steam games that were added before `source` existed only have this.
        let by_appid = origin.store == Store::Steam
            && self.appid.is_some_and(|id| id.to_string() == origin.id);
        by_appid || self.source.as_ref() == Some(origin)
    }

    pub fn parse(id: &str, text: &str) -> Result<Self> {
        // Split by key instead of using serde's `flatten`, which cannot be
        // combined with deny_unknown_fields. A typo must never be ignored:
        // it could be a sandbox rule.
        let mut settings: toml::Table = toml::from_str(text)?;
        let mut entry = toml::Table::new();
        for key in ENTRY_KEYS {
            if let Some(value) = settings.remove(*key) {
                entry.insert((*key).into(), value);
            }
        }
        let e: Entry = entry.try_into()?;
        let settings: Settings = settings.try_into()?;
        match e.runner {
            Runner::Steam if e.appid.is_none() => bail!("the steam runner needs `appid`"),
            Runner::Steam => {}
            _ if e.exe.is_none() => bail!("the {} runner needs `exe`", e.runner),
            _ => {}
        }
        Ok(Self {
            id: id.into(),
            name: e.name,
            runner: e.runner,
            exe: e.exe,
            args: e.args,
            dir: e.dir,
            prefix: e.prefix,
            folder: e.folder,
            appid: e.appid,
            umu_id: e.umu_id,
            source: e.source,
            installed: e.installed,
            tags: e.tags,
            program: e.program,
            save_folders: e.save_folders,
            settings,
        })
    }
}

/// All layers merged.
#[derive(Debug, Clone, Default)]
pub struct Resolved {
    pub env: BTreeMap<String, String>,
    pub wrappers: Vec<String>,
    pub tools: Tools,
    pub dll_overrides: BTreeMap<String, String>,
    pub proton: Option<String>,
    pub locale: Option<String>,
    pub timezone: Option<String>,
    pub hooks: Hooks,
    pub sandbox: Vec<SandboxLayer>,
}

pub fn resolve(global: &Global, game: &Game, one_off: &SandboxLayer) -> Resolved {
    let mut out = merge(
        [
            Some(&global.defaults),
            global.runner.get(&game.runner),
            Some(&game.settings),
        ]
        .into_iter()
        .flatten(),
    );
    out.sandbox.push(one_off.clone());
    out
}

/// Combine layers; later ones win.
pub fn merge<'a>(layers: impl IntoIterator<Item = &'a Settings>) -> Resolved {
    let mut out = Resolved::default();
    for s in layers {
        out.env.extend(s.env.clone());
        out.dll_overrides.extend(s.dll_overrides.clone());
        if let Some(w) = &s.wrappers {
            out.wrappers = w.clone();
        }
        out.tools.apply(&s.tools());
        if s.proton.is_some() {
            out.proton = s.proton.clone();
        }
        if s.locale.is_some() {
            out.locale = s.locale.clone();
        }
        if s.timezone.is_some() {
            out.timezone = s.timezone.clone();
        }
        out.hooks.pre.extend(s.hooks.pre.clone());
        out.hooks.post.extend(s.hooks.post.clone());
        out.sandbox.push(s.sandbox.clone());
    }
    out
}

impl Global {
    /// The stores that are switched on.
    pub fn stores(&self) -> Vec<Store> {
        let mut stores = Store::ALL.to_vec();
        stores.retain(|store| !self.disabled_stores.contains(store));
        stores
    }

    /// In percent. The window stays usable whatever the file says.
    pub const SCALES: RangeInclusive<u32> = 75..=200;

    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("invalid config.toml")
    }

    pub fn scale(&self) -> u32 {
        let (least, most) = (*Self::SCALES.start(), *Self::SCALES.end());
        self.ui_scale.unwrap_or(100).clamp(least, most)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_game_is_three_lines() {
        let g = Game::parse("x", "name='X'\nrunner='native'\nexe='/x/y'").unwrap();
        assert_eq!(g.runner, Runner::Native);
    }

    #[test]
    fn typos_are_errors() {
        let base = "name='X'\nrunner='native'\nexe='/x/y'\n";
        for bad in [
            "wrapers=[]",
            "[sandbox]\nmod='off'",
            "[sandbox]\ndeny=['netwrok']",
        ] {
            assert!(Game::parse("x", &format!("{base}{bad}")).is_err(), "{bad}");
        }
        assert!(Global::parse("[default]").is_err());
    }

    #[test]
    fn old_settings_are_ignored() {
        assert!(Global::parse("sleepy_scorpion = true").is_ok());
    }

    #[test]
    fn later_layers_win() {
        let global = Global::parse(
            "[defaults]\nwrappers=['mangohud']\nenv={A='1',B='1'}\n[runner.native]\nenv={B='2',C='2'}\n[runner.wine]\nenv={C='no'}",
        )
        .unwrap();
        let game = Game::parse(
            "x",
            "name='X'\nrunner='native'\nexe='/x/y'\nwrappers=[]\nenv={C='3'}",
        )
        .unwrap();
        let r = resolve(&global, &game, &SandboxLayer::default());
        assert!(r.wrappers.is_empty());
        let env: Vec<_> = r.env.values().map(String::as_str).collect();
        assert_eq!(env, ["1", "2", "3"]);
    }
}
