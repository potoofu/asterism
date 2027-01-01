//! Starting over with a new prefix, without losing saves.
//!
//! A new prefix has no files in its user folder, only folders. So everything
//! in there comes from games: saves, settings and caches.
//!
//! Games can write to their prefix. Links in there are never followed, because
//! they could lead to files that the game may not read.

use crate::backup::{self, Reason};
use crate::config::{Game, Runner, resolve};
use crate::host::Host;
use crate::launch;
use crate::library::{Library, Part};
use crate::sandbox::SandboxLayer;
use crate::{delete, gather, proton, tricks};
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};

/// Where a prefix has its user folders.
const USERS: [&str; 2] = ["drive_c", "users"];

/// That as a path.
pub(crate) fn users() -> PathBuf {
    USERS.iter().collect()
}

/// The folders with saves and settings, like "Documents/Foo". An error means
/// that there may be some that can't be read.
pub fn saves(prefix: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut found = BTreeSet::new();
    each_save(prefix, &mut |file| {
        // Without the name of the user.
        let folder: PathBuf = file.parent().into_iter().flatten().skip(1).collect();
        let length = if folder.starts_with("AppData") { 3 } else { 2 };
        found.insert(folder.iter().take(length).collect());
        Ok(())
    })?;
    Ok(found)
}

/// Move a prefix to the trash, except for the saves. `trash` gets the folder.
/// If anything fails before that, nothing has changed.
pub fn trash_but_saves(prefix: &Path, trash: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    // The whole prefix goes to the trash, so that it can be brought back.
    let prefix = prefix.canonicalize()?;
    let name = prefix.file_name().context("not a prefix")?;
    let new = prefix.with_file_name(format!(".{}-new", name.to_string_lossy()));
    if new.symlink_metadata().is_ok() {
        fs::remove_dir_all(&new)?;
    }
    let users = users();
    let result = each_save(&prefix, &mut |file| {
        let (from, to) = (prefix.join(&users).join(file), new.join(&users).join(file));
        fs::create_dir_all(to.parent().context("no folder")?)?;
        fs::copy(&from, &to).with_context(|| format!("cannot copy {}", from.display()))?;
        // Games show when something was saved.
        File::open(&to)?.set_modified(from.metadata()?.modified()?)?;
        Ok(())
    })
    .and_then(|()| keep_user_links(&prefix.join(&users), &new.join(&users)))
    .and_then(|()| trash(&prefix));
    if result.is_err() {
        let _ = fs::remove_dir_all(&new);
        return result;
    }
    if new.exists() {
        fs::rename(&new, &prefix).with_context(|| format!("the saves are in {}", new.display()))?;
    }
    Ok(())
}

/// The same without a trash: everything but the saves is gone for good.
pub fn delete_but_saves(prefix: &Path) -> Result<()> {
    delete::afterwards(|set_aside| trash_but_saves(prefix, set_aside))
}

