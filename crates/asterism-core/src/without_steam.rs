//! Starting a game from Steam without the Steam client, and so in the sandbox.
//!
//! Such a game is like any other: it has a program and a runner. What tells it
//! apart is its app ID. Steam still installs and updates its files, so nothing
//! here changes or moves them.

use crate::config::{Game, Runner};
use crate::host::Host;
use crate::install::{letters, windows_programs};
use crate::launch;
use crate::library::{Library, Scope, guess_runner, put};
use crate::play;
use crate::sandbox::{self, Profile};
use crate::source::Store;
use crate::{steam, tricks};
use anyhow::{Context, Result, bail};
use std::cmp::Reverse;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The app ID of a game that Steam installed, whoever starts it.
fn appid(game: &Game) -> Option<u32> {
    let origin = game.origin().filter(|o| o.store == Store::Steam)?;
    origin.id.parse().ok()
}

/// Whether a game could be started by Steam or without it.
pub fn applies(game: &Game) -> bool {
    appid(game).is_some()
}

pub fn is_on(game: &Game) -> bool {
    applies(game) && game.runner != Runner::Steam
}

/// Whether Steam manages the files in this folder.
pub fn is_steams(host: &Host, folder: &Path) -> bool {
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.into());
    let libraries = steam::libraries(host).into_iter();
    libraries
        .map(|library| library.join("steamapps"))
        .any(|apps| folder.starts_with(apps))
}

/// Programs that may start the game, the most likely one first.
pub fn programs(host: &Host, game: &Game) -> Result<Vec<PathBuf>> {
    let folder = steam::game_folder(host, appid(game).context("this game is not from Steam")?)?;
    let wanted = letters(&game.name);
    let matches = |path: &Path| {
        let stem = letters(&path.file_stem().unwrap_or_default().to_string_lossy());
        !stem.is_empty() && (wanted.contains(&stem) || stem.contains(&wanted))
    };
    let mut native = Vec::new();
    native_programs(&folder, 0, &mut native);
    // Games often have a script at the top that prepares something first.
    native.sort_by_key(|(path, depth, size)| (*depth, !matches(path), Reverse(*size)));
    let native = native.into_iter().map(|(path, ..)| path);
    let mut windows = windows_programs(&folder);
    // What Unreal calls the game itself.
    let shipping = |path: &Path| {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        stem.to_lowercase().ends_with("-shipping")
    };
    windows.sort_by_key(|(path, size)| {
        let likely = matches(path) || shipping(path);
        (!likely, Reverse(*size), path.clone())
    });
    let windows = windows.into_iter().map(|(path, _)| path);

    let mut steam_game = game.clone();
    steam_game.runner = Runner::Steam;
    // Then Steam has started the Windows version.
    Ok(match tricks::applies(host, &steam_game) {
        true => windows.chain(native).collect(),
        false => native.chain(windows).collect(),
    })
}

/// Steam marks nearly every file as executable, so look into them.
fn native_programs(folder: &Path, depth: usize, found: &mut Vec<(PathBuf, usize, u64)>) {
    /// Deeper ones are parts of an engine or of tools.
    const DEEPEST: usize = 4;
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy().to_lowercase();
        // Symlinks are neither, so this never leaves the folder.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth < DEEPEST {
            native_programs(&path, depth + 1, found);
        } else if kind.is_file()
            && may_be_program(&name)
            && !["crash", "setup", "install"]
                .iter()
                .any(|s| name.contains(s))
            && let Ok(meta) = entry.metadata()
            && meta.permissions().mode() & 0o111 != 0
            && is_native(&path)
        {
            found.push((path, depth, meta.len()));
        }
    }
}

/// By its name, because looking into every file of a large game takes long.
fn may_be_program(name: &str) -> bool {
    const ENDINGS: &[&str] = &["bin", "run", "sh", "x64", "x86", "x86_64"];
    match name.rsplit_once('.') {
        Some((_, ending)) => ENDINGS.contains(&ending),
        None => true,
    }
}

