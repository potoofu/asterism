//! Where downloads are until they are installed, and what is still there.
//!
//! New games are remembered with all that was chosen for them, so that they can
//! go on after Asterism was closed. Of anything else only the files are known.

use crate::config::Runner;
use crate::host::{Host, write_private};
use crate::install::{Install, check_location, name_from_setup};
use crate::launch;
use crate::library::{Library, slug};
use crate::source::{Account, Found, Installer, Origin, Store};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Has a folder for each download, and nothing else. `.asterism` is for all that
/// Asterism itself needs next to the games, where there is space for big files.
const FOLDER: &str = ".asterism/downloads";

/// Everything that was chosen before the download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub game: Found,
    pub installer: Installer,
    /// What the user wants to call the game.
    pub name: String,
    pub runner: Option<Runner>,
    /// Only for the setup program.
    pub network: bool,
    /// Let the user answer the questions of the setup program.
    #[serde(default)]
    pub ask: bool,
    /// The game gets its own folder in here.
    pub location: PathBuf,
    /// Of the download.
    pub folder: PathBuf,
}

/// Files of a download that was not installed, such as of an update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rest {
    pub name: String,
    pub folder: PathBuf,
    /// If it is of a game that isn't in the library, so that it can be installed.
    #[serde(skip)]
    pub game: Option<Origin>,
}

/// Unique for each game of a store.
pub fn key(origin: &Origin) -> String {
    format!("{}-{}", origin.store.key(), slug(&origin.id))
}

fn records(host: &Host) -> PathBuf {
    host.data_dir.join("downloads")
}

impl Order {
    pub fn key(&self) -> String {
        key(&self.game.origin)
    }

    fn path(&self, host: &Host) -> PathBuf {
        records(host).join(self.key() + ".json")
    }

    pub fn save(&self, host: &Host) -> Result<()> {
        write_private(&self.path(host), &serde_json::to_string_pretty(self)?)
            .context("cannot remember the download")
    }

    /// The same installer as the store has it now, which can be a newer version.
    pub fn newest(&self, host: &Host, account: &dyn Account) -> Installer {
        let offers = account.installers(host, &self.game).unwrap_or_default();
        let old = &self.installer;
        offers
            .into_iter()
            .find(|i| i.windows == old.windows && i.language == old.language)
            .unwrap_or_else(|| old.clone())
    }

    /// `installer` is the one that `file` was downloaded with.
    pub fn install(&self, host: &Host, installer: &Installer, file: &Path) -> Result<Install> {
        let location = Some(self.location.clone());
        let install = Install::new(host, file, Some(self.name.clone()), self.runner, location)?;
        let origin = self.game.origin.clone();
        let installed = installer.as_installed(&origin.id);
        Ok(install.from_store(origin, installed))
    }
}

/// The folder for the games and that for the download. `location` is the first
/// one, or `None` for the default.
pub fn places(
    host: &Host,
    location: Option<PathBuf>,
    origin: &Origin,
) -> Result<(PathBuf, PathBuf)> {
    let location = check_location(host, location)?;
    let folder = folder(host, &location, origin)?;
    Ok((location, folder))
}

/// Where downloads are for games in the usual folder.
pub fn usual_folder(host: &Host) -> Result<PathBuf> {
    let library = Library::new(host);
    let parent = match library.global()?.download_folder {
        Some(chosen) => host.expand(&chosen),
        None => library.games_folder()?,
    };
    Ok(parent.join(FOLDER))
}

/// Where to download something to that belongs into `location`. If there already
/// is a part of it, that place comes first.
pub(crate) fn folder(host: &Host, location: &Path, origin: &Origin) -> Result<PathBuf> {
    let name = key(origin);
    let chosen = Library::new(host).global()?.download_folder;
    let parent = chosen.map_or_else(|| location.to_path_buf(), |f| host.expand(&f));
    let wanted = parent.join(FOLDER).join(&name);
    let others = [
        location.join(FOLDER).join(&name),
        // As it was up to version 0.4.5.
        location.join(name + "-download"),
    ];
    let mut there = [&wanted].into_iter().chain(&others).filter(|f| f.is_dir());
    Ok(there.next().unwrap_or(&wanted).clone())
}

