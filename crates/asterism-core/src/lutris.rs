//! Importing games from Lutris. It has a database with names and play times,
//! and one YAML file per game with everything else. Both are only read.
//!
//! The games stay where they are, and so do their prefixes, unless the user
//! wants to move them.

use crate::config::Runner;
use crate::gather::How;
use crate::host::Host;
use crate::library::{Library, NewGame, put, section};
use crate::play::{self, Play};
use crate::shortcut::{self, Place};
use crate::source::{Origin, Store};
use crate::tools::Size;
use crate::{art, gather, gog, locale, proton};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml_edit::{Array, DocumentMut};

/// Where Lutris keeps its things.
struct Folders {
    data: PathBuf,
    config: PathBuf,
}

/// A game that Lutris has, and that isn't in the library yet.
#[derive(Debug, Clone)]
pub struct Found {
    pub name: String,
    /// The number that Lutris knows it by.
    number: i64,
    exe: PathBuf,
    prefix: Option<PathBuf>,
    dir: Option<PathBuf>,
    args: Vec<String>,
    runner: Runner,
    source: Option<Origin>,
    tags: Vec<String>,
    play: Play,
    cover: PathBuf,
    banner: PathBuf,
    icon: PathBuf,
    settings: Settings,
    /// Why it can't be imported, if so.
    pub problem: Option<String>,
    /// Settings that have no counterpart here, or won't work.
    pub left_out: Vec<String>,
}

