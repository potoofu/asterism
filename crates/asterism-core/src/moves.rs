//! Moving folders in a way that can be undone, even if it was stopped in the
//! middle by a crash or a power cut.

use crate::config::Game;
use crate::delete;
use crate::gather;
use crate::host::Host;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Called before each change to the disk, so that tests can stop there.
#[cfg(not(test))]
fn before_step() {}
#[cfg(not(test))]
use std::fs::rename;
#[cfg(test)]
use testing::{before_step, rename};

/// In our own data, where games can't change it.
pub(crate) fn record_path(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("moves").join(format!("{id}.json"))
}

/// The settings that say where a game is.
pub(crate) type Paths = [Option<PathBuf>; 4];

pub(crate) fn places(game: &Game) -> Paths {
    [&game.exe, &game.dir, &game.prefix, &game.folder].map(|p| p.clone())
}

/// What was done, in order. Each step is written down before it happens, so that
/// it can be undone even after a power cut.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Moves {
    #[serde(skip)]
    pub(crate) record: PathBuf,
    /// Where the common folder goes
    pub(crate) parent: PathBuf,
    /// A folder to delete at the end if nothing is left in it
    pub(crate) old: Option<PathBuf>,
    /// The link to a game on drive C, and where it led before anything moved.
    /// Settings can have paths that go through it.
    pub(crate) shortcut: Option<(PathBuf, PathBuf)>,
    pub(crate) steps: Vec<Step>,
    /// The settings before all this
    pub(crate) before: Paths,
    /// How they will be. By then, all files are in place.
    pub(crate) after: Option<Paths>,
    /// Whether that has happened
    pub(crate) saved: bool,
    /// A folder that wasn't there when a move into it was undone, probably
    /// because its drive was gone. So a copy in there couldn't be deleted.
    pub(crate) copy_in: Option<PathBuf>,
}

/// The last one may not have happened, or only in part.
#[derive(Serialize, Deserialize)]
pub(crate) enum Step {
    /// A new folder
    Created(PathBuf),
    /// `token` is part of the names that the folder has in the meantime.
    Moved {
        from: PathBuf,
        to: PathBuf,
        token: String,
    },
    /// A new link, and its target
    Linked(PathBuf, PathBuf),
    /// A link that is gone, and its target
    Unlinked(PathBuf, PathBuf),
}

