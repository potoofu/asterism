//! The on-disk library: one TOML file per game.

use crate::app_icon::AppIcon;
use crate::config::{Game, Global, Installed, Resolved, Runner, Settings, merge, resolve};
use crate::gog;
use crate::host::Host;
use crate::lock::{self, Lock};
use crate::play::{self, Play};
use crate::sandbox::{Mode, Permission, Policy, Profile, SandboxLayer};
use crate::source::{Found, Origin, Store};
use crate::tags::Spelling;
use crate::view::{Background, Column, Constellation, Sort};
use crate::{art, gather, launch, sandbox, shortcut, steam, tags};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value, value};

pub struct Library<'a> {
    pub(crate) host: &'a Host,
}

/// What a setting applies to. Later ones win over earlier ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    AllGames,
    /// All games of one runner.
    Runner(Runner),
    Game(String),
}

/// The settings of one scope, and what it gets from the scopes above it.
#[derive(Debug, Clone)]
pub struct Scoped {
    pub own: Settings,
    pub inherited: Resolved,
    pub effective: Resolved,
}

impl Scoped {
    /// False if everything about modes and permissions is inherited.
    pub fn has_own_sandbox(&self) -> bool {
        let own = &self.own.sandbox;
        own.mode.is_some() || !own.allow.is_empty() || !own.deny.is_empty()
    }
}

/// A new value for one of the options in `Tools`.
#[derive(Debug, Clone, PartialEq)]
pub enum New {
    /// Follow the layers above.
    Inherit,
    Switch(bool),
    Number(u32),
    Text(String),
    List(Vec<String>),
}

/// A persistent change to a `[sandbox]` table.
#[derive(Debug, Default)]
pub struct SandboxEdit {
    pub mode: Option<Mode>,
    /// Drop this scope's own mode, going back to the inherited one.
    pub clear_mode: bool,
    pub allow: Vec<Permission>,
    pub deny: Vec<Permission>,
    /// Neither allow nor deny these here; leave them to the other layers.
    pub clear: Vec<Permission>,
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    /// Drop these from both path lists, before adding any.
    pub forget: Vec<PathBuf>,
}

/// A game to add. Everything left empty is guessed.
#[derive(Debug, Default)]
pub struct NewGame {
    pub exe: PathBuf,
    pub name: Option<String>,
    pub id: Option<String>,
    pub runner: Option<Runner>,
    /// Install directory, if it is not the one holding `exe`.
    pub dir: Option<PathBuf>,
    /// Holds the private home and prefix; see `Game::folder`.
    pub folder: Option<PathBuf>,
    pub args: Vec<String>,
    /// The store it is from.
    pub source: Option<Origin>,
    pub installed: Installed,
    /// A program rather than a game.
    pub program: bool,
}

/// The parts of a game that can be deleted one by one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Game,
    Prefix,
    Home,
    Extras,
    /// Something else in the game's own folder.
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Leftover {
    pub part: Part,
    pub path: PathBuf,
    /// The game itself is installed in there.
    pub holds_game: bool,
}

/// What a list of games needs to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub id: String,
    pub name: String,
    /// The runner and effective sandbox, or why the game can't be used.
    pub detail: Result<(Runner, Profile), String>,
    pub cover: Option<PathBuf>,
    /// The game's folder; unknown for Steam games.
    pub location: Option<PathBuf>,
    pub tags: Vec<String>,
    /// Where it is from, if that is known.
    pub store: Option<Store>,
    pub program: bool,
    pub play: Play,
    /// The app ID, if Steam starts it.
    pub steam_app: Option<u32>,
}

impl<'a> Library<'a> {
    pub fn new(host: &'a Host) -> Self {
        Self { host }
    }

    /// Hold this from reading something until its change is written.
    pub(crate) fn lock(&self) -> Result<Lock> {
        lock::wait(&self.host.data_dir.join("library.lock"))
    }

