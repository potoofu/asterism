//! Putting everything that belongs to a game into one folder:
//!
//! ```text
//! <parent>/<id>/game
//! <parent>/<id>/home
//! <parent>/<id>/prefix
//! <parent>/<id>/extras
//! ```
//!
//! A game that was installed on drive C stays there, and `game` is a link to it.
//! The other way around, some games notice the link on drive C and refuse to
//! update themselves. Versions up to 0.7.2 did that, so `installed_at` finds
//! those games, and `gather` puts them back.

use crate::backup;
use crate::config::{Game, Runner};
use crate::host::Host;
use crate::launch;
use crate::library::{Library, put, put_list};
use crate::moves::{Moves, Step, delete_record, is_copy, places, record_path};
use crate::paths::real;
use crate::sandbox;
use crate::without_steam;
use anyhow::{Context, Result, anyhow, bail};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use toml_edit::Item;

/// Whether the game, home and prefix are already next to each other.
pub fn is_gathered(host: &Host, game: &Game) -> bool {
    let inside = launch::data_dir(host, game).join("game");
    let Some(exe) = game.exe.as_ref().map(|e| host.expand(e)) else {
        return false;
    };
    // The settings can also name the game by way of a link. But if `game` is a
    // link that the user made, the game is somewhere else.
    let ours = !inside.is_symlink() || is_shortcut(&inside);
    let is_inside = exe.starts_with(&inside) || ours && real(&exe).starts_with(real(&inside));
    game.prefix.is_none() && is_inside
}

/// Whether this is the link from `game` to a game on drive C.
pub(crate) fn is_shortcut(path: &Path) -> bool {
    std::fs::read_link(path).is_ok_and(|target| target.starts_with("prefix"))
}

/// Remove the link to a game on drive C if that is gone.
pub(crate) fn remove_dead_link(data: &Path) {
    let link = data.join("game");
    if is_shortcut(&link) && !link.exists() {
        let _ = std::fs::remove_file(link);
    }
}

/// Whether moving a game was stopped in the middle, for example by a power cut.
pub fn is_interrupted(host: &Host, id: &str) -> bool {
    record_path(host, id).exists()
}

/// Give up a move that was interrupted. The files stay where they are.
pub(crate) fn forget(host: &Host, id: &str) -> Result<()> {
    delete_record(&record_path(host, id))
}

/// The folders where files of a game may be if moving it was interrupted.
pub fn scattered(host: &Host, id: &str) -> Vec<PathBuf> {
    let Ok(Some(moves)) = Moves::read(host, id) else {
        return Vec::new();
    };
    let mut folders = vec![moves.parent.join(id)];
    folders.extend(moves.old);
    for step in moves.steps {
        if let Step::Moved { from, to, .. } = step {
            for path in [from, to] {
                if !folders.iter().any(|f| path.starts_with(f)) {
                    folders.push(path);
                }
            }
        }
    }
    folders
}

/// Until a move is finished, a game's files can be in two places, so nothing may
/// use or delete them. Moving the game again finishes it.
pub(crate) fn check_finished(host: &Host, id: &str) -> Result<()> {
    if is_interrupted(host, id) {
        bail!(
            "moving this game to another folder isn't finished. If it was interrupted, finish it \
             in the game's Storage tab, or with: asterism gather {id}"
        );
    }
    Ok(())
}

/// Whether the game itself is in this folder. Its settings can name it by way of
/// a link, and an update that failed can leave no program or not even a folder.
pub(crate) fn holds_game(host: &Host, game: &Game, folder: &Path) -> bool {
    let Some(exe) = game.exe.as_ref().map(|e| host.expand(e)) else {
        return false;
    };
    let mut places = vec![real(&exe)];
    places.extend(exe.parent().map(real));
    places.push(exe);
    let real_folder = real(folder);
    places
        .iter()
        .any(|p| p.starts_with(folder) || p.starts_with(&real_folder))
}

/// Where on drive C a game was installed, if Asterism has moved it out and left
/// a link there.
pub fn installed_at(host: &Host, game: &Game) -> Option<PathBuf> {
    let root = game_root(host, game).ok()??;
    let prefix = real(&launch::prefix_dir(host, game));
    if !is_on_c(&prefix, &root) {
        return old_links(&prefix, &root).into_iter().next();
    }
    // Only the settings may still be wrong.
    let shortcut = launch::data_dir(host, game).join("game");
    let exe = host.expand(game.exe.as_ref()?);
    (is_shortcut(&shortcut) && exe.starts_with(shortcut)).then_some(root)
}

/// Whether a prefix without the game in it is possible.
pub(crate) fn can_leave_prefix(host: &Host, game: &Game) -> bool {
    let prefix = real(&launch::prefix_dir(host, game));
    matches!(game_root(host, game), Ok(Some(root)) if !is_on_c(&prefix, &root))
}

fn is_on_c(prefix: &Path, root: &Path) -> bool {
    drives(prefix).iter().any(|drive| root.starts_with(drive))
}

/// The links that versions up to 0.7.2 left on drive C. There is only one, unless
/// somebody has made another one just like it. All others are not ours: the
/// user, the game or its setup program may have made them.
fn old_links(prefix: &Path, root: &Path) -> Vec<PathBuf> {
    if prefix.with_file_name("game") != root {
        return Vec::new();
    }
    // Games can write here, so only go into real folders.
    let is_folder = |p: &PathBuf| p.symlink_metadata().is_ok_and(|m| m.is_dir());
    let entries = |folder: &PathBuf| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|e| e.path()).collect()
    };
    let mut found = Vec::new();
    for drive in drives(prefix) {
        if real(&drive) == drive {
            let top = entries(&drive);
            let shared = top.iter().filter(|p| is_folder(p) && is_shared(p));
            found.extend(shared.flat_map(entries));
            found.extend(top);
        }
    }
    found.retain(|link| {
        let up = link
            .strip_prefix(prefix)
            .map_or(0, |p| p.components().count());
        let target: PathBuf = std::iter::repeat_n("..", up).chain(["game"]).collect();
        std::fs::read_link(link).is_ok_and(|t| t == target)
    });
    found.sort();
    found
}

/// The folder on drive C where a game belongs, relative to the prefix.
fn place_on_c(prefix: &Path, root: &Path) -> Result<Option<PathBuf>> {
    let inside = |path: &Path| Ok(Some(path.strip_prefix(prefix)?.into()));
    if is_on_c(prefix, root) {
        return inside(root);
    }
    match &old_links(prefix, root)[..] {
        [] => Ok(None),
        [link] => inside(link),
        links => {
            let names = links.iter().map(|l| format!("\n{}", l.display()));
            bail!(
                "more than one link leads to this game, so it isn't clear where it was \
                 installed. Delete the wrong ones first:{}",
                names.collect::<String>()
            )
        }
    }
}

/// A good parent folder for a game: the configured one, or else where the game
/// already is, so that nothing big has to move between drives.
pub fn suggest_parent(host: &Host, id: &str) -> Result<PathBuf> {
    if let Some(moves) = Moves::read(host, id)? {
        // Where it was going.
        return Ok(moves.parent);
    }
    let game = Library::new(host).get(id)?;
    if is_gathered(host, &game)
        && let Some(parent) = launch::data_dir(host, &game).parent()
    {
        return Ok(parent.into());
    }
    let root = game_root(host, &game)?;
    let root = root.filter(|r| !r.starts_with(real(&launch::prefix_dir(host, &game))));
    parent_for(host, root.as_deref())
}

pub fn parent_for(host: &Host, game_folder: Option<&Path>) -> Result<PathBuf> {
    let library = Library::new(host);
    match game_folder.and_then(Path::parent) {
        Some(parent) if library.global()?.folder.is_none() => Ok(parent.into()),
        _ => library.games_folder(),
    }
}

/// What `gather` has done.
#[derive(Debug)]
pub struct Moved {
    /// Where everything is now
    pub folder: PathBuf,
    /// Part of a copy may be left in this folder: an earlier move there was
    /// interrupted, and its drive was gone when that was undone.
    pub copy_in: Option<PathBuf>,
}

/// Move everything into `<parent>/<id>` and update the game's file. If any
/// step fails, the steps before it are undone. If it is interrupted, the next
/// call undoes them first.
pub fn gather(host: &Host, id: &str, parent: &Path) -> Result<Moved> {
    move_game(host, id, parent, true)
}