impl Moves {
    /// What an interrupted move has left, if there was one.
    pub(crate) fn read(host: &Host, id: &str) -> Result<Option<Self>> {
        let record = record_path(host, id);
        let text = match std::fs::read_to_string(&record) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read {}", record.display()));
            }
        };
        let moves: Self = serde_json::from_str(&text)
            .with_context(|| format!("{} is damaged", record.display()))?;
        Ok(Some(Self { record, ..moves }))
    }

    pub(crate) fn save(&self) -> Result<()> {
        before_step();
        let write = || -> Result<()> {
            let folder = self.record.parent().context("no parent folder")?;
            std::fs::create_dir_all(folder)?;
            let tmp = self.record.with_extension("json.tmp");
            let mut file = File::create(&tmp)?;
            file.write_all(serde_json::to_string(self)?.as_bytes())?;
            // It has to be on the drive before the files start to move.
            file.sync_all()?;
            std::fs::rename(&tmp, &self.record)?;
            File::open(folder)?.sync_all()?;
            Ok(())
        };
        write().with_context(|| format!("cannot write {}", self.record.display()))
    }

    fn plan(&mut self, step: Step) -> Result<()> {
        self.steps.push(step);
        self.save()?;
        before_step();
        Ok(())
    }

    pub(crate) fn create(&mut self, folder: &Path) -> Result<()> {
        self.plan(Step::Created(folder.into()))?;
        std::fs::create_dir(folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;
        sync_folder_of(folder)
    }

    /// Does nothing if there is nothing to move.
    pub(crate) fn run(&mut self, from: &Path, to: &Path) -> Result<()> {
        if from == to || !from.exists() {
            return Ok(());
        }
        // Checked first, because a step that is written down gets undone.
        check_free(to)?;
        let token = new_token()?;
        let names = Names::new(from, to, &token);
        names.check_free()?;
        self.plan(Step::Moved {
            from: from.into(),
            to: to.into(),
            token,
        })?;
        move_folder(from, to, &names)
    }

    pub(crate) fn link(&mut self, target: &Path, link: &Path) -> Result<()> {
        check_free(link)?;
        self.plan(Step::Linked(link.into(), target.into()))?;
        symlink(target, link).with_context(|| format!("cannot create {}", link.display()))?;
        sync_folder_of(link)
    }

    /// Only removes links, never files or folders.
    pub(crate) fn unlink(&mut self, link: &Path) -> Result<()> {
        let target = std::fs::read_link(link)
            .with_context(|| format!("{} is not a link", link.display()))?;
        self.plan(Step::Unlinked(link.into(), target))?;
        std::fs::remove_file(link).with_context(|| format!("cannot remove {}", link.display()))?;
        sync_folder_of(link)
    }

    /// Where a path is now.
    pub(crate) fn apply(&self, path: &Path) -> PathBuf {
        let mut path = path.to_path_buf();
        let moved = self.steps.iter().filter_map(|step| match step {
            Step::Moved { from, to, .. } => Some((from, to)),
            _ => None,
        });
        let shortcut = self.shortcut.iter().map(|(from, to)| (from, to));
        for (from, to) in shortcut.chain(moved) {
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

    /// Every step may have happened or not.
    pub(crate) fn undo(&mut self) -> Result<()> {
        self.after = None;
        self.saved = false;
        // The last one first, because it may be in the way of those before it.
        while let Some(step) = self.steps.last() {
            before_step();
            match step {
                // If this fails, moving something back there does, too.
                Step::Created(folder) => {
                    let was_empty = std::fs::remove_dir(folder).is_ok();
                    if was_empty && self.copy_in.as_ref() == Some(folder) {
                        // Its drive is back, and there is no copy.
                        self.copy_in = None;
                    }
                }
                Step::Moved { from, to, token } => {
                    let folder = to.parent().context("no parent folder")?;
                    let missing = !is_there(folder)?;
                    put_back(from, to, token)?;
                    if missing {
                        self.copy_in = Some(folder.into());
                    }
                }
                Step::Linked(link, target) => {
                    if std::fs::read_link(link).is_ok_and(|t| t == *target) {
                        std::fs::remove_file(link)?;
                        sync_folder_of(link)?;
                    }
                }
                Step::Unlinked(link, target) => {
                    if !is_there(link)? {
                        symlink(target, link)?;
                        sync_folder_of(link)?;
                    }
                }
            }
            self.steps.pop();
            // If the drive is full, going on is better than leaving it half
            // done. The older record only lists more than there is to undo.
            let _ = self.save();
        }
        before_step();
        delete_record(&self.record)
    }

    /// Continue after an interruption: with everything either in the new place
    /// or in the old one.
    pub(crate) fn recover(&mut self, game: &Game, settings: &Path) -> Result<()> {
        let now = places(game);
        match &self.after {
            None => self.undo(),
            Some(after) if self.saved || now == *after => self.finish(settings),
            Some(_) if now == self.before => self.undo(),
            Some(after) => {
                let names = ["exe", "dir", "prefix", "folder"];
                let lines = names.iter().zip(after).map(|(name, path)| match path {
                    Some(path) => format!("\n{name} = '{}'", path.display()),
                    None => format!("\n(no line with {name})"),
                });
                bail!(
                    "the game's settings have changed since then, so Asterism can't tell where \
                     its files belong. Change these in {}, then try again:{}",
                    settings.display(),
                    lines.collect::<String>()
                )
            }
        }
    }

    /// Clean up once the settings are saved.
    pub(crate) fn finish(&self, settings: &Path) -> Result<()> {
        // Without the record, only they tell where the files are.
        let settings = settings.canonicalize()?;
        File::open(&settings)?.sync_all()?;
        sync_folder_of(&settings)?;
        before_step();
        if let Some(old) = &self.old {
            gather::remove_dead_link(old);
            // Now empty, if nothing else was in there.
            let _ = std::fs::remove_dir(old);
        }
        before_step();
        delete_record(&self.record)
    }
}

pub(crate) fn delete_record(record: &Path) -> Result<()> {
    match std::fs::remove_file(record) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot delete {}", record.display()))
        }
        _ => Ok(()),
    }
}

