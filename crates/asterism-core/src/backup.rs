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
use crate::paths;
use crate::{launch, prefix, sandbox, saves};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// In the folder of a backup, next to the files.
const INFO: &str = "backup.toml";
/// The checksum of each file, which `sha256sum -c` can also read.
const LIST: &str = "checksums.txt";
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
    /// One elsewhere in the prefix, relative to it, so that it can move along
    InPrefix(PathBuf),
}

impl Place {
    /// Its folder in a backup.
    fn inside(&self) -> PathBuf {
        match self {
            Place::Prefix => "prefix".into(),
            Place::Home => "home".into(),
            Place::Game(path) => Path::new("game").join(path),
            Place::InPrefix(path) => Path::new("in-prefix").join(path),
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
            (Some("in-prefix"), false) => Place::InPrefix(rest.into()),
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
            Place::Game(path) => {
                let folder = game_folder(host, game).context("the game has no folder")?;
                split(host, game, &folder, path)?
            }
            Place::Folder(path) => split(host, game, path, Path::new(""))?,
            Place::InPrefix(path) => (launch::prefix_dir(host, game), path.clone()),
        })
    }
}

/// `folder` and `rest`, for `Place::path`. If `folder` is in the prefix or the
/// private home, the game can replace each part of it, even if it is missing now.
fn split(host: &Host, game: &Game, folder: &Path, rest: &Path) -> Result<(PathBuf, PathBuf)> {
    let real = launch::real_path(host, game, folder)?;
    for own in launch::own_folders(host, game) {
        if let Ok(inside) = real.strip_prefix(paths::real(&own)) {
            let inside = inside.join(rest);
            return Ok((own, inside));
        }
    }
    Ok((folder.into(), rest.into()))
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
    /// The checksum of `LIST`. Version 0.7.0 didn't make one.
    checksums: Option<String>,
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
    /// The checksum of `LIST`. Version 0.7.0 didn't make one.
    checksums: Option<String>,
}

/// The size, and when it was changed.
type Stamp = (u64, SystemTime);
type Files = BTreeMap<PathBuf, Stamp>;
/// The checksum of each file.
type Sums = BTreeMap<PathBuf, String>;

/// Steam has its own way to keep the saves of the games that it starts, which
/// restoring would confuse.
pub fn applies(game: &Game) -> bool {
    game.runner != Runner::Steam
}

pub(crate) fn game_folder(host: &Host, game: &Game) -> Option<PathBuf> {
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
    let own = own.and_then(|own| part_of(&own, &folder));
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
            launch::real_path(host, &game, &folder)?;
            folder
        }
    };
    library.edit_save_folders(id, |folders| {
        if !folders.contains(&entry) {
            folders.push(entry);
        }
    })
}

/// The rest of the path if `folder` is in `own`, which can also be by way of a
/// link such as `game`. If `folder` is a link itself, it isn't followed.
fn part_of(own: &Path, folder: &Path) -> Option<PathBuf> {
    if let Ok(inside) = folder.strip_prefix(own) {
        return Some(inside.into());
    }
    let own = paths::real(own);
    if paths::real(folder) == own {
        return Some(PathBuf::new());
    }
    let place = paths::real(folder.parent()?).join(folder.file_name()?);
    place.strip_prefix(own).ok().map(PathBuf::from)
}

/// `folder` as in `Found::added`.
pub fn remove_folder(host: &Host, id: &str, folder: &Path) -> Result<()> {
    Library::new(host).edit_save_folders(id, |folders| folders.retain(|f| f != folder))
}

/// Every place of a game, and what the user called it if they added it.
fn places(host: &Host, game: &Game) -> Result<Vec<(Place, Option<PathBuf>)>> {
    let mut out = Vec::new();
    let prefix = paths::real(&launch::prefix_dir(host, game));
    for folder in &game.save_folders {
        let path = host.expand(folder);
        let place = if path.is_absolute() {
            let real = launch::real_path(host, game, &path)?;
            match real.strip_prefix(&prefix) {
                Ok(inside) if real != prefix => Place::InPrefix(inside.into()),
                _ => Place::Folder(path),
            }
        } else {
            Place::Game(folder.clone())
        };
        out.push((place, Some(folder.clone())));
    }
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
    let mut new = Vec::new();
    for name in names {
        let path = joined(Place::Game(name.clone()).path(host, &game)?);
        if !known.iter().any(|k| path.starts_with(k)) {
            new.push(name);
        }
    }
    let found = new.into_iter().map(|name| {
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
        checksums: info.checksums,
    })
}