    pub fn global(&self) -> Result<Global> {
        match std::fs::read_to_string(self.host.config_dir.join("config.toml")) {
            Ok(text) => Global::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Global::default()),
            Err(e) => Err(e).context("cannot read config.toml"),
        }
    }

    /// The folder in which new games get their own folder.
    pub fn games_folder(&self) -> Result<PathBuf> {
        Ok(match self.global()?.folder {
            Some(f) => self.host.expand(&f),
            None => self.host.data_dir.join("games"),
        })
    }

    pub fn set_games_folder(&self, folder: &Path) -> Result<()> {
        sandbox::check_path(self.host, folder, false)?;
        let folder = folder.to_str().context("the path is not valid UTF-8")?;
        self.set_global("folder", folder)
    }

    pub fn set_download_folder(&self, folder: &Path) -> Result<()> {
        sandbox::check_path(self.host, folder, false)?;
        let folder = folder.to_str().context("the path is not valid UTF-8")?;
        self.set_global("download_folder", folder)
    }

    /// Back to downloading next to the game.
    pub fn clear_download_folder(&self) -> Result<()> {
        self.edit_global(|doc| {
            doc.remove("download_folder");
            Ok(())
        })
    }

    pub fn set_list_view(&self, on: bool) -> Result<()> {
        self.set_global("list_view", on)
    }

    pub fn set_hide_sidebar(&self, on: bool) -> Result<()> {
        self.set_global("hide_sidebar", on)
    }

    pub fn set_find_artwork(&self, on: bool) -> Result<()> {
        self.set_global("find_artwork", on)
    }

    /// Only saves it, see `app_icon::set`.
    pub(crate) fn set_app_icon(&self, icon: AppIcon) -> Result<()> {
        self.set_global("app_icon", icon.key())
    }

    pub fn set_background(&self, background: Background) -> Result<()> {
        self.set_global("background", background.key())
    }

    pub fn set_constellation(&self, constellation: Constellation) -> Result<()> {
        self.set_global("constellation", constellation.key())
    }

    pub fn set_twinkling_stars(&self, on: bool) -> Result<()> {
        self.set_global("twinkling_stars", on)
    }

    pub fn set_system_font(&self, on: bool) -> Result<()> {
        self.set_global("system_font", on)
    }

    pub fn set_basic_hover(&self, on: bool) -> Result<()> {
        self.set_global("basic_hover", on)
    }

    pub fn set_hide_scorpion(&self, on: bool) -> Result<()> {
        self.set_global("hide_scorpion", on)
    }

    pub fn set_close_to_tray(&self, on: bool) -> Result<()> {
        self.set_global("close_to_tray", on)
    }

    pub fn set_minimize_on_launch(&self, on: bool) -> Result<()> {
        self.set_global("minimize_on_launch", on)
    }

    pub fn set_system_icons(&self, on: bool) -> Result<()> {
        self.set_global("system_icons", on)
    }

    /// In percent.
    pub fn set_ui_scale(&self, scale: u32) -> Result<()> {
        if !Global::SCALES.contains(&scale) {
            bail!("the scale has to be from 75 to 200 percent");
        }
        self.edit_global(|doc| {
            match scale {
                100 => drop(doc.remove("ui_scale")),
                _ => put(doc.as_table_mut(), "ui_scale", i64::from(scale)),
            }
            Ok(())
        })
    }

    /// The folder that holds a folder with the backups of each game.
    pub fn backup_folder(&self) -> Result<PathBuf> {
        Ok(match self.global()?.backups.folder {
            Some(folder) => self.host.expand(&folder),
            None => self.host.data_dir.join("backups"),
        })
    }

    /// `None` goes back to the default. What is in the old one stays there.
    pub fn set_backup_folder(&self, folder: Option<&Path>) -> Result<()> {
        if let Some(folder) = folder {
            sandbox::check_path(self.host, folder, false)?;
        }
        let folder = folder.map(|f| f.to_str().context("the path is not valid UTF-8"));
        self.edit_backups("folder", folder.transpose()?)
    }

    pub fn set_automatic_backups(&self, on: bool) -> Result<()> {
        self.edit_backups("automatic", Some(on))
    }

    /// How many of the automatic ones to keep for each game.
    pub fn set_kept_backups(&self, count: u32) -> Result<()> {
        self.edit_backups("keep", Some(i64::from(count)))
    }

    fn edit_backups(&self, key: &str, new: Option<impl Into<Value>>) -> Result<()> {
        self.edit_global(|doc| {
            let table = section(doc.as_table_mut(), "backups")?;
            match new {
                Some(new) => put(table, key, new),
                None => drop(table.remove(key)),
            }
            Ok(())
        })
    }

    pub(crate) fn edit_save_folders(
        &self,
        id: &str,
        change: impl FnOnce(&mut Vec<PathBuf>),
    ) -> Result<()> {
        let _lock = self.lock()?;
        let mut folders = self.get(id)?.save_folders;
        change(&mut folders);
        let folders = folders.iter().map(|f| f.to_str().map(String::from));
        let folders: Option<Vec<String>> = folders.collect();
        let folders = folders.context("the path is not valid UTF-8")?;
        self.edit(id, |doc| {
            put_list(doc.as_table_mut(), "save_folders", folders);
            Ok(())
        })
    }

    pub fn set_pixel_covers(&self, on: bool) -> Result<()> {
        self.set_global("pixel_covers", on)
    }

    /// Back to keeping new games where they are.
    pub fn clear_games_folder(&self) -> Result<()> {
        self.edit_global(|doc| {
            doc.remove("folder");
            Ok(())
        })
    }

    fn set_global(&self, key: &str, new: impl Into<Value>) -> Result<()> {
        self.edit_global(|doc| {
            put(doc.as_table_mut(), key, new);
            Ok(())
        })
    }

    pub(crate) fn edit_global(
        &self,
        change: impl FnOnce(&mut DocumentMut) -> Result<()>,
    ) -> Result<()> {
        let _lock = self.lock()?;
        let path = self.host.config_dir.join("config.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).context("cannot read config.toml"),
        };
        let mut doc: DocumentMut = text.parse()?;
        change(&mut doc)?;
        let text = doc.to_string();
        Global::parse(&text).context("refusing to save invalid settings")?;
        std::fs::create_dir_all(&self.host.config_dir)?;
        replace_file(&path, &text)
    }

    pub fn scoped(&self, scope: &Scope) -> Result<Scoped> {
        let global = self.global()?;
        let for_runner = |r| global.runner.get(r).cloned().unwrap_or_default();
        let layers = match scope {
            Scope::AllGames => vec![global.defaults.clone()],
            Scope::Runner(runner) => vec![global.defaults.clone(), for_runner(runner)],
            Scope::Game(id) => {
                let game = self.get(id)?;
                let runner = for_runner(&game.runner);
                vec![global.defaults.clone(), runner, game.settings]
            }
        };
        let (own, above) = layers.split_last().context("no settings")?;
        Ok(Scoped {
            own: own.clone(),
            inherited: merge(above),
            effective: merge(&layers),
        })
    }

    /// Change the table that holds the settings of a scope.
    fn edit_settings(
        &self,
        scope: &Scope,
        change: impl FnOnce(&mut dyn TableLike) -> Result<()>,
    ) -> Result<()> {
        match scope {
            Scope::AllGames => {
                self.edit_global(|doc| change(section(doc.as_table_mut(), "defaults")?))
            }
            Scope::Runner(runner) => self.edit_global(|doc| {
                let runners = section(doc.as_table_mut(), "runner")?;
                change(section(runners, &runner.to_string())?)
            }),
            Scope::Game(id) => self.edit(id, |doc| change(doc.as_table_mut())),
        }
    }

    pub fn path(&self, id: &str) -> Result<PathBuf> {
        // IDs become file and directory names, so keep them boring.
        let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if id.is_empty() || !id.chars().all(ok) {
            bail!("invalid id '{id}': use lowercase letters, digits and '-'");
        }
        Ok(self
            .host
            .config_dir
            .join("games")
            .join(format!("{id}.toml")))
    }

    pub fn get(&self, id: &str) -> Result<Game> {
        let path = self.path(id)?;
        let text = std::fs::read_to_string(&path).map_err(|e| {
            let text = match e.kind() {
                std::io::ErrorKind::NotFound => format!("no game '{id}' ({})", path.display()),
                _ => format!("cannot read {}", path.display()),
            };
            anyhow::Error::new(e).context(text)
        })?;
        Game::parse(id, &text).with_context(|| format!("in {}", path.display()))
    }

    /// Every game by ID. A broken file does not hide the others.
    pub fn all(&self) -> Result<BTreeMap<String, Result<Game>>> {
        let entries = match std::fs::read_dir(self.host.config_dir.join("games")) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e).context("cannot read the games directory"),
        };
        let mut out = BTreeMap::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "toml")
                && let Some(id) = path.file_stem().and_then(|s| s.to_str())
            {
                out.insert(id.to_string(), self.get(id));
            }
        }
        Ok(out)
    }

    /// The game that Steam knows by this ID.
    pub fn steam_game(&self, appid: u32) -> Result<Option<Game>> {
        let mut games = self.all()?.into_values().flatten();
        Ok(games.find(|g| g.steam_app() == Some(appid)))
    }

    /// Every game sorted by name, including broken ones.
    pub fn overview(&self) -> Result<Vec<Overview>> {
        let global = self.global()?;
        let steam = steam::play_times(self.host);
        let mut spelling = Spelling::default();
        spelling.unify(global.tags.clone());
        let mut out: Vec<Overview> = self
            .all()?
            .into_iter()
            .map(|(id, game)| {
                let name = game
                    .as_ref()
                    .map_or_else(|_| id.clone(), |g| g.name.clone());
                let cover = game
                    .as_ref()
                    .ok()
                    .and_then(|g| art::find(self.host, g, art::Kind::Cover));
                let location = game.as_ref().ok().and_then(|g| {
                    let exe = g.exe.as_ref().and_then(|e| e.parent());
                    let folder = g.dir.as_deref().or(exe)?;
                    Some(self.host.expand(folder))
                });
                let (tags, program, play) = match &game {
                    Ok(g) => {
                        let tags = spelling.unify(g.tags.clone());
                        (tags, g.program, self.play(g, &steam))
                    }
                    Err(_) => Default::default(),
                };
                let steam_app = game.as_ref().ok().and_then(Game::steam_app);
                let origin = game.as_ref().ok().and_then(Game::origin);
                let detail = game
                    .and_then(|g| {
                        let layers = resolve(&global, &g, &SandboxLayer::default()).sandbox;
                        Ok((g.runner, Policy::resolve(&layers)?.profile()))
                    })
                    .map_err(|e| format!("{e:#}"));
                Overview {
                    id,
                    name,
                    detail,
                    cover,
                    location,
                    tags,
                    store: origin.map(|o| o.store),
                    program,
                    play,
                    steam_app,
                }
            })
            .collect();
        global.sort.apply(&mut out);
        Ok(out)
    }

    /// Of one game. For Steam games this is what Steam last saved.
    pub fn play_time(&self, game: &Game) -> Play {
        let steam = match game.runner {
            Runner::Steam => steam::play_times(self.host),
            _ => BTreeMap::new(),
        };
        self.play(game, &steam)
    }

    fn play(&self, game: &Game, steam: &BTreeMap<u32, Play>) -> Play {
        match game.steam_app() {
            Some(appid) => Play {
                added: play::load(self.host, &game.id).added,
                ..steam.get(&appid).copied().unwrap_or_default()
            },
            None => play::load(self.host, &game.id),
        }
    }

    /// Every tag, with the number of games that have it.
    pub fn tags(&self) -> Result<BTreeMap<String, usize>> {
        let mut spelling = Spelling::default();
        let known = spelling.unify(self.global()?.tags);
        let mut out: BTreeMap<String, usize> = known.into_iter().map(|t| (t, 0)).collect();
        for game in self.all()?.into_values().flatten() {
            for tag in spelling.unify(game.tags) {
                *out.entry(tag).or_default() += 1;
            }
        }
        Ok(out)
    }

    /// Make a tag available, and return it the way it is spelled already:
    /// "RPG" and "rpg" are the same tag.
    pub fn create_tag(&self, tag: &str) -> Result<String> {
        let tag = check_tag(tag)?;
        let _lock = self.lock()?;
        let known = self.tags()?.into_keys().find(|t| same_tag(t, tag));
        let tag = known.unwrap_or_else(|| tag.to_string());
        let mut tags = self.global()?.tags;
        if !tags.contains(&tag) {
            tags.push(tag.clone());
            self.set_global_list("tags", tags)?;
        }
        Ok(tag)
    }

    /// The same for several, with commas between them. If one of them can't be a
    /// tag, none are created.
    pub fn create_tags(&self, text: &str) -> Result<()> {
        // There may be a comma at the end.
        let tags = text.split(',').filter(|tag| !tag.trim().is_empty());
        let tags: Vec<&str> = tags.map(check_tag).collect::<Result<_>>()?;
        if tags.is_empty() {
            bail!("enter a name for the tag");
        }
        let _lock = self.lock()?;
        for tag in tags {
            self.create_tag(tag)?;
        }
        Ok(())
    }

    pub fn add_tag(&self, id: &str, tag: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut tags = self.get(id)?.tags;
        let tag = self.create_tag(tag)?;
        if !tags.iter().any(|t| same_tag(t, &tag)) {
            tags.push(tag);
            self.set_tags(id, tags)?;
        }
        Ok(())
    }

    /// The tag itself stays available, even if no other game has it.
    pub fn remove_tag(&self, id: &str, tag: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut tags = self.get(id)?.tags;
        if tags.iter().any(|t| same_tag(t, tag)) {
            self.create_tag(tag)?;
            tags.retain(|t| !same_tag(t, tag));
            self.set_tags(id, tags)?;
        }
        Ok(())
    }

    /// Add a tag to several games, or take it off them. Returns the IDs of those
    /// that changed, so that it can be undone. Unlike `add_tag` for each of them,
    /// this doesn't read the whole library every time.
    pub fn tag_all(&self, ids: &[String], tag: &str, on: bool) -> Result<Vec<String>> {
        let _lock = self.lock()?;
        // Taking off a tag that doesn't exist must not create it.
        let exists = self.tags()?.keys().any(|t| same_tag(t, tag.trim()));
        let tag = match on || exists {
            true => self.create_tag(tag)?,
            false => tag.trim().to_string(),
        };
        let mut changed = Vec::new();
        self.for_each(ids, |id| {
            let mut tags = self.get(id)?.tags;
            if tags.iter().any(|t| same_tag(t, &tag)) == on {
                return Ok(());
            }
            match on {
                true => tags.push(tag.clone()),
                false => tags.retain(|t| !same_tag(t, &tag)),
            }
            self.set_tags(id, tags)?;
            changed.push(id.to_string());
            Ok(())
        })?;
        Ok(changed)
    }

    /// Remove several games, which leaves all of their files where they are.
    pub fn remove_all(&self, ids: &[String]) -> Result<()> {
        self.for_each(ids, |id| {
            // Only its own page tells where the files may be then.
            if gather::is_interrupted(self.host, id) {
                bail!("moving it was interrupted. Open it to finish that, or to remove it");
            }
            self.remove(id)
        })
    }

    /// If this fails for some games, the others are still changed, and the
    /// error names those that are not.
    fn for_each(&self, ids: &[String], mut change: impl FnMut(&str) -> Result<()>) -> Result<()> {
        let mut failed = Vec::new();
        for id in ids {
            let name = self.get(id).map_or(id.clone(), |game| game.name);
            if let Err(e) = change(id) {
                failed.push(format!("{name}: {e:#}"));
            }
        }
        if !failed.is_empty() {
            bail!("{}", failed.join("\n"));
        }
        Ok(())
    }

    fn set_tags(&self, id: &str, mut tags: Vec<String>) -> Result<()> {
        tags.sort_by_key(|t| t.to_lowercase());
        self.edit(id, |doc| {
            put_list(doc.as_table_mut(), "tags", tags);
            Ok(())
        })
    }

    pub fn rename_tag(&self, old: &str, new: &str) -> Result<()> {
        let new = check_tag(new)?;
        let _lock = self.lock()?;
        let others = self.tags()?.into_keys().filter(|t| !same_tag(t, old));
        if let Some(other) = others.into_iter().find(|t| same_tag(t, new)) {
            bail!("there already is a tag '{other}'");
        }
        self.replace_tag(old, Some(new))
    }

    /// Take a tag off every game and forget it.
    pub fn delete_tag(&self, tag: &str) -> Result<()> {
        self.replace_tag(tag, None)
    }

    fn replace_tag(&self, old: &str, new: Option<&str>) -> Result<()> {
        let _lock = self.lock()?;
        // The new one goes where the old one was, as the order can be the user's.
        let replace = |tags: Vec<String>| -> Vec<String> {
            // What is left of one that had the new name before doesn't count.
            let gone = |t: &String| !same_tag(t, old) && new.is_some_and(|new| same_tag(t, new));
            let mut tags: Vec<_> = tags.into_iter().filter(|t| !gone(t)).collect();
            let place = tags.iter().position(|t| same_tag(t, old));
            tags.retain(|t| !same_tag(t, old));
            if let (Some(place), Some(new)) = (place, new) {
                tags.insert(place, new.to_string());
            }
            tags
        };
        for game in self.all()?.into_values().flatten() {
            if game.tags.iter().any(|t| same_tag(t, old)) {
                self.set_tags(&game.id, replace(game.tags))?;
            }
        }
        let mut global = self.global()?;
        for category in &mut global.tag_categories {
            category.tags = replace(std::mem::take(&mut category.tags));
        }
        let icon = tags::icon(&global, old).map(String::from);
        self.edit_global(|doc| {
            let doc = doc.as_table_mut();
            put_list(doc, "hidden_tags", replace(global.hidden_tags));
            put_list(doc, "tags", replace(global.tags));
            put_list(doc, "tag_order", replace(global.tag_order));
            tags::put_categories(doc, &global.tag_categories);
            tags::put_icon(doc, old, None)?;
            match new {
                Some(new) => tags::put_icon(doc, new, icon.as_deref()),
                None => Ok(()),
            }
        })
    }

    /// Whether games with this tag are left out unless asked for.
    pub fn hide_tag(&self, tag: &str, hide: bool) -> Result<()> {
        let _lock = self.lock()?;
        let mut hidden = self.global()?.hidden_tags;
        hidden.retain(|t| !same_tag(t, tag));
        if hide {
            hidden.push(tag.to_string());
        }
        self.set_global_list("hidden_tags", hidden)
    }

    fn set_global_list(&self, key: &str, list: Vec<String>) -> Result<()> {
        self.edit_global(|doc| {
            put_list(doc.as_table_mut(), key, list);
            Ok(())
        })
    }

    /// Mark as a program, or as a game again.
    pub fn set_program(&self, id: &str, program: bool) -> Result<()> {
        self.edit(id, |doc| {
            if program {
                put(doc.as_table_mut(), "program", true);
            } else {
                doc.remove("program");
            }
            Ok(())
        })?;
        shortcut::refresh(self.host, id);
        Ok(())
    }

    pub fn columns(&self) -> Result<Vec<Column>> {
        Ok(self.global()?.columns.unwrap_or(Column::DEFAULT.to_vec()))
    }

    pub fn set_column(&self, column: Column, shown: bool) -> Result<()> {
        let _lock = self.lock()?;
        let mut columns = self.columns()?;
        columns.retain(|c| *c != column);
        if shown {
            columns.push(column);
        }
        // Written even if empty: that is a choice, too.
        let keys: Array = columns.iter().map(|c| c.key()).collect();
        self.set_global("columns", keys)
    }

    pub fn set_sort(&self, sort: Sort) -> Result<()> {
        self.set_global("sort", sort.key())
    }

    /// Add a game and return its ID. Problems that would stop it from ever
    /// starting are reported now.
    pub fn add(&self, new: NewGame) -> Result<String> {
        let exe = self.host.expand(&new.exe);
        if !exe.is_absolute() || !exe.is_file() {
            bail!("{} is not a file", exe.display());
        }
        let real = exe.canonicalize()?;
        let _lock = self.lock()?;
        let global = self.global()?;
        let games = self.all()?;
        for game in games.values().flatten() {
            let other = game.exe.as_ref().map(|e| self.host.expand(e));
            if other.and_then(|e| e.canonicalize().ok()) == Some(real.clone()) {
                bail!("already in the library as '{}' ({})", game.name, game.id);
            }
        }

        if launch::is_msi(&exe) {
            bail!("{} is an installer, not a game", exe.display());
        }
        let runner = new.runner.unwrap_or_else(|| guess_runner(&exe));
        if runner == Runner::Native && real.metadata()?.permissions().mode() & 0o111 == 0 {
            bail!(
                "{0} is not executable. If you trust it, run: chmod +x '{0}'",
                exe.display()
            );
        }
        let parent = exe.parent().context("the file has no folder")?;
        let dir = new.dir.filter(|d| d != parent);
        let folder = self
            .host
            .expand(dir.as_deref().unwrap_or(parent))
            .canonicalize()?;
        if !real.starts_with(&folder) {
            bail!("{} is not inside {}", exe.display(), folder.display());
        }
        if !folder.starts_with("/usr") {
            sandbox::check_path(self.host, &folder, true)
                .context("the game needs a folder of its own")?;
        }

        let name = new.name.unwrap_or_else(|| guess_name(&exe));
        let name = name.trim();
        if name.is_empty() {
            bail!("a game needs a name");
        }
        let id = new
            .id
            .unwrap_or_else(|| free_id(name, |id| games.contains_key(id)));

        let text = |p: &Path| -> Result<String> {
            let text = p.to_str().context("the path is not valid UTF-8")?;
            Ok(text.into())
        };
        let mut doc = DocumentMut::new();
        doc["name"] = value(name);
        doc["runner"] = value(runner.to_string());
        doc["exe"] = value(text(&exe)?);
        if let Some(dir) = dir {
            doc["dir"] = value(text(&dir)?);
        }
        let folder = new.folder.or_else(|| self.new_folder(&global, &id));
        if let Some(folder) = folder.filter(|f| *f != launch::default_data_dir(self.host, &id)) {
            doc["folder"] = value(text(&folder)?);
        }
        put_list(doc.as_table_mut(), "args", new.args);
        if new.program {
            doc["program"] = value(true);
        }
        if let Some(origin) = &new.source {
            put_source(&mut doc, origin);
        }
        put_installed(&mut doc, &new.installed)?;
        self.create(&id, &doc)?;
        Ok(id)
    }

    /// Where a new game gets its own folder, if that was configured.
    pub(crate) fn new_folder(&self, global: &Global, id: &str) -> Option<PathBuf> {
        let folder = self.host.expand(global.folder.as_ref()?).join(id);
        (!folder.exists()).then_some(folder)
    }

    /// Write a new game file. Never overwrites an existing one.
    fn create(&self, id: &str, doc: &DocumentMut) -> Result<PathBuf> {
        let path = self.path(id)?;
        let text = doc.to_string();
        Game::parse(id, &text).context("refusing to save an invalid game")?;
        let _lock = self.lock()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut file = std::fs::File::create_new(&path)
            .with_context(|| format!("cannot create {} (choose another --id?)", path.display()))?;
        file.write_all(text.as_bytes())?;
        // An older game may have had the same ID.
        gather::forget(self.host, id)?;
        // Only for sorting, so not worth failing for.
        let _ = play::added(self.host, id);
        Ok(path)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let path = self.path(id)?;
        // If moving it was interrupted, this is the way out if the files can't
        // be put back. But another process may still be moving it.
        let _moving = match gather::is_interrupted(self.host, id) {
            true => Some(launch::lock_out_unfinished(self.host, id)?),
            false => None,
        };
        let _lock = self.lock()?;
        let folder = self.get(id).map(|g| launch::data_dir(self.host, &g));
        std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        gather::forget(self.host, id)?;
        // This only works if nothing is left in there.
        if let Ok(folder) = folder {
            gather::remove_dead_link(&folder);
            let _ = std::fs::remove_dir(folder);
        }
        // Copies of images; a later game with this ID must not inherit them.
        let _ = std::fs::remove_dir_all(art::folder(self.host, id));
        shortcut::remove(self.host, id);
        Ok(())
    }

    /// What removing a game leaves behind, part by part. The caller decides
    /// what happens to it; nothing in the core deletes game data. Empty if a move
    /// was interrupted, because nobody knows then what is complete.
    pub fn leftovers(&self, id: &str) -> Result<Vec<Leftover>> {
        const PARTS: [(&str, Part); 4] = [
            ("game", Part::Game),
            ("prefix", Part::Prefix),
            ("home", Part::Home),
            ("extras", Part::Extras),
        ];
        let game = self.get(id)?;
        if gather::is_interrupted(self.host, id) {
            return Ok(Vec::new());
        }
        let holds_game = |f: &Path| gather::holds_game(self.host, &game, f);
        let data = launch::data_dir(self.host, &game);
        let prefix = launch::prefix_dir(self.host, &game);
        let shared = self
            .all()?
            .values()
            .flatten()
            .any(|g| g.id != id && launch::prefix_dir(self.host, g) == prefix);

        let mut found: Vec<(Part, PathBuf)> = PARTS
            .iter()
            .map(|(name, part)| (*part, data.join(name)))
            // Deleting a link would leave the game itself in the prefix.
            .filter(|(_, path)| path.is_dir() && !gather::is_shortcut(path))
            .collect();
        let entries = std::fs::read_dir(&data).into_iter().flatten().flatten();
        let mut others: Vec<_> = entries
            .map(|e| e.path())
            .filter(|path| found.iter().all(|(_, f)| f != path) && !gather::is_shortcut(path))
            .map(|path| (Part::Other, path))
            .collect();
        others.sort_by(|a, b| a.1.cmp(&b.1));
        if game.folder.is_none() {
            found.extend(others);
        } else if !others.is_empty() {
            // A folder chosen by hand may hold other things, too.
            found.retain(|(part, path)| match part {
                Part::Game => holds_game(path),
                Part::Extras => game.source.is_some(),
                _ => true,
            });
        }
        // Another game may still need it.
        found.retain(|(_, path)| !(shared && *path == prefix));
        // Only offer something outside our own data that surely is a prefix.
        if game.prefix.is_some()
            && !shared
            && prefix.join("drive_c").is_dir()
            && sandbox::check_path(self.host, &prefix, true).is_ok()
            && !found.iter().any(|(_, f)| prefix.starts_with(f))
        {
            found.push((Part::Prefix, prefix));
        }
        Ok(found
            .into_iter()
            .map(|(part, path)| Leftover {
                part,
                holds_game: holds_game(&path),
                path,
            })
            .collect())
    }

    /// Change a game file in place, keeping comments and formatting. Nothing
    /// is written if the result would be invalid.
    pub(crate) fn edit(
        &self,
        id: &str,
        change: impl FnOnce(&mut DocumentMut) -> Result<()>,
    ) -> Result<()> {
        // An update can finish on another thread while the user changes
        // something, and so can the command line.
        let _lock = self.lock()?;
        // Resolve symlinks, so that linked dotfiles stay links.
        let path = self
            .path(id)?
            .canonicalize()
            .with_context(|| format!("no game '{id}'"))?;
        let mut doc: DocumentMut = std::fs::read_to_string(&path)?.parse()?;
        change(&mut doc)?;
        let text = doc.to_string();
        Game::parse(id, &text).context("refusing to save an invalid game")?;
        replace_file(&path, &text)
    }

    /// Remember the versions of what was just installed.
    pub fn add_installed(&self, id: &str, new: &Installed) -> Result<()> {
        self.edit(id, |doc| put_installed(doc, new))
    }

    pub fn set_name(&self, id: &str, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            bail!("a game needs a name");
        }
        self.edit(id, |doc| {
            put(doc.as_table_mut(), "name", name.trim());
            Ok(())
        })?;
        shortcut::refresh(self.host, id);
        Ok(())
    }

    pub fn set_args(&self, id: &str, args: Vec<String>) -> Result<()> {
        self.edit(id, |doc| {
            put_list(doc.as_table_mut(), "args", args);
            Ok(())
        })
    }

    /// Start another program of the same game. What the sandbox shows of the
    /// game stays the same. Arguments that GOG gave the old program are replaced
    /// with those of the new one, but never the user's own.
    pub fn set_exe(&self, id: &str, exe: &Path) -> Result<()> {
        let _lock = launch::lock_out(self.host, id)?;
        let game = self.get(id)?;
        let old = game.exe.as_ref().filter(|_| game.runner != Runner::Steam);
        let old = old.context("Steam chooses the program of this game")?;
        let exe = self.host.expand(exe);
        if !exe.is_absolute() || !exe.is_file() {
            bail!("{} is not a file", exe.display());
        }
        if launch::is_msi(&exe) {
            bail!("{} is an installer, not a game", exe.display());
        }
        let is_native = guess_runner(&exe) == Runner::Native;
        if is_native != (game.runner == Runner::Native) {
            bail!(
                "this game runs with {}, which does not fit {}",
                game.runner,
                exe.display()
            );
        }
        let real = exe.canonicalize()?;
        if is_native && real.metadata()?.permissions().mode() & 0o111 == 0 {
            bail!(
                "{0} is not executable. If you trust it, run: chmod +x '{0}'",
                exe.display()
            );
        }
        let folder = game.dir.as_deref().or(old.parent());
        let folder = folder.context("the old program has no folder")?;
        let real_folder = self.host.expand(folder);
        let real_folder = real_folder
            .canonicalize()
            .with_context(|| format!("cannot find {}", real_folder.display()))?;
        if !real.starts_with(&real_folder) {
            bail!(
                "{} is not inside the game's folder, {}. To use a larger folder, set `dir` in \
                 the game's settings file",
                exe.display(),
                real_folder.display()
            );
        }
        let parent = exe.parent().context("the file has no folder")?;
        // Otherwise the game could only see the subfolder from now on.
        let keep = game.dir.is_none() && parent.canonicalize()? != real_folder;
        let text = |p: &Path| p.to_str().map(String::from).context("not valid UTF-8");
        let given = |program: &Path| gog::start_arguments(program).unwrap_or_default();
        let args = (game.args == given(&self.host.expand(old))).then(|| given(&exe));
        self.edit(id, |doc| {
            put(doc.as_table_mut(), "exe", text(&exe)?);
            if let Some(args) = args {
                put_list(doc.as_table_mut(), "args", args);
            }
            if keep {
                put(doc.as_table_mut(), "dir", text(folder)?);
            }
            Ok(())
        })?;
        // The icon may be from the program.
        shortcut::refresh(self.host, id);
        Ok(())
    }

    /// `None` goes back to the inherited Proton build.
    pub fn set_proton(&self, scope: &Scope, build: Option<&str>) -> Result<()> {
        self.edit_settings(scope, |table| {
            match build {
                Some(build) => put(table, "proton", build),
                None => drop(table.remove("proton")),
            }
            Ok(())
        })
    }

    /// Make `build` the default for all Proton games, unless they already have one.
    pub fn keep_proton(&self, build: &str) -> Result<()> {
        let _lock = self.lock()?;
        let scope = Scope::Runner(Runner::Proton);
        match self.scoped(&scope)?.effective.proton {
            Some(_) => Ok(()),
            None => self.set_proton(&scope, Some(build)),
        }
    }

    /// Have no default for Proton games anymore, if it is still `build`.
    pub(crate) fn forget_proton(&self, build: &str) -> Result<()> {
        let _lock = self.lock()?;
        let scope = Scope::Runner(Runner::Proton);
        match self.scoped(&scope)?.own.proton {
            Some(own) if own == build => self.set_proton(&scope, None),
            _ => Ok(()),
        }
    }

    /// `None` goes back to the inherited language and region.
    pub fn set_locale(&self, scope: &Scope, locale: Option<&str>) -> Result<()> {
        self.edit_settings(scope, |table| {
            match locale {
                Some(locale) => put(table, "locale", locale),
                None => drop(table.remove("locale")),
            }
            Ok(())
        })
    }

    /// `None` goes back to the inherited time zone.
    pub fn set_timezone(&self, scope: &Scope, zone: Option<&str>) -> Result<()> {
        self.edit_settings(scope, |table| {
            match zone {
                Some(zone) => put(table, "timezone", zone),
                None => drop(table.remove("timezone")),
            }
            Ok(())
        })
    }

    /// An empty list goes back to the inherited wrappers.
    pub fn set_wrappers(&self, scope: &Scope, wrappers: Vec<String>) -> Result<()> {
        self.edit_settings(scope, |table| {
            put_list(table, "wrappers", wrappers);
            Ok(())
        })
    }

    /// Change an option in `Tools`, named as in the file: "gamemode", or
    /// "gamescope.fps" for one in a table.
    pub fn set_tool(&self, scope: &Scope, option: &str, new: New) -> Result<()> {
        let change = |table: &mut dyn TableLike, key: &str| match new {
            New::Inherit => drop(table.remove(key)),
            New::Switch(on) => put(table, key, on),
            New::Number(number) => put(table, key, i64::from(number)),
            New::Text(text) => put(table, key, text),
            New::List(list) => put_list(table, key, list),
        };
        self.edit_settings(scope, |settings| {
            let Some((name, key)) = option.split_once('.') else {
                change(settings, option);
                return Ok(());
            };
            let table = section(settings, name)?;
            change(table, key);
            if table.is_empty() {
                settings.remove(name);
            }
            Ok(())
        })
    }

    /// Set or, with `None`, remove an environment variable.
    pub fn set_env(&self, scope: &Scope, name: &str, new: Option<&str>) -> Result<()> {
        self.set_entry(scope, "env", name, new)
    }

    pub fn set_dll_override(&self, scope: &Scope, dll: &str, new: Option<&str>) -> Result<()> {
        self.set_entry(scope, "dll_overrides", dll, new)
    }

    fn set_entry(&self, scope: &Scope, list: &str, name: &str, new: Option<&str>) -> Result<()> {
        if name.is_empty() || name.contains(|c: char| c == '=' || c.is_whitespace() || c == '\0') {
            bail!("'{name}' is not a valid name");
        }
        self.edit_settings(scope, |table| {
            let entries = section(table, list)?;
            match new {
                Some(new) => put(entries, name, new),
                None => drop(entries.remove(name)),
            }
            if entries.is_empty() {
                table.remove(list);
            }
            Ok(())
        })
    }

    pub fn edit_sandbox(&self, scope: &Scope, edit: &SandboxEdit) -> Result<()> {
        for path in &edit.read {
            sandbox::check_path(self.host, path, false)?;
        }
        for path in &edit.write {
            sandbox::check_path(self.host, path, true)?;
        }
        self.edit_settings(scope, |settings| {
            let table = section(settings, "sandbox")?;
            let mut update = |key: &str, add: Vec<String>, drop: Vec<String>| {
                let mut list: Vec<String> = table
                    .get(key)
                    .and_then(Item::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(String::from))
                    .filter(|v| !drop.contains(v) && !add.contains(v))
                    .collect();
                list.extend(add);
                put_list(table, key, list);
            };
            let names = |lists: &[&[Permission]]| {
                let all = lists.iter().copied().flatten();
                all.map(|p| p.to_string()).collect::<Vec<_>>()
            };
            let paths = |p: &[PathBuf]| -> Vec<String> {
                p.iter().map(|p| p.display().to_string()).collect()
            };
            update(
                "allow",
                names(&[&edit.allow]),
                names(&[&edit.deny, &edit.clear]),
            );
            update(
                "deny",
                names(&[&edit.deny]),
                names(&[&edit.allow, &edit.clear]),
            );
            update("read", paths(&edit.read), paths(&edit.forget));
            update("write", paths(&edit.write), paths(&edit.forget));
            if edit.clear_mode {
                table.remove("mode");
            }
            if let Some(mode) = edit.mode {
                put(table, "mode", mode.to_string());
            }
            if table.is_empty() {
                settings.remove("sandbox");
            }
            Ok(())
        })
    }

    /// Switch one permission. If that happens to complete a preset or the
    /// inherited selection, the scope then simply uses that.
    pub fn set_permission(
        &self,
        scope: &Scope,
        permission: Permission,
        allowed: bool,
    ) -> Result<()> {
        let _lock = self.lock()?;
        let scoped = self.scoped(scope)?;
        let policy = Policy::resolve(&scoped.effective.sandbox)?;
        let mut wanted = policy.permissions;
        if allowed {
            wanted.insert(permission);
        } else {
            wanted.remove(&permission);
        }
        if policy.mode == Mode::Off {
            // Remember the choice, but leave the sandbox off.
            let (mut edit, list) = (SandboxEdit::default(), vec![permission]);
            *if allowed {
                &mut edit.allow
            } else {
                &mut edit.deny
            } = list;
            return self.edit_sandbox(scope, &edit);
        }
        let above = Policy::resolve(&scoped.inherited.sandbox)?;
        if *scope != Scope::AllGames && above.mode != Mode::Off && above.permissions == wanted {
            return self.inherit_sandbox(scope);
        }
        self.set_permissions(scope, &wanted)
    }

    /// Drop the scope's own mode and permissions. Extra folders stay.
    pub fn inherit_sandbox(&self, scope: &Scope) -> Result<()> {
        let edit = SandboxEdit {
            clear_mode: true,
            clear: Permission::ALL.to_vec(),
            ..Default::default()
        };
        self.edit_sandbox(scope, &edit)
    }

    /// Choose a preset, dropping the scope's own permissions. `Off` remembers a
    /// custom selection, and `Custom` brings it back.
    pub fn set_profile(&self, scope: &Scope, profile: Profile) -> Result<()> {
        let _lock = self.lock()?;
        let mode = match profile {
            Profile::Strict => return self.set_permissions(scope, &Mode::Strict.preset()),
            Profile::Relaxed => return self.set_permissions(scope, &Mode::Relaxed.preset()),
            Profile::Custom => Mode::Strict,
            Profile::Off => Mode::Off,
        };
        let policy = Policy::resolve(&self.scoped(scope)?.effective.sandbox)?;
        let mut edit = SandboxEdit {
            mode: Some(mode),
            ..Default::default()
        };
        if profile == Profile::Off {
            match policy.profile() {
                // Write it relative to strict, which is what Custom restores.
                Profile::Custom => self.set_permissions(scope, &policy.permissions)?,
                Profile::Off => {}
                _ => edit.clear = Permission::ALL.to_vec(),
            }
        }
        self.edit_sandbox(scope, &edit)
    }

    /// Make exactly these permissions effective, whatever the scopes above
    /// say, writing down only what differs from them. A selection of one's own
    /// is always based on strict, so it can't grow if relaxed ever does.
    fn set_permissions(&self, scope: &Scope, wanted: &BTreeSet<Permission>) -> Result<()> {
        let mode = if *wanted == Mode::Relaxed.preset() {
            Mode::Relaxed
        } else {
            Mode::Strict
        };
        let mut layers = self.scoped(scope)?.inherited.sandbox;
        layers.push(SandboxLayer {
            mode: Some(mode),
            ..Default::default()
        });
        let base = Policy::resolve(&layers)?.permissions;
        let edit = SandboxEdit {
            mode: Some(mode),
            clear: Permission::ALL.to_vec(),
            allow: wanted.difference(&base).copied().collect(),
            deny: base.difference(wanted).copied().collect(),
            ..Default::default()
        };
        self.edit_sandbox(scope, &edit)
    }

    /// Switch a store on or off. Its games stay in the library either way.
    pub fn set_store(&self, store: Store, on: bool) -> Result<()> {
        let _lock = self.lock()?;
        let mut disabled = self.global()?.disabled_stores;
        disabled.retain(|s| *s != store);
        if !on {
            disabled.push(store);
        }
        let keys = disabled.iter().map(|s| s.key().to_string()).collect();
        self.set_global_list("disabled_stores", keys)
    }

    /// A store's games that are not in the library yet, with the ID each would get.
    pub fn new_games(&self, store: Store) -> Result<Vec<(String, Found)>> {
        let source = store.source();
        if !self.global()?.stores().contains(&store) {
            bail!("{} is switched off in the preferences", source.name());
        }
        let games = self.all()?;
        let taken: Vec<&str> = games.keys().map(String::as_str).collect();
        let mut out: Vec<(String, Found)> = Vec::new();
        for found in source.games(self.host)? {
            if games.values().flatten().any(|g| g.is_from(&found.origin)) {
                continue;
            }
            let is_taken = |id: &str| taken.contains(&id) || out.iter().any(|(o, _)| o == id);
            let mut id = slug(&found.name);
            if id.is_empty() || is_taken(&id) {
                id = format!("{}-{}", store.key(), slug(&found.origin.id));
            }
            if !is_taken(&id) {
                out.push((id, found));
            }
        }
        Ok(out)
    }

    pub fn import(&self, id: &str, game: &Found) -> Result<PathBuf> {
        let store = game.origin.store;
        let mut doc = DocumentMut::new();
        doc["name"] = value(&game.name);
        put_source(&mut doc, &game.origin);
        store.source().describe(game, &mut doc)?;
        self.create(id, &doc)
    }
}