/// With `split`, the game, its home and its prefix get a subfolder each, except
/// that a game on drive C stays there and gets a link.
/// Otherwise a prefix with a game in it moves in one piece. If they are apart,
/// they get subfolders anyway.
pub fn move_game(host: &Host, id: &str, parent: &Path, split: bool) -> Result<Moved> {
    // One after the other: they may share a drive, and the checks below only
    // know where the other games are while those stay there.
    static MOVING: Mutex<()> = Mutex::new(());
    let _moving = MOVING.lock().unwrap_or_else(|e| e.into_inner());
    let library = Library::new(host);
    let game = library.get(id)?;
    if game.runner == Runner::Steam {
        bail!("Steam manages the files of this game");
    }
    let _lock = launch::lock_out_unfinished(host, id)?;
    // Again, because another process may just have moved it.
    let game = library.get(id)?;
    let mut copy_in = None;
    if let Some(mut moves) = Moves::read(host, id)? {
        moves
            .recover(&game, &library.path(id)?)
            .context("moving this game was interrupted, and can't go on yet")?;
        if let Some(folder) = &moves.copy_in
            && folder
                .symlink_metadata()
                .is_err_and(|e| e.kind() == ErrorKind::NotFound)
            && host
                .expand(parent)
                .canonicalize()
                .is_ok_and(|p| p == moves.parent)
        {
            // A drive can leave an empty folder when it is disconnected. What is
            // moved into that is hidden as soon as the drive is back.
            let error = anyhow!(
                "{} is gone, so its drive is probably not connected. The game stays where it was. \
                 To move it, connect the drive and try again, or choose another folder",
                folder.display()
            );
            return Err(with_copy_text(error, Some(folder)));
        }
        copy_in = moves.copy_in;
    }
    match move_files(host, &library, &game, parent, split) {
        Ok(folder) => Ok(Moved { folder, copy_in }),
        Err(e) => Err(with_copy_text(e, copy_in.as_deref())),
    }
}

/// The record of the move is gone by then, so this is the only time to say it.
fn with_copy_text(error: anyhow::Error, copy_in: Option<&Path>) -> anyhow::Error {
    match copy_in {
        Some(folder) => anyhow!("{error:#}.\n\n{}", copy_text(folder)),
        None => error,
    }
}

/// What to tell about `Moved::copy_in`.
pub fn copy_text(folder: &Path) -> String {
    format!(
        "A move of this game was interrupted while a drive was gone. Part of a copy may be left \
         in {}. If you can't find that folder, look again once the drive is connected",
        folder.display()
    )
}

/// The part of `move_game` after the checks for other moves. Returns the folder
/// where everything is now.
fn move_files(
    host: &Host,
    library: &Library,
    game: &Game,
    parent: &Path,
    split: bool,
) -> Result<PathBuf> {
    let id = &game.id;
    let folder = game_root(host, game)?;
    if folder.is_some_and(|f| without_steam::is_steams(host, &f)) {
        bail!("Steam manages the files of this game");
    }

    let parent = host.expand(parent);
    if !parent.is_absolute() {
        bail!("{} is not an absolute path", parent.display());
    }
    // Any other problem with it is found below.
    if parent != host.data_dir.join("games")
        && parent
            .metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        bail!(
            "the folder {} isn't there. If it is on another drive, connect that",
            parent.display()
        );
    }
    if parent != host.data_dir.join("games") {
        sandbox::check_path(host, &parent, false)?;
    } else {
        std::fs::create_dir_all(&parent)?;
    }
    let parent = parent.canonicalize()?;
    let base = parent.join(id);
    let data = real(&launch::data_dir(host, game));
    let prefix = real(&launch::prefix_dir(host, game));
    let has_prefix = match game.runner {
        Runner::Native => false,
        // A folder chosen by hand may be something else, or not used yet.
        _ => game.prefix.is_none() || drives(&prefix).iter().any(|d| d.is_dir()),
    };
    let root = game_root(host, game)?;
    let split = split || !in_one_piece(host, game, &prefix, has_prefix);
    let on_c = match &root {
        Some(root) if has_prefix => place_on_c(&prefix, root)?,
        _ => None,
    };
    let shortcut = data.join("game");

    let (home, mut extras) = (data.join("home"), data.join("extras"));
    if game.prefix.is_some() && has_prefix && !extras.exists() {
        // Somebody may have put them there.
        extras = prefix.join("extras");
    }
    let mut sources = Vec::new();
    if split {
        sources.extend([home.clone(), extras.clone()]);
        sources.extend(root.clone());
    } else if !has_prefix {
        sources.extend(root.clone());
    }
    if has_prefix {
        sources.push(prefix.clone());
    }
    sources.retain(|s| s.exists());
    check_sources(host, library, id, &sources, &base)?;
    if let Some(root) = &root
        && [&home, &prefix].iter().any(|p| p.starts_with(root))
    {
        bail!("the prefix or private home is inside the game's own folder; move it out first");
    }
    let in_the_way = sources.contains(&base);
    let mut moves = Moves {
        record: record_path(host, id),
        parent: parent.clone(),
        old: split.then(|| data.clone()),
        before: places(game),
        ..Default::default()
    };
    if is_shortcut(&shortcut) {
        moves.shortcut = Some((shortcut.clone(), real(&shortcut)));
    }
    // The folder of the game itself, once it is known.
    let mut folder = None;
    let result = (|| {
        if split {
            if in_the_way {
                // Turn "foo" into "foo/game" by way of another name.
                moves.run(&base, &parent.join(format!(".{id}-moving")))?;
            }
            if !base.exists() {
                moves.create(&base)?;
            }
            moves.run(&home, &base.join("home"))?;
            moves.run(&moves.apply(&extras), &base.join("extras"))?;
            if has_prefix {
                moves.run(&moves.apply(&prefix), &base.join("prefix"))?;
            }
            if let Some(root) = &root {
                // It may have moved along with the prefix.
                let from = moves.apply(root);
                let to = base.join("game");
                match &on_c {
                    Some(place) => {
                        // Relative, so the common folder itself can be moved.
                        let place = Path::new("prefix").join(place);
                        let there = base.join(&place);
                        if from != there {
                            let above = there.parent().map(real).unwrap_or_default();
                            if !above.starts_with(real(&base)) {
                                bail!("{} leads out of the prefix", above.display());
                            }
                            if there.is_symlink() {
                                moves.unlink(&there)?;
                            }
                            moves.run(&from, &there)?;
                        }
                        if !is_shortcut(&to) || real(&to) != there {
                            if is_shortcut(&to) {
                                // It led to where the game was before.
                                moves.unlink(&to)?;
                            }
                            moves.link(&place, &to)?;
                        }
                        folder = Some(there);
                    }
                    None => {
                        if is_shortcut(&to) {
                            moves.unlink(&to)?;
                        }
                        moves.run(&from, &to)?;
                        if let Ok(inside) = from.strip_prefix(base.join("prefix")) {
                            // Next to drive C. The registry and shortcuts still
                            // name the old place.
                            let up = inside.components().count();
                            let up = std::iter::repeat_n("..", up);
                            let target: PathBuf = up.chain(["game"]).collect();
                            moves.link(&target, &from)?;
                        }
                        folder = Some(to);
                    }
                }
            }
        } else if let Some(whole) = sources.first() {
            moves.run(whole, &base)?;
        }
        if has_prefix {
            let prefix = moves.apply(&prefix);
            fix_links(&mut moves, &prefix)?;
        }
        let base = split.then_some(&base);
        update_file(host, library, game, base, folder.as_deref(), &mut moves)
    })();
    if let Err(e) = result {
        return Err(match moves.undo() {
            Ok(()) => with_copy_text(e.context("nothing was moved"), moves.copy_in.as_deref()),
            Err(undo) => e.context(format!("could not move everything back: {undo:#}")),
        });
    }
    moves.finish(&library.path(id)?)?;
    Ok(base)
}

/// Whether a single folder has everything but the private home.
fn in_one_piece(host: &Host, game: &Game, prefix: &Path, has_prefix: bool) -> bool {
    let exe = game.exe.as_ref().map(|e| real(&host.expand(e)));
    !has_prefix && game.prefix.is_none() || exe.is_some_and(|e| has_prefix && e.starts_with(prefix))
}