/// The settings that both launchers have.
#[derive(Debug, Clone, Default)]
struct Settings {
    env: BTreeMap<String, String>,
    dlls: BTreeMap<String, String>,
    locale: Option<String>,
    proton: Option<String>,
    gamemode: bool,
    mangohud: bool,
    /// Keys and values for `[gamescope]`.
    gamescope: Option<Vec<(&'static str, toml_edit::Value)>>,
}

fn folders(host: &Host) -> Option<Folders> {
    let flatpak = host.home.join(".var/app/net.lutris.Lutris");
    let config = host.config_dir.parent()?;
    [
        Folders {
            data: host.xdg_data.join("lutris"),
            config: config.join("lutris"),
        },
        Folders {
            data: flatpak.join("data/lutris"),
            config: flatpak.join("config/lutris"),
        },
    ]
    .into_iter()
    .find(|f| f.data.join("pga.db").is_file())
}

pub fn is_there(host: &Host) -> bool {
    folders(host).is_some()
}

/// All installed games that aren't in the library, by name. Steam's are left
/// out, because Asterism finds them by itself.
pub fn games(host: &Host) -> Result<Vec<Found>> {
    let folders = folders(host).context("Lutris has no library here")?;
    let library = Library::new(host).all()?;
    let names: Vec<&String> = library.values().flatten().map(|g| &g.name).collect();
    let known: Vec<PathBuf> = library
        .values()
        .flatten()
        .filter_map(|g| host.expand(g.exe.as_ref()?).canonicalize().ok())
        .collect();
    // Asking for these takes a moment, so only do it once.
    let system = System {
        locales: locale::installed(host)
            .into_iter()
            .map(|l| l.name)
            .collect(),
        builds: proton::installed(host)
            .iter()
            .map(|b| proton::name(b))
            .collect(),
    };
    let mut found = Vec::new();
    for row in rows(&folders.data.join("pga.db"))? {
        if row.runner == "steam" {
            continue;
        }
        let game = read(&folders, &system, row);
        let is_known = match game.exe.canonicalize() {
            Ok(exe) => known.contains(&exe),
            // It may have been imported and then moved.
            Err(_) => names.contains(&&game.name),
        };
        if !is_known {
            found.push(game);
        }
    }
    found.sort_by_key(|g| g.name.to_lowercase());
    Ok(found)
}

/// Add a game to the library. Returns its ID.
pub fn import(host: &Host, game: &Found) -> Result<String> {
    if let Some(problem) = &game.problem {
        bail!("{problem}");
    }
    let library = Library::new(host);
    let id = library.add(NewGame {
        exe: game.exe.clone(),
        name: Some(game.name.clone()),
        runner: Some(game.runner),
        dir: game.dir.clone(),
        args: game.args.clone(),
        source: game.source.clone(),
        ..Default::default()
    })?;
    if let Err(e) = library.edit(&id, |doc| write(doc, game)) {
        library.remove(&id)?;
        return Err(e);
    }
    for tag in &game.tags {
        library.add_tag(&id, tag)?;
    }
    play::import(host, &id, &game.play)?;
    for (kind, file) in [
        (art::Kind::Cover, &game.cover),
        (art::Kind::Banner, &game.banner),
    ] {
        // Artwork is never worth failing for.
        if file.is_file() {
            let _ = art::use_file(host, &id, kind, file);
        }
    }
    if game.icon.is_file() {
        let _ = art::use_icon(host, &id, &game.icon);
    }
    Ok(id)
}

/// Move an imported game. Without links Lutris no longer finds it, so its
/// shortcuts for the game wouldn't work either. Ours take their place.
pub fn move_game(host: &Host, game: &Found, id: &str, parent: &Path, how: How) -> Result<PathBuf> {
    let folder = gather::move_game(host, id, parent, how)?;
    if !how.links {
        replace_shortcuts(host, game.number, id)
            .context("it was moved, but its shortcuts from Lutris could not be replaced")?;
    }
    Ok(folder)
}

fn replace_shortcuts(host: &Host, number: i64, id: &str) -> Result<()> {
    for place in Place::ALL {
        let Some(folder) = shortcut::folder(host, place) else {
            continue;
        };
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
        for file in files.map(|f| f.path()) {
            let is_entry = file.extension().is_some_and(|e| e == "desktop");
            if is_entry && std::fs::read_to_string(&file).is_ok_and(|t| starts(&t, number)) {
                // Ours first, so that there always is one.
                shortcut::set(host, id, place, true)?;
                std::fs::remove_file(&file)
                    .with_context(|| format!("cannot remove {}", file.display()))?;
            }
        }
    }
    Ok(())
}

/// Whether a shortcut makes Lutris start this game. Its file name wouldn't
/// tell for sure, because it differs between versions.
fn starts(entry: &str, number: i64) -> bool {
    let mut commands = entry.lines().filter(|l| l.starts_with("Exec="));
    commands.any(|command| {
        let rest = command
            .split_once("lutris:rungameid/")
            .map(|(_, rest)| rest);
        rest.and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .is_some_and(|n| n == number.to_string())
    })
}

fn write(doc: &mut DocumentMut, game: &Found) -> Result<()> {
    let settings = &game.settings;
    let table = doc.as_table_mut();
    if let Some(prefix) = &game.prefix {
        let prefix = prefix.to_str().context("the prefix is not valid UTF-8")?;
        put(table, "prefix", prefix);
    }
    if let Some(proton) = &settings.proton {
        put(table, "proton", proton);
    }
    if let Some(locale) = &settings.locale {
        put(table, "locale", locale);
    }
    if settings.gamemode {
        put(table, "gamemode", true);
    }
    if settings.mangohud {
        put(section(table, "mangohud")?, "enabled", true);
    }
    if let Some(values) = &settings.gamescope {
        let gamescope = section(table, "gamescope")?;
        put(gamescope, "enabled", true);
        for (key, value) in values {
            put(gamescope, key, value.clone());
        }
    }
    for (key, list) in [("env", &settings.env), ("dll_overrides", &settings.dlls)] {
        for (name, value) in list {
            put(section(table, key)?, name, value);
        }
    }
    Ok(())
}

// ---- Reading ----

/// What Lutris has in its database.
struct Row {
    number: i64,
    name: String,
    slug: String,
    runner: String,
    config: String,
    directory: String,
    service: String,
    service_id: String,
    play: Play,
    categories: Vec<String>,
}

fn rows(database: &Path) -> Result<Vec<Row>> {
    // Lutris may be running, and nothing here may ever change its data.
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = db.prepare(
        "SELECT id, name, slug, runner, configpath, directory, service, service_id, \
         playtime, lastplayed FROM games WHERE installed = 1",
    )?;
    let games = query.query_map([], |row| {
        // Lutris leaves many fields empty.
        let text =
            |i| Ok::<_, rusqlite::Error>(row.get::<_, Option<String>>(i)?.unwrap_or_default());
        let hours: f64 = row.get::<_, Option<f64>>(8)?.unwrap_or_default();
        let last: i64 = row.get::<_, Option<i64>>(9)?.unwrap_or_default();
        let game = Row {
            number: row.get(0)?,
            name: text(1)?,
            slug: text(2)?,
            runner: text(3)?,
            config: text(4)?,
            directory: text(5)?,
            service: text(6)?,
            service_id: text(7)?,
            play: Play {
                seconds: (hours * 3600.0) as u64,
                last_played: last.max(0) as u64,
            },
            categories: Vec::new(),
        };
        Ok(game)
    })?;
    let mut games: Vec<Row> = games
        .collect::<rusqlite::Result<_>>()
        .context("this version of Lutris keeps its library in a way Asterism doesn't know")?;

    // Older versions have no categories, which is no reason to fail.
    if let Ok(mut query) =
        db.prepare("SELECT game_id, name FROM games_categories JOIN categories ON id = category_id")
    {
        let pairs = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        for (id, category) in pairs.flatten() {
            let id: i64 = id;
            if let Some(game) = games.iter_mut().find(|g| g.number == id) {
                game.categories.push(category);
            }
        }
    }
    Ok(games)
}

/// What this computer has.
struct System {
    locales: Vec<String>,
    builds: Vec<String>,
}

/// One section of Lutris' settings, merged from all of its files.
struct Section(Map<String, Value>);

impl Section {
    /// Later files win, but an empty value means "not set" in Lutris.
    fn merge(files: &[&Value], name: &str) -> Self {
        let mut all = Map::new();
        for file in files {
            for (key, value) in file[name].as_object().into_iter().flatten() {
                if !value.is_null() && value != "" {
                    all.insert(key.clone(), value.clone());
                }
            }
        }
        Self(all)
    }

