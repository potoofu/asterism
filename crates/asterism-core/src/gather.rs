//! Putting everything that belongs to a game into one folder:
//!
//! ```text
//! <parent>/<id>/game
//! <parent>/<id>/home
//! <parent>/<id>/prefix
//! <parent>/<id>/extras
//! ```

use crate::config::{Game, Runner};
use crate::host::Host;
use crate::launch;
use crate::library::{Library, put, put_list};
use crate::sandbox;
use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use toml_edit::Item;

/// Whether the game, home and prefix are already next to each other.
pub fn is_gathered(host: &Host, game: &Game) -> bool {
    let inside = launch::data_dir(host, game).join("game");
    let exe = game.exe.as_ref().map(|e| host.expand(e));
    game.prefix.is_none() && exe.is_some_and(|e| e.starts_with(inside))
}

/// A good parent folder for a game: the configured one, or else where the game
/// already is, so that nothing big has to move between drives.
pub fn suggest_parent(host: &Host, id: &str) -> Result<PathBuf> {
    let game = Library::new(host).get(id)?;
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

/// How to move a game.
#[derive(Debug, Clone, Copy)]
pub struct How {
    /// Give the game, its home and its prefix a subfolder each. Otherwise a
    /// prefix with a game in it moves in one piece. If they are apart, this
    /// happens anyway.
    pub split: bool,
    /// Leave links in the old places, for other launchers.
    pub links: bool,
}

/// Move everything into `<parent>/<id>` and update the game's file. If any
/// step fails, the steps before it are undone.
pub fn gather(host: &Host, id: &str, parent: &Path) -> Result<PathBuf> {
    let how = How {
        split: true,
        links: false,
    };
    move_game(host, id, parent, how)
}

pub fn move_game(host: &Host, id: &str, parent: &Path, how: How) -> Result<PathBuf> {
    let library = Library::new(host);
    let game = library.get(id)?;
    if game.runner == Runner::Steam {
        bail!("Steam manages the files of this game");
    }
    let _lock = launch::lock_out(host, id)?;

    let parent = host.expand(parent);
    if !parent.is_absolute() {
        bail!("{} is not an absolute path", parent.display());
    }
    if parent != host.data_dir.join("games") {
        sandbox::check_path(host, &parent, false)?;
    } else {
        std::fs::create_dir_all(&parent)?;
    }
    let parent = parent.canonicalize()?;
    let base = parent.join(id);
    let data = real(&launch::data_dir(host, &game));
    let prefix = real(&launch::prefix_dir(host, &game));
    let has_prefix = match game.runner {
        Runner::Native => false,
        // A folder chosen by hand may be something else, or not used yet.
        _ => game.prefix.is_none() || drives(&prefix).iter().any(|d| d.is_dir()),
    };
    let root = game_root(host, &game)?;
    let split = how.split || !in_one_piece(host, &game, &prefix, has_prefix);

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
    check_sources(host, &library, id, &sources, &base)?;
    if let Some(root) = &root
        && [&home, &prefix].iter().any(|p| p.starts_with(root))
    {
        bail!("the prefix or private home is inside the game's own folder; move it out first");
    }
    let in_the_way = sources.contains(&base);
    if in_the_way && how.links {
        bail!(
            "{} is where the game already is, so there can't be a link. Choose another folder",
            base.display()
        );
    }

    let mut moves = Moves::default();
    let result = (|| {
        if split {
            if in_the_way {
                // Turn "foo" into "foo/game" by way of another name.
                moves.run(&base, &parent.join(format!(".{id}-moving")))?;
            }
            if !base.exists() {
                std::fs::create_dir(&base)
                    .with_context(|| format!("cannot create {}", base.display()))?;
                moves.created = Some(base.clone());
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
                moves.run(&from, &to)?;
                if from.starts_with(base.join("prefix")) {
                    // Leave a link, because the registry and shortcuts still
                    // name the old place. Relative, so the folder itself can
                    // be moved.
                    let up = from.strip_prefix(&base)?.components().count() - 1;
                    let target: PathBuf = std::iter::repeat_n("..", up).chain(["game"]).collect();
                    symlink(target, &from)?;
                    moves.links.push(from);
                }
            }
        } else if let Some(whole) = sources.first() {
            moves.run(whole, &base)?;
        }
        if has_prefix {
            moves.fix_links(&moves.apply(&prefix))?;
        }
        if how.links {
            // The prefix first, because the game may have been in it.
            for old in [Some(&prefix), root.as_ref()].into_iter().flatten() {
                let new = moves.apply(old);
                if new != *old && old.symlink_metadata().is_err() {
                    symlink(new, old)?;
                    moves.links.push(old.clone());
                }
            }
        }
        update_file(host, &library, &game, split.then_some(&base), &moves)
    })();
    if let Err(e) = result {
        return Err(match moves.undo() {
            Ok(()) => e.context("nothing was moved"),
            Err(undo) => e.context(format!("could not move everything back: {undo:#}")),
        });
    }
    if split {
        // Now empty, if nothing else was in there.
        let _ = std::fs::remove_dir(&data);
    }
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

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.into())
}