/// Where a prefix can have its drive C. Some Proton versions use a subfolder.
fn drives(prefix: &Path) -> [PathBuf; 2] {
    [prefix.join("drive_c"), prefix.join("pfx/drive_c")]
}

/// The folder that holds the whole game, or `None` if it should stay put.
fn game_root(host: &Host, game: &Game) -> Result<Option<PathBuf>> {
    let Some(exe) = game.exe.as_ref().map(|e| host.expand(e)) else {
        return Ok(None);
    };
    let folder = exe.parent().context("`exe` has no parent directory")?;
    let folder = launch::real_folder(host, game, folder)?;
    if folder.starts_with("/usr")
        || folder.starts_with(real(&launch::data_dir(host, game)).join("home"))
    {
        return Ok(None);
    }
    let prefix = real(&launch::prefix_dir(host, game));
    for drive in drives(&prefix) {
        if let Ok(inside) = folder.strip_prefix(&drive) {
            return Ok(installed_root(inside).map(|r| drive.join(r)));
        }
    }
    if let Ok(inside) = folder.strip_prefix(&prefix) {
        // Next to drive C, which is common with Lutris. Without a folder of its
        // own, the game can't be told apart from the prefix.
        return Ok(inside.components().next().map(|first| prefix.join(first)));
    }
    Ok(Some(match &game.dir {
        Some(dir) => host.expand(dir).canonicalize().context("game `dir`")?,
        None => folder,
    }))
}

/// Folders on drive C that have a folder for each game.
fn is_shared(folder: &Path) -> bool {
    const SHARED: &[&str] = &["games", "gog games", "program files", "program files (x86)"];
    let name = folder.file_name().unwrap_or_default();
    SHARED.contains(&&*name.to_string_lossy().to_lowercase())
}

/// `Program Files/Foo/bin` -> `Program Files/Foo`
fn installed_root(folder: &Path) -> Option<PathBuf> {
    const KEEP: &[&str] = &["programdata", "users", "windows"];
    let mut parts = folder.components();
    let first = parts.next()?.as_os_str();
    let lower = first.to_string_lossy().to_lowercase();
    if KEEP.contains(&lower.as_str()) {
        return None;
    }
    if is_shared(first.as_ref()) {
        return Some(Path::new(first).join(parts.next()?));
    }
    Some(first.into())
}

/// Refuse anything where moving could break something else.
fn check_sources(
    host: &Host,
    library: &Library,
    id: &str,
    sources: &[PathBuf],
    base: &Path,
) -> Result<()> {
    for source in sources {
        sandbox::check_path(host, source, true)?;
        if let Some(program) = user_of(source) {
            bail!("{program} is still using {}", source.display());
        }
        let steam = Component::Normal("steamapps".as_ref());
        if source.components().any(|c| c == steam) {
            bail!("{} belongs to Steam", source.display());
        }
        if base != source && base.starts_with(source) {
            bail!("choose a folder outside of {}", source.display());
        }
        for (other_id, other) in library.all()? {
            let Ok(other) = other else { continue };
            if other_id == id {
                continue;
            }
            let paths = [&other.exe, &other.dir, &other.prefix, &other.folder];
            if paths
                .into_iter()
                .flatten()
                .any(|p| real(&host.expand(p)).starts_with(source))
            {
                bail!("{} is also used by '{}'", source.display(), other.name);
            }
        }
    }
    let ours = sources.iter().any(|s| s == base || s.starts_with(base));
    let empty = std::fs::read_dir(base).map_or(true, |mut d| d.next().is_none());
    if !ours && !empty {
        let entries = std::fs::read_dir(base).into_iter().flatten().flatten();
        if let Some(left) = entries.map(|e| e.path()).find(|p| is_copy(p)) {
            bail!(
                "{} seems to be part of a copy from a move that was interrupted. Move it somewhere \
                 else, then try again. Keep it until you are sure that the game has all of its \
                 files",
                left.display()
            );
        }
        bail!(
            "{} already exists and holds other files. Choose another folder, or move them \
             somewhere else first",
            base.display()
        );
    }
    Ok(())
}

/// The name of a program that works in a folder or uses it as its prefix. Our
/// own lock doesn't know about games that another launcher has started.
fn user_of(folder: &Path) -> Option<String> {
    let processes = std::fs::read_dir("/proc").ok()?.flatten();
    processes.map(|p| p.path()).find_map(|process| {
        // Those of other users can't be read, and don't matter.
        let current = std::fs::read_link(process.join("cwd")).ok();
        let variables = std::fs::read(process.join("environ")).unwrap_or_default();
        let prefix = variables
            .split(|byte| *byte == 0)
            .find_map(|v| v.strip_prefix(b"WINEPREFIX="));
        let prefix = prefix.map(|p| real(Path::new(OsStr::from_bytes(p))));
        let used = [current, prefix]
            .into_iter()
            .flatten()
            .any(|path| path.starts_with(folder));
        let name = || std::fs::read_to_string(process.join("comm")).unwrap_or_default();
        used.then(|| name().trim().to_string())
    })
}

/// The folders with saves that the user has added, for the game as it is now.
/// Those in its own folder are relative to that, which can be another one now.
fn save_folders(host: &Host, old: &Game, new: &Game, moves: &Moves) -> Vec<PathBuf> {
    let old_root = backup::game_folder(host, old).map(|f| real(&f));
    let new_root = backup::game_folder(host, new);
    let folders = old.save_folders.iter().map(|folder| {
        let path = host.expand(folder);
        if path.is_absolute() {
            let moved = moves.apply(&path);
            // Leave "~/..." as it was written, unless it moved.
            return if moved == path { folder.clone() } else { moved };
        }
        let (Some(old_root), Some(new_root)) = (&old_root, &new_root) else {
            return folder.clone();
        };
        let moved = moves.apply(&old_root.join(folder));
        moved
            .strip_prefix(new_root)
            .map_or(folder.clone(), PathBuf::from)
    });
    folders.collect()
}

/// `base` is the common folder, if there are subfolders now, and `folder` that
/// of the game itself.
fn update_file(
    host: &Host,
    library: &Library,
    game: &Game,
    base: Option<&PathBuf>,
    folder: Option<&Path>,
    moves: &mut Moves,
) -> Result<()> {
    let text = |p: &Path| -> Result<String> {
        Ok(p.to_str().context("a path is not valid UTF-8")?.into())
    };
    // Read again, because the user may have changed settings during the move.
    let game = &library.get(&game.id)?;
    // Resolve before looking: the old path may have contained links.
    let exe = game.exe.as_ref().map(|e| host.expand(e));
    let exe = exe.map(|e| moves.apply(&real(&e)));
    library.edit(&game.id, |doc| {
        let table = doc.as_table_mut();
        if let Some(exe) = &exe {
            put(table, "exe", text(exe)?);
        }
        if let (Some(exe), Some(folder)) = (&exe, folder) {
            if exe.parent() == Some(folder) {
                table.remove("dir");
            } else if exe.starts_with(folder) {
                put(table, "dir", text(folder)?);
            }
        }
        if let Some(base) = base {
            table.remove("prefix");
            if *base == launch::default_data_dir(host, &game.id) {
                table.remove("folder");
            } else {
                put(table, "folder", text(base)?);
            }
        } else {
            for (key, old) in [("prefix", &game.prefix), ("dir", &game.dir)] {
                if let Some(old) = old {
                    put(table, key, text(&moves.apply(&real(&host.expand(old))))?);
                }
            }
        }
        if let Some(sandbox) = table.get_mut("sandbox").and_then(Item::as_table_like_mut) {
            let own = &game.settings.sandbox;
            for (key, list) in [("read", &own.read), ("write", &own.write)] {
                let moved = list.iter().map(|p| {
                    let new = moves.apply(&host.expand(p));
                    // Leave "~/..." as it was written, unless it moved.
                    if new == host.expand(p) {
                        text(p)
                    } else {
                        text(&new)
                    }
                });
                put_list(sandbox, key, moved.collect::<Result<_>>()?);
            }
        }
        let new = Game::parse(&game.id, &doc.to_string())?;
        let folders = save_folders(host, game, &new, moves);
        let folders = folders.iter().map(|f| text(f)).collect::<Result<_>>()?;
        put_list(doc.as_table_mut(), "save_folders", folders);
        moves.after = Some(places(&new));
        moves.save()
    })?;
    moves.saved = true;
    // Without this, `recover` can still tell by the settings.
    let _ = moves.save();
    Ok(())
}