/// Wine and Proton have different names for the user. A link from one to the
/// other lets both find the same saves.
fn keep_user_links(from: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(from).into_iter().flatten().flatten() {
        let Ok(target) = fs::read_link(entry.path()) else {
            continue;
        };
        // Only to a folder next to it, never to anywhere else.
        let mut parts = target.components();
        let next_to_it = matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        );
        let known = to.join(&target).symlink_metadata();
        if next_to_it && known.is_ok_and(|m| m.is_dir()) {
            symlink(&target, to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// Proton rebuilds a prefix that a newer version has made. That deletes the
/// registry, without which many components don't work, but no saves.
#[derive(Debug, PartialEq, Eq)]
pub struct Rebuild {
    /// The name of the Proton build.
    pub build: String,
    /// The version that made the prefix, like "11.0".
    pub made_by: String,
    /// Whether another installed build would keep the prefix.
    pub has_newer: bool,
}

/// Whether that would happen the next time the game starts.
pub fn rebuild(host: &Host, game: &Game) -> Result<Option<Rebuild>> {
    if game.runner != Runner::Proton {
        return Ok(None);
    }
    let version = fs::read_to_string(launch::prefix_dir(host, game).join("version"));
    let Some(old) = version.ok().and_then(|v| proton::parse_version(&v)) else {
        return Ok(None);
    };
    let global = Library::new(host).global()?;
    let wanted = resolve(&global, game, &SandboxLayer::default()).proton;
    let build = proton::select(host, wanted.as_deref())?;
    Ok(is_older(&build, &old).then(|| Rebuild {
        has_newer: has_newer(&proton::installed(host), &old),
        build: proton::name(&build),
        made_by: old.iter().map(u32::to_string).collect::<Vec<_>>().join("."),
    }))
}

/// Compares number by number, so 9.0 comes before 10.0.
fn is_older(build: &Path, prefix: &[u32]) -> bool {
    proton::prefix_version(build).is_some_and(|new| new.as_slice() < prefix)
}

fn has_newer(builds: &[PathBuf], prefix: &[u32]) -> bool {
    let mut works = builds.iter().filter(|build| proton::works_here(build));
    works.any(|build| !is_older(build, prefix))
}

/// Call this before starting a game although its prefix will be rebuilt. The
/// error can be a `NoBackup`, unless `skip_backup`.
pub fn allow_rebuild(host: &Host, game: &Game, skip_backup: bool) -> Result<()> {
    let _lock = launch::lock_out(host, &game.id)?;
    backup::before(skip_backup, || {
        backup::automatic_locked(host, &game.id, Reason::OlderProton)
    })?;
    tricks::mark_deleted(host, game)
}

/// Why the prefix can't be reset, if the game itself would be deleted with it.
pub fn not_resettable(host: &Host, game: &Game) -> Option<&'static str> {
    if gather::is_interrupted(host, &game.id) {
        return Some("moving this game isn't finished");
    }
    if !gather::holds_game(host, game, &launch::prefix_dir(host, game)) {
        return None;
    }
    Some(match gather::can_leave_prefix(host, game) {
        true => "the game itself is in the prefix. Move its files into one folder first",
        false => {
            "the game itself is in the prefix and would be deleted, too. Back up its saves and \
             install the game again instead"
        }
    })
}

/// Trash the prefix of a game, which gets a new one when it starts. The error
/// can be a `NoBackup`, unless `skip_backup`.
pub fn reset(
    host: &Host,
    id: &str,
    keep_saves: bool,
    skip_backup: bool,
    trash: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let _lock = launch::lock_out(host, id)?;
    let library = Library::new(host);
    let game = library.get(id)?;
    let prefix = launch::prefix_dir(host, &game);
    ensure!(prefix.is_dir(), "there is no prefix yet");
    let parts = library.leftovers(id)?;
    ensure!(
        parts
            .iter()
            .any(|p| p.part == Part::Prefix && p.path == prefix),
        "another game uses this prefix, too, or it isn't only a prefix"
    );
    let real = prefix.canonicalize()?;
    if let Some(reason) = not_resettable(host, &game) {
        bail!("{reason}");
    }
    backup::before(skip_backup, || {
        backup::automatic_locked(host, id, Reason::Reset)
    })?;
    let mut components = tricks::installed(host, &game);
    components.extend(tricks::deleted(host, &game));

    if keep_saves {
        trash_but_saves(&real, trash)?;
    } else {
        trash(&real)?;
    }
    tricks::remember(&real, &components)
}

/// The same without a trash: the old prefix is gone for good.
pub fn reset_for_good(host: &Host, id: &str, keep_saves: bool, skip_backup: bool) -> Result<()> {
    delete::afterwards(|set_aside| reset(host, id, keep_saves, skip_backup, set_aside))
}

/// Calls `action` with each file, relative to the folder of all users.
pub(crate) fn each_save(prefix: &Path, action: &mut dyn FnMut(&Path) -> Result<()>) -> Result<()> {
    let mut users = prefix.to_path_buf();
    for name in USERS {
        users.push(name);
        match users.symlink_metadata() {
            Ok(found) if found.is_dir() => {}
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("cannot read {}", users.display()));
            }
            _ => return Ok(()),
        }
    }
    walk(&users, Path::new(""), action)
}

