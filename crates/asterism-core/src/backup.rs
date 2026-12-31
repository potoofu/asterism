//! Backups of a game's saves: plain folders that also work without Asterism.
//! Files that didn't change since the last backup are hard links to it, so they
//! take no space.
//!
//! Games can write to most of the places that are read and restored here. So
//! links in there are never followed: they could lead to anything.

use crate::config::{Game, Runner};
use crate::gather::disk_usage;
use crate::host::Host;
use crate::library::Library;
use crate::{launch, prefix, sandbox, saves};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// In the folder of a backup, next to the files.
const INFO: &str = "backup.toml";
/// Automatic backups skip a game if more than this is new. It is hardly saves then.
const MOST: u64 = 1_000_000_000;
/// What games call folders with saves, besides everything with "save" in it.
/// Without spaces and the like.
const SAVE_FOLDERS: &[&str] = &["player", "players", "profile", "profiles", "userdata"];
/// How deep to look for those.
const DEPTH: usize = 3;

/// Why a backup was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// The user wanted it. Only the user deletes it, too.
    Manual,
    Played,
    Update,
    Reset,
    OlderProton,
    Restore,
}

impl Reason {
    pub fn text(self) -> &'static str {
        match self {
            Reason::Manual => "made by you",
            Reason::Played => "after playing",
            Reason::Update => "before an update",
            Reason::Reset => "before resetting the prefix",
            Reason::OlderProton => "before using an older Proton",
            Reason::Restore => "before restoring another backup",
        }
    }
}

/// A place where a game keeps saves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The folders of all Windows users.
    Prefix,
    /// The private home, without caches.
    Home,
    /// Relative to the folder of the game.
    Game(PathBuf),
    /// Anywhere else.
    Folder(PathBuf),
}

impl Place {
    /// Its folder in a backup.
    fn inside(&self) -> PathBuf {
        match self {
            Place::Prefix => "prefix".into(),
            Place::Home => "home".into(),
            Place::Game(path) => Path::new("game").join(path),
            Place::Folder(path) => {
                Path::new("folders").join(path.strip_prefix("/").unwrap_or(path))
            }
        }
    }

    fn parse(text: &Path) -> Result<Self> {
        let normal = |c| matches!(c, Component::Normal(_));
        ensure!(text.components().all(normal), "the backup is damaged");
        let mut parts = text.components();
        let first = parts.next().map(|c| c.as_os_str().to_string_lossy());
        let rest = parts.as_path();
        Ok(match (first.as_deref(), rest.as_os_str().is_empty()) {
            (Some("prefix"), true) => Place::Prefix,
            (Some("home"), true) => Place::Home,
            (Some("game"), _) => Place::Game(rest.into()),
            (Some("folders"), false) => Place::Folder(Path::new("/").join(rest)),
            _ => bail!("the backup is damaged"),
        })
    }

    /// Where it really is: a folder that no game can replace with a link, and
    /// the rest of the path, where each part could be one.
    fn path(&self, host: &Host, game: &Game) -> Result<(PathBuf, PathBuf)> {
        Ok(match self {
            Place::Prefix => (launch::prefix_dir(host, game), prefix::users()),
            Place::Home => (launch::data_dir(host, game).join("home"), PathBuf::new()),
            Place::Game(path) => (
                game_folder(host, game).context("the game has no folder")?,
                path.clone(),
            ),
            Place::Folder(path) => (path.clone(), PathBuf::new()),
        })
    }
}

/// What a place holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub place: Place,
    pub path: PathBuf,
    pub files: usize,
    pub size: u64,
    /// The user has added it, as this in the game's settings.
    pub added: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// Also the name of its folder.
    pub name: String,
    pub path: PathBuf,
    /// In seconds since 1970.
    pub time: u64,
    pub reason: Reason,
    pub files: usize,
    pub size: u64,
    places: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum Outcome {
    Created(Backup),
    /// Nothing has changed since this one.
    Unchanged(Backup),
    NoSaves,
}

#[derive(Serialize, Deserialize)]
struct Info {
    time: u64,
    reason: Reason,
    files: usize,
    size: u64,
    places: Vec<PathBuf>,
}