fn put_source(doc: &mut DocumentMut, origin: &Origin) {
    let mut source = Table::new();
    source["store"] = value(origin.store.key());
    source["id"] = value(&origin.id);
    doc["source"] = Item::Table(source);
}

/// Versions that are already in there stay.
fn put_installed(doc: &mut DocumentMut, new: &Installed) -> Result<()> {
    if *new == Installed::default() {
        return Ok(());
    }
    let table = section(doc.as_table_mut(), "installed")?;
    if let Some(language) = &new.language {
        put(table, "language", language);
    }
    let versions = section(table, "versions")?;
    for (id, version) in &new.versions {
        put(versions, id, version);
    }
    Ok(())
}

/// Write beside the file and rename, so that a crash cannot truncate it. Only
/// one at a time, which is what the lock of the library is for.
fn replace_file(path: &Path, text: &str) -> Result<()> {
    // Resolve symlinks, so that linked dotfiles stay links.
    let path = path.canonicalize().unwrap_or_else(|_| path.into());
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .with_context(|| format!("cannot write {}", path.display()))
}

/// "RPG" and "rpg" are the same.
pub fn same_tag(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Whether this can be the name of a tag or category. Returns it without spaces
/// around it.
pub fn check_tag(tag: &str) -> Result<&str> {
    let tag = tag.trim();
    if tag.is_empty() || tag.contains(|c: char| c == ',' || c.is_control()) {
        bail!("'{tag}' can't be used as a tag");
    }
    Ok(tag)
}

/// The table under `key`, created if needed. A new one is only written to the
/// file once something is in it.
pub(crate) fn section<'t>(
    table: &'t mut dyn TableLike,
    key: &str,
) -> Result<&'t mut dyn TableLike> {
    let new = || {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    };
    table
        .entry(key)
        .or_insert_with(new)
        .as_table_like_mut()
        .with_context(|| format!("`{key}` is not a table"))
}

