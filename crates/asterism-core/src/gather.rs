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
use std::io::ErrorKind;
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

/// Move everything into `<parent>/<id>` and update the game's file. If any
/// step fails, the steps before it are undone.
pub fn gather(host: &Host, id: &str, parent: &Path) -> Result<PathBuf> {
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
    let base = parent.canonicalize()?.join(id);
    let data = real(&launch::data_dir(host, &game));
    let (home, prefix) = (data.join("home"), real(&launch::prefix_dir(host, &game)));
    let root = game_root(host, &game)?;

    let extras = data.join("extras");
    let mut sources = vec![home.clone(), extras.clone()];
    if matches!(game.runner, Runner::Wine | Runner::Proton) {
        sources.push(prefix.clone());
    }
    sources.extend(root.clone());
    sources.retain(|s| s.exists());
    check_sources(host, &library, id, &sources, &base)?;
    if let Some(root) = &root
        && [&home, &prefix].iter().any(|p| p.starts_with(root))
    {
        bail!("the prefix or private home is inside the game's own folder; move it out first");
    }

    let mut moves = Moves::default();
    let result = (|| {
        if root.as_ref() == Some(&base) {
            // Turn "foo" into "foo/game" by way of another name.
            moves.run(&base, &parent.canonicalize()?.join(format!(".{id}-moving")))?;
        }
        if !base.exists() {
            std::fs::create_dir(&base)
                .with_context(|| format!("cannot create {}", base.display()))?;
            moves.created = Some(base.clone());
        }
        moves.run(&home, &base.join("home"))?;
        moves.run(&extras, &base.join("extras"))?;
        if game.runner != Runner::Native {
            moves.run(&prefix, &base.join("prefix"))?;
        }
        if let Some(root) = &root {
            // It may have moved along with the prefix.
            let from = moves.apply(root);
            let to = base.join("game");
            moves.run(&from, &to)?;
            if from.starts_with(base.join("prefix")) {
                // Leave a link, because the registry and shortcuts still name
                // the old place. Relative, so the folder itself can be moved.
                let up = from.strip_prefix(&base)?.components().count() - 1;
                let target: PathBuf = std::iter::repeat_n("..", up).chain(["game"]).collect();
                std::os::unix::fs::symlink(target, &from)?;
                moves.links.push(from);
            }
        }
        update_file(host, &library, &game, &base, &moves)
    })();
    if let Err(e) = result {
        return Err(match moves.undo() {
            Ok(()) => e.context("nothing was moved"),
            Err(undo) => e.context(format!("could not move everything back: {undo:#}")),
        });
    }
    // Now empty, if nothing else was in there.
    let _ = std::fs::remove_dir(&data);
    Ok(base)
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
    let drive = real(&launch::prefix_dir(host, game)).join("drive_c");
    if let Ok(inside) = folder.strip_prefix(&drive) {
        return Ok(installed_root(inside).map(|r| drive.join(r)));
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

fn update_file(
    host: &Host,
    library: &Library,
    game: &Game,
    base: &Path,
    moves: &Moves,
) -> Result<()> {
    let text = |p: &Path| -> Result<String> {
        Ok(p.to_str().context("a path is not valid UTF-8")?.into())
    };
    // Resolve before looking: the old path may have contained links.
    let exe = game.exe.as_ref().map(|e| host.expand(e));
    let exe = exe.map(|e| moves.apply(&moves.original(&e)));
    library.edit(&game.id, |doc| {
        let table = doc.as_table_mut();
        if let Some(exe) = &exe {
            put(table, "exe", text(exe)?);
            let root = base.join("game");
            if exe.starts_with(&root) && exe.parent() != Some(&root) {
                put(table, "dir", text(&root)?);
            } else if exe.starts_with(&root) {
                table.remove("dir");
            }
        }
        table.remove("prefix");
        if base == launch::default_data_dir(host, &game.id) {
            table.remove("folder");
        } else {
            put(table, "folder", text(base)?);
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
        let running = launch::lock_out(&f.host, "two").unwrap();
        assert!(error("two", "a").contains("still running"));
        drop(running);
        gather(&f.host, "two", &f.at("a")).unwrap();
    }
}