    /// Numbers may be written with or without quotes.
    fn text(&self, key: &str) -> Option<String> {
        match self.0.get(key)? {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    fn is_on(&self, key: &str) -> bool {
        self.0.get(key) == Some(&Value::Bool(true))
    }

    fn is_off(&self, key: &str) -> bool {
        self.0.get(key) == Some(&Value::Bool(false))
    }

    /// The entries with a name and a value.
    fn entries(&self, key: &str) -> Vec<(String, String)> {
        let entries = self.0.get(key).and_then(Value::as_object);
        let texts = entries.into_iter().flatten().map(|(name, value)| {
            let value = match value {
                Value::String(text) => text.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            (name.trim().to_string(), value)
        });
        texts
            .filter(|(name, value)| !name.is_empty() && !value.is_empty())
            .collect()
    }
}

fn yaml(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    serde_yaml_ng::from_str(&text).unwrap_or_default()
}

fn read(folders: &Folders, system: &System, row: Row) -> Found {
    // Newer versions keep the settings with the data.
    let file = |name: String| {
        let places = [&folders.config, &folders.data].map(|f| f.join(&name));
        places.iter().find(|p| p.is_file()).map(|p| yaml(p))
    };
    let own = file(format!("games/{}.yml", row.config));
    let missing = own.is_none();
    let files = [
        file("system.yml".into()).unwrap_or_default(),
        file(format!("runners/{}.yml", row.runner)).unwrap_or_default(),
        own.unwrap_or_default(),
    ];
    let files: Vec<&Value> = files.iter().collect();
    let game = Section::merge(&files[2..], "game");
    let general = Section::merge(&files, "system");
    let wine = Section::merge(&files, "wine");

    let mut left_out = Vec::new();
    let prefix = game.text("prefix").map(PathBuf::from);
    let base = prefix
        .clone()
        .unwrap_or_else(|| row.directory.clone().into());
    // Also fine if it is absolute.
    let mut exe = base.join(game.text("exe").unwrap_or_default());
    let is_shortcut = exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    if is_shortcut && let Some(program) = exe.parent().and_then(gog::start_program) {
        exe = program;
    }

    let problem = if !["wine", "linux"].contains(&row.runner.as_str()) {
        Some(format!("Asterism can't run games for “{}”", row.runner))
    } else if missing || game.text("exe").is_none() {
        Some("Lutris has no program for it".into())
    } else if !exe.is_file() {
        Some("Its program no longer exists".into())
    } else if exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
    {
        Some("It starts with a Windows shortcut. Add its program by hand".into())
    } else {
        None
    };

    let mut settings = Settings::default();
    let runner = match row.runner.as_str() {
        "linux" => Runner::Native,
        _ => windows(system, &wine, &mut settings, &mut left_out),
    };
    read_general(system, &general, &mut settings, &mut left_out);

    let dir = game.text("working_dir").map(PathBuf::from).or_else(|| {
        // Lutris' own installers put the game next to its prefix.
        let folder = Path::new(&row.directory);
        let inside = exe.strip_prefix(folder).ok()?;
        let in_prefix = prefix.as_ref().is_some_and(|p| exe.starts_with(p));
        let has_folder = folder.is_absolute() && !in_prefix && inside.components().count() > 1;
        has_folder.then(|| folder.join(inside.components().next().unwrap()))
    });
    let source = (row.service == "gog" && !row.service_id.is_empty()).then(|| Origin {
        store: Store::Gog,
        id: row.service_id.clone(),
    });
    let image = |folder: &str| {
        let name = format!("{folder}/{}.jpg", row.slug);
        folders.data.join(name)
    };
    Found {
        prefix: prefix.filter(|_| runner != Runner::Native),
        // Only if it is the folder that holds everything.
        dir: dir.filter(|d| d.is_absolute() && exe.starts_with(d)),
        args: split(&game.text("args").unwrap_or_default()),
        runner,
        source,
        // Those with a dot are Lutris' own, such as ".hidden".
        tags: row
            .categories
            .iter()
            .filter(|c| !c.starts_with('.'))
            .cloned()
            .collect(),
        play: row.play,
        cover: image("coverart"),
        banner: image("banners"),
        // Next to the folder with its data, also for the Flatpak.
        icon: folders
            .data
            .with_file_name("icons/hicolor/128x128/apps")
            .join(format!("lutris_{}.png", row.slug)),
        number: row.number,
        name: row.name,
        exe,
        settings,
        problem,
        left_out,
    }
}

/// Settings of the "wine" runner, which also stands for Proton.
fn windows(
    system: &System,
    wine: &Section,
    settings: &mut Settings,
    left_out: &mut Vec<String>,
) -> Runner {
    for (dll, how) in wine.entries("overrides") {
        let dll = dll.strip_suffix(".dll").unwrap_or(&dll);
        settings.dlls.insert(dll.into(), how);
    }
    let version = wine.text("version").unwrap_or_default();
    // Without a version, Lutris uses the newest GE-Proton.
    if !version.is_empty() && !version.to_lowercase().contains("proton") {
        return Runner::Wine;
    }
    for (key, variable) in [
        ("dxvk", "PROTON_USE_WINED3D"),
        ("esync", "PROTON_NO_ESYNC"),
        ("fsync", "PROTON_NO_FSYNC"),
    ] {
        if wine.is_off(key) {
            settings.env.insert(variable.into(), "1".into());
        }
    }
    // The first one is the default anyway.
    match system.builds.iter().position(|b| *b == version) {
        Some(0) => {}
        Some(_) => settings.proton = Some(version),
        // This stands for the newest one.
        None if version.is_empty() || version.starts_with("GE-Proton (") => {}
        None => left_out.push(format!("Proton build {version}, which isn't installed")),
    }
    Runner::Proton
}

fn read_general(
    system: &System,
    general: &Section,
    settings: &mut Settings,
    left_out: &mut Vec<String>,
) {
    settings.gamemode = general.is_on("gamemode");
    settings.mangohud = general.is_on("mangohud");

    let mut wanted = general.text("locale");
    for (name, value) in general.entries("env") {
        match name.as_str() {
            "LC_ALL" | "LANG" => wanted = wanted.or(Some(value)),
            _ if name.contains(|c: char| c == '=' || c.is_whitespace()) => {
                left_out.push(format!("variable “{name}”"));
            }
            _ => drop(settings.env.insert(name, value)),
        }
    }
    if let Some(wanted) = wanted {
        // A game doesn't start with a language that the system doesn't have.
        match system.locales.iter().any(|l| locale::same(l, &wanted)) {
            true => settings.locale = Some(wanted),
            false => left_out.push(format!("language {wanted}, which isn't installed")),
        }
    }
    // These would run outside of the sandbox, so the user has to decide.
    for (key, name) in [
        ("prelaunch_command", "command before the game"),
        ("postexit_command", "command after the game"),
        ("prefix_command", "command prefix"),
    ] {
        if let Some(command) = general.text(key) {
            left_out.push(format!("{name}: {command}"));
        }
    }
    if general.is_on("gamescope") {
        settings.gamescope = Some(gamescope(general));
    }
}

fn gamescope(general: &Section) -> Vec<(&'static str, toml_edit::Value)> {
    let mut out: Vec<(&str, toml_edit::Value)> = Vec::new();
    for (key, name) in [
        ("gamescope_output_res", "output"),
        ("gamescope_game_res", "game"),
    ] {
        let size: Option<Size> = general.text(key).and_then(|t| t.parse().ok());
        out.extend(size.map(|s| (name, s.to_string().into())));
    }
    let window = match general.text("gamescope_window_mode").as_deref() {
        Some("-f") => Some("fullscreen"),
        Some("-b") => Some("borderless"),
        _ => None,
    };
    out.extend(window.map(|w| ("window", w.into())));
    let number = |key: &str| general.text(key)?.parse::<i64>().ok();
    out.extend(number("gamescope_fps_limiter").map(|n| ("fps", n.into())));
    if let Some(n) = number("gamescope_fsr_sharpness").filter(|n| (0..=20).contains(n)) {
        out.extend([("filter", "fsr".into()), ("sharpness", n.into())]);
    }
    if general.is_on("gamescope_hdr") {
        out.push(("hdr", true.into()));
    }
    let mut args = split(&general.text("gamescope_flags").unwrap_or_default());
    if general.is_on("gamescope_force_grab_cursor") {
        args.push("--force-grab-cursor".into());
    }
    if !args.is_empty() {
        out.push(("args", args.into_iter().collect::<Array>().into()));
    }
    out
}

/// Split arguments like a shell does.
fn split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (c, quote) {
            (c, Some(q)) if c == q => quote = None,
            ('\\', None | Some('"')) => {
                current.get_or_insert_default().extend(chars.next());
            }
            ('"' | '\'', None) => {
                quote = Some(c);
                // Even "" is an argument.
                current.get_or_insert_default();
            }
            (c, None) if c.is_whitespace() => out.extend(current.take()),
            (c, _) => current.get_or_insert_default().push(c),
        }
    }
    out.extend(current);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATABASE: &str = "
        CREATE TABLE games (id INTEGER PRIMARY KEY, name TEXT, slug TEXT, runner TEXT,
            configpath TEXT, directory TEXT, service TEXT, service_id TEXT, playtime REAL,
            lastplayed INTEGER, installed INTEGER);
        CREATE TABLE categories (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE games_categories (game_id INTEGER, category_id INTEGER);
        INSERT INTO games VALUES
            (1, 'Foo: Bar', 'foo', 'wine', 'foo-1', '', NULL, NULL, 1.5, 1700000000, 1),
            (2, 'Gone', 'gone', 'wine', 'gone-1', '', NULL, NULL, NULL, NULL, 1),
            (3, 'Native', 'native', 'linux', 'native-1', '', 'gog', '77', 0, 0, 1),
            (4, 'On Steam', 'steam', 'steam', 'steam-1', '', 'steam', '1', 0, 0, 1),
            (5, 'Removed', 'removed', 'wine', '', '', NULL, NULL, 0, 0, 0);
        INSERT INTO categories VALUES (1, 'to_play'), (2, '.hidden');
        INSERT INTO games_categories VALUES (1, 1), (1, 2);";

    const FOO: &str = r#"
game:
  exe: drive_c/Foo/foo.exe
  prefix: PREFIX/
  args: --a "b c" LD=""
system:
  env: {LC_ALL: xx_XX.utf8, FOO: 1, EMPTY: ''}
  gamescope: true
  gamescope_output_res: 3840x2160
  gamescope_game_res: ''
  gamescope_fps_limiter: '144'
  gamescope_flags: --scaler stretch
  gamemode: true
  mangohud: false
  prelaunch_command: rm -rf /
wine:
  dxvk: false
  overrides: {d2d1.dll: 'n,b', '': ''}
  version: Proton-Gone
"#;

    #[test]
    fn imports_games_with_their_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), root.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        assert!(!is_there(&host));
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let prefix = root.join("pfx").display().to_string();
        write("pfx/drive_c/Foo/foo.exe", "");
        write(
            ".config/lutris/games/foo-1.yml",
            &FOO.replace("PREFIX", &prefix),
        );
        write(
            ".local/share/lutris/games/gone-1.yml",
            "game: {exe: /gone.exe}",
        );
        write(
            ".config/lutris/games/native-1.yml",
            "game: {exe: /usr/bin/env}",
        );
        write(
            ".config/lutris/runners/wine.yml",
            "system: {mangohud: true}",
        );
        write(".local/share/lutris/coverart/foo.jpg", "RIFF....WEBP");
        let icon = ".local/share/icons/hicolor/128x128/apps/lutris_foo.png";
        write(icon, "");
        let db = Connection::open(root.join(".local/share/lutris/pga.db")).unwrap();
        db.execute_batch(DATABASE).unwrap();

        let found = games(&host).unwrap();
        let names: Vec<&str> = found.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Foo: Bar", "Gone", "Native"]);
        assert!(import(&host, &found[1]).is_err());
        // The missing build, language, and a command from outside the sandbox.
        assert_eq!(found[0].left_out.len(), 3, "{:?}", found[0].left_out);

        let id = import(&host, &found[0]).unwrap();
        let game = Library::new(&host).get(&id).unwrap();
        assert_eq!((id.as_str(), game.runner), ("foo-bar", Runner::Proton));
        assert_eq!(game.exe, Some(root.join("pfx/drive_c/Foo/foo.exe")));
        assert_eq!(game.prefix, Some(root.join("pfx/")));
        assert_eq!(game.args, ["--a", "b c", "LD="]);
        assert_eq!(game.tags, ["to_play"]);
        let settings = &game.settings;
        assert_eq!(settings.env["FOO"], "1");
        assert_eq!(settings.env["PROTON_USE_WINED3D"], "1");
        assert_eq!(settings.env.len(), 2);
        assert_eq!(settings.dll_overrides["d2d1"], "n,b");
        assert_eq!(settings.gamemode, Some(true));
        assert_eq!(settings.mangohud.enabled, None);
        assert!(settings.hooks.pre.is_empty());
        let gamescope = &settings.gamescope;
        assert_eq!((gamescope.fps, gamescope.game), (Some(144), None));
        assert_eq!(gamescope.output.unwrap().width, 3840);
        assert_eq!(gamescope.args.as_ref().unwrap().len(), 2);
        let play = play::load(&host, &id);
        assert_eq!((play.seconds, play.last_played), (5400, 1_700_000_000));
        assert!(art::is_chosen(&host, &id, art::Kind::Cover));
        assert!(art::icon(&host, &id).is_some());

        // Only shortcuts that no longer work are replaced.
        let entry = |n| format!("[Desktop Entry]\nExec=env A=1 lutris lutris:rungameid/{n}\n");
        let menu = root.join(".local/share/applications");
        write(
            ".local/share/applications/net.lutris.foo-1.desktop",
            &entry(1),
        );
        write(
            ".local/share/applications/net.lutris.foo-12.desktop",
            &entry(12),
        );
        std::fs::create_dir(root.join("Desktop")).unwrap();
        let how = |links| How { split: true, links };
        let parent = |name: &str| {
            std::fs::create_dir(root.join(name)).unwrap();
            root.join(name)
        };
        move_game(&host, &found[0], &id, &parent("one"), how(true)).unwrap();
        assert!(menu.join("net.lutris.foo-1.desktop").exists());
        assert!(!shortcut::exists(&host, &id, Place::Menu));
        move_game(&host, &found[0], &id, &parent("two"), how(false)).unwrap();
        assert!(!menu.join("net.lutris.foo-1.desktop").exists());
        assert!(menu.join("net.lutris.foo-12.desktop").exists());
        let text = std::fs::read_to_string(menu.join("asterism-foo-bar.desktop")).unwrap();
        assert!(text.contains("art/foo-bar/icon.png\n"), "{text}");
        assert!(!shortcut::exists(&host, &id, Place::Desktop));

        let id = import(&host, &found[2]).unwrap();
        let game = Library::new(&host).get(&id).unwrap();
        assert_eq!(game.runner, Runner::Native);
        assert_eq!(game.origin().unwrap().id, "77");
        // Both are known now.
        assert_eq!(games(&host).unwrap().len(), 1);
    }
}