fn is_native(path: &Path) -> bool {
    let mut start = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(4).read_to_end(&mut start));
    read.is_ok() && (start == b"\x7fELF" || start.starts_with(b"#!"))
}

/// Start the game with this program from now on, in the sandbox.
pub fn turn_on(host: &Host, id: &str, program: &Path) -> Result<()> {
    let library = Library::new(host);
    let game = library.get(id)?;
    let appid = appid(&game).context("this game is not from Steam")?;
    let _lock = launch::lock_out(host, id)?;
    let folder = steam::game_folder(host, appid)?;
    let program = program
        .canonicalize()
        .with_context(|| format!("cannot find {}", program.display()))?;
    if !program.is_file() || !program.starts_with(&folder) {
        bail!("{} is not in {}", program.display(), folder.display());
    }
    let runner = guess_runner(&program);
    if launch::is_msi(&program) || runner == Runner::Native && !is_native(&program) {
        bail!("{} is not a program that can be started", program.display());
    }
    sandbox::check_path(host, &folder, true)?;
    let steam_time = library.play_time(&game);
    let own_folder = library.new_folder(&library.global()?, id);

    // The sandbox first: should the rest fail, Steam games refuse to start with
    // one, instead of this one starting without.
    if game.runner == Runner::Steam {
        let scope = Scope::Game(id.into());
        let own = &game.settings.sandbox;
        match own.allow.is_empty() && own.deny.is_empty() {
            true => library.inherit_sandbox(&scope)?,
            // Chosen the last time it ran without Steam.
            false => library.set_profile(&scope, Profile::Custom)?,
        }
    }
    library.edit(id, |doc| {
        let table = doc.as_table_mut();
        let text = |p: &Path| p.to_str().map(String::from).context("not valid UTF-8");
        put(table, "runner", runner.to_string());
        put(table, "appid", i64::from(appid));
        put(table, "exe", text(&program)?);
        put(table, "dir", text(&folder)?);
        if let Some(folder) = own_folder.filter(|_| game.folder.is_none()) {
            put(table, "folder", text(&folder)?);
        }
        Ok(())
    })?;
    if game.runner == Runner::Steam {
        play::import(host, id, &steam_time)?;
    }
    Ok(())
}