fn walk(root: &Path, folder: &Path, action: &mut dyn FnMut(&Path) -> Result<()>) -> Result<()> {
    if folder.ends_with("AppData/Local/Temp") {
        return Ok(());
    }
    let full = root.join(folder);
    let entries = fs::read_dir(&full).with_context(|| format!("cannot read {}", full.display()))?;
    for entry in entries {
        let entry = entry?;
        let path = folder.join(entry.file_name());
        // This is about the entry itself, not about what a link leads to.
        let kind = entry.file_type()?;
        // Shortcuts are made by setup programs.
        let shortcut = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if kind.is_dir() {
            walk(root, &path, action)?;
        } else if kind.is_file() && !shortcut {
            action(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A game with a prefix, and a folder that stands for the trash.
    fn fixture() -> (tempfile::TempDir, Host, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), root.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let text = "name='G'\nrunner='wine'\nexe='~/g/game/g.exe'\nfolder='~/g'";
        write(host.config_dir.join("games/g.toml"), text);
        let prefix = root.join("g/prefix");
        let user = prefix.join("drive_c/users/me");
        write(user.join("AppData/Roaming/Foo/slot/1"), "saved");
        write(user.join("Documents/My Games/Foo/2"), "saved");
        write(user.join("AppData/Local/Temp/junk"), "");
        write(user.join("Desktop/Foo.lnk"), "");
        write(prefix.join("drive_c/windows/a.dll"), "");
        write(prefix.join("system.reg"), "");
        write(prefix.join("winetricks.log"), "corefonts\nvcrun2022\n");
        write(root.join("secret/key"), "secret");
        symlink(root.join("secret"), user.join("Music")).unwrap();
        symlink(root.join("secret/key"), user.join("key")).unwrap();
        symlink("me", prefix.join("drive_c/users/steamuser")).unwrap();
        symlink("../../../../secret", prefix.join("drive_c/users/trap")).unwrap();
        let trash = root.join("trash");
        (tmp, host, prefix, trash)
    }

    #[test]
    fn failed_backup_stops_a_prefix_reset() {
        let (_tmp, host, prefix, _) = fixture();
        write(host.data_dir.join("backups"), "not a folder");
        let result = reset(&host, "g", false, false, |_| panic!("unexpected trash"));
        assert!(result.unwrap_err().is::<backup::NoBackup>());
        assert!(prefix.join("system.reg").exists());
        let game = Library::new(&host).get("g").unwrap();
        assert!(allow_rebuild(&host, &game, false).is_err());
        assert!(prefix.join("winetricks.log").exists());
        // The user can still decide to go on.
        allow_rebuild(&host, &game, true).unwrap();
        assert!(!prefix.join("winetricks.log").exists());
        reset_for_good(&host, "g", false, true).unwrap();
        assert!(!prefix.join("system.reg").exists());
    }

    #[test]
    fn keeps_saves_and_remembers_components() {
        let (_tmp, host, prefix, trash) = fixture();
        let expected = ["AppData/Roaming/Foo", "Documents/My Games"];
        assert_eq!(saves(&prefix).unwrap(), expected.map(PathBuf::from).into());
        let user = prefix.join("drive_c/users/me");
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let slot = user.join("AppData/Roaming/Foo/slot/1");
        File::open(&slot).unwrap().set_modified(old).unwrap();

        reset(&host, "g", true, false, |p| Ok(fs::rename(p, &trash)?)).unwrap();
        assert_eq!(fs::read_to_string(&slot).unwrap(), "saved");
        assert_eq!(slot.metadata().unwrap().modified().unwrap(), old);
        assert!(user.join("Documents/My Games/Foo/2").is_file());
        // Proton still finds what Wine saved.
        let users = prefix.join("drive_c/users");
        assert!(users.join("steamuser/Documents/My Games/Foo/2").is_file());
        assert!(users.join("trap").symlink_metadata().is_err());
        // Links could lead to files that the game may not see.
        for gone in ["Music", "key", "AppData/Local/Temp", "Desktop"] {
            assert!(user.join(gone).symlink_metadata().is_err(), "{gone}");
        }
        assert!(!prefix.join("system.reg").exists());
        // Everything can be brought back.
        assert!(trash.join("drive_c/windows/a.dll").is_file());
        assert!(
            trash
                .join("drive_c/users/me/Documents/My Games/Foo/2")
                .is_file()
        );

        let game = Library::new(&host).get("g").unwrap();
        let deleted = || {
            tricks::deleted(&host, &game)
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert_eq!(deleted(), ["corefonts", "vcrun2022"]);
        write(prefix.join("winetricks.log"), "corefonts\n");
        assert_eq!(deleted(), ["vcrun2022"]);
    }

    #[test]
    fn without_a_trash_the_saves_stay_as_well() {
        let (_tmp, host, prefix, _) = fixture();
        reset_for_good(&host, "g", true, false).unwrap();
        let save = prefix.join("drive_c/users/me/Documents/My Games/Foo/2");
        assert_eq!(fs::read_to_string(&save).unwrap(), "saved");
        assert!(!prefix.join("system.reg").exists());
        // Nothing else is left, and links were not followed.
        let folder = prefix.parent().unwrap();
        assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
        assert!(folder.parent().unwrap().join("secret/key").is_file());
    }

    #[test]
    fn a_link_instead_of_the_user_folder_is_not_followed() {
        let (_tmp, _, prefix, _) = fixture();
        let users = prefix.join("drive_c/users");
        fs::remove_dir_all(&users).unwrap();
        symlink(prefix.join("../../secret"), &users).unwrap();
        assert!(saves(&prefix).unwrap().is_empty());
    }

    #[test]
    fn saves_that_cannot_be_read_are_not_missing() {
        let (_tmp, host, prefix, trash) = fixture();
        let locked = prefix.join("drive_c/users/me/Documents");
        let allow = |mode| fs::set_permissions(&locked, Permissions::from_mode(mode)).unwrap();
        allow(0o000);
        // Nothing is locked for root.
        if fs::read_dir(&locked).is_err() {
            let error = format!("{:#}", saves(&prefix).unwrap_err());
            assert!(error.contains("me/Documents"), "{error}");
            // Keeping them fails before anything has changed.
            assert!(reset(&host, "g", true, false, |p| Ok(fs::rename(p, &trash)?)).is_err());
            assert!(prefix.join("system.reg").is_file() && !trash.exists());
        }
        allow(0o755);
        assert_eq!(saves(&prefix).unwrap().len(), 2);
    }

    #[test]
    fn an_older_proton_rebuilds_the_prefix() {
        let (tmp, host, prefix, _) = fixture();
        let library = Library::new(&host);
        let build = tmp.path().join("Proton 9.0");
        let use_proton = |version: &str| {
            let script = format!("import os\nCURRENT_PREFIX_VERSION=\"{version}\"\n");
            write(build.join("proton"), &script);
            let text = format!(
                "name='G'\nrunner='proton'\nexe='~/g/game/g.exe'\nfolder='~/g'\nproton='{}'",
                build.display()
            );
            write(host.config_dir.join("games/g.toml"), &text);
            rebuild(&host, &library.get("g").unwrap()).unwrap()
        };
        // Made by Wine, which has no such file.
        assert_eq!(use_proton("9.0-203"), None);
        write(prefix.join("version"), "10.0-100\n");
        assert_eq!(use_proton("10.0-5"), None);
        assert_eq!(use_proton("11.0-1"), None);
        // Other builds on this computer don't matter here.
        let found = use_proton("9.0-203").unwrap();
        assert_eq!((&*found.build, &*found.made_by), ("Proton 9.0", "10.0"));

        let other = |name: &str, version: &str| {
            let build = tmp.path().join(name);
            let script = format!("CURRENT_PREFIX_VERSION=\"{version}\"\n");
            write(build.join("proton"), &script);
            build
        };
        let mut builds = vec![build.clone(), other("Proton 9.1", "9.1-1")];
        assert!(!has_newer(&builds, &[10, 0]));
        builds.push(other("Proton 11.0", "11.0-1"));
        assert!(has_newer(&builds, &[10, 0]));

        let game = library.get("g").unwrap();
        allow_rebuild(&host, &game, false).unwrap();
        assert!(tricks::installed(&host, &game).is_empty());
        assert_eq!(tricks::deleted(&host, &game).len(), 2);
    }

    #[test]
    fn failing_changes_nothing() {
        let (_tmp, host, prefix, trash) = fixture();
        assert!(reset(&host, "g", true, false, |_| anyhow::bail!("no trash")).is_err());
        assert!(prefix.join("system.reg").is_file());
        assert_eq!(fs::read_dir(prefix.parent().unwrap()).unwrap().count(), 1);

        let exe = prefix.join("drive_c/Foo/g.exe");
        write(exe.clone(), "");
        let text = format!(
            "name='G'\nrunner='wine'\nexe='{}'\nfolder='~/g'",
            exe.display()
        );
        write(host.config_dir.join("games/g.toml"), &text);
        let error = reset(&host, "g", false, false, |p| Ok(fs::rename(p, &trash)?)).unwrap_err();
        assert!(error.to_string().contains("the game itself"));
        assert!(exe.is_file());

        // Also by way of a link, and if the program is missing.
        symlink("prefix/drive_c/Foo", prefix.with_file_name("game")).unwrap();
        fs::rename(&exe, exe.with_file_name("renamed.exe")).unwrap();
        let text = "name='G'\nrunner='wine'\nexe='~/g/game/g.exe'\nfolder='~/g'";
        write(host.config_dir.join("games/g.toml"), text);
        let error = reset(&host, "g", false, false, |p| Ok(fs::rename(p, &trash)?)).unwrap_err();
        assert!(error.to_string().contains("the game itself"));
        assert!(exe.with_file_name("renamed.exe").is_file());

        // An update has failed and left the program's folder, or even that of
        // the game, under another name.
        let trash = |p: &Path| Ok(fs::rename(p, &trash)?);
        let foo = prefix.join("drive_c/Foo");
        let text = "name='G'\nrunner='wine'\nexe='~/g/game/bin/g.exe'\nfolder='~/g'";
        write(host.config_dir.join("games/g.toml"), text);
        assert!(reset(&host, "g", false, false, trash).is_err());
        fs::rename(&foo, prefix.join("drive_c/Foo.old")).unwrap();
        assert!(reset(&host, "g", false, false, trash).is_err());
        fs::rename(prefix.join("drive_c/Foo.old"), &foo).unwrap();

        // Only the program is a link into the prefix.
        let text = "name='G'\nrunner='wine'\nexe='~/g/start.exe'\nfolder='~/g'";
        write(host.config_dir.join("games/g.toml"), text);
        let start = prefix.with_file_name("start.exe");
        // The last two have led nowhere since an update failed.
        for target in [
            foo.join("renamed.exe"),
            foo.join("bin/g.exe"),
            "prefix/drive_c/Foo/bin/g.exe".into(),
        ] {
            let _ = fs::remove_file(&start);
            symlink(&target, &start).unwrap();
            let left = Library::new(&host).leftovers("g").unwrap();
            assert!(left.iter().any(|l| l.part == Part::Prefix && l.holds_game));
            assert!(
                reset(&host, "g", false, false, trash).is_err(),
                "{target:?}"
            );
        }
        assert!(foo.join("renamed.exe").is_file());
    }
}