fn is_there(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn check_free(path: &Path) -> Result<()> {
    if is_there(path)? {
        bail!("{} already exists", path.display());
    }
    Ok(())
}

/// Make sure that a change to the names in this folder is on the drive. Drives
/// don't have to write things in the order in which they happened.
fn sync_folder_of(path: &Path) -> Result<()> {
    let folder = path.parent().context("no parent folder")?;
    match File::open(folder).and_then(|f| f.sync_all()) {
        // Some file systems can't do that for folders.
        Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => Ok(()),
        result => result.with_context(|| format!("cannot write to {}", folder.display())),
    }
}

/// Rename, and only return once that is on the drive.
fn rename_for_sure(from: &Path, to: &Path) -> Result<()> {
    std::fs::rename(from, to)
        .with_context(|| format!("cannot rename {} to {}", from.display(), to.display()))?;
    sync_folder_of(to)?;
    sync_folder_of(from)
}

/// The names that a folder has while it moves to another drive:
///
/// 1. It is copied to `copy`.
/// 2. Once that is complete, the original becomes `original`.
/// 3. The copy gets its final name.
/// 4. The original becomes `trash` and is deleted.
///
/// So whenever this stops, the names tell which one is complete.
struct Names {
    original: PathBuf,
    copy: PathBuf,
    trash: PathBuf,
}

impl Names {
    /// The token makes sure that they are really ours: whatever has these names
    /// gets deleted.
    fn new(from: &Path, to: &Path, token: &str) -> Self {
        let name = |path: &Path, what: &str| {
            let mut name = OsString::from(format!(".asterism-{what}-{token}-"));
            name.push(path.file_name().unwrap_or_default());
            path.with_file_name(name)
        };
        Self {
            original: name(from, "original"),
            copy: name(to, "copy"),
            trash: name(from, "trash"),
        }
    }

    fn check_free(&self) -> Result<()> {
        check_free(&self.original)?;
        check_free(&self.copy)?;
        check_free(&self.trash)
    }
}

/// Whether this is named like `Names::copy`. That doesn't prove that it is one,
/// so it is only good for telling the user.
pub(crate) fn is_copy(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let rest = name.strip_prefix(".asterism-copy-");
    rest.and_then(|rest| rest.split_once('-'))
        .is_some_and(|(token, name)| {
            let is_hex = token.chars().all(|c| c.is_ascii_hexdigit());
            token.len() == 16 && is_hex && !name.is_empty()
        })
}

/// Nobody else can guess it, not even a game.
fn new_token() -> Result<String> {
    let mut bytes = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:016x}", u64::from_ne_bytes(bytes)))
}

/// Bring a move that was interrupted to where only `from` or only `to` is there.
fn settle(from: &Path, to: &Path, names: &Names) -> Result<()> {
    if is_there(&names.trash)? {
        // The copy was complete before the original got this name.
        if !is_there(to)? && is_there(&names.copy)? {
            rename_for_sure(&names.copy, to)?;
        }
        if !is_there(to)? {
            bail!("cannot find {}. {CONNECT}", to.display());
        }
        delete_folder(&names.trash)?;
    }
    if is_there(&names.original)? {
        // The copy only disappears by getting its final name.
        if is_there(to)? && !is_there(&names.copy)? {
            rename_for_sure(&names.original, &names.trash)?;
            delete_folder(&names.trash)?;
        } else {
            rename_for_sure(&names.original, from)?;
        }
    }
    if is_there(&names.copy)? {
        // It may be incomplete, but never delete the only one.
        let has_original = is_there(from)? && (has_files(from) || !has_files(&names.copy));
        if !has_original {
            bail!(
                "cannot find {}, only a copy that may be incomplete: {}. {CONNECT}",
                from.display(),
                names.copy.display()
            );
        }
        delete_folder(&names.copy)?;
    }
    Ok(())
}

const CONNECT: &str = "If it is on a drive that isn't connected, connect it and try again. If \
                       that drive is gone for good, you can only remove the game from the \
                       library, which doesn't delete any of its files";

fn delete_folder(path: &Path) -> Result<()> {
    delete::folder(path).with_context(|| {
        format!(
            "cannot delete {}, which isn't needed any more. Delete it yourself, then try again",
            path.display()
        )
    })
}