/// Make a backup because the user wants one.
pub fn create(host: &Host, id: &str) -> Result<Outcome> {
    let _lock = launch::lock_out(host, id)?;
    let game = Library::new(host).get(id)?;
    create_locked(host, &game, Reason::Manual, &[])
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
        create_locked(host, &game, reason, &[])?;
        tidy(host, id, None)?;
    }
    Ok(())
}

/// The backup before something that can go wrong has failed. The user can then
/// decide to go on without one.
#[derive(Debug)]
pub struct NoBackup;

impl std::fmt::Display for NoBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot back up the saves")
    }
}

/// Before something that can go wrong, unless the user wants no backup.
pub(crate) fn before(skip: bool, back_up: impl FnOnce() -> Result<()>) -> Result<()> {
    match skip {
        true => Ok(()),
        false => back_up().context(NoBackup),
    }
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn checksum(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hex(hash))
}

/// False as well if it can't be read, because it is of no use then.
fn is_intact(file: &Path, sum: &str) -> bool {
    let is_file = file.symlink_metadata().is_ok_and(|info| info.is_file());
    is_file && checksum(file).is_ok_and(|found| found == sum)
}

/// In the format of `sha256sum`. Names don't have to be valid UTF-8.
fn write_list(sums: &Sums) -> Vec<u8> {
    let mut out = Vec::new();
    for (file, sum) in sums {
        let name = file.as_os_str().as_bytes();
        // Such a name takes more than one line otherwise.
        let special = name.iter().any(|b| b"\\\n\r".contains(b));
        if special {
            out.push(b'\\');
        }
        out.extend(sum.as_bytes());
        out.extend(b"  ");
        for &byte in name {
            match byte {
                b'\\' => out.extend(b"\\\\"),
                b'\n' => out.extend(b"\\n"),
                b'\r' => out.extend(b"\\r"),
                byte => out.push(byte),
            }
        }
        out.push(b'\n');
    }
    out
}

/// `None` if it isn't one of ours.
fn read_list(list: &[u8]) -> Option<Sums> {
    let mut sums = Sums::new();
    for line in list.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let (special, line) = match line.strip_prefix(b"\\") {
            Some(line) => (true, line),
            None => (false, line),
        };
        let (sum, name) = line.split_at_checked(64)?;
        let mut rest = name.strip_prefix(b"  ")?.iter();
        let mut name = Vec::new();
        while let Some(&byte) = rest.next() {
            name.push(match byte {
                b'\\' if special => match rest.next()? {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    other => *other,
                },
                byte => byte,
            });
        }
        let name = PathBuf::from(OsString::from_vec(name));
        // Nothing that leads out of the backup.
        if !name.components().all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        sums.insert(name, String::from_utf8(sum.to_vec()).ok()?);
    }
    Some(sums)
}

/// The files of a backup, or an error if one of them isn't as it was. Others in
/// its folder, such as those that file managers leave, don't matter.
fn verify(backup: &Backup) -> Result<BTreeSet<PathBuf>> {
    let Some(expected) = &backup.checksums else {
        return verify_old(backup);
    };
    let path = backup.path.join(LIST);
    ensure!(
        is_intact(&path, expected),
        "the backup is damaged: {LIST} is missing or has changed"
    );
    let sums = read_list(&fs::read(&path)?).context("the backup is damaged")?;
    let is_bad = |(file, sum): &(&PathBuf, &String)| !is_intact(&backup.path.join(file), sum);
    let bad: Vec<_> = sums.iter().filter(is_bad).map(|(file, _)| file).collect();
    if let Some(first) = bad.first() {
        let more = match bad.len() {
            1 => String::new(),
            n => format!(", and {} more", n - 1),
        };
        bail!(
            "the backup is damaged. This file is missing or has changed: {}{more}. You can still \
             copy the others by hand from {}",
            first.display(),
            backup.path.display()
        );
    }
    Ok(sums.into_keys().collect())
}

/// Version 0.7.0 only counted the files.
fn verify_old(backup: &Backup) -> Result<BTreeSet<PathBuf>> {
    let mut files = Files::new();
    let skip = |path: &Path| path == Path::new(INFO);
    walk(&backup.path, Path::new(""), &skip, &mut files)?;
    let size: u64 = files.values().map(|(size, _)| size).sum();
    ensure!(
        (files.len(), size) == (backup.files, backup.size),
        "the backup may be damaged. It had {} files with {} bytes, but now has {} with {size}. You \
         can still copy them by hand from {}",
        backup.files,
        backup.size,
        files.len(),
        backup.path.display()
    );
    Ok(files.into_keys().collect())
}

