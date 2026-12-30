//! What GOG's installers contain.
//!
//! The ones for Linux are a script with a ZIP archive behind it. Unpacking that
//! is all it takes, so nothing of the installer itself ever runs.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zip::ZipArchive;

/// The folder in the archive that becomes the game's folder.
const CONTENT: &str = "data/noarch";
/// Starts the game, and is the same for all of them.
pub const START: &str = "start.sh";
/// Its name and version.
pub const INFO: &str = "gameinfo";

/// An add-on doesn't need to be able to start.
fn open(installer: &Path, addon: bool) -> Result<ZipArchive<BufReader<File>>> {
    let not_gog = || format!("{} is not an installer from GOG", installer.display());
    let archive = ZipArchive::new(BufReader::new(File::open(installer)?)).with_context(not_gog)?;
    let starts = archive.index_for_name(&format!("{CONTENT}/{START}"));
    let content = format!("{CONTENT}/");
    if starts.is_none()
        && !(addon
            && archive
                .file_names()
                .flatten()
                .any(|n| n.starts_with(&content)))
    {
        bail!(not_gog());
    }
    Ok(archive)
}

/// Whether this is one of GOG's installers for Linux games.
pub fn is_linux_installer(file: &Path) -> bool {
    file.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sh"))
        && open(file, false).is_ok()
}

/// The name of the game in a Linux installer.
pub fn name(installer: &Path) -> Option<String> {
    let mut archive = open(installer, false).ok()?;
    let info = archive.by_name(&format!("{CONTENT}/{INFO}")).ok()?;
    let mut text = String::new();
    info.take(10_000).read_to_string(&mut text).ok()?;
    let name = text.lines().next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Unpack a Linux game, or an add-on for one, into a new folder.
pub fn unpack(installer: &Path, folder: &Path, addon: bool, stop: &AtomicBool) -> Result<()> {
    let mut archive = open(installer, addon)?;
    std::fs::create_dir_all(folder.parent().context("no parent folder")?)?;
    std::fs::create_dir(folder).with_context(|| format!("cannot create {}", folder.display()))?;
    let mut links = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        // `None` for a path that leads out of the folder.
        let path = entry.enclosed_name();
        let path = path.context("the archive has an unsafe path")?;
        let Ok(path) = path.strip_prefix(CONTENT) else {
            continue;
        };
        let to = folder.join(path);
        if entry.is_dir() {
            std::fs::create_dir_all(to)?;
        } else if entry.is_symlink() {
            let mut target = String::new();
            entry.read_to_string(&mut target)?;
            if !stays_inside(path, Path::new(&target)) {
                bail!("unsafe link in archive: {} -> {target}", path.display());
            }
            links.push((to, target));
        } else {
            std::fs::create_dir_all(to.parent().unwrap_or(folder))?;
            let executable = entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
            let mode = match executable || path == Path::new(START) {
                true => 0o777,
                false => 0o666,
            };
            // The system takes away what the user's umask forbids.
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&to)
                .with_context(|| format!("cannot create {}", to.display()))?;
            copy(&mut entry, &mut file, stop)
                .with_context(|| format!("cannot unpack {}", path.display()))?;
        }
    }
    // Last, so that no file is ever written through a link.
    for (link, target) in links {
        std::fs::create_dir_all(link.parent().unwrap_or(folder))?;
        std::os::unix::fs::symlink(target, link)?;
    }
    Ok(())
}

/// Like `std::io::copy`, but can be stopped, because files can be huge.
fn copy(from: &mut impl Read, to: &mut impl Write, stop: &AtomicBool) -> Result<()> {
    let mut buffer = vec![0; 256 * 1024];
    loop {
        if stop.load(Ordering::Relaxed) {
            bail!("stopped");
        }
        match from.read(&mut buffer)? {
            0 => return Ok(()),
            count => to.write_all(&buffer[..count])?,
        }
    }
}

/// Whether a link at `path`, relative to the folder, points to something in it.
fn stays_inside(path: &Path, target: &Path) -> bool {
    let mut depth = path.components().count() as i32 - 1;
    target.components().all(|part| {
        match part {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return false,
        }
        depth >= 0
    })
}

/// The version of an unpacked Linux game.
pub fn unpacked_version(folder: &Path) -> Option<String> {
    let text = std::fs::read_to_string(folder.join(INFO)).ok()?;
    let version = text.lines().nth(1)?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

/// A game or add-on that is installed in a prefix.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Registered {
    pub version: String,
    /// Like `C:\GOG Games\Foo`.
    pub folder: String,
}

/// Arguments to install without questions. GOG's setup programs are made with
/// Inno Setup, which knows all of these. With only `/SILENT` there would still be
/// a large window, in which GOG advertises other games.
pub const SILENT: [&str; 4] = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"];