/// Undo `move_folder`, whether it is done, half done or hasn't started.
fn put_back(from: &Path, to: &Path, token: &str) -> Result<()> {
    // This may have been interrupted as well.
    let back = Names::new(to, from, token);
    settle(to, from, &back)?;
    settle(from, to, &Names::new(from, to, token))?;
    // Something may have made it again. Without files, nobody needs it.
    if is_there(to)? && is_there(from)? && !has_files(from) {
        delete_folder(from)?;
    }
    match (is_there(from)?, is_there(to)?) {
        (true, false) => Ok(()),
        (false, true) => move_folder(to, from, &back),
        (true, true) => bail!(
            "{} and {} both exist, and Asterism can't know which one is right. Move the one that \
             you don't need somewhere else, then try again",
            from.display(),
            to.display()
        ),
        (false, false) => bail!(
            "can find neither {} nor {}. {CONNECT}",
            from.display(),
            to.display()
        ),
    }
}

/// Whether there is anything but folders. Also true if that can't be read.
fn has_files(path: &Path) -> bool {
    if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return true;
    }
    let Ok(mut entries) = std::fs::read_dir(path) else {
        return true;
    };
    entries.any(|entry| entry.map_or(true, |e| has_files(&e.path())))
}

/// Rename, if both are on the same drive. Otherwise returns false.
fn is_renamed(from: &Path, to: &Path) -> Result<bool> {
    check_free(to)?;
    match rename(from, to) {
        Ok(()) => {
            sync_folder_of(to)?;
            sync_folder_of(from)?;
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::CrossesDevices => Ok(false),
        Err(e) => {
            Err(e).with_context(|| format!("cannot move {} to {}", from.display(), to.display()))
        }
    }
}

/// Rename, or copy and then delete if the target is on another drive.
fn move_folder(from: &Path, to: &Path, names: &Names) -> Result<()> {
    if is_renamed(from, to)? {
        return Ok(());
    }
    names.check_free()?;
    let copied = (|| {
        copy(from, &names.copy)?;
        before_step();
        rename_for_sure(from, &names.original)?;
        before_step();
        rename_for_sure(&names.copy, to)
    })();
    if let Err(e) = copied {
        let e = e.context(format!(
            "cannot move {} to {}",
            from.display(),
            to.display()
        ));
        return Err(match settle(from, to, names) {
            Ok(()) => e,
            Err(undo) => e.context(format!("{undo:#}")),
        });
    }
    before_step();
    rename_for_sure(&names.original, &names.trash)?;
    before_step();
    delete_folder(&names.trash)
}

/// The same without a record. So the original keeps its name until the copy has
/// its own: if this is stopped, there can be both, but never none.
pub(crate) fn move_without_record(from: &Path, to: &Path) -> Result<()> {
    if is_renamed(from, to)? {
        return Ok(());
    }
    let names = Names::new(from, to, &new_token()?);
    names.check_free()?;
    if let Err(e) = copy(from, &names.copy) {
        let _ = delete::folder(&names.copy);
        return Err(e.context(format!(
            "cannot move {} to {}",
            from.display(),
            to.display()
        )));
    }
    before_step();
    rename_for_sure(&names.copy, to)?;
    before_step();
    rename_for_sure(from, &names.trash)?;
    before_step();
    delete_folder(&names.trash)
}

/// Only returns once all of it is on the drive.
fn copy(from: &Path, to: &Path) -> Result<()> {
    before_step();
    // `cp` keeps links, permissions and times, which matter in a prefix.
    let output = Command::new("cp")
        .args(["--archive", "--no-target-directory", "--"])
        .args([from, to])
        .output()?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        let reason = reason.lines().next().unwrap_or("cp failed").to_string();
        bail!("{reason}");
    }
    let folder = to.parent().context("no parent folder")?;
    rustix::fs::syncfs(File::open(folder)?)?;
    Ok(())
}

/// To stop a move in the middle.
#[cfg(test)]
pub(crate) mod testing {
    use std::cell::Cell;
    use std::io::ErrorKind;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::Path;

    thread_local! {
        /// How many steps are left until `before_step` stops everything.
        static STEPS_LEFT: Cell<usize> = const { Cell::new(usize::MAX) };
        /// Behave as if every folder went to another drive.
        pub(crate) static ACROSS_DRIVES: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
        match ACROSS_DRIVES.get() {
            true => Err(ErrorKind::CrossesDevices.into()),
            false => std::fs::rename(from, to),
        }
    }

    pub(super) fn before_step() {
        let left = STEPS_LEFT.get();
        assert!(left > 0, "stopped by the test");
        STEPS_LEFT.set(left - 1);
    }