/// Prefixes can have links with a full path to one of their own folders,
/// such as the one from Proton's user name to Wine's. Without this, games
/// would no longer find their saves.
fn fix_links(moves: &mut Moves, prefix: &Path) -> Result<()> {
    // Games can write here, so never go through a link.
    let is_folder = |p: &PathBuf| p.symlink_metadata().is_ok_and(|m| m.is_dir());
    let mut folders = vec![prefix.to_path_buf(), prefix.join("pfx")];
    folders.retain(is_folder);
    for folder in folders.clone() {
        folders.push(folder.join("dosdevices"));
        let users = folder.join("drive_c/users");
        if is_folder(&folder.join("drive_c")) && is_folder(&users) {
            let entries = std::fs::read_dir(&users)?.flatten();
            folders.extend(entries.map(|e| e.path()));
            folders.push(users);
        }
    }
    folders.retain(is_folder);
    for folder in folders {
        for link in std::fs::read_dir(&folder)?.flatten().map(|e| e.path()) {
            let Ok(old) = std::fs::read_link(&link) else {
                continue;
            };
            let real = real(&old);
            let new = moves.apply(&real);
            if old.is_relative() || new == real {
                continue;
            }
            // Short if it is a neighbor, so that it survives the next move.
            let new = match new.file_name() {
                Some(name) if new.parent() == Some(&folder) => name.into(),
                _ => new,
            };
            moves.unlink(&link)?;
            moves.link(&new, &link)?;
        }
    }
    Ok(())
}