/// The folder that holds the whole game, or `None` if it should stay put.
fn game_root(host: &Host, game: &Game) -> Result<Option<PathBuf>> {
    let Some(exe) = game.exe.as_ref().map(|e| host.expand(e)) else {
        return Ok(None);
    };
    let folder = exe.parent().context("`exe` has no parent directory")?;
    let folder = folder
        .canonicalize()
        .with_context(|| format!("cannot find {}", folder.display()))?;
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

/// `Program Files/Foo/bin` -> `Program Files/Foo`
fn installed_root(folder: &Path) -> Option<PathBuf> {
    const SHARED: &[&str] = &["games", "gog games", "program files", "program files (x86)"];
    const KEEP: &[&str] = &["programdata", "users", "windows"];
    let mut parts = folder.components();
    let first = parts.next()?.as_os_str();
    let lower = first.to_string_lossy().to_lowercase();
    if KEEP.contains(&lower.as_str()) {
        return None;
    }
    if SHARED.contains(&lower.as_str()) {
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
        bail!("{} already exists and holds other files", base.display());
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

/// `base` is the common folder, if there are subfolders now.
fn update_file(
    host: &Host,
    library: &Library,
    game: &Game,
    base: Option<&PathBuf>,
    moves: &Moves,
) -> Result<()> {
    let text = |p: &Path| -> Result<String> {
        Ok(p.to_str().context("a path is not valid UTF-8")?.into())
    };
    // Resolve before looking: the old path may have contained links.
    let exe = game.exe.as_ref().map(|e| host.expand(e));
    let new = |old: &Path| moves.apply(&moves.original(&host.expand(old)));
    let exe = exe.map(|e| new(&e));
    library.edit(&game.id, |doc| {
        let table = doc.as_table_mut();
        if let Some(exe) = &exe {
            put(table, "exe", text(exe)?);
        }
        if let (Some(exe), Some(base)) = (&exe, base) {
            let root = base.join("game");
            if exe.starts_with(&root) && exe.parent() != Some(&root) {
                put(table, "dir", text(&root)?);
            } else if exe.starts_with(&root) {
                table.remove("dir");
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
                    put(table, key, text(&new(old))?);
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
        Ok(())
    })
}

/// Finished moves, in order.
#[derive(Default)]
struct Moves {
    done: Vec<(PathBuf, PathBuf)>,
    links: Vec<PathBuf>,
    /// Links with a new target, and the old one.
    fixed: Vec<(PathBuf, PathBuf)>,
    created: Option<PathBuf>,
}

impl Moves {
    /// Does nothing if there is nothing to move.
    fn run(&mut self, from: &Path, to: &Path) -> Result<()> {
        if from == to || !from.exists() {
            return Ok(());
        }
        move_folder(from, to)?;
        self.done.push((from.into(), to.into()));
        Ok(())
    }

    /// Where a path is now.
    fn apply(&self, path: &Path) -> PathBuf {
        let mut path = path.to_path_buf();
        for (from, to) in &self.done {
            if let Ok(rest) = path.strip_prefix(from) {
                path = if rest.as_os_str().is_empty() {
                    to.clone()
                } else {
                    to.join(rest)
                };
            }
        }
        path
    }

    /// Prefixes can have links with a full path to one of their own folders,
    /// such as the one from Proton's user name to Wine's. Without this, games
    /// would no longer find their saves.
    fn fix_links(&mut self, prefix: &Path) -> Result<()> {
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
                let real = self.original(&old);
                let new = self.apply(&real);
                if old.is_relative() || new == real {
                    continue;
                }
                // Short if it is a neighbor, so that it survives the next move.
                let new = match new.file_name() {
                    Some(name) if new.parent() == Some(&folder) => name.into(),
                    _ => new,
                };
                std::fs::remove_file(&link)?;
                self.fixed.push((link.clone(), old));
                symlink(new, &link)?;
            }
        }
        Ok(())
    }

    /// The real form of a path as it was before moving: links that led to a
    /// moved folder can no longer be followed, but links above it can.
    fn original(&self, path: &Path) -> PathBuf {
        for step in path.ancestors() {
            if let Ok(found) = step.canonicalize()
                && let Ok(rest) = path.strip_prefix(step)
            {
                return if rest.as_os_str().is_empty() {
                    found
                } else {
                    found.join(rest)
                };
            }
        }
        path.into()
    }

    fn undo(&mut self) -> Result<()> {
        for link in self.links.drain(..) {
            std::fs::remove_file(link)?;
        }
        for (link, old) in self.fixed.drain(..) {
            let _ = std::fs::remove_file(&link);
            symlink(old, &link)?;
        }
        let created = self.created.take();
        while let Some((from, to)) = self.done.pop() {
            // Moving "foo" back needs the new "foo" out of the way.
            if created.as_ref() == Some(&from) {
                std::fs::remove_dir(&from)?;
            }
            move_folder(&to, &from)?;
        }
        if let Some(created) = created {
            let _ = std::fs::remove_dir(created);
        }
        Ok(())
    }
}

/// Rename, or copy and then delete if the target is on another drive.
fn move_folder(from: &Path, to: &Path) -> Result<()> {
    if to.symlink_metadata().is_ok() {
        bail!("{} already exists", to.display());
    }
    match std::fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
        Err(e) => {
            return Err(e)
                .with_context(|| format!("cannot move {} to {}", from.display(), to.display()));
        }
    }
    // `cp` keeps links, permissions and times, which matter in a prefix.
    let copy = Command::new("cp")
        .args(["--archive", "--no-target-directory", "--"])
        .args([from, to])
        .output()?;
    if !copy.status.success() {
        // The original is untouched, so only the partial copy has to go.
        let _ = std::fs::remove_dir_all(to);
        let reason = String::from_utf8_lossy(&copy.stderr);
        let reason = reason.lines().next().unwrap_or("cp failed").to_string();
        bail!("cannot copy {}: {reason}", from.display());
    }
    std::fs::remove_dir_all(from).with_context(|| {
        format!(
            "copied everything to {}, but cannot delete {}",
            to.display(),
            from.display()
        )
    })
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
    use std::fs;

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

    #[test]
    fn takes_an_installed_game_out_of_its_prefix() {
        let f = fixture();
        f.file("ssd/foo/prefix/drive_c/GOG Games/Foo/bin/g.exe");
        f.game("foo", "runner='proton'\nfolder='$T/ssd/foo'\nexe='$T/ssd/foo/prefix/drive_c/GOG Games/Foo/bin/g.exe'");
        gather(&f.host, "foo", &f.at("ssd")).unwrap();
        assert_eq!(f.get("foo").exe, Some(f.at("ssd/foo/game/bin/g.exe")));
        // The path the installer wrote down still works, even after moving on.
        gather(&f.host, "foo", &f.host.home).unwrap();
        let old = f.at("u/foo/prefix/drive_c/GOG Games/Foo");
        assert!(old.is_symlink() && old.join("bin/g.exe").is_file());
        assert_eq!(f.get("foo").exe, Some(f.at("u/foo/game/bin/g.exe")));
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
        let how = How {
            split: true,
            links: true,
        };
        move_game(&f.host, "foo", &f.at("games"), how).unwrap();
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
        // Links with a full path were adapted, others not.
        let link = |path: &str| fs::read_link(new.join("prefix").join(path)).unwrap();
        assert_eq!(link("pfx"), new.join("prefix"));
        assert_eq!(link("drive_c/users/steamuser"), Path::new("me"));
        assert_eq!(link("dosdevices/z:"), Path::new("/"));
        // Everything that Lutris knows is still there.
        assert!(old.is_symlink());
        assert!(old.join("Foo/bin/g.exe").is_file());
        assert!(old.join("drive_c/users/steamuser/save").is_file());
    }

    #[test]
    fn moves_a_prefix_in_one_piece() {
        let f = fixture();
        let old = from_lutris(&f);
        let how = How {
            split: false,
            links: false,
        };
        move_game(&f.host, "foo", &f.at("games"), how).unwrap();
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
        let how = How {
            split: true,
            links: true,
        };
        assert!(move_game(&f.host, "foo", &f.at("win"), how).is_err());
        assert!(old.join("Foo/data.pak").is_file());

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