    /// Stop after some steps, without undoing them, as if the computer had
    /// crashed. `None` if that has happened.
    pub(crate) fn stop_after<T>(steps: usize, action: impl FnOnce() -> T) -> Option<T> {
        STEPS_LEFT.set(steps);
        let result = catch_unwind(AssertUnwindSafe(action));
        STEPS_LEFT.set(usize::MAX);
        result.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{ACROSS_DRIVES, stop_after};
    use super::*;
    use std::fs;

    /// Folders in a temporary folder, each with one file that has this text.
    fn folders(all: &[(&Path, &str)]) {
        for (folder, text) in all {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("file"), text).unwrap();
        }
    }

    #[test]
    fn the_names_tell_what_is_complete() {
        // What there is, and where the complete one has to be afterwards.
        let states: [(&[&str], &str); 8] = [
            (&["from"], "from"),
            (&["from", "half a copy"], "from"),
            (&["original", "copy"], "from"),
            (&["original", "to"], "to"),
            (&["trash", "to"], "to"),
            (&["to"], "to"),
            // Drives can write things in another order.
            (&["half the trash", "copy"], "to"),
            (&["original"], "from"),
        ];
        for (state, expected) in states {
            let tmp = tempfile::tempdir().unwrap();
            let (from, to) = (tmp.path().join("a/x"), tmp.path().join("b/x"));
            let names = Names::new(&from, &to, "1");
            fs::create_dir(tmp.path().join("a")).unwrap();
            fs::create_dir(tmp.path().join("b")).unwrap();
            for name in state {
                folders(&[match *name {
                    "from" => (&from, "all"),
                    "to" => (&to, "all"),
                    "copy" => (&names.copy, "all"),
                    "half a copy" => (&names.copy, "half"),
                    "original" => (&names.original, "all"),
                    "trash" => (&names.trash, "all"),
                    _ => (&names.trash, "half"),
                }]);
            }
            settle(&from, &to, &names).unwrap();
            let (there, gone) = match expected {
                "from" => (&from, &to),
                _ => (&to, &from),
            };
            let text = fs::read_to_string(there.join("file")).unwrap();
            assert_eq!(text, "all", "{state:?}");
            assert!(!gone.exists(), "{state:?}");
            names.check_free().unwrap();
        }
    }

    #[test]
    fn never_deletes_the_only_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("a/x"), tmp.path().join("b/x"));
        let names = Names::new(&from, &to, "1");
        folders(&[(&names.copy, "all")]);
        for from_is_new in [false, true] {
            if from_is_new {
                fs::create_dir_all(from.join("empty")).unwrap();
            }
            let error = put_back(&from, &to, "1").unwrap_err().to_string();
            assert!(error.contains(names.copy.to_str().unwrap()), "{error}");
            assert!(names.copy.join("file").is_file());
        }
    }

    #[test]
    fn without_a_record_there_is_always_one_that_can_be_found() {
        ACROSS_DRIVES.set(true);
        for steps in 0.. {
            let tmp = tempfile::tempdir().unwrap();
            let (from, to) = (tmp.path().join("a/x"), tmp.path().join("b/x"));
            folders(&[(&from, "all")]);
            fs::create_dir(tmp.path().join("b")).unwrap();
            let result = stop_after(steps, || move_without_record(&from, &to));
            let complete = [&from, &to].map(|folder| {
                fs::read_to_string(folder.join("file")).is_ok_and(|text| text == "all")
            });
            assert!(complete.contains(&true), "{steps}");
            if let Some(result) = result {
                result.unwrap();
                assert_eq!(complete, [false, true]);
                assert_eq!(fs::read_dir(tmp.path().join("a")).unwrap().count(), 0);
                assert!(steps > 3);
                break;
            }
        }
        ACROSS_DRIVES.set(false);
    }

    #[test]
    fn a_copy_that_fails_changes_nothing() {
        ACROSS_DRIVES.set(true);
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("a/x"), tmp.path().join("missing/x"));
        folders(&[(&from, "all")]);
        move_without_record(&from, &to).unwrap_err();
        move_folder(&from, &to, &Names::new(&from, &to, "1")).unwrap_err();
        assert!(from.join("file").is_file());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
        ACROSS_DRIVES.set(false);
    }
}