/// Space taken by everything in a folder. Links are not followed.
pub fn disk_usage(path: &Path) -> u64 {
    let Ok(info) = path.symlink_metadata() else {
        return 0;
    };
    let mut total = std::os::unix::fs::MetadataExt::blocks(&info) * 512;
    if info.is_dir() {
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            total += disk_usage(&entry.path());
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moves::testing::{ACROSS_DRIVES, stop_after};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    struct Fixture {
        tmp: tempfile::TempDir,
        host: Host,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"]
            .map(|k| (k.into(), tmp.path().join("u").display().to_string()));
        fs::create_dir(tmp.path().join("u")).unwrap();
        let host = Host::from_env(env.into()).unwrap();
        fs::create_dir_all(host.config_dir.join("games")).unwrap();
        Fixture { tmp, host }
    }

    impl Fixture {
        fn at(&self, path: &str) -> PathBuf {
            self.tmp.path().canonicalize().unwrap().join(path)
        }
        fn file(&self, path: &str) -> PathBuf {
            let path = self.at(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "x").unwrap();
            path
        }
        fn game(&self, id: &str, text: &str) {
            let text = text.replace("$T", self.at("").to_str().unwrap().trim_end_matches('/'));
            let text = format!("# mine\nname = 'G'\n{text}");
            fs::write(self.host.config_dir.join(format!("games/{id}.toml")), text).unwrap();
        }
        fn get(&self, id: &str) -> Game {
            Library::new(&self.host).get(id).unwrap()
        }
    }

    #[test]
    fn turns_a_game_folder_into_the_common_folder() {
        let f = fixture();
        f.file("ssd/foo/bin/g.exe");
        f.file("ssd/foo/data.pak");
        f.file("u/.local/share/asterism/games/foo/home/save");
        f.file("u/.local/share/asterism/games/foo/extras/Manual/m.pdf");
        f.file("u/.local/share/asterism/games/foo/prefix/drive_c/x");
        f.game("foo", "runner='wine'\nexe='$T/ssd/foo/bin/g.exe'\ndir='$T/ssd/foo'\n[sandbox]\nread=['$T/ssd/foo/mods','~/m']");
        let parent = suggest_parent(&f.host, "foo").unwrap();
        assert_eq!(parent, f.at("ssd"));
        assert!(!is_gathered(&f.host, &f.get("foo")));
        gather(&f.host, "foo", &parent).unwrap();
        for file in [
            "game/bin/g.exe",
            "game/data.pak",
            "home/save",
            "extras/Manual/m.pdf",
            "prefix/drive_c/x",
        ] {
            assert!(f.at("ssd/foo").join(file).is_file(), "{file}");
        }
        assert_eq!(fs::read_dir(f.at("ssd")).unwrap().count(), 1);
        assert!(!launch::default_data_dir(&f.host, "foo").exists());
        let game = f.get("foo");
        assert!(is_gathered(&f.host, &game));
        assert_eq!(game.exe, Some(f.at("ssd/foo/game/bin/g.exe")));
        assert_eq!(game.dir, Some(f.at("ssd/foo/game")));
        let mods = f.at("ssd/foo/game/mods");
        assert_eq!(game.settings.sandbox.read, [mods, "~/m".into()]);
        // Doing it again changes nothing.
        gather(&f.host, "foo", &parent).unwrap();
        assert_eq!(f.get("foo").exe, game.exe);
    }

    const ON_C: &str = "prefix/drive_c/GOG Games/Foo";

    /// A game that a setup program has put on drive C.
    fn installed(f: &Fixture) {
        f.file("ssd/foo/prefix/drive_c/GOG Games/Foo/bin/g.exe");
        f.file("ssd/foo/home/save");
        f.game("foo", "runner='proton'\nfolder='$T/ssd/foo'\nexe='$T/ssd/foo/prefix/drive_c/GOG Games/Foo/bin/g.exe'");
    }

    /// The same, as versions up to 0.7.2 left it: with the link on drive C.
    fn moved_out(f: &Fixture) {
        f.file("ssd/foo/game/bin/g.exe");
        f.file("ssd/foo/home/save");
        f.file("ssd/foo/prefix/drive_c/GOG Games/other");
        symlink("../../../game", f.at("ssd/foo").join(ON_C)).unwrap();
        f.game("foo", "runner='proton'\nfolder='$T/ssd/foo'\nexe='$T/ssd/foo/game/bin/g.exe'\ndir='$T/ssd/foo/game'");
    }

    /// The game is really on drive C, and `game` leads there.
    fn assert_on_c(f: &Fixture, base: &str) {
        let base = f.at(base);
        let place = base.join(ON_C);
        // No link on the way: some games refuse to update themselves then.
        assert_eq!(place.canonicalize().unwrap(), place);
        assert!(place.join("bin/g.exe").is_file());
        assert_eq!(fs::read_link(base.join("game")).unwrap(), Path::new(ON_C));
        assert!(base.join("home/save").is_file());
        let game = f.get("foo");
        assert_eq!(game.exe, Some(place.join("bin/g.exe")));
        assert_eq!(game.dir, Some(place));
        assert!(is_gathered(&f.host, &game));
        assert_eq!(installed_at(&f.host, &game), None);
    }

    #[test]
    fn an_installed_game_stays_on_drive_c() {
        let f = fixture();
        installed(&f);
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_on_c(&f, "ssd/foo");
        // Doing it again changes nothing, and it can move on.
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_on_c(&f, "ssd/foo");
        fs::create_dir(f.at("hdd")).unwrap();
        gather(&f.host, "foo", &f.at("hdd")).unwrap();
        assert_on_c(&f, "hdd/foo");
        assert!(f.at("ssd/foo").symlink_metadata().is_err());
    }

    #[test]
    fn puts_a_game_back_on_drive_c() {
        let f = fixture();
        moved_out(&f);
        assert_eq!(
            installed_at(&f.host, &f.get("foo")),
            Some(f.at("ssd/foo").join(ON_C))
        );
        // Not into a folder in its own folder.
        let parent = suggest_parent(&f.host, "foo").unwrap();
        assert_eq!(parent, f.at("ssd"));
        gather(&f.host, "foo", &parent).unwrap();
        assert_on_c(&f, "ssd/foo");
        assert!(f.at("ssd/foo/prefix/drive_c/GOG Games/other").is_file());

        // Also while it moves to another place.
        let f = fixture();
        moved_out(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        gather(&f.host, "foo", &f.at("hdd")).unwrap();
        assert_on_c(&f, "hdd/foo");
        assert!(f.at("ssd/foo").symlink_metadata().is_err());
    }

    #[test]
    fn a_failure_brings_the_link_on_drive_c_back() {
        for to in ["ssd", "hdd"] {
            let f = fixture();
            moved_out(&f);
            fs::create_dir(f.at("hdd")).unwrap();
            let block = f.host.config_dir.join("games/foo.toml.tmp");
            fs::create_dir(&block).unwrap();
            let error = format!("{:#}", gather(&f.host, "foo", &f.at(to)).unwrap_err());
            assert!(error.contains("nothing was moved"), "{error}");
            let link = f.at("ssd/foo").join(ON_C);
            assert_eq!(fs::read_link(&link).unwrap(), Path::new("../../../game"));
            assert!(link.join("bin/g.exe").is_file());
            assert!(!f.at("ssd/foo/game").is_symlink());
            assert_eq!(fs::read_dir(f.at("hdd")).unwrap().count(), 0);
            // Nothing is in the way of trying again.
            fs::remove_dir(&block).unwrap();
            gather(&f.host, "foo", &f.at(to)).unwrap();
            assert_on_c(&f, &format!("{to}/foo"));
        }
    }

    #[test]
    fn a_read_only_folder_can_go_to_another_drive() {
        use std::os::unix::fs::PermissionsExt;
        let read_only = |path: &Path| {
            fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
        };
        ACROSS_DRIVES.set(true);
        let f = fixture();
        installed(&f);
        read_only(&f.at("ssd/foo").join(ON_C).join("bin"));
        fs::create_dir(f.at("hdd")).unwrap();
        gather(&f.host, "foo", &f.at("hdd")).unwrap();
        assert_on_c(&f, "hdd/foo");
        assert!(f.at("ssd/foo").symlink_metadata().is_err());
        assert!(!is_interrupted(&f.host, "foo"));
        ACROSS_DRIVES.set(false);
        // So that the test can tidy up.
        let game = f.at("hdd/foo").join(ON_C).join("bin");
        assert_eq!(game.metadata().unwrap().permissions().mode() & 0o777, 0o555);
        fs::set_permissions(&game, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_running_game_is_not_put_back() {
        let f = fixture();
        moved_out(&f);
        let running = launch::lock_out(&f.host, "foo").unwrap();
        gather(&f.host, "foo", &f.at("ssd")).unwrap_err();
        drop(running);
        assert!(!f.at("ssd/foo/game").is_symlink());
        assert!(f.at("ssd/foo").join(ON_C).is_symlink());
    }

    /// Returns false if it was done before that.
    fn stopped_after(steps: usize, f: &Fixture, to: &str) -> bool {
        match stop_after(steps, || gather(&f.host, "foo", &f.at(to))) {
            Some(result) => result.map(|_| false).unwrap(),
            None => true,
        }
    }

    /// Finished in `to`, and nothing is left anywhere else.
    fn assert_finished(f: &Fixture, to: &str, context: &str) {
        assert_on_c(f, &format!("{to}/foo"));
        for (folder, count) in [("ssd", 0), ("hdd", 0), (to, 1)] {
            let names: Vec<_> = fs::read_dir(f.at(folder)).unwrap().flatten().collect();
            assert!(folder == to || names.len() == count, "{context}: {names:?}");
        }
        assert_eq!(fs::read_dir(f.at(to)).unwrap().count(), 1, "{context}");
        let names: Vec<_> = fs::read_dir(f.at(to).join("foo")).unwrap().collect();
        assert_eq!(names.len(), 3, "{context}: {names:?}");
        assert!(!is_interrupted(&f.host, "foo"));
    }

    #[test]
    fn goes_on_after_being_stopped_at_any_step() {
        for (to, drives) in [("ssd", false), ("hdd", false), ("hdd", true)] {
            for steps in 0.. {
                let context = format!("{to} {drives} {steps}");
                let f = fixture();
                moved_out(&f);
                fs::create_dir(f.at("hdd")).unwrap();
                ACROSS_DRIVES.set(drives);
                if !stopped_after(steps, &f, to) {
                    assert!(steps > 5);
                    assert_finished(&f, to, &context);
                    break;
                }
                if is_interrupted(&f.host, "foo") {
                    // Until it is finished, nothing may use or delete the files.
                    assert_eq!(Library::new(&f.host).leftovers("foo").unwrap(), []);
                    assert!(launch::lock_out(&f.host, "foo").is_err());
                    let (global, once) = Default::default();
                    let plan = launch::plan(&f.host, &global, &f.get("foo"), &once);
                    let error = plan.unwrap_err().to_string();
                    assert!(error.contains("isn't finished"), "{error}");
                    // Without another folder, it goes where it was going.
                    let parent = suggest_parent(&f.host, "foo").unwrap();
                    assert_eq!(parent, f.at(to), "{context}");
                }
                gather(&f.host, "foo", &f.at(to)).expect(&context);
                assert_finished(&f, to, &context);
            }
        }
        ACROSS_DRIVES.set(false);
    }

    #[test]
    fn goes_on_after_being_stopped_twice() {
        ACROSS_DRIVES.set(true);
        for first in (0..).step_by(3) {
            let f = fixture();
            moved_out(&f);
            fs::create_dir(f.at("hdd")).unwrap();
            if !stopped_after(first, &f, "hdd") {
                assert!(first > 5);
                break;
            }
            for second in 0.. {
                let context = format!("{first} {second}");
                let f = fixture();
                moved_out(&f);
                fs::create_dir(f.at("hdd")).unwrap();
                assert!(stopped_after(first, &f, "hdd"));
                // This time, somebody wants it to stay where it was.
                let stopped = stopped_after(second, &f, "ssd");
                gather(&f.host, "foo", &f.at("ssd")).expect(&context);
                assert_finished(&f, "ssd", &context);
                if !stopped {
                    break;
                }
            }
        }
        ACROSS_DRIVES.set(false);
    }

    /// Everything is done but deleting the record.
    fn stopped_at_the_end(f: &Fixture) {
        let done = |f: &Fixture| f.get("foo").folder == Some(f.at("hdd/foo"));
        for steps in 0.. {
            assert!(stopped_after(steps, f, "hdd"));
            if done(f) && is_interrupted(&f.host, "foo") {
                break;
            }
            Moves::read(&f.host, "foo").unwrap().map(|mut m| m.undo());
        }
    }

    #[test]
    fn a_finished_move_stays_finished_if_settings_change() {
        let f = fixture();
        moved_out(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        stopped_at_the_end(&f);
        // Until the record says so, only the settings can tell.
        let settings = f.host.config_dir.join("games/foo.toml");
        let text = fs::read_to_string(&settings).unwrap();
        fs::write(&settings, text.replace("g.exe", "other.exe")).unwrap();
        let there = f.at("hdd/foo").join(ON_C).join("bin/g.exe");
        if let Err(e) = gather(&f.host, "foo", &f.at("hdd")) {
            let error = format!("{e:#}");
            assert!(error.contains("settings have changed"), "{error}");
            assert!(there.is_file() && is_interrupted(&f.host, "foo"));
            fs::write(&settings, text).unwrap();
            gather(&f.host, "foo", &f.at("hdd")).unwrap();
        }
        assert!(there.is_file());
        assert!(!is_interrupted(&f.host, "foo"));
    }

    #[test]
    fn looks_at_the_settings_after_waiting_for_the_lock() {
        let f = fixture();
        moved_out(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        let settings = f.host.config_dir.join("games/foo.toml");
        let old = fs::read_to_string(&settings).unwrap();
        stopped_at_the_end(&f);
        // As it is for another process while the first one is still at it.
        let new = fs::read_to_string(&settings).unwrap();
        fs::write(&settings, old).unwrap();
        let lock = launch::lock_out_unfinished(&f.host, "foo").unwrap();
        std::thread::scope(|scope| {
            let other = scope.spawn(|| gather(&f.host, "foo", &f.at("ssd")));
            std::thread::sleep(std::time::Duration::from_millis(60));
            fs::write(&settings, new).unwrap();
            drop(lock);
            // On a busy computer, it may have given up waiting.
            let _ = other.join().unwrap();
        });
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_finished(&f, "ssd", "");
    }

    /// A game on "ssd" that was being copied to "usb". Returns that copy.
    fn stopped_while_copying(f: &Fixture) -> PathBuf {
        f.file("ssd/foo/g");
        fs::create_dir(f.at("usb")).unwrap();
        f.game("foo", "runner='native'\nexe='$T/ssd/foo/g'");
        let mut copy = None;
        ACROSS_DRIVES.set(true);
        for steps in 1..100 {
            let run = || gather(&f.host, "foo", &f.at("usb"));
            assert!(stop_after(steps, run).is_none());
            let entries = fs::read_dir(f.at("usb/foo")).into_iter().flatten();
            let mut paths = entries.flatten().map(|e| e.path());
            copy = paths.find(|p| is_copy(p) && p.to_string_lossy().ends_with("-game"));
            if copy.is_some() {
                break;
            }
        }
        ACROSS_DRIVES.set(false);
        copy.unwrap()
    }

    #[test]
    fn names_what_is_left_of_a_move_to_a_drive_that_was_gone() {
        let f = fixture();
        let copy = stopped_while_copying(&f);
        let error = || format!("{:#}", gather(&f.host, "foo", &f.at("usb")).unwrap_err());
        fs::rename(f.at("usb"), f.at("away")).unwrap();
        let text = error();
        assert!(text.contains("usb isn't there"), "{text}");
        assert!(text.contains("Part of a copy"), "{text}");
        assert!(f.at("ssd/foo/g").is_file() && !is_interrupted(&f.host, "foo"));

        fs::rename(f.at("away"), f.at("usb")).unwrap();
        let text = error();
        assert!(text.contains(copy.to_str().unwrap()), "{text}");
        assert!(f.at("ssd/foo/g").is_file());
        fs::rename(copy, f.at("old")).unwrap();
        gather(&f.host, "foo", &f.at("usb")).unwrap();
        assert!(f.at("usb/foo/game/g").is_file());
    }

    /// The record of the move is gone after that, so nothing else would tell.
    #[test]
    fn mentions_the_copy_also_when_the_game_goes_somewhere_else() {
        // Some drives leave an empty folder when they are disconnected.
        for stays in [false, true] {
            let f = fixture();
            stopped_while_copying(&f);
            fs::rename(f.at("usb"), f.at("away")).unwrap();
            if stays {
                fs::create_dir(f.at("usb")).unwrap();
            }
            fs::create_dir(f.at("hdd")).unwrap();
            let moved = gather(&f.host, "foo", &f.at("hdd")).unwrap();
            assert_eq!(moved.folder, f.at("hdd/foo"));
            assert_eq!(moved.copy_in, Some(f.at("usb/foo")));
            // Only once.
            let moved = gather(&f.host, "foo", &f.at("ssd")).unwrap();
            assert_eq!(moved.copy_in, None);

            // Also if that fails.
            let f = fixture();
            stopped_while_copying(&f);
            fs::rename(f.at("usb"), f.at("away")).unwrap();
            f.file("hdd/foo/other");
            let error = gather(&f.host, "foo", &f.at("hdd")).unwrap_err();
            let error = format!("{error:#}");
            assert!(error.contains("holds other files"), "{error}");
            assert!(error.contains(f.at("usb/foo").to_str().unwrap()), "{error}");
        }
        // Not if the drive is there, as nothing is left then.
        let f = fixture();
        stopped_while_copying(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        let moved = gather(&f.host, "foo", &f.at("hdd")).unwrap();
        assert_eq!(moved.copy_in, None);
        assert!(!f.at("usb/foo").exists());
    }

    /// Undoing it stops at the home then. But by that time, it has already given
    /// up the copy of the game.
    #[test]
    fn mentions_the_copy_also_if_undoing_takes_two_tries() {
        let f = fixture();
        f.file("u/.local/share/asterism/games/foo/home/save");
        let copy = stopped_while_copying(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        fs::rename(f.at("usb"), f.at("away")).unwrap();
        let error = gather(&f.host, "foo", &f.at("hdd")).unwrap_err();
        assert!(format!("{error:#}").contains("connect it"), "{error:#}");
        assert!(is_interrupted(&f.host, "foo"));

        fs::rename(f.at("away"), f.at("usb")).unwrap();
        let moved = gather(&f.host, "foo", &f.at("hdd")).unwrap();
        assert!(f.at("hdd/foo/home/save").is_file() && f.at("hdd/foo/game/g").is_file());
        assert!(copy.exists());
        assert_eq!(moved.copy_in, Some(f.at("usb/foo")));
    }

    /// The game would end up below the drive, and be hidden once that is back.
    #[test]
    fn a_retry_does_not_move_into_the_empty_folder_of_a_drive() {
        let f = fixture();
        stopped_while_copying(&f);
        fs::rename(f.at("usb"), f.at("away")).unwrap();
        fs::create_dir(f.at("usb")).unwrap();
        // Also if it is written in another way.
        std::os::unix::fs::symlink(f.at("usb"), f.at("link")).unwrap();
        let error = gather(&f.host, "foo", &f.at("link")).unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("choose another folder"), "{error}");
        assert!(error.contains("Part of a copy"), "{error}");
        assert_eq!(fs::read_dir(f.at("usb")).unwrap().count(), 0);
        // It can be played where it was.
        assert!(f.at("ssd/foo/g").is_file() && !is_interrupted(&f.host, "foo"));
        assert_eq!(f.get("foo").exe, Some(f.at("ssd/foo/g")));
    }

    /// Nothing is left then, so there is no reason to refuse or to warn.
    #[test]
    fn a_retry_works_if_the_drive_is_back_without_a_copy() {
        let f = fixture();
        f.file("u/.local/share/asterism/games/foo/home/save");
        let copy = stopped_while_copying(&f);
        fs::rename(f.at("usb"), f.at("away")).unwrap();
        gather(&f.host, "foo", &f.at("usb")).unwrap_err();
        assert!(is_interrupted(&f.host, "foo"));
        fs::rename(f.at("away"), f.at("usb")).unwrap();
        fs::remove_dir_all(copy).unwrap();
        let moved = gather(&f.host, "foo", &f.at("usb")).unwrap();
        assert_eq!(moved.copy_in, None);
        assert!(f.at("usb/foo/home/save").is_file() && f.at("usb/foo/game/g").is_file());
    }

    /// Something else can have such a name, and `original` is even complete.
    #[test]
    fn only_a_copy_is_called_a_copy() {
        for (name, expected) in [
            (".asterism-copy-0123456789abcdef-game", true),
            (".asterism-original-0123456789abcdef-game", false),
            (".asterism-trash-0123456789abcdef-game", false),
            (".asterism-copy-0123456789abcdef-", false),
            (".asterism-copy-0123-game", false),
            (".asterism-copy-of-my-saves-and-more", false),
            (".asterism-backup", false),
        ] {
            assert_eq!(is_copy(Path::new(name)), expected, "{name}");
            let f = fixture();
            f.file("ssd/foo/g");
            f.file(&format!("usb/foo/{name}/x"));
            f.game("foo", "runner='native'\nexe='$T/ssd/foo/g'");
            let error = gather(&f.host, "foo", &f.at("usb")).unwrap_err();
            let error = format!("{error:#}").to_lowercase();
            assert!(!error.contains("delete"), "{error}");
            assert_eq!(error.contains(name), expected, "{error}");
        }
    }

    #[test]
    fn a_game_can_be_removed_if_a_drive_is_gone_for_good() {
        let f = fixture();
        moved_out(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        for steps in 0.. {
            assert!(stopped_after(steps, &f, "hdd"));
            if f.at("hdd/foo/prefix").exists() {
                break;
            }
            Moves::read(&f.host, "foo").unwrap().map(|mut m| m.undo());
        }
        fs::remove_dir_all(f.at("hdd")).unwrap();
        let error = format!("{:#}", gather(&f.host, "foo", &f.at("ssd")).unwrap_err());
        assert!(error.contains("remove the game"), "{error}");
        let library = Library::new(&f.host);
        assert_eq!(library.leftovers("foo").unwrap(), []);
        // Not while another process is still moving it.
        let moving = launch::lock_out_unfinished(&f.host, "foo").unwrap();
        library.remove("foo").unwrap_err();
        drop(moving);
        library.remove("foo").unwrap();
        assert!(!is_interrupted(&f.host, "foo"));
        assert!(f.at("ssd/foo/game/bin/g.exe").is_file());
    }

    #[test]
    fn replaces_a_link_to_another_folder() {
        // The game was installed again, in another folder on drive C.
        let f = fixture();
        installed(&f);
        fs::create_dir(f.at("ssd/foo/prefix/drive_c/Old")).unwrap();
        symlink("prefix/drive_c/Old", f.at("ssd/foo/game")).unwrap();
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        let link = fs::read_link(f.at("ssd/foo/game")).unwrap();
        assert_eq!(link, Path::new(ON_C));

        // Or outside of it.
        let f = fixture();
        f.file("other/bin/g.exe");
        f.file("ssd/foo/prefix/drive_c/Old/x");
        symlink("prefix/drive_c/Old", f.at("ssd/foo/game")).unwrap();
        f.game(
            "foo",
            "runner='proton'\nfolder='$T/ssd/foo'\nexe='$T/other/bin/g.exe'\ndir='$T/other'",
        );
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert!(!f.at("ssd/foo/game").is_symlink());
        assert!(f.at("ssd/foo/game/bin/g.exe").is_file());
        assert!(f.at("ssd/foo/prefix/drive_c/Old/x").is_file());
    }

    #[test]
    fn puts_a_game_back_whose_program_was_chosen_on_drive_c() {
        let f = fixture();
        moved_out(&f);
        let exe = format!("$T/ssd/foo/{ON_C}/bin/g.exe");
        f.game(
            "foo",
            &format!("runner='proton'\nfolder='$T/ssd/foo'\nexe='{exe}'\ndir='$T/ssd/foo/game'"),
        );
        let game = f.get("foo");
        let folder = f.at("ssd/foo").join(ON_C).join("bin");
        let real = launch::real_folder(&f.host, &game, &folder).unwrap();
        assert_eq!(real, f.at("ssd/foo/game/bin"));
        assert!(installed_at(&f.host, &game).is_some());
        assert!(is_gathered(&f.host, &game));
        assert_eq!(suggest_parent(&f.host, "foo").unwrap(), f.at("ssd"));
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_on_c(&f, "ssd/foo");
    }

    /// All files, folders and links, and the settings.
    fn everything(f: &Fixture) -> Vec<String> {
        let mut found = vec![
            fs::read_to_string(f.host.config_dir.join("games/foo.toml")).unwrap(),
            is_interrupted(&f.host, "foo").to_string(),
        ];
        let mut folders = vec![f.at("")];
        while let Some(folder) = folders.pop() {
            for path in fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
                let link = fs::read_link(&path);
                found.push(format!("{path:?} {link:?}"));
                // Locks and the like are different after a second attempt.
                if link.is_err() && path.is_dir() && path != f.at("u") {
                    folders.push(path);
                }
            }
        }
        let mut found: Vec<_> = found
            .iter()
            .map(|line| line.replace(f.at("").to_str().unwrap(), "/"))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn an_interruption_makes_no_difference_in_the_end() {
        for (drives, split) in [(false, true), (true, true), (false, false), (true, false)] {
            ACROSS_DRIVES.set(drives);
            let f = fixture();
            from_lutris(&f);
            move_game(&f.host, "foo", &f.at("games"), split).unwrap();
            let expected = everything(&f);
            for steps in 0.. {
                let f = fixture();
                from_lutris(&f);
                let run = || move_game(&f.host, "foo", &f.at("games"), split);
                let stopped = stop_after(steps, run).is_none();
                move_game(&f.host, "foo", &f.at("games"), split).unwrap();
                assert_eq!(everything(&f), expected, "{drives} {split} {steps}");
                if !stopped {
                    assert!(steps > 5);
                    break;
                }
            }
        }
        ACROSS_DRIVES.set(false);
    }

    #[test]
    fn never_deletes_folders_that_only_look_like_its_own() {
        for fails in [false, true] {
            let f = fixture();
            moved_out(&f);
            let names = ["copy", "original", "trash"].map(|what| format!(".asterism-{what}-"));
            let folders = ["ssd/foo", "ssd/foo/prefix/drive_c/GOG Games"];
            let mut keep = Vec::new();
            for (name, folder) in names.iter().flat_map(|n| folders.map(|f| (n, f))) {
                keep.push(f.file(&format!("{folder}/{name}Foo/keep")));
                keep.push(f.file(&format!("{folder}/{name}game/keep")));
            }
            let block = f.host.config_dir.join("games/foo.toml.tmp");
            if fails {
                fs::create_dir(&block).unwrap();
            }
            assert_eq!(gather(&f.host, "foo", &f.at("ssd")).is_err(), fails);
            assert!(f.at("ssd/foo/game/bin/g.exe").is_file());
            for file in keep {
                assert!(file.is_file(), "{fails} {}", file.display());
            }
        }
    }

    #[test]
    fn never_guesses_which_folder_is_right() {
        let f = fixture();
        moved_out(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        let prefix = f.at("hdd/foo/prefix");
        let mut steps = 0;
        while !prefix.exists() {
            let _ = Moves::read(&f.host, "foo").map(|m| m.map(|mut m| m.undo()));
            assert!(stopped_after(steps, &f, "hdd"));
            steps += 1;
        }
        // An older version has started the game, which made a new prefix.
        let new = f.file("ssd/foo/prefix/drive_c/new");
        let error = format!("{:#}", gather(&f.host, "foo", &f.at("hdd")).unwrap_err());
        assert!(error.contains("both exist"), "{error}");
        assert!(new.is_file() && prefix.join("drive_c/GOG Games/other").is_file());
        // An empty one doesn't matter.
        fs::remove_file(&new).unwrap();
        fs::remove_dir(new.parent().unwrap()).unwrap();
        gather(&f.host, "foo", &f.at("hdd")).unwrap();
        assert_finished(&f, "hdd", "");
    }

    #[test]
    fn waits_for_a_drive_that_is_missing() {
        let f = fixture();
        moved_out(&f);
        fs::create_dir(f.at("hdd")).unwrap();
        let mut steps = 0;
        while !f.at("hdd/foo/prefix").exists() {
            let _ = Moves::read(&f.host, "foo").map(|m| m.map(|mut m| m.undo()));
            assert!(stopped_after(steps, &f, "hdd"));
            steps += 1;
        }
        fs::rename(f.at("hdd"), f.at("unplugged")).unwrap();
        let error = format!("{:#}", gather(&f.host, "foo", &f.at("ssd")).unwrap_err());
        assert!(error.contains("connect"), "{error}");
        assert!(is_interrupted(&f.host, "foo"));
        fs::rename(f.at("unplugged"), f.at("hdd")).unwrap();
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_finished(&f, "ssd", "");
    }

    #[test]
    fn folders_named_by_way_of_the_link_move_along() {
        let f = fixture();
        installed(&f);
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        f.file("ssd/foo/game/mods/a");
        let settings = f.host.config_dir.join("games/foo.toml");
        let text = fs::read_to_string(&settings).unwrap();
        let mods = f.at("ssd/foo/game/mods");
        let text = format!("{text}\n[sandbox]\nread=['{}']", mods.display());
        fs::write(settings, text).unwrap();
        fs::create_dir(f.at("hdd")).unwrap();
        gather(&f.host, "foo", &f.at("hdd")).unwrap();
        let read = f.get("foo").settings.sandbox.read;
        assert_eq!(read, [f.at("hdd/foo").join(ON_C).join("mods")]);
    }

    #[test]
    fn only_the_link_that_asterism_made_is_the_place() {
        let f = fixture();
        moved_out(&f);
        let drive = f.at("ssd/foo/prefix/drive_c");
        symlink("GOG Games/Foo", drive.join("Alias")).unwrap();
        symlink(f.at("ssd/foo/game"), drive.join("Direct")).unwrap();
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_on_c(&f, "ssd/foo");
        assert!(drive.join("Alias").is_symlink() && drive.join("Direct").is_symlink());

        // Two of them: nobody can know which one is right.
        let f = fixture();
        moved_out(&f);
        let other = f.at("ssd/foo/prefix/drive_c/Other");
        symlink("../../game", &other).unwrap();
        let error = format!("{:#}", gather(&f.host, "foo", &f.at("ssd")).unwrap_err());
        assert!(
            error.contains("Other") && error.contains("GOG Games/Foo"),
            "{error}"
        );
        assert!(!f.at("ssd/foo/game").is_symlink());
        fs::remove_file(other).unwrap();
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_on_c(&f, "ssd/foo");
    }

    #[test]
    fn does_not_follow_links_that_the_game_has_planted() {
        // Its own folder leads elsewhere now.
        let f = fixture();
        installed(&f);
        let place = f.at("ssd/foo").join(ON_C);
        fs::remove_dir_all(&place).unwrap();
        f.file("u/.ssh/bin/key");
        symlink(f.at("u/.ssh"), &place).unwrap();
        let error = format!("{:#}", gather(&f.host, "foo", &f.at("ssd")).unwrap_err());
        assert!(error.contains("leads out of"), "{error}");
        assert!(f.at("u/.ssh/bin/key").is_file() && !f.at("ssd/foo/game").exists());

        // The folder above the link on drive C leads elsewhere.
        let f = fixture();
        moved_out(&f);
        let above = f.at("ssd/foo/prefix/drive_c/GOG Games");
        fs::remove_dir_all(&above).unwrap();
        fs::create_dir(f.at("u/other")).unwrap();
        symlink(f.at("ssd/foo/game"), f.at("u/other/Foo")).unwrap();
        symlink(f.at("u/other"), &above).unwrap();
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert!(f.at("ssd/foo/game/bin/g.exe").is_file() && f.at("u/other/Foo").is_symlink());
    }

    /// How Lutris often has it: the game next to drive C.
    fn from_lutris(f: &Fixture) -> PathBuf {
        let old = f.at("win/foo");
        f.file("win/foo/Foo/bin/g.exe");
        f.file("win/foo/Foo/data.pak");
        f.file("win/foo/extras/manual.pdf");
        f.file("win/foo/drive_c/users/me/save");
        symlink(&old, old.join("pfx")).unwrap();
        symlink(
            old.join("drive_c/users/me"),
            old.join("drive_c/users/steamuser"),
        )
        .unwrap();
        fs::create_dir_all(old.join("dosdevices")).unwrap();
        symlink("/", old.join("dosdevices/z:")).unwrap();
        fs::create_dir_all(f.at("games")).unwrap();
        f.game(
            "foo",
            "runner='proton'\nexe='$T/win/foo/Foo/bin/g.exe'\nprefix='$T/win/foo/'",
        );
        old
    }

    #[test]
    fn splits_a_prefix_with_a_game_next_to_drive_c() {
        let f = fixture();
        let old = from_lutris(&f);
        move_game(&f.host, "foo", &f.at("games"), true).unwrap();
        let new = f.at("games/foo");
        for file in [
            "game/data.pak",
            "extras/manual.pdf",
            "prefix/drive_c/users/me/save",
        ] {
            assert!(new.join(file).is_file(), "{file}");
        }
        let game = f.get("foo");
        assert_eq!(game.exe, Some(new.join("game/bin/g.exe")));
        assert_eq!(game.dir, Some(new.join("game")));
        assert!(is_gathered(&f.host, &game));
        // The registry still names the old place.
        let left = fs::read_dir(new.join("prefix")).unwrap().flatten();
        let left: Vec<_> = left
            .filter(|e| e.path().join("data.pak").is_file())
            .collect();
        assert_eq!(left.len(), 1);
        assert_eq!(fs::read_link(left[0].path()).unwrap(), Path::new("../game"));
        // Links with a full path were adapted, others not.
        let link = |path: &str| fs::read_link(new.join("prefix").join(path)).unwrap();
        assert_eq!(link("pfx"), new.join("prefix"));
        assert_eq!(link("drive_c/users/steamuser"), Path::new("me"));
        assert_eq!(link("dosdevices/z:"), Path::new("/"));
        assert!(!old.exists() && !old.is_symlink());
    }

    #[test]
    fn moves_a_prefix_in_one_piece() {
        let f = fixture();
        let old = from_lutris(&f);
        move_game(&f.host, "foo", &f.at("games"), false).unwrap();
        let new = f.at("games/foo");
        assert!(!old.exists() && !old.is_symlink());
        assert!(new.join("drive_c/users/steamuser/save").is_file());
        let game = f.get("foo");
        assert_eq!(game.exe, Some(new.join("Foo/bin/g.exe")));
        assert_eq!(game.prefix, Some(new));
        assert_eq!(game.folder, None);
    }

    #[test]
    fn a_prefix_can_become_the_common_folder() {
        let f = fixture();
        let old = from_lutris(&f);
        // A failure also brings back the links.
        let block = f.host.config_dir.join("games/foo.toml.tmp");
        fs::create_dir(&block).unwrap();
        gather(&f.host, "foo", &f.at("win")).unwrap_err();
        let link = fs::read_link(old.join("drive_c/users/steamuser")).unwrap();
        assert_eq!(link, old.join("drive_c/users/me"));
        assert!(old.join("Foo/data.pak").is_file() && !old.join("Foo").is_symlink());
        fs::remove_dir(&block).unwrap();

        gather(&f.host, "foo", &f.at("win")).unwrap();
        assert!(old.join("game/bin/g.exe").is_file());
        assert!(old.join("prefix/drive_c/users/steamuser/save").is_file());
        assert_eq!(fs::read_dir(f.at("win")).unwrap().count(), 1);
    }

    #[test]
    fn a_game_mixed_into_its_prefix_stays_in_it() {
        let f = fixture();
        f.file("win/foo/g.exe");
        f.file("win/foo/drive_c/x");
        fs::create_dir(f.at("games")).unwrap();
        f.game(
            "foo",
            "runner='wine'\nexe='$T/win/foo/g.exe'\nprefix='$T/win/foo'",
        );
        gather(&f.host, "foo", &f.at("games")).unwrap();
        let game = f.get("foo");
        assert_eq!(game.exe, Some(f.at("games/foo/prefix/g.exe")));
        assert_eq!((game.prefix, game.folder), (None, Some(f.at("games/foo"))));
    }

    #[test]
    fn a_failure_puts_everything_back() {
        let f = fixture();
        f.file("ssd/foo/g");
        f.file("u/.local/share/asterism/games/foo/home/save");
        f.file("u/pfx/drive_c/x");
        f.game("foo", "runner='wine'\nexe='$T/ssd/foo/g'\nprefix='~/pfx'");
        // Saving the game's file cannot work while this folder is in the way.
        let block = f.host.config_dir.join("games/foo.toml.tmp");
        fs::create_dir(&block).unwrap();
        let error = format!("{:#}", gather(&f.host, "foo", &f.at("ssd")).unwrap_err());
        assert!(error.contains("nothing was moved"), "{error}");
        for file in [
            "ssd/foo/g",
            "u/.local/share/asterism/games/foo/home/save",
            "u/pfx/drive_c/x",
        ] {
            assert!(f.at(file).is_file(), "{file}");
        }
        assert_eq!(fs::read_dir(f.at("ssd/foo")).unwrap().count(), 1);
    }

    #[test]
    fn refuses_what_would_break_something() {
        let f = fixture();
        f.file("steamapps/common/foo/g");
        f.file("a/shared/g");
        f.file("a/shared/h");
        f.file("b/two/other");
        f.game("steam", "runner='native'\nexe='$T/steamapps/common/foo/g'");
        f.game("one", "runner='native'\nexe='$T/a/shared/g'");
        f.game("two", "runner='native'\nexe='$T/a/shared/h'");
        let error =
            |id: &str, to: &str| format!("{:#}", gather(&f.host, id, &f.at(to)).unwrap_err());
        assert!(error("steam", "b").contains("belongs to Steam"));
        assert!(error("one", "b").contains("also used by"));
        fs::remove_file(f.host.config_dir.join("games/one.toml")).unwrap();
        assert!(error("two", "b").contains("holds other files"));
        assert!(error("two", "a/shared").contains("outside of"));
        let mut other = Command::new("sleep")
            .arg("60")
            .env("WINEPREFIX", f.at("a/shared"))
            .spawn()
            .unwrap();
        // For a moment, a new program has no variables to look at yet.
        for _ in 0..500 {
            if user_of(&f.at("a/shared")).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let used = error("two", "a");
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(used.contains("sleep is still using"), "{used}");
        let running = launch::lock_out(&f.host, "two").unwrap();
        assert!(error("two", "a").contains("still running"));
        drop(running);
        gather(&f.host, "two", &f.at("a")).unwrap();
    }
}