/// Let Steam start the game again. Its prefix and private home stay, in case
/// this is turned on again.
pub fn turn_off(host: &Host, id: &str) -> Result<()> {
    let library = Library::new(host);
    let game = library.get(id)?;
    if !is_on(&game) {
        bail!("Steam already starts this game, or it is not from Steam");
    }
    let _lock = launch::lock_out(host, id)?;
    // The runner first, for the same reason as above.
    library.edit(id, |doc| {
        let table = doc.as_table_mut();
        put(table, "runner", Runner::Steam.to_string());
        if let Some(origin) = game.origin() {
            put(table, "appid", origin.id.parse::<i64>()?);
        }
        table.remove("exe");
        table.remove("dir");
        Ok(())
    })?;
    library.set_profile(&Scope::Game(id.into()), Profile::Off)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Global;
    use crate::gather;
    use crate::library::Part;
    use crate::sandbox::{Mode, Permission, SandboxLayer};
    use std::fs;

    fn fixture() -> (tempfile::TempDir, Host, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        for tool in ["bwrap", "steam"] {
            fs::write(bin.join(tool), "").unwrap();
        }
        let env = [
            ("HOME", root.join("home")),
            ("XDG_RUNTIME_DIR", root.join("run")),
            ("PATH", bin),
        ];
        fs::create_dir(root.join("home")).unwrap();
        let env = env.map(|(k, v)| (k.to_string(), v.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let apps = host.xdg_data.join("Steam/steamapps");
        let folder = apps.join("common/The Game");
        fs::create_dir_all(folder.join("bin64")).unwrap();
        let manifest = r#""AppState" { "appid" "42" "name" "Game" "installdir" "The Game" }"#;
        fs::write(apps.join("appmanifest_42.acf"), manifest).unwrap();
        for (name, text) in [
            ("run.sh", "#!/bin/sh"),
            ("icon.bmp", "BM.."),
            ("bin64/engine", "\x7fELF.."),
            ("bin64/libx.so.1", "\x7fELF"),
            ("Game.exe", "MZ"),
            ("UnityCrashHandler64.exe", "MZ..."),
            ("bin64/Helper.exe", "MZ......"),
            ("bin64/X-Win64-Shipping.exe", "MZ."),
        ] {
            fs::write(folder.join(name), text).unwrap();
            let all = fs::Permissions::from_mode(0o755);
            fs::set_permissions(folder.join(name), all).unwrap();
        }
        let library = Library::new(&host);
        for (id, found) in library.new_games(Store::Steam).unwrap() {
            library.import(&id, &found).unwrap();
        }
        (tmp, host, folder)
    }

    #[test]
    fn finds_programs_of_the_version_that_steam_uses() {
        let (_tmp, host, folder) = fixture();
        let game = Library::new(&host).get("game").unwrap();
        let native = ["run.sh", "bin64/engine"];
        let windows = ["bin64/X-Win64-Shipping.exe", "Game.exe", "bin64/Helper.exe"];
        let names = || -> Vec<String> {
            let found = programs(&host, &game).unwrap().into_iter();
            let short = |p: PathBuf| p.strip_prefix(&folder).unwrap().display().to_string();
            found.map(short).collect()
        };
        assert_eq!(names(), [&native[..], &windows].concat());
        let prefix = folder.join("../../compatdata/42/pfx");
        fs::create_dir_all(&prefix).unwrap();
        fs::write(prefix.join("system.reg"), "").unwrap();
        assert_eq!(names(), [&windows[..], &native].concat());
    }

    #[test]
    fn has_a_sandbox_exactly_while_it_is_on() {
        let (_tmp, host, folder) = fixture();
        let library = Library::new(&host);
        let get = || library.get("game").unwrap();
        let plan = || {
            let one_off = SandboxLayer::default();
            launch::plan(&host, &Global::default(), &get(), &one_off).unwrap()
        };
        assert!(applies(&get()) && !is_on(&get()));
        assert!(turn_off(&host, "game").is_err());
        assert!(turn_on(&host, "game", Path::new("/usr/bin/env")).is_err());
        assert!(turn_on(&host, "game", &folder.join("icon.bmp")).is_err());
        assert!(!is_on(&get()));

        turn_on(&host, "game", &folder.join("bin64/engine")).unwrap();
        let game = get();
        assert_eq!((game.runner, game.dir), (Runner::Native, Some(folder)));
        assert!(is_on(&get()));
        assert_eq!(plan().policy.mode, Mode::Strict);
        assert_eq!(plan().env["SteamAppId"], "42");
        // It is still known to be from Steam, which owns its files.
        assert!(library.new_games(Store::Steam).unwrap().is_empty());
        assert!(gather::gather(&host, "game", &host.home).is_err());
        let left = library.leftovers("game").unwrap();
        assert!(left.iter().all(|l| l.part == Part::Home && !l.holds_game));

        // One's own permissions survive a while with Steam.
        let scope = Scope::Game("game".into());
        library
            .set_permission(&scope, Permission::Audio, false)
            .unwrap();
        turn_off(&host, "game").unwrap();
        assert_eq!((get().runner, get().exe), (Runner::Steam, None));
        assert_eq!(plan().policy.mode, Mode::Off);
        turn_on(&host, "game", &get_program(&host)).unwrap();
        let policy = plan().policy;
        assert!(policy.mode == Mode::Strict && !policy.allows(Permission::Audio));
        assert!(policy.allows(Permission::Gpu) && !policy.allows(Permission::Network));
    }

    fn get_program(host: &Host) -> PathBuf {
        let game = Library::new(host).get("game").unwrap();
        programs(host, &game).unwrap().remove(0)
    }
}