/// The size, and when it was changed.
type Stamp = (u64, SystemTime);
type Files = BTreeMap<PathBuf, Stamp>;

/// Steam has its own way to keep the saves of the games that it starts, which
/// restoring would confuse.
pub fn applies(game: &Game) -> bool {
    game.runner != Runner::Steam
}

fn game_folder(host: &Host, game: &Game) -> Option<PathBuf> {
    let folder = match (&game.dir, &game.exe) {
        (Some(dir), _) => host.expand(dir),
        (None, exe) => host.expand(exe.as_ref()?).parent()?.to_path_buf(),
    };
    // Nothing that is installed for all users has saves in it.
    (!folder.starts_with("/usr")).then_some(folder)
}

/// Add a folder to the backups. One in the game's folder is kept relative to
/// it, so that the game can move.
pub fn add_folder(host: &Host, id: &str, folder: &Path) -> Result<()> {
    let library = Library::new(host);
    let game = library.get(id)?;
    let folder = host.expand(folder);
    ensure!(folder.is_dir(), "{} is not a folder", folder.display());
    let own = game_folder(host, &game);
    let own = own.and_then(|own| folder.strip_prefix(own).ok().map(PathBuf::from));
    let entry = match own {
        Some(own) => {
            ensure!(
                !own.as_os_str().is_empty(),
                "this is the whole game. Choose the folder in it that has the saves"
            );
            own
        }
        None => {
            sandbox::check_path(host, &folder, true)?;
            folder
        }
    };
    let mut folders = game.save_folders;
    if !folders.contains(&entry) {
        folders.push(entry);
        library.set_save_folders(id, &folders)?;
    }
    Ok(())
}

/// `folder` as in `Found::added`.
pub fn remove_folder(host: &Host, id: &str, folder: &Path) -> Result<()> {
    let library = Library::new(host);
    let mut folders = library.get(id)?.save_folders;
    folders.retain(|f| f != folder);
    library.set_save_folders(id, &folders)
}

/// Every place of a game, and what the user called it if they added it.
fn places(host: &Host, game: &Game) -> Result<Vec<(Place, Option<PathBuf>)>> {
    let mut out = Vec::new();
    let added = game.save_folders.iter().map(|folder| {
        let path = host.expand(folder);
        let place = match path.is_absolute() {
            true => Place::Folder(path),
            false => Place::Game(folder.clone()),
        };
        (place, Some(folder.clone()))
    });
    out.extend(added);
    if matches!(game.runner, Runner::Wine | Runner::Proton) {
        out.push((Place::Prefix, None));
    }
    out.push((Place::Home, None));
    if saves::applies(host, game) {
        let shared = saves::folders(host, game)?;
        let shared = shared.into_iter().filter(|f| f.shared);
        out.extend(shared.map(|f| (Place::Folder(f.path), None)));
    }
    // One in another one would be there twice.
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut unique = Vec::new();
    for (place, added) in out {
        let (root, rest) = place.path(host, game)?;
        let path = root.join(rest);
        if !roots.iter().any(|r| path.starts_with(r)) {
            roots.push(path);
            unique.push((place, added));
        }
    }
    Ok(unique)
}

/// Folders in the game's own folder that may have saves, by their names. It is
/// only a guess, so the user decides which ones to add.
pub fn suggestions(host: &Host, id: &str) -> Result<Vec<Found>> {
    let game = Library::new(host).get(id)?;
    let Some(root) = game_folder(host, &game) else {
        return Ok(Vec::new());
    };
    let known = covered(host, &game)?;
    let mut names = Vec::new();
    find_saves(&root, Path::new(""), &mut names);
    names.sort();
    names.retain(|name| !known.iter().any(|k| root.join(name).starts_with(k)));
    let found = names.into_iter().map(|name| {
        let path = root.join(&name);
        look(host, &game, Place::Game(name), path, None)
    });
    found.collect()
}