/// The same for an update or an add-on.
pub(crate) fn folder_for_update(host: &Host, location: &Path, origin: &Origin) -> Result<PathBuf> {
    // The setting may have been another one then.
    let text = std::fs::read_to_string(rest_path(host, origin)).unwrap_or_default();
    match serde_json::from_str::<Rest>(&text) {
        Ok(rest) if is_ours(&rest.folder) && rest.folder.is_dir() => Ok(rest.folder),
        _ => folder(host, location, origin),
    }
}

fn rest_path(host: &Host, origin: &Origin) -> PathBuf {
    records(host).join(format!("update-{}.json", key(origin)))
}

/// Remember what an update is until its folder is deleted.
pub(crate) fn save_update(host: &Host, origin: &Origin, rest: &Rest) -> Result<()> {
    write_private(&rest_path(host, origin), &serde_json::to_string(rest)?)
}

/// Whether this can only be a download, because it may get deleted.
fn is_ours(folder: &Path) -> bool {
    let name = |path: &Path| Some(path.file_name()?.to_str()?.to_string());
    let (Some(own), Some(parent)) = (name(folder), folder.parent().and_then(name)) else {
        return false;
    };
    let in_ours = folder.parent().is_some_and(|p| p.ends_with(FOLDER));
    in_ours || is_old(&own) || parent == "extras" && is_part(&own)
}

/// "gog-123-download"
fn is_old(name: &str) -> bool {
    let id = |store: Store| {
        let rest = name.strip_prefix(store.key())?.strip_prefix('-')?;
        rest.strip_suffix("-download")
    };
    let is_id = |id: &str| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric());
    Store::ALL.into_iter().filter_map(id).any(is_id)
}

/// An extra that isn't complete, see `addons`.
fn is_part(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".part")
}