fn create_locked(
    host: &Host,
    game: &Game,
    reason: Reason,
    restoring: &[PathBuf],
) -> Result<Outcome> {
    ensure!(applies(game), "Steam keeps the saves of this game");
    let mut places_kept = Vec::new();
    // Where each file is, and its place in the backup.
    let mut sources = BTreeMap::new();
    let mut files = Files::new();
    for (place, _) in places(host, game)? {
        let found = files_in(host, game, &place)?;
        let (root, rest) = place.path(host, game)?;
        // An empty location is part of the snapshot. An undo snapshot must
        // also clear files brought back into a previously absent location.
        if found.is_empty()
            && !is_real_folder(&root, &rest)?
            && !restoring.contains(&place.inside())
        {
            continue;
        }
        for (file, stamp) in found {
            let inside = place.inside().join(&file);
            sources.insert(inside.clone(), root.join(&rest).join(file));
            files.insert(inside, stamp);
        }
        places_kept.push(place.inside());
    }
    if files.is_empty() && reason != Reason::Restore {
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
    let is_limited = !matches!(reason, Reason::Manual | Reason::Restore);
    let mut sums = Sums::new();
    // Those that are the same in the last backup. It may be damaged, and then
    // they are simply copied again.
    let mut same = BTreeSet::new();
    let mut new = 0;
    for (file, now) in &files {
        let before = last.as_ref().map(|last| last.path.join(file));
        let before = before.filter(|before| stamp(before).is_ok_and(|old| old == *now));
        let mut sum = None;
        if let Some(before) = before {
            let found = checksum(&sources[file])?;
            if is_intact(&before, &found) {
                same.insert(file.clone());
            }
            sum = Some(found);
        }
        if !same.contains(file) {
            new += now.0;
            ensure!(
                !is_limited || new <= MOST,
                "more than {} GB are new, which is too much for a backup that nobody asked for. \
                 You can still make one yourself",
                MOST / 1_000_000_000
            );
        }
        let sum = sum.map_or_else(|| checksum(&sources[file]), Ok)?;
        sums.insert(file.clone(), sum);
    }
    let list = write_list(&sums);
    let checksums = Some(hex(Sha256::new_with_prefix(&list)));
    let is_same = |last: &Backup| {
        same.len() == files.len()
            && last.places == places_kept
            && last.checksums == checksums
            && fs::read(last.path.join(LIST)).is_ok_and(|old| old == list)
    };
    if let Some(mut last) = last.clone().filter(is_same) {
        // From now on, only the user deletes it.
        if reason == Reason::Manual && last.reason != reason {
            last.reason = reason;
            write_info(&last)?;
        }
        return Ok(Outcome::Unchanged(last));
    }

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
        checksums,
        name,
    };
    let write = || -> Result<()> {
        for place in &backup.places {
            fs::create_dir_all(part.join(place))?;
        }
        for file in files.keys() {
            let to = part.join(file);
            fs::create_dir_all(to.parent().context("no folder")?)?;
            // Not every drive can do that.
            if let Some(last) = last.as_ref().filter(|_| same.contains(file))
                && fs::hard_link(last.path.join(file), &to).is_ok()
            {
                continue;
            }
            copy(&sources[file], &to)?;
        }
        fs::write(part.join(LIST), &list)?;
        // Without the reason, which names a folder that is about to be deleted.
        ensure!(
            verify(&backup).is_ok(),
            "the copy isn't the same as the saves. They may have changed meanwhile, so try again"
        );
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
        checksums: backup.checksums.clone(),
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

/// Delete the oldest ones that nobody asked for, except for `keep`. Failing to
/// delete one is no reason to say that the new backup has failed.
fn tidy(host: &Host, id: &str, keep: Option<&str>) -> Result<()> {
    let most = Library::new(host).global()?.backups.keep.max(1);
    let automatic = all(host, id)?;
    let automatic = automatic.iter().filter(|b| b.reason != Reason::Manual);
    for old in automatic.skip(most as usize) {
        if Some(old.name.as_str()) != keep
            && let Err(e) = fs::remove_dir_all(&old.path)
        {
            eprintln!("cannot delete the old backup {}: {e}", old.path.display());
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

/// The backup has no files for these folders, but they have some now. Maybe they
/// really were empty, or their drive wasn't connected. Only the user knows.
#[derive(Debug)]
pub struct WouldEmpty(pub Vec<PathBuf>);

impl std::fmt::Display for WouldEmpty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let folders: Vec<_> = self.0.iter().map(|p| p.display().to_string()).collect();
        write!(
            f,
            "nothing was restored. The backup has no files for these folders, so what is in them \
             now would be deleted: {}",
            folders.join(", ")
        )
    }
}

impl std::error::Error for WouldEmpty {}

/// Bring the saves back as they were. What is there now gets a backup first,
/// and nothing changes if that fails. The error can be a `WouldEmpty`, unless
/// `may_empty`.
pub fn restore(host: &Host, id: &str, name: &str, may_empty: bool) -> Result<()> {
    let _lock = launch::lock_out(host, id)?;
    let game = Library::new(host).get(id)?;
    let backup = get(host, id, name)?;
    let intact = verify(&backup).context("nothing was restored")?;
    let current = covered(host, &game)?;

    // What to copy where, and what to delete.
    let (mut new, mut gone) = (Vec::new(), Vec::new());
    let mut emptied = Vec::new();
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
        let files = intact.iter().filter_map(|f| f.strip_prefix(inside).ok());
        let files: BTreeSet<&Path> = files.collect();
        let now = files_in(host, &game, &place)?;
        if files.is_empty() && !now.is_empty() {
            emptied.push(path);
        }
        for file in now.into_keys() {
            if !files.contains(file.as_path()) {
                gone.push(root.join(&rest).join(file));
            }
        }
        for file in files {
            let from = backup.path.join(inside).join(file);
            new.push((from, root.clone(), rest.join(file)));
        }
    }
    ensure!(may_empty || emptied.is_empty(), WouldEmpty(emptied));
    let undo = create_locked(host, &game, Reason::Restore, &backup.places)
        .context("cannot back up the current saves")?;
    let undo = match undo {
        Outcome::Created(undo) | Outcome::Unchanged(undo) => undo.name,
        Outcome::NoSaves => bail!("nothing was restored: the current saves have no backup"),
    };

    // First everything next to its place, as this is what can fail.
    let mut ready: Vec<(PathBuf, PathBuf)> = Vec::new();
    let targets: BTreeSet<PathBuf> = new.iter().map(|(_, root, file)| root.join(file)).collect();
    let copied = new.iter().try_for_each(|(from, root, file)| {
        let folder = file.parent().context("no folder")?;
        if !is_real_folder(root, folder)? {
            fs::create_dir_all(root.join(folder))?;
        }
        let to = root.join(file);
        ensure!(
            !to.symlink_metadata().is_ok_and(|info| info.is_dir()),
            "{} is a folder now, but a file in the backup. Move the folder away first",
            to.display()
        );
        let tmp = free_name(&to, ready.len(), &targets);
        ready.push((tmp.clone(), to));
        copy(from, &tmp)
    });
    // Those that already replaced a file are no longer there.
    let clean_up = || {
        for (tmp, _) in &ready {
            let _ = fs::remove_file(tmp);
        }
    };
    if let Err(e) = copied {
        clean_up();
        return Err(e.context("nothing was restored"));
    }
    let replace = || -> Result<()> {
        for (tmp, to) in &ready {
            fs::rename(tmp, to).with_context(|| format!("cannot replace {}", to.display()))?;
        }
        for file in gone {
            fs::remove_file(&file).with_context(|| format!("cannot delete {}", file.display()))?;
        }
        Ok(())
    };
    if let Err(e) = replace() {
        clean_up();
        return Err(e.context(format!(
            "not everything was restored. What was there before is in the backup {undo}"
        )));
    }
    tidy(host, id, Some(name))
}

/// A name next to `file` that nothing has, not even what a stopped restore left
/// behind, and that nothing gets. The name of the file itself may be too long
/// to add something to it.
fn free_name(file: &Path, mut number: usize, taken: &BTreeSet<PathBuf>) -> PathBuf {
    loop {
        let path = file.with_file_name(format!(".asterism-new-{number}"));
        if path.symlink_metadata().is_err() && !taken.contains(&path) {
            return path;
        }
        number += 1;
    }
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
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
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

        restore(&host, "g", &first.name, false).unwrap();
        assert_eq!(fs::read_to_string(&one).unwrap(), "one");
        assert!(root.join("g/home/.config/G/3").is_file());
        assert!(!root.join("g/game/savedata/new").exists());
        assert!(root.join("g/home/.cache/junk").is_file());
        assert!(root.join("g/game/bin/g.exe").is_file());
        // And this can be undone.
        let undo = &all(&host, "g").unwrap()[0];
        assert_eq!(undo.reason, Reason::Restore);
        // The private home was empty then, so this has to be confirmed.
        let error = restore(&host, "g", &undo.name, false).unwrap_err();
        assert!(error.is::<WouldEmpty>());
        restore(&host, "g", &undo.name, true).unwrap();
        assert_eq!(fs::read_to_string(&one).unwrap(), "worse");
        assert_eq!(one.metadata().unwrap().modified().unwrap(), old);
        assert!(root.join("g/game/savedata/new").is_file());
        let left = fs::read_dir(root.join("g/game/savedata")).unwrap().count();
        assert_eq!(left, 2);
    }

    #[test]
    fn a_game_in_its_prefix_cannot_redirect_its_saves() {
        let (_tmp, host, root) = fixture();
        let place = root.join("g/prefix/drive_c/Games/G");
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        fs::rename(root.join("g/game"), &place).unwrap();
        let settings = host.config_dir.join("games/g.toml");
        let text = fs::read_to_string(&settings).unwrap();
        let text = text.replace("~/g/game", "~/g/prefix/drive_c/Games/G");
        fs::write(settings, text).unwrap();
        let first = created(create(&host, "g").unwrap());
        assert!(first.path.join("game/savedata/1").is_file());
        write(place.join("savedata/1"), "worse");
        restore(&host, "g", &first.name, false).unwrap();
        assert_eq!(fs::read(place.join("savedata/1")).unwrap(), b"one");

        write(root.join("private/savedata/key"), "secret");
        fs::remove_dir_all(&place).unwrap();
        symlink(root.join("private"), &place).unwrap();
        assert!(create(&host, "g").is_err());
        assert!(restore(&host, "g", &first.name, true).is_err());
        let left = fs::read_dir(root.join("private/savedata")).unwrap().count();
        assert_eq!(left, 1);
    }

    #[test]
    fn equal_size_and_time_do_not_hide_changes() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        let file = root.join("g/game/savedata/1");
        let time = file.metadata().unwrap().modified().unwrap();
        write(file.clone(), "new");
        File::open(&file).unwrap().set_modified(time).unwrap();
        restore(&host, "g", &first.name, false).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"one");
        let undo = &all(&host, "g").unwrap()[0];
        assert_eq!(undo.reason, Reason::Restore);
        restore(&host, "g", &undo.name, false).unwrap();
        assert_eq!(fs::read(file).unwrap(), b"new");
    }

    #[test]
    fn rejects_damaged_backups_before_touching_live_files() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        let saved = first.path.join("game/savedata/1");
        let live = root.join("g/game/savedata/1");
        write(live.clone(), "current");
        write(saved.clone(), "bad");
        assert!(restore(&host, "g", &first.name, false).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"current");
        fs::remove_file(&saved).unwrap();
        assert!(restore(&host, "g", &first.name, false).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"current");
        assert_eq!(all(&host, "g").unwrap().len(), 1);
    }

    #[test]
    fn lists_files_with_any_name() {
        let names: [&[u8]; 4] = [b"a  b", b"back\\slash", b"line\nbreak\r", b"\xff\xfe"];
        let path = |name: &[u8]| Path::new("home").join(OsString::from_vec(name.into()));
        let sums: Sums = names.map(|n| (path(n), "a".repeat(64))).into();
        assert_eq!(read_list(&write_list(&sums)).unwrap(), sums);
        for bad in ["/etc/passwd", "../a"] {
            let line = format!("{}  {bad}\n", "a".repeat(64));
            assert_eq!(read_list(line.as_bytes()), None);
        }
        // Others can read it as well.
        let tmp = tempfile::tempdir().unwrap();
        let mut sums = Sums::new();
        fs::create_dir(tmp.path().join("home")).unwrap();
        for name in names {
            fs::write(tmp.path().join(path(name)), name).unwrap();
            sums.insert(path(name), checksum(&tmp.path().join(path(name))).unwrap());
        }
        fs::write(tmp.path().join(LIST), write_list(&sums)).unwrap();
        let mut check = std::process::Command::new("sha256sum");
        check.args(["--check", "--strict", "--quiet", LIST]);
        assert!(check.current_dir(tmp.path()).status().unwrap().success());
    }

    #[test]
    fn a_stopped_restore_can_be_repeated() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        let folder = root.join("g/game/savedata");
        // The second name is from version 0.7.0.
        for left in [".asterism-new-0", "1.asterism-new"] {
            write(folder.join(left), "half");
        }
        write(folder.join("1"), "worse");
        restore(&host, "g", &first.name, false).unwrap();
        assert_eq!(fs::read(folder.join("1")).unwrap(), b"one");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn a_folder_above_the_game_cannot_be_redirected_either() {
        let (_tmp, host, root) = fixture();
        let games = root.join("g/prefix/drive_c/Games");
        write(games.join("G/bin/g.exe"), "game");
        write(games.join("G/savedata/1"), "one");
        fs::remove_dir_all(root.join("g/game")).unwrap();
        symlink("prefix/drive_c/Games/G", root.join("g/game")).unwrap();
        let backup = created(create(&host, "g").unwrap());
        fs::remove_dir_all(&games).unwrap();
        fs::create_dir(root.join("private")).unwrap();
        symlink(root.join("private"), &games).unwrap();
        for exists in [false, true] {
            if exists {
                fs::create_dir(root.join("private/G")).unwrap();
            }
            for game in ["~/g/game", "~/g/prefix/drive_c/Games/G"] {
                let settings = host.config_dir.join("games/g.toml");
                let text = format!(
                    "name='G'\nrunner='wine'\nexe='{game}/bin/g.exe'\ndir='{game}'\n\
                     folder='~/g'\nsave_folders=['savedata']"
                );
                fs::write(settings, text).unwrap();
                assert!(restore(&host, "g", &backup.name, true).is_err(), "{game}");
                assert!(!root.join("private/G/savedata").exists());
            }
        }
    }

    #[test]
    fn a_folder_chosen_by_way_of_a_link_belongs_to_the_game() {
        let (_tmp, host, root) = fixture();
        let place = root.join("g/prefix/drive_c/Games/G");
        write(place.join("bin/g.exe"), "game");
        write(place.join("mine/1"), "one");
        fs::remove_dir_all(root.join("g/game")).unwrap();
        symlink("prefix/drive_c/Games/G", root.join("g/game")).unwrap();
        let settings = host.config_dir.join("games/g.toml");
        let text = "name='G'\nrunner='wine'\nexe='~/g/prefix/drive_c/Games/G/bin/g.exe'\n\
                    dir='~/g/prefix/drive_c/Games/G'\nfolder='~/g'";
        fs::write(settings, text).unwrap();
        add_folder(&host, "g", &root.join("g/game/mine")).unwrap();
        let folders = || Library::new(&host).get("g").unwrap().save_folders;
        assert_eq!(folders(), [Path::new("mine")]);
        // The whole game is still too much, and links must not lead out.
        assert!(add_folder(&host, "g", &root.join("g/game")).is_err());
        fs::create_dir(root.join("private")).unwrap();
        let planted = root.join("g/prefix/drive_c/planted");
        symlink(root.join("private"), &planted).unwrap();
        assert!(add_folder(&host, "g", &planted).is_err());
        assert_eq!(folders().len(), 1);

        // One in the prefix that becomes a link later.
        let other = root.join("g/prefix/drive_c/Other");
        write(other.join("1"), "one");
        add_folder(&host, "g", &other).unwrap();
        created(create(&host, "g").unwrap());
        fs::remove_dir_all(&other).unwrap();
        symlink(root.join("private"), &other).unwrap();
        assert!(create(&host, "g").is_err());
    }

    #[test]
    fn a_folder_in_place_of_a_save_stops_a_restore_early() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        let two = root.join("g/prefix/drive_c/users/me/Documents/G/2");
        fs::remove_file(&two).unwrap();
        write(two.join("inner"), "inner");
        let one = root.join("g/game/savedata/1");
        write(one.clone(), "current");
        let error = format!("{:#}", restore(&host, "g", &first.name, false).unwrap_err());
        assert!(error.contains("nothing was restored"), "{error}");
        assert_eq!(fs::read(&one).unwrap(), b"current");
        assert_eq!(fs::read(two.join("inner")).unwrap(), b"inner");
        for folder in [one.parent(), two.parent()] {
            assert_eq!(fs::read_dir(folder.unwrap()).unwrap().count(), 1);
        }
    }

    #[test]
    fn restores_the_longest_names() {
        let (_tmp, host, root) = fixture();
        let file = root.join("g/game/savedata").join("n".repeat(255));
        write(file.clone(), "long");
        let first = created(create(&host, "g").unwrap());
        fs::remove_file(&file).unwrap();
        restore(&host, "g", &first.name, false).unwrap();
        assert_eq!(fs::read(file).unwrap(), b"long");
    }

    #[test]
    fn says_where_the_old_saves_are_if_a_restore_stops_late() {
        let allow = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        write(root.join("g/home/locked/new"), "new");
        allow(&root.join("g/home/locked"), 0o500);
        let error = restore(&host, "g", &first.name, false).unwrap_err();
        allow(&root.join("g/home/locked"), 0o700);
        let undo = &all(&host, "g").unwrap()[0];
        assert_eq!(undo.reason, Reason::Restore);
        assert!(format!("{error:#}").contains(&undo.name), "{error:#}");
    }

    #[test]
    fn says_which_file_is_damaged() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        write(first.path.join("home/.config/G/3"), "THREE");
        let error = format!("{:#}", restore(&host, "g", &first.name, false).unwrap_err());
        assert!(error.contains("home/.config/G/3"), "{error}");
        fs::remove_file(first.path.join("game/savedata/1")).unwrap();
        let error = format!("{:#}", restore(&host, "g", &first.name, false).unwrap_err());
        assert!(error.contains("game/savedata/1"), "{error}");
        assert!(root.join("g/game/savedata/1").exists());
    }

    #[test]
    fn other_files_in_a_backup_do_not_matter() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        write(first.path.join(".directory"), "left by a file manager");
        write(first.path.join("game/savedata/.directory"), "here, too");
        let live = root.join("g/game/savedata/1");
        write(live.clone(), "current");
        restore(&host, "g", &first.name, false).unwrap();
        assert_eq!(fs::read(live).unwrap(), b"one");
        assert!(!root.join("g/game/savedata/.directory").exists());
    }

    #[test]
    fn an_unreadable_backup_does_not_stop_new_ones() {
        let allow = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let (_tmp, host, root) = fixture();
        write(host.config_dir.join("config.toml"), "[backups]\nkeep = 1");
        automatic(&host, "g", Reason::Played).unwrap();
        let first = all(&host, "g").unwrap().remove(0);
        let live = root.join("g/game/savedata/1");
        let saved = first.path.join("game/savedata/1");

        allow(&saved, 0o000);
        let second = created(create(&host, "g").unwrap());
        assert_eq!(
            fs::read(second.path.join("game/savedata/1")).unwrap(),
            b"one"
        );
        // Not even its folder, so it can't be deleted either.
        delete(&host, "g", &second.name).unwrap();
        let folder = saved.parent().unwrap();
        allow(folder, 0o000);
        write(live.clone(), "newer");
        let result = automatic(&host, "g", Reason::Played);
        allow(folder, 0o755);
        result.unwrap();
        let newest = all(&host, "g").unwrap().remove(0);
        assert_ne!(newest.name, first.name);
        write(live.clone(), "worse");
        restore(&host, "g", &newest.name, false).unwrap();
        assert_eq!(fs::read(live).unwrap(), b"newer");
    }

    #[test]
    fn legacy_backups_still_check_totals() {
        let (_tmp, host, root) = fixture();
        let mut first = created(create(&host, "g").unwrap());
        first.checksums = None;
        fs::remove_file(first.path.join(LIST)).unwrap();
        write_info(&first).unwrap();
        let live = root.join("g/game/savedata/1");
        write(live.clone(), "current");
        restore(&host, "g", &first.name, false).unwrap();
        assert_eq!(fs::read(&live).unwrap(), b"one");
        fs::remove_file(first.path.join("game/savedata/1")).unwrap();
        assert!(restore(&host, "g", &first.name, false).is_err());
        assert!(live.exists());
    }

    #[test]
    fn restore_can_return_to_empty_locations() {
        let (_tmp, host, root) = fixture();
        let first = created(create(&host, "g").unwrap());
        let one = root.join("g/game/savedata/1");
        let two = root.join("g/prefix/drive_c/users/me/Documents/G/2");
        let three = root.join("g/home/.config/G/3");
        fs::remove_file(&one).unwrap();
        let partial = created(create(&host, "g").unwrap());
        fs::remove_file(&two).unwrap();
        fs::remove_file(&three).unwrap();
        fs::remove_dir(one.parent().unwrap()).unwrap();
        // An unrelated unavailable folder must not be cleared by undo.
        let other = root.join("g/game/other");
        fs::create_dir(&other).unwrap();
        add_folder(&host, "g", &other).unwrap();
        fs::remove_dir(&other).unwrap();
        restore(&host, "g", &first.name, false).unwrap();
        assert!(one.exists() && two.exists() && three.exists());
        let empty = all(&host, "g").unwrap().remove(0);
        assert_eq!(empty.files, 0);
        restore(&host, "g", &partial.name, true).unwrap();
        assert!(!one.exists() && two.exists() && three.exists());
        write(other.join("new"), "keep");
        restore(&host, "g", &empty.name, true).unwrap();
        assert!(other.join("new").exists());
        assert!(!one.exists() && !two.exists() && !three.exists());
        assert!(root.join("g/home/.cache/junk").exists());
    }

    #[test]
    fn asks_before_emptying_a_folder() {
        let (_tmp, host, root) = fixture();
        // Without its drive, a mount point is just an empty folder.
        let drive = root.join("drive");
        fs::create_dir(&drive).unwrap();
        add_folder(&host, "g", &drive).unwrap();
        let first = created(create(&host, "g").unwrap());
        // Nothing to ask while there is nothing in it.
        restore(&host, "g", &first.name, false).unwrap();
        let before = all(&host, "g").unwrap().len();

        let (save, live) = (drive.join("save"), root.join("g/game/savedata/1"));
        write(save.clone(), "only here");
        write(live.clone(), "current");
        let error = restore(&host, "g", &first.name, false).unwrap_err();
        assert_eq!(error.downcast::<WouldEmpty>().unwrap().0, [drive]);
        assert_eq!(fs::read(&save).unwrap(), b"only here");
        assert_eq!(fs::read(&live).unwrap(), b"current");
        assert_eq!(all(&host, "g").unwrap().len(), before);

        // The user can still want that, and undo it.
        restore(&host, "g", &first.name, true).unwrap();
        assert!(!save.exists());
        assert_eq!(fs::read(&live).unwrap(), b"one");
        let undo = all(&host, "g").unwrap().remove(0);
        restore(&host, "g", &undo.name, false).unwrap();
        assert_eq!(fs::read(&save).unwrap(), b"only here");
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
        restore(&host, "g", &oldest.name, false).unwrap();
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
        let error = format!("{:#}", restore(&host, "g", &first.name, false).unwrap_err());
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
        assert!(restore(&host, "g", &first.name, false).is_err());
        let one = root.join("g/game/savedata/1");
        assert_eq!(fs::read_to_string(&one).unwrap(), "now");
        add_folder(&host, "g", &root.join("g/game/savedata")).unwrap();
        restore(&host, "g", &first.name, false).unwrap();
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
        restore(&host, "g", &backup.name, false).unwrap();
        assert!(root.join("Other/5").is_file());
        // Without being asked to, nothing is written there.
        remove_folder(&host, "g", &root.join("Other")).unwrap();
        assert!(restore(&host, "g", &backup.name, false).is_err());
    }

    #[test]
    fn added_folders_move_along_with_the_game() {
        let (_tmp, host, root) = fixture();
        let game = root.join("g/prefix/drive_c/GOG Games/G");
        write(game.join("bin/g.exe"), "game");
        write(game.join("bin/mine/1"), "one");
        write(root.join("g/prefix/drive_c/Other/2"), "two");
        write(root.join("Elsewhere/3"), "three");
        fs::remove_dir_all(root.join("g/game")).unwrap();
        let settings = host.config_dir.join("games/g.toml");
        let text = "name='G'\nrunner='wine'\nexe='~/g/prefix/drive_c/GOG Games/G/bin/g.exe'\n\
                    folder='~/g'";
        fs::write(settings, text).unwrap();
        add_folder(&host, "g", &game.join("bin/mine")).unwrap();
        add_folder(&host, "g", &root.join("g/prefix/drive_c/Other")).unwrap();
        add_folder(&host, "g", &root.join("Elsewhere")).unwrap();
        let old = created(create(&host, "g").unwrap());

        fs::create_dir(root.join("hdd")).unwrap();
        crate::gather::gather(&host, "g", &root.join("hdd")).unwrap();
        let new = root.join("hdd/g/prefix/drive_c");
        let saves = [new.join("GOG Games/G/bin/mine/1"), new.join("Other/2")];
        for save in &saves {
            fs::write(save, "new").unwrap();
        }
        let backup = created(create(&host, "g").unwrap());
        assert_eq!(backup.files, old.files);
        for save in &saves {
            fs::write(save, "broken").unwrap();
        }
        restore(&host, "g", &backup.name, false).unwrap();
        for save in &saves {
            assert_eq!(fs::read_to_string(save).unwrap(), "new");
        }
    }

    #[test]
    fn a_backup_from_before_the_game_moved_can_be_restored() {
        let (_tmp, host, root) = fixture();
        write(root.join("g/prefix/drive_c/Other/2"), "two");
        add_folder(&host, "g", &root.join("g/prefix/drive_c/Other")).unwrap();
        let old = created(create(&host, "g").unwrap());
        fs::create_dir(root.join("hdd")).unwrap();
        crate::gather::gather(&host, "g", &root.join("hdd")).unwrap();
        let save = root.join("hdd/g/prefix/drive_c/Other/2");
        fs::write(&save, "broken").unwrap();
        restore(&host, "g", &old.name, false).unwrap();
        assert_eq!(fs::read_to_string(&save).unwrap(), "two");
        assert!(!root.join("g").exists());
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
            Place::InPrefix("drive_c/a".into()),
        ] {
            assert_eq!(Place::parse(&place.inside()).unwrap(), place);
        }
    }
}