fn find_saves(root: &Path, folder: &Path, found: &mut Vec<PathBuf>) {
    if folder.components().count() >= DEPTH {
        return;
    }
    let entries = fs::read_dir(root.join(folder)).into_iter().flatten();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = folder.join(entry.file_name());
        match may_have_saves(&entry.file_name().to_string_lossy()) {
            true => found.push(path),
            false => find_saves(root, &path, found),
        }
    }
}

fn may_have_saves(name: &str) -> bool {
    let name = name.to_lowercase();
    let name: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
    let is_save = name.contains("save") && !name.contains("saver");
    is_save || SAVE_FOLDERS.contains(&name.as_str())
}

/// The folders that are backed up now.
fn covered(host: &Host, game: &Game) -> Result<Vec<PathBuf>> {
    let places = places(host, game)?.into_iter();
    let paths = places.map(|(place, _)| Ok(joined(place.path(host, game)?)));
    paths.collect()
}

/// Joining nothing would add a slash.
fn joined((root, rest): (PathBuf, PathBuf)) -> PathBuf {
    root.join(rest).components().collect()
}

/// The files of a place, relative to it. An error means that some can't be read.
fn files_in(host: &Host, game: &Game, place: &Place) -> Result<Files> {
    let (root, rest) = place.path(host, game)?;
    let mut files = Files::new();
    let folder = root.join(&rest);
    if !is_real_folder(&root, &rest)? {
        return Ok(files);
    }
    // The game itself can be in the prefix or the private home.
    let own = game_folder(host, game);
    let skip = |path: &Path| match place {
        Place::Home => {
            saves::is_cache(path) || own.as_ref().is_some_and(|own| folder.join(path) == *own)
        }
        _ => false,
    };
    if *place == Place::Prefix {
        prefix::each_save(&root, &mut |file| {
            let full = folder.join(file);
            if !own.as_ref().is_some_and(|own| full.starts_with(own)) {
                files.insert(file.into(), stamp(&full)?);
            }
            Ok(())
        })?;
    } else {
        walk(&folder, Path::new(""), &skip, &mut files)?;
    }
    Ok(files)
}

