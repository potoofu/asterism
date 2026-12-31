//! The save folders of native games from Steam. Those games keep their saves
//! right in the home folder, which the sandbox replaces with a private one.
//! Sharing a folder with the game keeps one set of saves, which Steam Cloud
//! sees as well.

use crate::config::{Game, Runner, resolve};
use crate::host::Host;
use crate::launch;
use crate::library::{Library, SandboxEdit, Scope};
use crate::moves::move_without_record;
use crate::sandbox::{self, Policy, SandboxLayer};
use crate::source::Store;
use crate::{steam, steam_cloud, tricks};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Folders in the home folder that many programs share.
const COMMON: &[&str] = &[
    ".config/unity3d",
    ".local/share/godot/app_userdata",
    ".local/state",
];

/// Folders that no game should be given, and nothing in them either.
const SECRET: &[&str] = &[
    ".aws",
    ".cache",
    ".config/autostart",
    ".config/systemd",
    ".gnupg",
    ".kube",
    ".local/bin",
    ".local/share/Steam",
    ".local/share/applications",
    ".local/share/keyrings",
    ".mozilla",
    ".password-store",
    ".pki",
    ".ssh",
    ".steam",
];

/// What drivers and libraries leave in any home folder, not only in a game's.
const NOT_SAVES: &[&str] = &[
    ".nv",
    "asterism",
    "dconf",
    "fontconfig",
    "gamescope",
    "gtk-3.0",
    "gtk-4.0",
    "ibus",
    "icons",
    "lsfg-vk",
    "mangohud",
    "mesa_shader_cache",
    "nvidia",
    "pulse",
    "themes",
    "umu",
    "vkbasalt",
    "vulkan",
];

/// What desktops and Wine's menus leave in a home folder.
const FOR_DESKTOPS: &[&str] = &["applications", "desktop-directories", "menus"];