/// Set a value, keeping the comments around an existing one.
pub(crate) fn put(table: &mut dyn TableLike, key: &str, new: impl Into<Value>) {
    let mut new = new.into();
    // insert() would also replace the key, which holds the comment above it.
    if let Some(item) = table.get_mut(key) {
        if let Some(old) = item.as_value() {
            *new.decor_mut() = old.decor().clone();
        }
        *item = Item::Value(new);
    } else {
        table.insert(key, Item::Value(new));
    }
}

pub(crate) fn put_list(table: &mut dyn TableLike, key: &str, list: Vec<String>) {
    if list.is_empty() {
        table.remove(key);
    } else {
        put(table, key, list.into_iter().collect::<Array>());
    }
}

pub fn guess_runner(exe: &Path) -> Runner {
    let windows = exe.extension().is_some_and(|e| {
        ["exe", "msi", "bat"]
            .iter()
            .any(|w| e.eq_ignore_ascii_case(w))
    });
    if windows {
        Runner::Proton
    } else {
        Runner::Native
    }
}

/// Names that say nothing about the game; the folder above says more.
const GENERIC: &[&str] = &[
    "app", "bin", "binaries", "game", "launch", "launcher", "linux", "linux64", "main", "play",
    "release", "run", "start", "win32", "win64", "windows", "x64", "x86", "x86_64",
];