/// False if it isn't there. A link in `rest` is an error.
fn is_real_folder(root: &Path, rest: &Path) -> Result<bool> {
    let mut path = root.to_path_buf();
    let mut check = |part: Option<Component>| -> Result<bool> {
        path.extend(part);
        let info = match path.symlink_metadata() {
            Ok(info) => info,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        // The root itself may be one: the user made it.
        let real = info.is_dir() || part.is_none() && path.is_dir();
        ensure!(real, "{} is a link or not a folder", path.display());
        Ok(true)
    };
    if !check(None)? {
        return Ok(false);
    }
    for part in rest.components() {
        if !check(Some(part))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn stamp(file: &Path) -> Result<Stamp> {
    let info = file.symlink_metadata()?;
    Ok((info.len(), info.modified()?))
}

fn walk(root: &Path, folder: &Path, skip: &dyn Fn(&Path) -> bool, files: &mut Files) -> Result<()> {
    let full = root.join(folder);
    let entries = fs::read_dir(&full).with_context(|| format!("cannot read {}", full.display()))?;
    for entry in entries {
        let entry = entry?;
        let path = folder.join(entry.file_name());
        // About the entry itself, not about what a link leads to.
        let kind = entry.file_type()?;
        if skip(&path) {
            continue;
        }
        if kind.is_dir() {
            walk(root, &path, skip, files)?;
        } else if kind.is_file() {
            files.insert(path.clone(), stamp(&root.join(&path))?);
        }
    }
    Ok(())
}

/// What a backup contains, for showing it.
pub fn found(host: &Host, game: &Game) -> Result<Vec<Found>> {
    let places = places(host, game)?.into_iter();
    let found = places.map(|(place, added)| {
        let path = joined(place.path(host, game)?);
        look(host, game, place, path, added)
    });
    found.collect()
}

fn look(
    host: &Host,
    game: &Game,
    place: Place,
    path: PathBuf,
    added: Option<PathBuf>,
) -> Result<Found> {
    let files = files_in(host, game, &place)?;
    Ok(Found {
        files: files.len(),
        size: files.values().map(|(size, _)| size).sum(),
        place,
        path,
        added,
    })
}

/// The folder with all backups of a game.
pub fn folder(host: &Host, id: &str) -> Result<PathBuf> {
    // Also makes sure that the ID can't lead anywhere else.
    Library::new(host).path(id)?;
    Ok(Library::new(host).backup_folder()?.join(id))
}

/// Every backup of a game, the newest one first.
pub fn all(host: &Host, id: &str) -> Result<Vec<Backup>> {
    let entries = match fs::read_dir(folder(host, id)?) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).context("cannot read the backups"),
    };
    // Whatever else is in there is not ours.
    let mut out: Vec<Backup> = entries.flatten().filter_map(|e| read(&e.path())).collect();
    out.sort_by(|a, b| (b.time, &b.name).cmp(&(a.time, &a.name)));
    Ok(out)
}

fn read(path: &Path) -> Option<Backup> {
    let name = path.file_name()?.to_str()?;
    // Not finished.
    if name.starts_with('.') {
        return None;
    }
    let info: Info = toml::from_str(&fs::read_to_string(path.join(INFO)).ok()?).ok()?;
    Some(Backup {
        name: name.into(),
        path: path.into(),
        time: info.time,
        reason: info.reason,
        files: info.files,
        size: info.size,
        places: info.places,
    })
}

/// Make a backup because the user wants one.
pub fn create(host: &Host, id: &str) -> Result<Outcome> {
    let _lock = launch::lock_out(host, id)?;
    let game = Library::new(host).get(id)?;
    create_locked(host, &game, Reason::Manual)
}

/// Make one if the settings allow it. Not for programs, which have no saves.
pub fn automatic(host: &Host, id: &str, reason: Reason) -> Result<()> {
    if !is_automatic(host, &Library::new(host).get(id)?)? {
        return Ok(());
    }
    let _lock = launch::lock_out(host, id)?;
    automatic_locked(host, id, reason)
}

fn is_automatic(host: &Host, game: &Game) -> Result<bool> {
    let on = Library::new(host).global()?.backups.automatic;
    Ok(on && applies(game) && !game.program)
}

/// The same while the caller keeps the game from starting.
pub(crate) fn automatic_locked(host: &Host, id: &str, reason: Reason) -> Result<()> {
    let game = Library::new(host).get(id)?;
    if is_automatic(host, &game)? {
        create_locked(host, &game, reason)?;
        tidy(host, id, None)?;
    }
    Ok(())
}

/// Before something that can go wrong. It is still done without a backup:
/// everyone who calls this keeps the saves, or moves them to the trash.
pub(crate) fn before(result: Result<()>) {
    if let Err(e) = result {
        eprintln!("no backup of the saves: {e:#}");
    }
}

fn create_locked(host: &Host, game: &Game, reason: Reason) -> Result<Outcome> {
    ensure!(applies(game), "Steam keeps the saves of this game");
    let mut places_kept = Vec::new();
    // Where each file is, and its place in the backup.
    let mut sources = BTreeMap::new();
    let mut files = Files::new();
    for (place, _) in places(host, game)? {
        let found = files_in(host, game, &place)?;
        if found.is_empty() {
            continue;
        }
        let (root, rest) = place.path(host, game)?;
        for (file, stamp) in found {
            let inside = place.inside().join(&file);
            sources.insert(inside.clone(), root.join(&rest).join(file));
            files.insert(inside, stamp);
        }
        places_kept.push(place.inside());
    }
    if files.is_empty() {
        return Ok(Outcome::NoSaves);
    }
    let folder = folder(host, &game.id)?;
    let data = launch::data_dir(host, game);
    let reachable = [Some(data), game_folder(host, game)];
    ensure!(
        !reachable.iter().flatten().any(|f| folder.starts_with(f)),
        "the folder for backups is in the game's own folder, where the game could change them"
    );

    let last = all(host, &game.id)?.into_iter().next();
    let mut old = Files::new();
    if let Some(last) = &last {
        walk(
            &last.path,
            Path::new(""),
            &|p| p == Path::new(INFO),
            &mut old,
        )?;
    }
    if let Some(mut last) = last.clone().filter(|_| old == files) {
        // From now on, only the user deletes it.
        if reason == Reason::Manual && last.reason != reason {
            last.reason = reason;
            write_info(&last)?;
        }
        return Ok(Outcome::Unchanged(last));
    }
    let is_old = |file: &PathBuf, stamp: &Stamp| old.get(file) == Some(stamp);
    let new = files.iter().filter(|(file, stamp)| !is_old(file, stamp));
    let new: u64 = new.map(|(_, (size, _))| size).sum();
    ensure!(
        reason == Reason::Manual || reason == Reason::Restore || new <= MOST,
        "{:.1} GB are new, which is too much for a backup that nobody asked for. You can still \
         make one yourself",
        new as f64 / 1e9
    );

    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    // Always later than the last one, so that their order is clear.
    let time = last.as_ref().map_or(now, |last| now.max(last.time + 1));
    let name = date(time);
    // Left over if Asterism was ended in the middle of one.
    let part = folder.join(".part");
    if part.exists() {
        fs::remove_dir_all(&part)?;
    }
    let mut backup = Backup {
        path: part.clone(),
        time,
        reason,
        files: files.len(),
        size: files.values().map(|(size, _)| size).sum(),
        places: places_kept,
        name,
    };
    let write = || -> Result<()> {
        for (file, stamp) in &files {
            let to = part.join(file);
            fs::create_dir_all(to.parent().context("no folder")?)?;
            // Not every drive can do that.
            if let Some(last) = last.as_ref().filter(|_| is_old(file, stamp))
                && fs::hard_link(last.path.join(file), &to).is_ok()
            {
                continue;
            }
            copy(&sources[file], &to)?;
        }
        write_info(&backup)
    };
    if let Err(e) = write() {
        let _ = fs::remove_dir_all(&part);
        return Err(e);
    }
    backup.path = folder.join(&backup.name);
    fs::rename(&part, &backup.path)?;
    Ok(Outcome::Created(backup))
}

fn write_info(backup: &Backup) -> Result<()> {
    let info = Info {
        time: backup.time,
        reason: backup.reason,
        files: backup.files,
        size: backup.size,
        places: backup.places.clone(),
    };
    let path = backup.path.join(INFO);
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, toml::to_string(&info)?)?;
    Ok(fs::rename(&tmp, &path)?)
}