/// Without a sandbox, Wine writes the registry a moment after the last program
/// has ended. False if what `is_there` looks for doesn't appear.
pub fn wait_for_registry(
    prefix: &Path,
    is_there: impl Fn(&BTreeMap<String, Registered>) -> bool,
) -> bool {
    for _ in 0..20 {
        if is_there(&registered(prefix)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

/// What GOG's Windows installers noted in the registry, by ID. Programs in the
/// prefix can write there, too, so this is nothing to rely on for safety.
pub fn registered(prefix: &Path) -> BTreeMap<String, Registered> {
    const KEY: &str = r"[software\\wow6432node\\gog.com\\games\\";
    let bytes = std::fs::read(prefix.join("system.reg")).unwrap_or_default();
    let mut found = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in String::from_utf8_lossy(&bytes).lines() {
        if line.starts_with('[') {
            let line = line.to_lowercase();
            let id = line.strip_prefix(KEY).and_then(|l| l.split(']').next());
            current = id
                .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()))
                .map(String::from);
        } else if let Some(id) = &current
            && let Some((name, value)) = line.split_once("\"=\"")
        {
            let game: &mut Registered = found.entry(id.clone()).or_default();
            let value = unescape(value.strip_suffix('"').unwrap_or(value));
            match name.to_lowercase().as_str() {
                "\"ver" => game.version = value,
                "\"path" => game.folder = value,
                _ => {}
            }
        }
    }
    found
}

/// Undo what Wine does to text in its registry files.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some('x')) => {
                chars.next();
                let mut code = 0;
                for _ in 0..4 {
                    let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) else {
                        break;
                    };
                    code = code * 16 + digit;
                    chars.next();
                }
                out.extend(char::from_u32(code));
            }
            ('\\', Some(_)) => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// `goggame-<id>.info`, next to an installed Windows game.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    game_id: Option<String>,
    root_game_id: Option<String>,
    build_id: Option<String>,
    #[serde(default)]
    play_tasks: Vec<Task>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    #[serde(default)]
    is_primary: bool,
    path: Option<String>,
    arguments: Option<String>,
}

/// If GOG says that this program starts the game: the arguments it needs.
pub fn start_arguments(program: &Path) -> Option<Vec<String>> {
    let folders = program.ancestors().skip(1);
    folders
        .take_while(|folder| !folder.ends_with("drive_c"))
        .find_map(|folder| {
            let inside = program.strip_prefix(folder).ok()?;
            let inside = inside.to_string_lossy().to_lowercase();
            let task = primary_tasks(folder).into_iter().find(|task| {
                let path = task.path.as_deref().unwrap_or_default();
                path.replace('\\', "/").to_lowercase() == inside
            })?;
            Some(split(&task.arguments.unwrap_or_default()))
        })
}

/// The program that starts the game which is installed in a folder.
pub fn start_program(folder: &Path) -> Option<PathBuf> {
    let paths = primary_tasks(folder).into_iter().filter_map(|t| t.path);
    paths
        .map(|path| folder.join(path.replace('\\', "/")))
        .find(|path| path.is_file())
}

/// The build of a Windows game that this program belongs to. It is there even
/// if the game was installed without GOG's setup program.
pub fn build(program: &Path, id: &str) -> Option<String> {
    let name = format!("goggame-{id}.info");
    let mut files = program.ancestors().skip(1).map(|folder| folder.join(&name));
    let build = read_info(&files.find(|file| file.is_file())?)?.build_id?;
    let valid = !build.is_empty() && build.chars().all(|c| c.is_ascii_digit());
    valid.then_some(build)
}

fn read_info(file: &Path) -> Option<Info> {
    let text = std::fs::read_to_string(file).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn primary_tasks(folder: &Path) -> Vec<Task> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path())
        .filter(|path: &PathBuf| is_info(path))
        .filter_map(|path| read_info(&path))
        // Add-ons have a file of their own.
        .filter(|info| info.root_game_id.is_none() || info.root_game_id == info.game_id)
        .flat_map(|info| info.play_tasks)
        .filter(|task| task.is_primary)
        .collect()
}

fn is_info(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.starts_with("goggame-") && name.ends_with(".info")
}