pub fn guess_name(exe: &Path) -> String {
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
    let folders = exe.ancestors().skip(1).filter_map(Path::file_name);
    let name = std::iter::once(stem.clone())
        .chain(folders.map(|f| f.to_string_lossy()))
        .find(|n| !GENERIC.contains(&n.to_lowercase().as_str()))
        .unwrap_or(stem);
    if name.chars().any(char::is_uppercase) {
        return name.replace('_', " ");
    }
    // "black-souls" -> "Black Souls"
    let words = name.split(['-', '_', ' ']).filter(|w| !w.is_empty());
    let capitalized = words.map(|word| {
        let mut chars = word.chars();
        let first = chars.next().into_iter().flat_map(char::to_uppercase);
        first.chain(chars).collect::<String>()
    });
    capitalized.collect::<Vec<_>>().join(" ")
}

/// An ID made from the name, with a number if that one is taken.
pub(crate) fn free_id(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = Some(slug(name)).filter(|s| !s.is_empty());
    let base = base.unwrap_or_else(|| "game".into());
    let numbered = (2..).map(|n| format!("{base}-{n}"));
    let mut ids = std::iter::once(base.clone()).chain(numbered);
    ids.find(|id| !taken(id)).expect("endless")
}

pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if c != '\'' && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs;

    #[test]
    fn overview_sorts_and_keeps_broken_games() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let games = host.config_dir.join("games");
        std::fs::create_dir_all(&games).unwrap();
        std::fs::write(
            host.config_dir.join("config.toml"),
            "[runner.wine.sandbox]\nmode='relaxed'",
        )
        .unwrap();
        std::fs::write(games.join("a.toml"), "name='zeta'\nrunner='wine'\nexe='/z'").unwrap();
        std::fs::write(
            games.join("b.toml"),
            "name='Alpha'\nrunner='native'\nexe='/a'",
        )
        .unwrap();
        std::fs::write(games.join("m.toml"), "nonsense").unwrap();
        let list = Library::new(&host).overview().unwrap();
        let names: Vec<_> = list.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "m", "zeta"]);
        assert_eq!(list[0].detail, Ok((Runner::Native, Profile::Strict)));
        assert!(list[1].detail.is_err());
        assert_eq!(list[2].detail, Ok((Runner::Wine, Profile::Relaxed)));
    }

    #[test]
    fn imports_from_stores_that_are_on() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let library = Library::new(&host);
        let steam = Store::Steam;
        assert!(steam.source().problem(&host).is_some());

        let apps = host.xdg_data.join("Steam/steamapps");
        std::fs::create_dir_all(&apps).unwrap();
        for (appid, name) in [(1, "Same"), (2, "Same"), (3, "Old")] {
            let text = format!(r#""AppState" {{ "appid" "{appid}" "name" "{name}" }}"#);
            std::fs::write(apps.join(format!("appmanifest_{appid}.acf")), text).unwrap();
        }
        assert!(steam.source().problem(&host).is_none());
        // Added before game files had a source.
        std::fs::create_dir_all(host.config_dir.join("games")).unwrap();
        let old = "name='Old'\nrunner='steam'\nappid=3";
        std::fs::write(host.config_dir.join("games/renamed.toml"), old).unwrap();

        let found = library.new_games(steam).unwrap();
        let ids: Vec<_> = found.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["same", "steam-2"]);
        for (id, game) in &found {
            library.import(id, game).unwrap();
        }
        let game = library.get("same").unwrap();
        assert_eq!(game.source.as_ref(), Some(&found[0].1.origin));
        assert_eq!((game.runner, game.appid), (Runner::Steam, Some(1)));
        assert!(library.new_games(steam).unwrap().is_empty());

        library.set_store(steam, false).unwrap();
        assert!(!library.global().unwrap().stores().contains(&steam));
        assert!(library.new_games(steam).is_err());
        assert_eq!(library.all().unwrap().values().flatten().count(), 3);
        library.set_store(steam, true).unwrap();
        assert_eq!(library.global().unwrap().stores(), Store::ALL);
    }

    #[test]
    fn stores_are_read_as_written() {
        for store in Store::ALL {
            let text = format!("disabled_stores = [\"{}\"]", store.key());
            assert_eq!(Global::parse(&text).unwrap().disabled_stores, [store]);
            assert_eq!(Store::from_key(store.key()), Some(store));
        }
    }

    fn g() -> Scope {
        Scope::Game("g".into())
    }

    fn host_with(file: &str) -> (tempfile::TempDir, Host) {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        std::fs::create_dir_all(host.config_dir.join("games")).unwrap();
        std::fs::write(host.config_dir.join("games/g.toml"), file).unwrap();
        (tmp, host)
    }

    fn file(host: &Host) -> String {
        std::fs::read_to_string(host.config_dir.join("games/g.toml")).unwrap()
    }

    #[test]
    fn permissions_are_only_written_when_they_differ() {
        let original = "name = \"G\" # mine\nrunner = \"native\"\nexe = \"/g\"\n";
        let (_tmp, host) = host_with(original);
        let lib = Library::new(&host);
        lib.set_permission(&g(), Permission::Network, false)
            .unwrap();
        assert_eq!(file(&host), original);
        lib.set_permission(&g(), Permission::Network, true).unwrap();
        lib.set_permission(&g(), Permission::Audio, false).unwrap();
        // The mode is written, too, so that new defaults can't loosen this.
        for part in [
            "mode = \"strict\"",
            "allow = [\"network\"]",
            "deny = [\"audio\"]",
        ] {
            assert!(file(&host).contains(part));
        }
        lib.set_permission(&g(), Permission::Network, false)
            .unwrap();
        lib.set_permission(&g(), Permission::Audio, true).unwrap();
        assert_eq!(file(&host), original);

        // With a global rule in place, the same wish needs the opposite entry.
        let global = "[defaults.sandbox]\nallow = ['network']";
        std::fs::write(host.config_dir.join("config.toml"), global).unwrap();
        lib.set_permission(&g(), Permission::Network, false)
            .unwrap();
        assert!(file(&host).contains("deny = [\"network\"]"));
    }

    #[test]
    fn profiles_mean_what_they_say() {
        let (_tmp, host) = host_with("name='G'\nrunner='native'\nexe='/g'");
        let lib = Library::new(&host);
        let policy = || Policy::resolve(&lib.scoped(&g()).unwrap().effective.sandbox).unwrap();
        let profile = || policy().profile();
        let set = |p, on| lib.set_permission(&g(), p, on).unwrap();
        assert_eq!(profile(), Profile::Strict);
        set(Permission::Network, true);
        assert_eq!(profile(), Profile::Custom);
        // Completing a preset by hand selects it.
        set(Permission::AllInput, true);
        assert_eq!(profile(), Profile::Relaxed);
        assert!(!file(&host).contains("allow"));

        // A custom selection survives switching the sandbox off and on.
        set(Permission::Audio, false);
        let custom = policy().permissions;
        assert_eq!(profile(), Profile::Custom);
        lib.set_profile(&g(), Profile::Off).unwrap();
        assert_eq!(profile(), Profile::Off);
        lib.set_profile(&g(), Profile::Custom).unwrap();
        assert_eq!((profile(), policy().permissions), (Profile::Custom, custom));

        lib.set_profile(&g(), Profile::Relaxed).unwrap();
        lib.set_profile(&g(), Profile::Off).unwrap();
        assert!(!file(&host).contains("allow") && !file(&host).contains("deny"));

        // A preset is exact even if the global settings say otherwise.
        let global = "[defaults.sandbox]\nallow = ['network']\ndeny = ['gpu']";
        std::fs::write(host.config_dir.join("config.toml"), global).unwrap();
        for (choice, mode) in [
            (Profile::Strict, Mode::Strict),
            (Profile::Relaxed, Mode::Relaxed),
        ] {
            lib.set_profile(&g(), choice).unwrap();
            assert_eq!((profile(), policy().permissions), (choice, mode.preset()));
        }
    }

    #[test]
    fn games_follow_the_defaults_until_they_differ() {
        let (_tmp, host) = host_with("name='G'\nrunner='native'\nexe='/g'");
        let config = host.config_dir.join("config.toml");
        std::fs::write(&config, "# mine\nlist_view = true\n").unwrap();
        let lib = Library::new(&host);
        let profile = |scope: &Scope| {
            let scoped = lib.scoped(scope).unwrap();
            let policy = Policy::resolve(&scoped.effective.sandbox).unwrap();
            (policy.profile(), scoped.has_own_sandbox())
        };
        let native = Scope::Runner(Runner::Native);
        assert_eq!(profile(&g()), (Profile::Strict, false));

        lib.set_profile(&Scope::AllGames, Profile::Relaxed).unwrap();
        assert_eq!(profile(&g()), (Profile::Relaxed, false));
        lib.set_permission(&native, Permission::Audio, false)
            .unwrap();
        assert_eq!(profile(&g()), (Profile::Custom, false));
        assert_eq!(profile(&Scope::AllGames), (Profile::Relaxed, true));

        // A choice of its own stays the same whatever the defaults become.
        lib.set_profile(&g(), Profile::Strict).unwrap();
        lib.set_profile(&native, Profile::Off).unwrap();
        assert_eq!(profile(&g()), (Profile::Strict, true));
        lib.inherit_sandbox(&native).unwrap();
        assert_eq!(profile(&native), (Profile::Relaxed, false));

        // Going back by hand to what the defaults are means following them.
        lib.set_permission(&g(), Permission::Network, true).unwrap();
        lib.set_permission(&g(), Permission::AllInput, true)
            .unwrap();
        assert_eq!(profile(&g()), (Profile::Relaxed, false));

        lib.set_env(&native, "A", Some("1")).unwrap();
        lib.set_env(&g(), "B", Some("2")).unwrap();
        lib.set_wrappers(&Scope::AllGames, vec!["mangohud".into()])
            .unwrap();
        lib.set_tool(&Scope::AllGames, "gamescope.fps", New::Number(60))
            .unwrap();
        let game = Scope::Game("g".into());
        let on = New::Switch(true);
        lib.set_tool(&game, "gamescope.enabled", on.clone())
            .unwrap();
        lib.set_tool(&game, "gamemode", on).unwrap();
        let bad = New::Text("big".into());
        assert!(lib.set_tool(&game, "gamescope.output", bad).is_err());
        let tools = lib.scoped(&game).unwrap().effective.tools;
        assert_eq!(tools.gamescope.fps, Some(60));
        assert!(tools.uses_gamescope() && tools.uses_gamemode());
        lib.set_tool(&game, "gamescope.enabled", New::Inherit)
            .unwrap();
        lib.set_tool(&game, "gamemode", New::Inherit).unwrap();
        let own = lib.scoped(&game).unwrap().own;
        assert_eq!(own.tools(), Default::default());
        let effective = lib.scoped(&g()).unwrap().effective;
        assert_eq!(effective.env.len(), 2);
        assert_eq!(effective.wrappers, ["mangohud"]);
        assert!(lib.set_env(&g(), "A=B", Some("")).is_err());
        lib.set_env(&g(), "B", None).unwrap();
        assert!(!file(&host).contains("env"));

        lib.set_env(&native, "A", None).unwrap();
        std::fs::create_dir(host.home.join("games")).unwrap();
        lib.set_games_folder(&host.home.join("games")).unwrap();
        lib.clear_games_folder().unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.starts_with("# mine\nlist_view = true\n"), "{text}");
        assert!(!text.contains("folder") && !text.contains("env"), "{text}");
    }

    /// Games named like their IDs, in capitals.
    fn host_with_games(ids: &[String]) -> (tempfile::TempDir, Host) {
        let (tmp, host) = host_with("");
        let games = host.config_dir.join("games");
        std::fs::remove_file(games.join("g.toml")).unwrap();
        for id in ids {
            let text = format!("name='{}'\nrunner='native'\nexe='/g'", id.to_uppercase());
            std::fs::write(games.join(format!("{id}.toml")), text).unwrap();
        }
        (tmp, host)
    }

    #[test]
    fn several_games_get_a_tag_at_once() {
        let ids = ["a", "b", "c"].map(String::from);
        let (_tmp, host) = host_with_games(&ids);
        let lib = Library::new(&host);
        lib.add_tag("b", "RPG").unwrap();
        lib.add_tag("c", "co-op").unwrap();
        assert_eq!(lib.tag_all(&ids, "rpg", true).unwrap(), ["a", "c"]);
        assert_eq!(lib.tags().unwrap()["RPG"], 3);
        assert_eq!(lib.get("c").unwrap().tags, ["co-op", "RPG"]);
        assert!(lib.tag_all(&ids, "x,y", true).is_err());

        // Spelled in two ways, which only happens in an editor. Undoing it must
        // not take the tag off the one that had it.
        let file = host.config_dir.join("games/a.toml");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("RPG", "rpg")).unwrap();
        lib.remove_tag("c", "RPG").unwrap();
        assert_eq!(lib.tag_all(&ids, "RPG", true).unwrap(), ["c"]);

        // One that is broken, and one that is gone.
        let broken = host.config_dir.join("games/b.toml");
        std::fs::write(&broken, "name=").unwrap();
        let some = ["b", "gone", "c"].map(String::from);
        let error = lib.tag_all(&some, "RPG", false).unwrap_err().to_string();
        assert!(error.contains("b: ") && error.contains("gone: "), "{error}");
        assert!(!error.contains("C: "), "{error}");
        assert_eq!(std::fs::read_to_string(&broken).unwrap(), "name=");
        assert_eq!(lib.get("c").unwrap().tags, ["co-op"]);
        assert_eq!(lib.get("a").unwrap().tags, ["rpg"]);
        // Also if nobody has the tag.
        assert!(lib.tag_all(&some, "typo", false).is_err());
        assert!(!lib.tags().unwrap().contains_key("typo"));
    }

    #[test]
    fn removing_several_games_keeps_their_files() {
        let ids = ["a", "b", "c"].map(String::from);
        let (_tmp, host) = host_with_games(&ids);
        let lib = Library::new(&host);
        let save = host.data_dir.join("games/a/home/save");
        std::fs::create_dir_all(save.parent().unwrap()).unwrap();
        std::fs::write(&save, "1").unwrap();
        // Moving this one was interrupted.
        let record = crate::moves::record_path(&host, "b");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, "{}").unwrap();

        let error = lib.remove_all(&ids).unwrap_err().to_string();
        assert!(error.starts_with("B: ") && !error.contains('\n'), "{error}");
        assert!(lib.get("b").is_ok() && record.exists());
        assert_eq!(lib.all().unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(&save).unwrap(), "1");
    }

    #[test]
    fn a_game_that_cannot_be_read_is_not_missing() {
        let (_tmp, host) = host_with("");
        let file = host.config_dir.join("games/g.toml");
        std::fs::remove_file(&file).unwrap();
        let error = || format!("{:#}", Library::new(&host).get("g").unwrap_err());
        assert!(error().starts_with("no game 'g'"), "{}", error());
        // This fails in a way that also works as root.
        std::fs::create_dir(&file).unwrap();
        assert!(error().starts_with("cannot read "), "{}", error());
    }

    #[test]
    fn says_which_file_cannot_be_written() {
        let (_tmp, host) = host_with("name='G'\nrunner='native'\nexe='/g'");
        // The name that the new file has first.
        std::fs::create_dir(host.config_dir.join("games/g.toml.tmp")).unwrap();
        let error = Library::new(&host).set_name("g", "New").unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.starts_with("cannot write ") && error.contains("g.toml"),
            "{error}"
        );
    }

    #[test]
    fn tags_are_shared_between_games() {
        let (_tmp, host) = host_with("name='G'\nrunner='native'\nexe='/g'");
        let games = host.config_dir.join("games");
        std::fs::write(
            games.join("h.toml"),
            "name='H'\nrunner='native'\nexe='/h'\ntags=['RPG']\n",
        )
        .unwrap();
        let lib = Library::new(&host);
        lib.add_tag("g", " rpg ").unwrap();
        lib.add_tag("g", "co-op").unwrap();
        assert_eq!(lib.get("g").unwrap().tags, ["co-op", "RPG"]);
        assert_eq!(lib.tags().unwrap()["RPG"], 2);
        assert!(lib.add_tag("g", "a,b").is_err() && lib.add_tag("g", " ").is_err());

        lib.hide_tag("RPG", true).unwrap();
        lib.set_sort(Sort::PlayTime).unwrap();
        assert_eq!(lib.global().unwrap().hidden_tags, ["RPG"]);
        assert!(lib.rename_tag("RPG", "CO-OP").is_err());
        lib.rename_tag("RPG", "Role-playing").unwrap();
        assert_eq!(lib.get("h").unwrap().tags, ["Role-playing"]);
        assert_eq!(lib.global().unwrap().hidden_tags, ["Role-playing"]);
        lib.delete_tag("role-playing").unwrap();
        assert!(lib.get("h").unwrap().tags.is_empty());
        lib.remove_tag("g", "CO-OP").unwrap();
        assert!(lib.get("g").unwrap().tags.is_empty());
        lib.add_tag("g", "Co-op").unwrap();
        // A tag that no game has is still there to choose.
        lib.remove_tag("g", "co-op").unwrap();
        assert_eq!(lib.create_tag("Co-Op").unwrap(), "co-op");
        assert_eq!(lib.tags().unwrap(), BTreeMap::from([("co-op".into(), 0)]));
        let global = lib.global().unwrap();
        assert!(global.hidden_tags.is_empty() && global.sort == Sort::PlayTime);

        for column in Column::ALL {
            lib.set_column(column, false).unwrap();
        }
        assert_eq!(lib.columns().unwrap(), []);
        lib.set_column(Column::LastPlayed, true).unwrap();
        assert_eq!(lib.columns().unwrap(), [Column::LastPlayed]);

        lib.set_program("h", true).unwrap();
        assert!(lib.overview().unwrap().iter().any(|g| g.program));
        lib.set_program("h", false).unwrap();
        let text = std::fs::read_to_string(games.join("h.toml")).unwrap();
        assert!(!text.contains("program") && !text.contains("tags"));
    }

    #[test]
    fn edits_keep_comments_and_reject_bad_values() {
        let (_tmp, host) = host_with(
            "# top\nname = \"G\" # mine\nrunner = \"proton\"\nexe = \"/g\"\n\n[env]\nA = \"1\" # why\n",
        );
        let lib = Library::new(&host);
        lib.set_name("g", " New ").unwrap();
        lib.set_args("g", vec!["-a".into(), "b c".into()]).unwrap();
        lib.set_proton(&g(), Some("GE")).unwrap();
        let text = file(&host);
        for part in ["# top", "name = \"New\" # mine", "A = \"1\" # why"] {
            assert!(text.contains(part), "{part} missing in:\n{text}");
        }
        let game = lib.get("g").unwrap();
        assert_eq!(game.args, ["-a", "b c"]);
        assert_eq!(game.settings.proton.as_deref(), Some("GE"));
        lib.set_locale(&g(), Some("ja_JP.UTF-8")).unwrap();
        let game = lib.get("g").unwrap();
        assert_eq!(game.settings.locale.as_deref(), Some("ja_JP.UTF-8"));
        lib.set_locale(&g(), None).unwrap();
        assert!(!file(&host).contains("locale"));
        lib.set_proton(&g(), None).unwrap();
        lib.set_args("g", vec![]).unwrap();
        assert!(!file(&host).contains("proton =") && !file(&host).contains("args"));

        let before = file(&host);
        assert!(lib.set_name("g", "  ").is_err());
        let write = vec!["~".into()];
        let edit = SandboxEdit {
            write,
            ..Default::default()
        };
        assert!(lib.edit_sandbox(&g(), &edit).is_err());
        assert_eq!(file(&host), before);
    }

    #[test]
    fn leftovers_never_include_shared_or_broad_folders() {
        let (tmp, host) =
            host_with("name='G'\nrunner='wine'\nexe='~/pfx/drive_c/G/g.exe'\nprefix='~/pfx'");
        let lib = Library::new(&host);
        assert_eq!(lib.leftovers("g").unwrap(), []);
        let prefix = tmp.path().canonicalize().unwrap().join("pfx");
        std::fs::create_dir_all(prefix.join("drive_c")).unwrap();
        let data = launch::default_data_dir(&host, "g");
        std::fs::create_dir_all(data.join("home")).unwrap();
        let expected = [
            Leftover {
                part: Part::Home,
                path: data.join("home"),
                holds_game: false,
            },
            Leftover {
                part: Part::Prefix,
                path: prefix,
                holds_game: true,
            },
        ];
        assert_eq!(lib.leftovers("g").unwrap(), expected);

        let other = "name='H'\nrunner='wine'\nexe='/h'\nprefix='~/pfx'";
        std::fs::write(host.config_dir.join("games/h.toml"), other).unwrap();
        assert_eq!(lib.leftovers("g").unwrap().len(), 1);

        std::fs::create_dir(tmp.path().join("drive_c")).unwrap();
        let broad = "name='G'\nrunner='wine'\nexe='/g'\nprefix='~'";
        std::fs::write(host.config_dir.join("games/g.toml"), broad).unwrap();
        assert_eq!(lib.leftovers("g").unwrap().len(), 1);
    }

    #[test]
    fn leftovers_are_separate_parts() {
        let (tmp, host) = host_with("name='G'\nrunner='wine'\nexe='~/g/game/g.exe'\nfolder='~/g'");
        let lib = Library::new(&host);
        let folder = tmp.path().join("g");
        for part in ["extras", "game", "home", "prefix"] {
            std::fs::create_dir_all(folder.join(part)).unwrap();
        }
        let parts = || {
            let all = lib.leftovers("g").unwrap();
            all.iter().map(|l| l.part).collect::<Vec<_>>()
        };
        use Part::*;
        assert_eq!(parts(), [Game, Prefix, Home, Extras]);
        // Now it is not only ours, and "extras" may be somebody else's.
        std::fs::write(folder.join("notes.txt"), "").unwrap();
        assert_eq!(parts(), [Game, Prefix, Home]);
        // Another game still needs the prefix.
        let other = "name='H'\nrunner='wine'\nexe='/h'\nprefix='~/g/prefix'";
        std::fs::write(host.config_dir.join("games/h.toml"), other).unwrap();
        assert_eq!(parts(), [Game, Home]);

        lib.remove("g").unwrap();
        assert!(folder.join("game").is_dir());
    }

    #[test]
    fn a_link_to_a_game_on_drive_c_is_not_the_game() {
        let exe = "~/g/prefix/drive_c/Games/G/g.exe";
        let (tmp, host) = host_with(&format!(
            "name='G'\nrunner='wine'\nexe='{exe}'\nfolder='~/g'"
        ));
        let lib = Library::new(&host);
        let folder = tmp.path().join("g");
        std::fs::create_dir_all(folder.join("prefix/drive_c/Games/G")).unwrap();
        std::os::unix::fs::symlink("prefix/drive_c/Games/G", folder.join("game")).unwrap();
        let left = lib.leftovers("g").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].part, left[0].holds_game), (Part::Prefix, true));
        // The settings can also name the link.
        let text = std::fs::read_to_string(lib.path("g").unwrap()).unwrap();
        let old = text.replace(exe, "~/g/game/g.exe");
        std::fs::write(lib.path("g").unwrap(), old).unwrap();
        let left = lib.leftovers("g").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].part, left[0].holds_game), (Part::Prefix, true));
        // As long as the game is there, the link is, too.
        lib.remove("g").unwrap();
        assert!(folder.join("game").is_dir());

        std::fs::write(lib.path("g").unwrap(), text).unwrap();
        std::fs::remove_dir_all(folder.join("prefix")).unwrap();
        lib.remove("g").unwrap();
        assert!(folder.symlink_metadata().is_err());
    }

    #[test]
    fn removing_a_game_only_removes_an_empty_folder() {
        let (_tmp, host) = host_with("name='G'\nrunner='native'\nexe='/g'");
        let lib = Library::new(&host);
        let data = launch::default_data_dir(&host, "g");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("mod.zip"), "").unwrap();
        assert_eq!(lib.leftovers("g").unwrap()[0].part, Part::Other);
        std::fs::remove_file(data.join("mod.zip")).unwrap();
        lib.remove("g").unwrap();
        assert!(!data.exists());
    }

    #[test]
    fn folders_move_between_lists() {
        let (tmp, host) = host_with("name='G'\nrunner='native'\nexe='/g'");
        let mods = tmp.path().join("mods");
        std::fs::create_dir(&mods).unwrap();
        let lib = Library::new(&host);
        let read = SandboxEdit {
            read: vec![mods.clone()],
            ..Default::default()
        };
        lib.edit_sandbox(&g(), &read).unwrap();
        let write = SandboxEdit {
            write: vec![mods.clone()],
            forget: vec![mods.clone()],
            ..Default::default()
        };
        lib.edit_sandbox(&g(), &write).unwrap();
        let own = lib.get("g").unwrap().settings.sandbox;
        assert_eq!((own.read, own.write), (vec![], vec![mods]));
    }

    #[test]
    fn guesses() {
        let name = |p: &str| guess_name(Path::new(p));
        assert_eq!(name("/g/black-souls/Game.exe"), "Black Souls");
        assert_eq!(name("/g/Some Game/bin/x64/start.sh"), "Some Game");
        assert_eq!(name("/g/x/hollow_knight.x86_64"), "Hollow Knight");
        assert_eq!(name("/g/x/HoloCure.exe"), "HoloCure");
        assert_eq!(name("/game.exe"), "Game");
        assert_eq!(guess_runner(Path::new("/a/B.EXE")), Runner::Proton);
        assert_eq!(guess_runner(Path::new("/a/b.x86_64")), Runner::Native);
    }

    #[test]
    fn adding_games() {
        let (tmp, host) = host_with("name='G'\nrunner='native'\nexe='/g'");
        let lib = Library::new(&host);
        let file = |path: &str, mode: u32| {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        let add = |exe: &Path| {
            lib.add(NewGame {
                exe: exe.into(),
                ..Default::default()
            })
        };
        let error = |exe: &Path| format!("{:#}", add(exe).unwrap_err());

        let first = file("games/foo-bar/bin/Game.exe", 0o644);
        assert_eq!(add(&first).unwrap(), "foo-bar");
        assert_eq!(lib.get("foo-bar").unwrap().runner, Runner::Proton);
        assert!(error(&first).contains("already in the library"));
        // The same name from another folder gets its own ID.
        assert_eq!(
            add(&file("other/foo-bar/game.exe", 0o644)).unwrap(),
            "foo-bar-2"
        );

        assert!(error(&file("games/n/tool", 0o644)).contains("chmod"));
        assert!(error(&file("loose.exe", 0o644)).contains("folder of its own"));

        let deep = file("games/baz/bin/baz.exe", 0o644);
        let with_dir = |dir: &str| NewGame {
            exe: deep.clone(),
            dir: Some(tmp.path().join(dir)),
            ..Default::default()
        };
        assert!(lib.add(with_dir("games/n")).is_err());
        let id = lib.add(with_dir("games/baz")).unwrap();
        assert_eq!(
            lib.get(&id).unwrap().dir,
            Some(tmp.path().join("games/baz"))
        );
    }

    #[test]
    fn scaling_the_window() {
        let (_tmp, host) = host_with("");
        let lib = Library::new(&host);
        let scale = || lib.global().unwrap().scale();
        assert_eq!(scale(), 100);
        lib.set_ui_scale(125).unwrap();
        assert_eq!(scale(), 125);
        assert!(lib.set_ui_scale(500).is_err());
        lib.set_ui_scale(100).unwrap();
        assert_eq!(lib.global().unwrap().ui_scale, None);
        // Written by hand.
        assert_eq!(Global::parse("ui_scale = 9000").unwrap().scale(), 200);
    }

    #[test]
    fn changing_the_program() {
        let (tmp, host) =
            host_with("# mine\nname='G'\nrunner='proton'\nexe='~/games/foo/Launcher.exe'");
        let lib = Library::new(&host);
        let file = |path: &str| {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            path
        };
        file("games/foo/Launcher.exe");
        let error = |exe: &Path| format!("{:#}", lib.set_exe("g", exe).unwrap_err());

        assert!(error(&file("games/other/x.exe")).contains("not inside"));
        assert!(error(&file("games/foo/setup.msi")).contains("installer"));
        assert!(error(&file("games/foo/start.sh")).contains("does not fit"));
        assert!(error(&tmp.path().join("games/foo/none.exe")).contains("not a file"));
        assert!(file_is_untouched(&host));

        // Next to the old one, the folder needs no mention.
        let beside = file("games/foo/Game.exe");
        lib.set_exe("g", &beside).unwrap();
        let game = lib.get("g").unwrap();
        assert_eq!((game.exe, game.dir), (Some(beside.clone()), None));

        // In a subfolder, the game still sees all of its files.
        let deep = file("games/foo/bin/Game.exe");
        lib.set_exe("g", &deep).unwrap();
        let game = lib.get("g").unwrap();
        let folder = Some(tmp.path().join("games/foo"));
        assert_eq!((game.exe, game.dir), (Some(deep.clone()), folder.clone()));

        // And back up again, because the folder was kept.
        lib.set_exe("g", &beside).unwrap();
        assert_eq!(lib.get("g").unwrap().dir, folder);
        assert!(super::tests::file(&host).contains("# mine"));

        // Only what this game can start with; the one GOG names comes first.
        let found = |lib: &Library| programs::of_game(&host, &lib.get("g").unwrap()).unwrap();
        file("games/foo/unins000.exe");
        assert_eq!(found(&lib)[0], beside);
        let info = r#"{"playTasks":[{"isPrimary":true,"path":"bin\\Game.exe","arguments":"-x"}]}"#;
        std::fs::write(tmp.path().join("games/foo/goggame-1.info"), info).unwrap();
        let old = tmp.path().join("games/foo/Launcher.exe");
        assert_eq!(found(&lib), [deep.clone(), beside.clone(), old]);

        // GOG's arguments belong to its program, one's own to the game.
        let args = || lib.get("g").unwrap().args;
        lib.set_exe("g", &deep).unwrap();
        assert_eq!(args(), ["-x"]);
        lib.set_exe("g", &beside).unwrap();
        assert!(args().is_empty());
        lib.set_args("g", vec!["-mine".into()]).unwrap();
        lib.set_exe("g", &deep).unwrap();
        assert_eq!(args(), ["-mine"]);

        std::fs::write(lib.path("g").unwrap(), "name='G'\nrunner='steam'\nappid=1").unwrap();
        assert!(error(&beside).contains("Steam chooses"));
    }

    fn file_is_untouched(host: &Host) -> bool {
        file(host).ends_with("exe='~/games/foo/Launcher.exe'")
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Granblue Fantasy: Relink"), "granblue-fantasy-relink");
        assert_eq!(slug("Baldur's Gate 3!"), "baldurs-gate-3");
        assert_eq!(slug("咲夜"), "");
    }
}