/// With the time of its last change, which games show.
fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to).with_context(|| format!("cannot copy {}", from.display()))?;
    let changed = from.symlink_metadata()?.modified()?;
    let file = File::options().append(true).open(to);
    // Files that nobody may write have a time as well.
    file.or_else(|_| File::open(to))?.set_modified(changed)?;
    Ok(())
}

/// Delete the oldest ones that nobody asked for, except for `keep`.
fn tidy(host: &Host, id: &str, keep: Option<&str>) -> Result<()> {
    let most = Library::new(host).global()?.backups.keep.max(1);
    let automatic = all(host, id)?;
    let automatic = automatic.iter().filter(|b| b.reason != Reason::Manual);
    for old in automatic.skip(most as usize) {
        if Some(old.name.as_str()) != keep {
            fs::remove_dir_all(&old.path)?;
        }
    }
    Ok(())
}

pub fn get(host: &Host, id: &str, name: &str) -> Result<Backup> {
    let mut all = all(host, id)?.into_iter();
    let found = all.find(|b| b.name == name);
    found.with_context(|| format!("there is no backup '{name}'"))
}

/// Delete a backup for good.
pub fn delete(host: &Host, id: &str, name: &str) -> Result<()> {
    let _lock = launch::lock_out(host, id)?;
    let backup = get(host, id, name)?;
    fs::remove_dir_all(&backup.path).context("cannot delete the backup")
}