/// Split arguments the way Windows does, where a backslash is part of a path.
fn split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                // Even "" is an argument.
                current.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => out.extend(current.take()),
            c => current.get_or_insert_default().push(c),
        }
    }
    out.extend(current);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use zip::write::{SimpleFileOptions, ZipWriter};

    /// An installer like GOG's: a script, other data, and then the archive.
    pub(crate) fn installer(path: &Path, link: &str) {
        let mut file = File::create(path).unwrap();
        file.write_all(b"#!/bin/sh\nexit 1\n\x00\x01binary")
            .unwrap();
        let mut zip = ZipWriter::new(file);
        let plain = SimpleFileOptions::default().unix_permissions(0o644);
        let program = plain.unix_permissions(0o755);
        for (name, options, text) in [
            ("meta/other", plain, "not part of the game"),
            ("data/noarch/gameinfo", plain, "Foo: The Bar\n1.0\nx\n"),
            ("data/noarch/start.sh", plain, "#!/bin/sh\n./game/foo\n"),
            ("data/noarch/game/foo", program, "#!/bin/sh\n"),
            ("data/noarch/game/data.txt", plain, "data"),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.add_symlink("data/noarch/game/link", link, plain)
            .unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn unpacks_linux_games() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("foo_1_0_123.sh");
        installer(&file, "data.txt");
        assert!(is_linux_installer(&file));
        assert_eq!(name(&file).as_deref(), Some("Foo: The Bar"));

        let folder = tmp.path().join("new/game");
        unpack(&file, &folder, false, &AtomicBool::new(false)).unwrap();
        let executable = |path: &str| {
            let mode = folder.join(path).metadata().unwrap().permissions().mode();
            mode & 0o100 != 0
        };
        assert!(executable("start.sh") && executable("game/foo"));
        assert!(!executable("game/data.txt"));
        let linked = std::fs::read_to_string(folder.join("game/link")).unwrap();
        assert_eq!(linked, "data");
        assert!(!folder.join("meta").exists());
        // Never into an existing folder, and not after "Stop".
        assert!(unpack(&file, &folder, false, &AtomicBool::new(false)).is_err());
        let other = tmp.path().join("other");
        assert!(unpack(&file, &other, false, &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn refuses_other_files_and_links_to_the_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("script.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        assert!(!is_linux_installer(&script));
        for (i, target) in ["/etc/passwd", "../../../x"].iter().enumerate() {
            let file = tmp.path().join(format!("{i}.sh"));
            installer(&file, target);
            let folder = tmp.path().join(format!("out{i}"));
            let error = unpack(&file, &folder, false, &AtomicBool::new(false)).unwrap_err();
            assert!(error.to_string().contains("unsafe link"), "{error}");
        }
        assert!(stays_inside(Path::new("a/b/c"), Path::new("../../d")));
        assert!(!stays_inside(Path::new("a/b"), Path::new("../../a/b")));
    }

    #[test]
    fn reads_the_registry() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(registered(tmp.path()).is_empty());
        let text = r#"WINE REGISTRY Version 2

[Software\\Wow6432Node\\GOG.com\\Games\\123] 1700000000
#time=1da
"gameName"="Foo"
"PATH"="C:\\GOG Games\\Caf\xe9 \"x\""
"ver"="1.2 (A)"

[Software\\Wow6432Node\\GOG.com\\Games\\..\\x] 1700000000
"ver"="9"
[Software\\Other] 1700000000
"ver"="8"
"#;
        std::fs::write(tmp.path().join("system.reg"), text).unwrap();
        let found = registered(tmp.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found["123"].version, "1.2 (A)");
        assert_eq!(found["123"].folder, "C:\\GOG Games\\Café \"x\"");
    }

    #[test]
    fn knows_what_starts_a_windows_game() {
        let tmp = tempfile::tempdir().unwrap();
        let game = tmp.path().join("drive_c/GOG Games/Old Game");
        std::fs::create_dir_all(&game).unwrap();
        let info = r#"{ "gameId": "1", "rootGameId": "1", "buildId": "55", "name": "Old Game", "playTasks": [
            { "category": "game", "isPrimary": true, "type": "FileTask",
              "path": "DOSBOX\\DOSBox.exe", "workingDir": "DOSBOX",
              "arguments": "-conf \"..\\old game.conf\" -noconsole -c exit" },
            { "type": "URLTask", "link": "https://example.com" }] }"#;
        std::fs::write(game.join("goggame-1.info"), info).unwrap();
        std::fs::write(game.join("goggame-2.info"), "nonsense").unwrap();
        let arguments = start_arguments(&game.join("dosbox/DOSBox.exe")).unwrap();
        let expected = ["-conf", "..\\old game.conf", "-noconsole", "-c", "exit"];
        assert_eq!(arguments, expected);
        assert_eq!(start_arguments(&game.join("setup.exe")), None);
        let program = game.join("DOSBOX/DOSBox.exe");
        assert_eq!(build(&program, "1").as_deref(), Some("55"));
        assert_eq!(build(&program, "2"), None);
        assert_eq!(build(&program, "3"), None);
        assert_eq!(split("  a \"\" b"), ["a", "", "b"]);
    }
}