/// Whether this folder in a private home surely has no saves.
pub(crate) fn is_cache(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let folder = path.parent().unwrap_or(Path::new(""));
    let known = NOT_SAVES.iter().chain(FOR_DESKTOPS);
    match folder.to_str() {
        Some("") => [".cache", ".nv", ".steam"].contains(&name),
        Some(".config" | ".local/share") => {
            let name = name.to_lowercase();
            known.into_iter().any(|k| *k == name)
        }
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    /// The game uses it, also in the sandbox.
    pub shared: bool,
    /// There are files in it.
    pub used: bool,
    /// The sandboxed game has saved something in its own copy of it.
    pub private: bool,
}

impl Folder {
    /// Whether `share` can work. With two sets of saves, only the user can tell
    /// which one to keep.
    pub fn can_share(&self) -> bool {
        !self.shared && !(self.used && self.private)
    }
}

/// Whether a game may have saves that the sandbox hides. Those of Windows games
/// are in their prefix.
pub fn applies(host: &Host, game: &Game) -> bool {
    let from_steam = game.origin().is_some_and(|o| o.store == Store::Steam);
    match game.runner {
        Runner::Native => from_steam,
        Runner::Steam => !tricks::applies(host, game),
        _ => false,
    }
}

/// Folders that probably have a game's saves: those that Steam Cloud covers,
/// those with the game's name, and what the game has saved in its private home.
pub fn folders(host: &Host, game: &Game) -> Result<Vec<Folder>> {
    let private_home = launch::data_dir(host, game).join("home");
    let layers = resolve(
        &Library::new(host).global()?,
        game,
        &SandboxLayer::default(),
    )
    .sandbox;
    let policy = Policy::resolve(&layers)?;
    let appid = game.origin().and_then(|origin| origin.id.parse().ok());

    let mut paths = appid.map_or(Vec::new(), |id| steam_cloud::folders(host, id));
    let game_folder = appid.and_then(|id| steam::game_folder(host, id).ok());
    paths.extend(named_after(host, game, game_folder.as_deref()));
    // Those that the user has added by hand may be for anything, such as mods,
    // so they are only of interest if the game has them in here, too.
    let kept = candidates(&private_home).into_iter().filter_map(|path| {
        let path = path.strip_prefix(&private_home).ok()?;
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        (!NOT_SAVES.contains(&name.as_str())).then(|| host.home.join(path))
    });
    paths.extend(kept.filter(|path| has_files(&inside(host, &private_home, path))));

    let mut out: Vec<Folder> = Vec::new();
    for path in paths {
        if !is_allowed(host, &path) || out.iter().any(|f| path.starts_with(&f.path)) {
            continue;
        }
        let shared = policy
            .write
            .iter()
            .any(|w| path.starts_with(host.expand(w)));
        out.push(Folder {
            shared,
            used: has_files(&path),
            private: !shared && has_files(&inside(host, &private_home, &path)),
            path,
        });
    }
    Ok(out)
}

/// Let a game use one of its folders in the sandbox, too. What it has saved in
/// its private home moves there, but never over other files.
pub fn share(host: &Host, id: &str, path: &Path) -> Result<()> {
    // It must not save anything while its files move.
    let _lock = launch::lock_out(host, id)?;
    let library = Library::new(host);
    let game = library.get(id)?;
    let path = host.expand(path);
    if !is_allowed(host, &path) {
        bail!("{} is not a folder for a game's saves", path.display());
    }
    let private_home = launch::data_dir(host, &game).join("home");
    let private = inside(host, &private_home, &path);
    if has_files(&private) {
        if has_files(&path) {
            bail!(
                "There are two sets of saves, and Asterism doesn't know which one you want. \
                 Without the sandbox: {}. With it: {}. Move the one that you don't need \
                 somewhere else, then try again",
                path.display(),
                private.display()
            );
        }
        if path.is_dir() {
            fs::remove_dir(&path)
                .with_context(|| format!("{} has empty folders in it", path.display()))?;
        }
        fs::create_dir_all(path.parent().context("no parent folder")?)?;
        move_without_record(&private, &path)?;
    } else {
        // For games that haven't run yet.
        fs::create_dir_all(&path).with_context(|| format!("cannot create {}", path.display()))?;
    }
    let edit = SandboxEdit {
        write: vec![path],
        ..Default::default()
    };
    library.edit_sandbox(&Scope::Game(id.into()), &edit)
}

/// The game's own copy of a folder, or a path that doesn't exist if there can
/// be none. The game controls what is in there, so links don't count.
fn inside(host: &Host, private_home: &Path, path: &Path) -> PathBuf {
    let mut out = private_home.to_path_buf();
    for part in path.strip_prefix(&host.home).into_iter().flatten() {
        out.push(part);
        if out.is_symlink() {
            return PathBuf::new();
        }
    }
    out
}

fn is_allowed(host: &Host, path: &Path) -> bool {
    if !path.starts_with(&host.home) || !is_for_games(host, path) {
        return false;
    }
    // It may be a link, for example to another drive.
    match path.canonicalize() {
        Ok(real) => is_for_games(host, &real) && sandbox::check_path(host, path, true).is_ok(),
        Err(_) => !path.is_symlink(),
    }
}

fn is_for_games(host: &Host, path: &Path) -> bool {
    let normal = |c| matches!(c, Component::Normal(_));
    let is_own = |own: &PathBuf| own.starts_with(path) || path.starts_with(own);
    if is_own(&host.config_dir) || is_own(&host.data_dir) {
        return false;
    }
    let Ok(short) = path.strip_prefix(&host.home) else {
        // On another drive, where a link led.
        return true;
    };
    let secret = SECRET.iter().any(|s| short.starts_with(s));
    let contains = [COMMON, SECRET]
        .concat()
        .iter()
        .any(|p| Path::new(p).starts_with(short));
    short.components().all(normal) && !secret && !contains
}

/// Folders of a home in which programs keep their files.
fn candidates(home: &Path) -> Vec<PathBuf> {
    let folders = |path: PathBuf| -> Vec<PathBuf> {
        let entries = fs::read_dir(path).into_iter().flatten().flatten();
        let is_folder = |e: &fs::DirEntry| e.file_type().is_ok_and(|t| t.is_dir());
        entries.filter(is_folder).map(|e| e.path()).collect()
    };
    let mut out = folders(home.to_path_buf());
    for place in [".local/share", ".config", ".local/share/godot/app_userdata"] {
        out.extend(folders(home.join(place)));
    }
    // Here, the game's folder is in one of its developer.
    let developers = folders(home.join(".config/unity3d"));
    out.extend(developers.into_iter().flat_map(folders));
    let known = [COMMON, SECRET].concat();
    out.retain(|path| {
        let short = path.strip_prefix(home).unwrap_or(path);
        !known.iter().any(|k| Path::new(k).starts_with(short))
    });
    out.sort();
    out
}

/// Existing folders in the usual places whose name is that of the game.
fn named_after(host: &Host, game: &Game, game_folder: Option<&Path>) -> Vec<PathBuf> {
    let plain = |name: &str| -> String {
        let letters = name.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let folder_name = game_folder.and_then(|f| f.file_name()?.to_str());
    let names: Vec<String> = [Some(game.name.as_str()), folder_name]
        .into_iter()
        .flatten()
        .map(plain)
        // Too short to mean much.
        .filter(|name| name.chars().count() > 2)
        .collect();
    let mut out = candidates(&host.home);
    out.retain(|path| {
        let name = path.file_name().and_then(|n| n.to_str());
        name.is_some_and(|name| names.contains(&plain(name)))
    });
    out.extend(game_folder.and_then(|folder| unity_folder(host, folder)));
    out
}

/// Games made with Unity say themselves what their folder is called.
fn unity_folder(host: &Host, game_folder: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(game_folder).ok()?.flatten();
    let text = entries
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with("_Data"))
        .find_map(|p| fs::read_to_string(p.join("app.info")).ok())?;
    let mut lines = text.lines().map(str::trim);
    let (developer, name) = (lines.next()?, lines.next()?);
    let usable = |name: &str| !name.is_empty() && !name.contains('/') && name != "..";
    let config = host.config_dir.parent()?;
    let both = usable(developer) && usable(name);
    both.then(|| config.join("unity3d").join(developer).join(name))
}

/// Links are not followed.
fn has_files(folder: &Path) -> bool {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.into_iter().any(|entry| match entry.file_type() {
        Ok(kind) if kind.is_dir() => has_files(&entry.path()),
        Ok(_) => true,
        Err(_) => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moves::testing::{ACROSS_DRIVES, stop_after};
    use crate::steam_cloud::tests::file;

    struct Fixture {
        _tmp: tempfile::TempDir,
        host: Host,
    }

    /// A game in Steam that saves in `~/.local/share/Baba`.
    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let env = [
            ("HOME", home.to_str().unwrap()),
            ("XDG_RUNTIME_DIR", "/run/x"),
        ];
        let env = env.map(|(k, v)| (k.to_string(), v.to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let info = host.xdg_data.join("Steam/appcache/appinfo");
        fs::create_dir_all(&info).unwrap();
        let rule = serde_json::json!({"savefiles": {
            "0": {"root": "LinuxXdgDataHome", "path": "Baba"},
            "1": {"root": "LinuxHome", "path": ".ssh"},
            "2": {"root": "LinuxHome", "path": "."}
        }});
        fs::write(info.join("appinfo_07.vdf"), file(7, rule)).unwrap();
        let games = host.config_dir.join("games");
        fs::create_dir_all(&games).unwrap();
        fs::write(games.join("g.toml"), "name='G G'\nrunner='steam'\nappid=7").unwrap();
        Fixture { _tmp: tmp, host }
    }

    impl Fixture {
        fn write(&self, path: &str) -> PathBuf {
            let path = self.host.home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, path.to_str().unwrap()).unwrap();
            path
        }
        fn folders(&self) -> Vec<(String, bool, bool, bool)> {
            let game = Library::new(&self.host).get("g").unwrap();
            assert!(applies(&self.host, &game));
            let found = folders(&self.host, &game).unwrap().into_iter();
            let short = |p: &Path| {
                p.strip_prefix(&self.host.home)
                    .unwrap()
                    .display()
                    .to_string()
            };
            found
                .map(|f| (short(&f.path), f.shared, f.used, f.private))
                .collect()
        }
    }

    const BABA: &str = ".local/share/Baba";
    const PRIVATE: &str = ".local/share/asterism/games/g/home";

    #[test]
    fn shares_what_steam_cloud_covers() {
        let f = fixture();
        assert_eq!(f.folders(), [(BABA.into(), false, false, false)]);
        let save = f.write(&format!("{BABA}/save"));
        assert_eq!(f.folders(), [(BABA.into(), false, true, false)]);
        share(&f.host, "g", &f.host.home.join(BABA)).unwrap();
        assert_eq!(f.folders(), [(BABA.into(), true, true, false)]);
        assert!(save.exists());
    }

    #[test]
    fn saves_are_found_again_after_an_interruption() {
        ACROSS_DRIVES.set(true);
        for steps in 0.. {
            let f = fixture();
            let private = f.write(&format!("{PRIVATE}/{BABA}/save"));
            let path = f.host.home.join(BABA);
            // These only look as if they were left behind.
            let foreign = [
                f.write(".local/share/.asterism-copy-Baba/keep"),
                f.write(&format!(
                    "{PRIVATE}/.local/share/.asterism-original-Baba/keep"
                )),
            ];
            let stopped = stop_after(steps, || share(&f.host, "g", &path)).is_none();
            match share(&f.host, "g", &path) {
                Ok(()) => assert!(path.join("save").is_file(), "{steps}"),
                // Both are complete, and the user is asked which one to keep.
                Err(e) => {
                    assert!(e.to_string().contains("two sets"), "{steps} {e:#}");
                    assert!(path.join("save").is_file() && private.is_file());
                }
            }
            assert!(foreign.iter().all(|file| file.is_file()));
            if !stopped {
                assert!(steps > 3);
                break;
            }
        }
        ACROSS_DRIVES.set(false);
    }

    #[test]
    fn moves_private_saves_but_never_over_others() {
        let f = fixture();
        f.write(&format!("{PRIVATE}/{BABA}/save"));
        f.write(&format!("{PRIVATE}/.config/pulse/cookie"));
        f.write(&format!("{PRIVATE}/.config/unity3d/Dev/Game/prefs"));
        let unity = ".config/unity3d/Dev/Game".to_string();
        let expected = [
            (BABA.into(), false, false, true),
            (unity.clone(), false, false, true),
        ];
        assert_eq!(f.folders(), expected);
        share(&f.host, "g", &f.host.home.join(BABA)).unwrap();
        assert!(f.host.home.join(BABA).join("save").exists());
        assert!(!f.host.home.join(PRIVATE).join(BABA).exists());

        let theirs = f.write(&format!("{unity}/prefs"));
        let error = share(&f.host, "g", &f.host.home.join(&unity)).unwrap_err();
        assert!(error.to_string().contains("two sets"), "{error}");
        let text = fs::read_to_string(&theirs).unwrap();
        assert_eq!(text, theirs.to_str().unwrap());
        assert!(!f.folders()[1].1);
    }

    #[test]
    fn offers_only_what_can_be_shared() {
        let f = fixture();
        f.write(&format!("{BABA}/save"));
        share(&f.host, "g", &f.host.home.join(BABA)).unwrap();
        // Vulkan layers and drivers leave these in both homes.
        for path in [".config/lsfg-vk/conf.toml", ".nv/GLCache/x"] {
            f.write(path);
            f.write(&format!("{PRIVATE}/{path}"));
        }
        assert_eq!(f.folders(), [(BABA.into(), true, true, false)]);

        // Something unknown in both is listed, but sharing it can't work.
        f.write(".config/other/x");
        f.write(&format!("{PRIVATE}/.config/other/x"));
        let game = Library::new(&f.host).get("g").unwrap();
        let can_share = |f: &Fixture| -> Vec<bool> {
            let found = folders(&f.host, &game).unwrap();
            found.iter().map(Folder::can_share).collect()
        };
        assert_eq!(can_share(&f), [false, false]);
        fs::remove_dir_all(f.host.home.join(".config/other")).unwrap();
        assert_eq!(can_share(&f), [false, true]);
    }

    #[test]
    fn finds_folders_with_the_games_name() {
        let f = fixture();
        f.write(".config/g_g/x");
        f.write(".config/unity3d/Dev/GG/x");
        f.write(".config/other/x");
        let names: Vec<String> = f.folders().into_iter().map(|f| f.0).collect();
        // Two letters are too few to tell.
        assert_eq!(names, [BABA]);
        let file = f.host.config_dir.join("games/g.toml");
        fs::write(file, "name='G. Game'\nrunner='steam'\nappid=7").unwrap();
        f.write(".config/g_game/x");
        f.write(".config/unity3d/Dev/GGame/x");
        let names: Vec<String> = f.folders().into_iter().map(|f| f.0).collect();
        assert_eq!(names, [BABA, ".config/g_game", ".config/unity3d/Dev/GGame"]);
    }

    #[test]
    fn refuses_folders_that_are_not_for_games() {
        let f = fixture();
        let home = &f.host.home;
        for path in [
            "",
            ".config",
            ".local/share",
            ".ssh",
            ".ssh/x",
            ".local/share/Steam/x",
            ".config/asterism",
            ".config/autostart",
            ".config/a/../../.ssh",
        ] {
            let path = home.join(path);
            assert!(share(&f.host, "g", &path).is_err(), "{}", path.display());
        }
        // Neither through a link that the game has made.
        f.write(".ssh/key");
        std::os::unix::fs::symlink(home.join(".ssh"), home.join(".local/share/Baba")).unwrap();
        let private = home.join(PRIVATE).join(".local");
        fs::create_dir_all(&private).unwrap();
        std::os::unix::fs::symlink(home.join(".local/share"), private.join("share")).unwrap();
        assert!(f.folders().is_empty());
        assert!(share(&f.host, "g", &home.join(BABA)).is_err());
    }
}