/// Delete a download for good, and forget it.
pub fn delete(host: &Host, folder: &Path) -> Result<()> {
    ensure!(is_ours(folder), "{} is not a download", folder.display());
    match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    if let Some(parent) = folder.parent().filter(|p| p.ends_with(FOLDER)) {
        // Each of these only works if the folder is empty.
        let _ = std::fs::remove_dir(parent);
        let _ = parent.parent().map(std::fs::remove_dir);
    }
    // Both kinds of records have it.
    #[derive(Deserialize)]
    struct Record {
        folder: PathBuf,
    }
    for (path, text) in read_records(host) {
        if serde_json::from_str::<Record>(&text).is_ok_and(|r| r.folder == folder) {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

fn read_records(host: &Host) -> Vec<(PathBuf, String)> {
    let files = std::fs::read_dir(records(host)).into_iter().flatten();
    let paths = files.flatten().map(|file| file.path());
    paths
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .filter_map(|path| Some((path.clone(), std::fs::read_to_string(path).ok()?)))
        .collect()
}

/// All new games that still have files. Others may be on a drive that isn't
/// there now.
pub fn all(host: &Host) -> Vec<Order> {
    let records = read_records(host);
    let mut orders: Vec<Order> = records
        .iter()
        .filter_map(|(_, text)| serde_json::from_str::<Order>(text).ok())
        .filter(|order| is_ours(&order.folder) && order.folder.is_dir())
        .collect();
    orders.sort_by_key(|order| order.name.to_lowercase());
    orders
}

/// All other downloads with files, also those that Asterism knows nothing about
/// anymore.
pub fn rest(host: &Host) -> Vec<Rest> {
    let library = Library::new(host);
    let games: Vec<_> = library.all().unwrap_or_default().into_values().collect();
    let games: Vec<_> = games.into_iter().flatten().collect();
    let known: Vec<PathBuf> = all(host).into_iter().map(|order| order.folder).collect();
    let mut found: Vec<Rest> = read_records(host)
        .iter()
        // An `Order` has both fields, too.
        .filter(|(_, text)| serde_json::from_str::<Order>(text).is_err())
        .filter_map(|(_, text)| serde_json::from_str(text).ok())
        .filter(|rest: &Rest| is_ours(&rest.folder) && rest.folder.is_dir())
        .collect();

    // Everywhere that games are.
    let mut places: BTreeSet<PathBuf> = [host.data_dir.join("games")].into();
    places.extend(library.games_folder());
    let chosen = library.global().ok().and_then(|g| g.download_folder);
    places.extend(chosen.map(|f| host.expand(&f)));
    let data = games.iter().map(|game| launch::data_dir(host, game));
    places.extend(data.filter_map(|d| d.parent().map(Path::to_path_buf)));
    let mut add = |name: String, folder: PathBuf, game: Option<Origin>| {
        if !known.contains(&folder) && found.iter().all(|r| r.folder != folder) {
            found.push(Rest { name, folder, game });
        }
    };
    for place in places {
        let old = folders(&place).into_iter().filter(|(name, _)| is_old(name));
        for (name, folder) in folders(&place.join(FOLDER)).into_iter().chain(old) {
            let key_of = name.strip_suffix("-download").unwrap_or(&name);
            let is_from = |origin: Origin| key(&origin) == key_of;
            if let Some(game) = games.iter().find(|g| g.origin().is_some_and(is_from)) {
                add(game.name.clone(), folder, None);
                continue;
            }
            let setup = files(&folder).into_iter().next();
            let shown = setup.map_or(name.clone(), |file| name_from_setup(&file));
            add(shown, folder, origin_from(key_of));
        }
    }
    for game in &games {
        let extras = folders(&launch::data_dir(host, game).join("extras"));
        for (name, folder) in extras.into_iter().filter(|(name, _)| is_part(name)) {
            let name = name.trim_start_matches('.').trim_end_matches(".part");
            add(format!("{}: {name}", game.name), folder, None);
        }
    }
    found.sort_by_key(|rest| rest.name.to_lowercase());
    found
}

/// The opposite of `key`, for stores that games can be downloaded from.
fn origin_from(key: &str) -> Option<Origin> {
    let (store, id) = key.split_once('-')?;
    let store = Store::from_key(store)?;
    store.source().account()?;
    Some(Origin {
        store,
        id: id.into(),
    })
}

/// What was downloaded to this folder, also if it isn't complete. The setup
/// program comes first.
fn files(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = entries
        .map(|entry| entry.path())
        .map(|path| match path.extension().is_some_and(|e| e == "part") {
            true => path.with_extension(""),
            false => path,
        })
        .collect();
    let is_program = |f: &PathBuf| f.extension().is_some_and(|e| e == "exe" || e == "sh");
    files.sort_by_key(|file| (!is_program(file), file.clone()));
    files
}

/// Put those first that the files in this folder can be from.
pub fn prefer_downloaded(folder: &Path, installers: &mut [Installer]) {
    if let Some(file) = files(folder).first() {
        let windows = file.extension().is_none_or(|e| e != "sh");
        installers.sort_by_key(|i| i.windows != windows);
    }
}

/// Names and paths. Without links, which could lead anywhere.
fn folders(parent: &Path) -> Vec<(String, PathBuf)> {
    let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Store;

    #[test]
    fn remembers_downloads() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        assert!(all(&host).is_empty());
        let origin = Origin {
            store: Store::Gog,
            id: "12".into(),
        };
        let (location, folder) = places(&host, None, &origin).unwrap();
        assert_eq!(folder, location.join(".asterism/downloads/gog-12"));
        let order = Order {
            location,
            folder,
            game: Found {
                name: "Foo".into(),
                origin,
            },
            installer: Installer {
                windows: true,
                language: "English".into(),
                version: Some("1.0".into()),
                size: 5,
                files: vec!["https://example.com/a".into()],
            },
            name: "My Foo".into(),
            runner: Some(Runner::Proton),
            network: false,
            ask: true,
        };
        order.save(&host).unwrap();
        // Nothing was downloaded, or its drive is gone.
        assert!(all(&host).is_empty());
        std::fs::create_dir_all(&order.folder).unwrap();
        assert_eq!(all(&host), std::slice::from_ref(&order));

        let setup = order.folder.join("setup.exe");
        std::fs::write(&setup, "").unwrap();
        let install = order.install(&host, &order.installer, &setup).unwrap();
        assert_eq!((install.id(), &*install.name), ("my-foo", "My Foo"));

        // Never delete some other folder.
        let mut other = order.clone();
        other.folder = tmp.path().into();
        other.save(&host).unwrap();
        assert!(all(&host).is_empty());
        assert!(delete(&host, tmp.path()).is_err() && tmp.path().is_dir());

        order.save(&host).unwrap();
        assert_eq!((all(&host).len(), rest(&host)), (1, vec![]));
        delete(&host, &order.folder).unwrap();
        assert!(all(&host).is_empty() && read_records(&host).is_empty());
        // Not left behind when it is empty, but the folder for the games is.
        assert!(!order.location.join(".asterism").exists() && order.location.is_dir());
    }

    #[test]
    fn finds_everything_that_is_left() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let path = |p: &str| tmp.path().join(p);
        let text = format!(
            "name='Foo'\nrunner='native'\nexe='/foo'\nfolder='{}'\n[source]\nstore='gog'\nid='1'",
            path("ssd/foo").display()
        );
        std::fs::create_dir_all(host.config_dir.join("games")).unwrap();
        std::fs::write(host.config_dir.join("games/foo.toml"), text).unwrap();
        for folder in [
            "ssd/foo/extras/.Music.part",
            "ssd/foo/extras/Manual",
            "ssd/gog-1-download",
            "ssd/gog-my-download",
            "ssd/my-download",
            "ssd/.asterism/other/gog-5",
            "ssd/.asterism/downloads/gog-2",
            "elsewhere/.asterism/downloads/gog-3",
        ] {
            std::fs::create_dir_all(path(folder)).unwrap();
        }
        std::os::unix::fs::symlink(path("elsewhere"), path("ssd/.asterism/downloads/x")).unwrap();
        let origin = |id: &str| Origin {
            store: Store::Gog,
            id: id.into(),
        };
        // An update from when another folder was chosen.
        let update = Rest {
            name: "Foo: More".into(),
            folder: path("elsewhere/.asterism/downloads/gog-3"),
            game: None,
        };
        save_update(&host, &origin("3"), &update).unwrap();
        let names = || -> Vec<String> { rest(&host).into_iter().map(|r| r.name).collect() };
        assert_eq!(
            names(),
            ["Foo", "Foo: More", "Foo: Music", "gog-2", "gog-my-download"]
        );
        // The setup file says more, and is there from the start.
        let folder = path("ssd/.asterism/downloads/gog-2");
        for file in [
            "setup_big_game_2_1.0_(5)-1.bin",
            "setup_big_game_2_1.0_(5).exe.part",
        ] {
            std::fs::write(folder.join(file), "").unwrap();
        }
        let all = rest(&host);
        let big = all.iter().find(|r| r.folder == folder).unwrap();
        assert_eq!(big.name, "Big Game 2");
        assert_eq!(big.game, Some(origin("2")));
        // The others are for a game in the library.
        let others = all.iter().filter(|r| r.name.starts_with("Foo"));
        assert!(others.map(|r| &r.game).all(Option::is_none));
        let installer = |windows| Installer {
            windows,
            language: "English".into(),
            version: None,
            size: 0,
            files: Vec::new(),
        };
        let mut installers = [installer(false), installer(true)];
        prefer_downloaded(&folder, &mut installers);
        assert!(installers[0].windows);

        // They are used again.
        let ssd = path("ssd");
        let place = |id: &str| folder_for_update(&host, &ssd, &origin(id)).unwrap();
        assert_eq!(place("1"), ssd.join("gog-1-download"));
        assert_eq!(place("3"), update.folder);
        assert_eq!(place("4"), ssd.join(".asterism/downloads/gog-4"));
        std::fs::create_dir(path("fast")).unwrap();
        let library = Library::new(&host);
        library.set_download_folder(&path("fast")).unwrap();
        assert_eq!(place("4"), path("fast/.asterism/downloads/gog-4"));
        let usual = || usual_folder(&host).unwrap();
        assert_eq!(usual(), path("fast/.asterism/downloads"));
        assert_eq!(place("2"), ssd.join(".asterism/downloads/gog-2"));

        for rest in rest(&host) {
            delete(&host, &rest.folder).unwrap();
        }
        assert!(rest(&host).is_empty() && read_records(&host).is_empty());
        assert!(path("ssd/foo/extras/Manual").is_dir() && path("ssd/my-download").is_dir());
        // Anything else in our folder stays, too.
        assert!(path("ssd/.asterism/other/gog-5").is_dir());
        library.clear_download_folder().unwrap();
        let games = library.games_folder().unwrap();
        assert_eq!(usual(), games.join(".asterism/downloads"));
        assert_eq!(place("4"), ssd.join(".asterism/downloads/gog-4"));
    }
}