/// Bring the saves back as they were. What is there now gets a backup first,
/// and nothing changes if that fails.
pub fn restore(host: &Host, id: &str, name: &str) -> Result<()> {
    let _lock = launch::lock_out(host, id)?;
    let game = Library::new(host).get(id)?;
    let backup = get(host, id, name)?;
    let current = covered(host, &game)?;

    // What to copy where, and what to delete.
    let (mut new, mut gone) = (Vec::new(), Vec::new());
    for inside in &backup.places {
        let place = Place::parse(inside)?;
        let (root, rest) = place.path(host, &game)?;
        // Or else what is there now would be replaced without a backup.
        let path = joined((root.clone(), rest.clone()));
        let known = current.iter().any(|folder| path.starts_with(folder));
        ensure!(
            known,
            "{} is no longer backed up. Add this folder first, so that what is in it now \
             gets a backup, too",
            path.display()
        );
        let mut files = Files::new();
        walk(
            &backup.path.join(inside),
            Path::new(""),
            &|_| false,
            &mut files,
        )?;
        for file in files_in(host, &game, &place)?.into_keys() {
            if !files.contains_key(&file) {
                gone.push(root.join(&rest).join(file));
            }
        }
        for file in files.into_keys() {
            let from = backup.path.join(inside).join(&file);
            new.push((from, root.clone(), rest.join(file)));
        }
    }
    create_locked(host, &game, Reason::Restore).context("cannot back up the current saves")?;

    // First everything next to its place, as this is what can fail.
    let mut ready: Vec<(PathBuf, PathBuf)> = Vec::new();
    let copied = new.iter().try_for_each(|(from, root, file)| {
        let folder = file.parent().context("no folder")?;
        if !is_real_folder(root, folder)? {
            fs::create_dir_all(root.join(folder))?;
        }
        let to = root.join(file);
        let mut tmp = to.clone().into_os_string();
        tmp.push(".asterism-new");
        let tmp = PathBuf::from(tmp);
        // Not through a link with this name.
        if tmp.symlink_metadata().is_ok() {
            fs::remove_file(&tmp)?;
        }
        ready.push((tmp.clone(), to));
        copy(from, &tmp)
    });
    if let Err(e) = copied {
        for (tmp, _) in ready {
            let _ = fs::remove_file(tmp);
        }
        return Err(e.context("nothing was restored"));
    }
    for (tmp, to) in &ready {
        fs::rename(tmp, to).with_context(|| format!("cannot replace {}", to.display()))?;
    }
    for file in gone {
        fs::remove_file(&file).with_context(|| format!("cannot delete {}", file.display()))?;
    }
    tidy(host, id, Some(name))
}

/// The space that all backups of a game really take.
pub fn space(host: &Host, id: &str) -> Result<u64> {
    Ok(disk_usage(&folder(host, id)?))
}

