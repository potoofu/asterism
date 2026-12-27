//! The on-disk library: one TOML file per game.

use crate::config::{Game, Global, Runner, resolve};
use crate::host::Host;
use crate::sandbox::{Mode, Permission, Policy, SandboxLayer};
use crate::{sandbox, steam};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value, value};

pub struct Library<'a> {
    host: &'a Host,
}

/// A persistent change to a game's `[sandbox]` table.
#[derive(Debug, Default)]
pub struct SandboxEdit {
    pub mode: Option<Mode>,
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
    pub args: Vec<String>,
}

/// What a list of games needs to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub id: String,
    pub name: String,
    /// The runner and effective sandbox mode, or why the game can't be used.
    pub detail: Result<(Runner, Mode), String>,
}

impl<'a> Library<'a> {
    pub fn new(host: &'a Host) -> Self {
        Self { host }
    }

    pub fn global(&self) -> Result<Global> {
        match std::fs::read_to_string(self.host.config_dir.join("config.toml")) {
            Ok(text) => Global::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Global::default()),
            Err(e) => Err(e).context("cannot read config.toml"),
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
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("no game '{id}' ({})", path.display()))?;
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

    /// Every game sorted by name, including broken ones.
    pub fn overview(&self) -> Result<Vec<Overview>> {
        let global = self.global()?;
        let mut out: Vec<Overview> = self
            .all()?
            .into_iter()
            .map(|(id, game)| {
                let name = game
                    .as_ref()
                    .map_or_else(|_| id.clone(), |g| g.name.clone());
                let detail = game
                    .and_then(|g| {
                        let layers = resolve(&global, &g, &SandboxLayer::default()).sandbox;
                        Ok((g.runner, Policy::resolve(&layers)?.mode))
                    })
                    .map_err(|e| format!("{e:#}"));
                Overview { id, name, detail }
            })
            .collect();
        out.sort_by_key(|g| (g.name.to_lowercase(), g.id.clone()));
        Ok(out)
    }

    /// Add a game and return its ID. Problems that would stop it from ever
    /// starting are reported now.
    pub fn add(&self, new: NewGame) -> Result<String> {
        let exe = self.host.expand(&new.exe);
        if !exe.is_absolute() || !exe.is_file() {
            bail!("{} is not a file", exe.display());
        }
        let real = exe.canonicalize()?;
        let games = self.all()?;
        for game in games.values().flatten() {
            let other = game.exe.as_ref().map(|e| self.host.expand(e));
            if other.and_then(|e| e.canonicalize().ok()) == Some(real.clone()) {
                bail!("already in the library as '{}' ({})", game.name, game.id);
            }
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
        let id = new.id.unwrap_or_else(|| {
            let base = Some(slug(name)).filter(|s| !s.is_empty());
            let base = base.unwrap_or_else(|| "game".into());
            let numbered = (2..).map(|n| format!("{base}-{n}"));
            let mut ids = std::iter::once(base.clone()).chain(numbered);
            ids.find(|id| !games.contains_key(id)).expect("endless")
        });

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
        put_list(doc.as_table_mut(), "args", new.args);
        self.create(&id, &doc)?;
        Ok(id)
    }

    /// Write a new game file. Never overwrites an existing one.
    fn create(&self, id: &str, doc: &DocumentMut) -> Result<PathBuf> {
        let path = self.path(id)?;
        let text = doc.to_string();
        Game::parse(id, &text).context("refusing to save an invalid game")?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut file = std::fs::File::create_new(&path)
            .with_context(|| format!("cannot create {} (choose another --id?)", path.display()))?;
        file.write_all(text.as_bytes())?;
        Ok(path)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let path = self.path(id)?;
        std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))
    }

    /// Change a game file in place, keeping comments and formatting. Nothing
    /// is written if the result would be invalid.
    fn edit(&self, id: &str, change: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
        // Resolve symlinks, so that linked dotfiles stay links.
        let path = self
            .path(id)?
            .canonicalize()
            .with_context(|| format!("no game '{id}'"))?;
        let mut doc: DocumentMut = std::fs::read_to_string(&path)?.parse()?;
        change(&mut doc)?;
        let text = doc.to_string();
        Game::parse(id, &text).context("refusing to save an invalid game")?;
        // Write beside it and rename, so a crash cannot truncate the file.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn set_name(&self, id: &str, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            bail!("a game needs a name");
        }
        self.edit(id, |doc| {
            put(doc.as_table_mut(), "name", name.trim());
            Ok(())
        })
    }

    pub fn set_args(&self, id: &str, args: Vec<String>) -> Result<()> {
        self.edit(id, |doc| {
            put_list(doc.as_table_mut(), "args", args);
            Ok(())
        })
    }

    /// `None` goes back to the inherited Proton build.
    pub fn set_proton(&self, id: &str, build: Option<&str>) -> Result<()> {
        self.edit(id, |doc| {
            match build {
                Some(build) => put(doc.as_table_mut(), "proton", build),
                None => drop(doc.remove("proton")),
            }
            Ok(())
        })
    }

    pub fn edit_sandbox(&self, id: &str, edit: &SandboxEdit) -> Result<()> {
        for path in &edit.read {
            sandbox::check_path(self.host, path, false)?;
        }
        for path in &edit.write {
            sandbox::check_path(self.host, path, true)?;
        }
        self.edit(id, |doc| {
            let table = doc
                .entry("sandbox")
                .or_insert_with(|| Item::Table(Table::new()))
                .as_table_like_mut()
                .context("`sandbox` is not a table")?;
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
            if let Some(mode) = edit.mode {
                put(table, "mode", mode.to_string());
            }
            if table.is_empty() {
                doc.remove("sandbox");
            }
            Ok(())
        })
    }

    /// Switch one permission, writing it down only if it differs from what the
    /// game would get anyway from its mode and the global settings.
    pub fn set_permission(&self, id: &str, permission: Permission, allowed: bool) -> Result<()> {
        let mut game = self.get(id)?;
        let own = &mut game.settings.sandbox;
        own.allow.retain(|p| *p != permission);
        own.deny.retain(|p| *p != permission);
        let layers = resolve(&self.global()?, &game, &SandboxLayer::default()).sandbox;
        let inherited = Policy::resolve(&layers)?.allows(permission);
        let mut edit = SandboxEdit::default();
        match (allowed == inherited, allowed) {
            (true, _) => edit.clear.push(permission),
            (false, true) => edit.allow.push(permission),
            (false, false) => edit.deny.push(permission),
        }
        self.edit_sandbox(id, &edit)
    }

    /// Steam games not in the library yet, with the ID each would get.
    pub fn new_steam_games(&self) -> Result<Vec<(String, steam::App)>> {
        let games = self.all()?;
        let known: Vec<u32> = games.values().flatten().filter_map(|g| g.appid).collect();
        let mut taken: Vec<String> = games.into_keys().collect();
        let mut out = Vec::new();
        for app in steam::installed(self.host) {
            if known.contains(&app.appid) {
                continue;
            }
            let mut id = slug(&app.name);
            if id.is_empty() || taken.contains(&id) {
                id = format!("steam-{}", app.appid);
            }
            if taken.contains(&id) {
                continue;
            }
            taken.push(id.clone());
            out.push((id, app));
        }
        Ok(out)
    }

    pub fn import_steam(&self, id: &str, app: &steam::App) -> Result<PathBuf> {
        let mut doc = DocumentMut::new();
        doc["name"] = value(&app.name);
        doc["runner"] = value("steam");
        doc["appid"] = value(i64::from(app.appid));
        let mut sandbox = Table::new();
        sandbox
            .decor_mut()
            .set_prefix("\n# Steam starts its games itself, so Asterism cannot sandbox them.\n");
        sandbox["mode"] = value("off");
        doc["sandbox"] = Item::Table(sandbox);
        self.create(id, &doc)
    }
}