/// "2026-12-31_14-05-33Z", in UTC: what is a folder name should not depend on
/// where the user is.
fn date(time: u64) -> String {
    let (days, seconds) = (time / 86400, time % 86400);
    // Counted from March, so that a leap day is the last day of a year. The
    // calendar repeats every 400 years, which are 146097 days.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = era * 400 + year + u64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    format!("{year}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::time::Duration;

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, Host, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), root.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let text = "name='G'\nrunner='wine'\nexe='~/g/game/bin/g.exe'\ndir='~/g/game'\nfolder='~/g'\n\
             save_folders=['savedata']";
        write(host.config_dir.join("games/g.toml"), text);
        write(root.join("g/game/bin/g.exe"), "game");
        write(root.join("g/game/savedata/1"), "one");
        write(root.join("g/prefix/drive_c/users/me/Documents/G/2"), "two");
        write(root.join("g/home/.config/G/3"), "three");
        write(root.join("g/home/.cache/junk"), "");
        write(root.join("g/home/.local/share/umu/junk"), "");
        write(root.join("secret"), "secret");
        (tmp, host, root)
    }

    fn created(outcome: Outcome) -> Backup {
        match outcome {
            Outcome::Created(backup) => backup,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn dates_are_right() {
        assert_eq!(date(0), "1970-01-01_00-00-00Z");
        assert_eq!(date(951_782_400), "2000-02-29_00-00-00Z");
        assert_eq!(date(1_798_725_933), "2026-12-31_14-05-33Z");
        assert_eq!(date(4_107_542_399), "2100-02-28_23-59-59Z");
        assert_eq!(date(4_107_542_400), "2100-03-01_00-00-00Z");
    }

    #[test]
    fn restores_exactly_what_was_there() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        assert_eq!((first.files, first.size), (3, 11));
        for file in [
            "game/savedata/1",
            "prefix/me/Documents/G/2",
            "home/.config/G/3",
        ] {
            assert!(first.path.join(file).is_file(), "{file}");
        }
        let again = create(&host, "g").unwrap();
        assert!(matches!(again, Outcome::Unchanged(b) if b.name == first.name));

        let one = root.join("g/game/savedata/1");
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        write(one.clone(), "worse");
        write(root.join("g/game/savedata/new"), "new");
        fs::remove_file(root.join("g/home/.config/G/3")).unwrap();
        File::open(&one).unwrap().set_modified(old).unwrap();

        restore(&host, "g", &first.name).unwrap();
        assert_eq!(fs::read_to_string(&one).unwrap(), "one");
        assert!(root.join("g/home/.config/G/3").is_file());
        assert!(!root.join("g/game/savedata/new").exists());
        assert!(root.join("g/home/.cache/junk").is_file());
        assert!(root.join("g/game/bin/g.exe").is_file());
        // And this can be undone.
        let undo = &all(&host, "g").unwrap()[0];
        assert_eq!(undo.reason, Reason::Restore);
        restore(&host, "g", &undo.name).unwrap();
        assert_eq!(fs::read_to_string(&one).unwrap(), "worse");
        assert_eq!(one.metadata().unwrap().modified().unwrap(), old);
        assert!(root.join("g/game/savedata/new").is_file());
        let left = fs::read_dir(root.join("g/game/savedata")).unwrap().count();
        assert_eq!(left, 2);
    }

    #[test]
    fn unchanged_files_take_no_space() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        write(root.join("g/game/savedata/new"), "new");
        let second = created(create(&host, "g").unwrap());
        let number = |b: &Backup, f| b.path.join(f).metadata().unwrap().ino();
        let file = "home/.config/G/3";
        assert_eq!(number(&first, file), number(&second, file));
        // The game's own file is never the same one: it could be changed in place.
        let own = root.join("g/home/.config/G/3").metadata().unwrap().ino();
        assert_ne!(number(&first, file), own);
        delete(&host, "g", &first.name).unwrap();
        assert!(second.path.join(file).is_file());
    }

    #[test]
    fn only_deletes_what_nobody_asked_for() {
        let (_tmp, host, root) = fixture();
        write(host.config_dir.join("config.toml"), "[backups]\nkeep = 2");
        let mine = created(create(&host, "g").unwrap());
        for n in 0..4 {
            write(root.join("g/game/savedata/1"), &"x".repeat(n));
            automatic(&host, "g", Reason::Played).unwrap();
        }
        let left = all(&host, "g").unwrap();
        assert_eq!(left.len(), 3);
        assert!(left.iter().any(|b| b.name == mine.name));
        // The oldest one is still there while it is being restored.
        let oldest = left.iter().rfind(|b| b.reason == Reason::Played).unwrap();
        write(root.join("g/game/savedata/1"), "newest");
        restore(&host, "g", &oldest.name).unwrap();
        assert_eq!(fs::read(root.join("g/game/savedata/1")).unwrap(), b"xx");

        write(
            host.config_dir.join("config.toml"),
            "[backups]\nautomatic = false",
        );
        write(root.join("g/game/savedata/1"), "again");
        let before = all(&host, "g").unwrap().len();
        automatic(&host, "g", Reason::Played).unwrap();
        assert_eq!(all(&host, "g").unwrap().len(), before);
    }

    #[test]
    fn links_are_never_followed() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        symlink(root.join("secret"), root.join("g/game/savedata/link")).unwrap();
        symlink(&root, root.join("g/home/.config/all")).unwrap();
        // Nothing has changed that counts.
        assert!(matches!(create(&host, "g").unwrap(), Outcome::Unchanged(_)));

        // The game wants its save written somewhere else.
        let folder = root.join("g/home/.config/G");
        fs::remove_dir_all(&folder).unwrap();
        fs::create_dir(root.join("outside")).unwrap();
        symlink(root.join("outside"), &folder).unwrap();
        write(root.join("g/game/savedata/1"), "now");
        let error = format!("{:#}", restore(&host, "g", &first.name).unwrap_err());
        assert!(error.contains("is a link"), "{error}");
        assert_eq!(fs::read_dir(root.join("outside")).unwrap().count(), 0);
        // And then nothing else has changed either.
        let saves = root.join("g/game/savedata");
        assert_eq!(fs::read_to_string(saves.join("1")).unwrap(), "now");
        assert_eq!(fs::read_dir(saves).unwrap().count(), 2);
    }

    #[test]
    fn only_suggests_folders_of_the_game() {
        let (_tmp, host, root) = fixture();
        for file in ["My Saves/1", "data/Profiles/2", "screensaver/3", "maps/4"] {
            write(root.join("g/game").join(file), "x");
        }
        let names = || -> Vec<PathBuf> {
            let found = suggestions(&host, "g").unwrap().into_iter();
            let names = found.map(|f| f.path.strip_prefix(root.join("g/game")).unwrap().into());
            names.collect()
        };
        assert_eq!(names(), ["My Saves", "data/Profiles"].map(PathBuf::from));
        // None of them is in a backup before the user adds it.
        assert_eq!(created(create(&host, "g").unwrap()).files, 3);
        add_folder(&host, "g", &root.join("g/game/My Saves")).unwrap();
        assert_eq!(names(), ["data/Profiles"].map(PathBuf::from));
        remove_folder(&host, "g", Path::new("savedata")).unwrap();
        assert_eq!(names().len(), 2);
    }

    #[test]
    fn restores_nothing_that_has_no_backup_now() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        remove_folder(&host, "g", Path::new("savedata")).unwrap();
        write(root.join("g/game/savedata/1"), "now");
        assert!(restore(&host, "g", &first.name).is_err());
        let one = root.join("g/game/savedata/1");
        assert_eq!(fs::read_to_string(&one).unwrap(), "now");
        add_folder(&host, "g", &root.join("g/game/savedata")).unwrap();
        restore(&host, "g", &first.name).unwrap();
        assert_eq!(fs::read_to_string(&one).unwrap(), "one");
    }

    #[test]
    fn the_user_can_add_folders() {
        let (_tmp, host, root) = fixture();
        write(root.join("g/game/data/user/4"), "four");
        write(root.join("Other/5"), "five");
        add_folder(&host, "g", &root.join("g/game/data/user")).unwrap();
        add_folder(&host, "g", &root.join("Other")).unwrap();
        for bad in ["g/game", "", "missing"] {
            assert!(add_folder(&host, "g", &root.join(bad)).is_err(), "{bad}");
        }
        let game = Library::new(&host).get("g").unwrap();
        assert_eq!(game.save_folders[1], Path::new("data/user"));
        let backup = created(create(&host, "g").unwrap());
        assert_eq!(backup.files, 5);
        fs::remove_file(root.join("Other/5")).unwrap();
        restore(&host, "g", &backup.name).unwrap();
        assert!(root.join("Other/5").is_file());
        // Without being asked to, nothing is written there.
        remove_folder(&host, "g", &root.join("Other")).unwrap();
        assert!(restore(&host, "g", &backup.name).is_err());
    }

    #[test]
    fn a_damaged_backup_cannot_lead_anywhere_else() {
        for bad in [
            "../x",
            "/etc",
            "game/../../x",
            "prefix/x",
            "folders",
            "x",
            "",
        ] {
            assert!(Place::parse(Path::new(bad)).is_err(), "{bad}");
        }
        for place in [
            Place::Prefix,
            Place::Home,
            Place::Game("a/b".into()),
            Place::Folder("/a/b".into()),
        ] {
            assert_eq!(Place::parse(&place.inside()).unwrap(), place);
        }
    }
}