/// Set a value, keeping the comments around an existing one.
fn put(table: &mut dyn TableLike, key: &str, new: impl Into<Value>) {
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

fn put_list(table: &mut dyn TableLike, key: &str, list: Vec<String>) {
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
        assert_eq!(list[0].detail, Ok((Runner::Native, Mode::Strict)));
        assert!(list[1].detail.is_err());
        assert_eq!(list[2].detail, Ok((Runner::Wine, Mode::Relaxed)));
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
        lib.set_permission("g", Permission::Network, false).unwrap();
        assert_eq!(file(&host), original);
        lib.set_permission("g", Permission::Network, true).unwrap();
        lib.set_permission("g", Permission::Audio, false).unwrap();
        assert!(file(&host).contains("allow = [\"network\"]\ndeny = [\"audio\"]"));
        lib.set_permission("g", Permission::Network, false).unwrap();
        lib.set_permission("g", Permission::Audio, true).unwrap();
        assert_eq!(file(&host), original);

        // With a global rule in place, the same wish needs the opposite entry.
        let global = "[defaults.sandbox]\nallow = ['network']";
        std::fs::write(host.config_dir.join("config.toml"), global).unwrap();
        lib.set_permission("g", Permission::Network, false).unwrap();
        assert!(file(&host).contains("deny = [\"network\"]"));
    }

    #[test]
    fn edits_keep_comments_and_reject_bad_values() {
        let (_tmp, host) = host_with(
            "# top\nname = \"G\" # mine\nrunner = \"proton\"\nexe = \"/g\"\n\n[env]\nA = \"1\" # why\n",
        );
        let lib = Library::new(&host);
        lib.set_name("g", " New ").unwrap();
        lib.set_args("g", vec!["-a".into(), "b c".into()]).unwrap();
        lib.set_proton("g", Some("GE")).unwrap();
        let text = file(&host);
        for part in ["# top", "name = \"New\" # mine", "A = \"1\" # why"] {
            assert!(text.contains(part), "{part} missing in:\n{text}");
        }
        let game = lib.get("g").unwrap();
        assert_eq!(game.args, ["-a", "b c"]);
        assert_eq!(game.settings.proton.as_deref(), Some("GE"));
        lib.set_proton("g", None).unwrap();
        lib.set_args("g", vec![]).unwrap();
        assert!(!file(&host).contains("proton =") && !file(&host).contains("args"));

        let before = file(&host);
        assert!(lib.set_name("g", "  ").is_err());
        let write = vec!["~".into()];
        let edit = SandboxEdit {
            write,
            ..Default::default()
        };
        assert!(lib.edit_sandbox("g", &edit).is_err());
        assert_eq!(file(&host), before);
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
        lib.edit_sandbox("g", &read).unwrap();
        let write = SandboxEdit {
            write: vec![mods.clone()],
            forget: vec![mods.clone()],
            ..Default::default()
        };
        lib.edit_sandbox("g", &write).unwrap();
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
    fn slugs() {
        assert_eq!(slug("Granblue Fantasy: Relink"), "granblue-fantasy-relink");
        assert_eq!(slug("Baldur's Gate 3!"), "baldurs-gate-3");
        assert_eq!(slug("咲夜"), "");
    }
}
