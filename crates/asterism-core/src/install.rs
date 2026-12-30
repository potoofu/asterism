//! Installing games from a setup file.
//!
//! GOG's installers for Linux are only unpacked. A Windows setup program runs in
//! the new game's own sandbox and prefix. Whatever it installs ends up inside
//! that prefix, where we then look for the game.

use crate::addons::Progress;
use crate::config::{Game, Global, Installed, Runner, Settings};
use crate::gog;
use crate::host::Host;
use crate::launch::{self, Plan};
use crate::library::{Library, NewGame, free_id, guess_name, guess_runner};
use crate::sandbox::{self, SandboxLayer};
use crate::setup_progress;
use crate::source::{Origin, Store};
use anyhow::{Context, Result, bail, ensure};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone)]
pub struct Install {
    pub name: String,
    /// The setup program, dressed up as a game with the final ID and prefix.
    setup: Game,
    installed: Installed,
}

impl Install {
    /// `location` is a folder in which the game gets its own subfolder.
    pub fn new(
        host: &Host,
        setup: &Path,
        name: Option<String>,
        runner: Option<Runner>,
        location: Option<PathBuf>,
    ) -> Result<Self> {
        let setup = host.expand(setup);
        if !setup.is_file() {
            bail!("{} is not a file", setup.display());
        }
        let runner = match gog::is_linux_installer(&setup) {
            true => Runner::Native,
            false => runner.unwrap_or_else(|| guess_runner(&setup)),
        };
        if runner == Runner::Native && !gog::is_linux_installer(&setup) {
            bail!("only Windows installers (.exe or .msi) and GOG's for Linux (.sh) are supported");
        }
        if runner == Runner::Steam {
            bail!("Steam installs its games itself");
        }
        let name = name.unwrap_or_else(|| name_from_setup(&setup));
        let name = name.trim().to_string();
        if name.is_empty() {
            bail!("a game needs a name");
        }
        // Everything has to be new, so that discarding a failed install can
        // never take older files with it.
        let library = Library::new(host);
        let location = check_location(host, location)?;
        let games = library.all()?;
        let id = free_id(&name, |id| {
            games.contains_key(id) || location.join(id).exists()
        });
        Ok(Self {
            setup: Game {
                folder: Some(location.join(&id)),
                id,
                name: name.clone(),
                runner,
                exe: Some(setup),
                args: Vec::new(),
                dir: None,
                prefix: None,
                appid: None,
                umu_id: None,
                source: None,
                installed: Installed::default(),
                tags: Vec::new(),
                program: false,
                save_folders: Vec::new(),
                settings: Settings::default(),
            },
            name,
            installed: Installed::default(),
        })
    }

    /// Remember the store that the game is from, and which version it is.
    pub fn from_store(mut self, origin: Origin, installed: Installed) -> Self {
        self.installed = installed;
        self.setup.source = Some(origin);
        self
    }

    pub fn id(&self) -> &str {
        &self.setup.id
    }

    /// Whether this is only unpacked with `unpack`, instead of running `plan`
    /// and letting the user choose one of the `programs`.
    pub fn is_archive(&self) -> bool {
        self.setup.runner == Runner::Native
    }

    /// Unpack the game, add it to the library and return its ID.
    pub fn unpack(&self, host: &Host, stop: &AtomicBool) -> Result<String> {
        let setup = self.setup.exe.as_ref().context("no setup file")?;
        // Where `gather` would put it, too.
        let folder = launch::data_dir(host, &self.setup).join("game");
        gog::unpack(setup, &folder, false, stop)?;
        self.finish(host, &folder.join(gog::START))
    }

    pub fn prefix(&self, host: &Host) -> PathBuf {
        launch::prefix_dir(host, &self.setup)
    }

    /// The folder that holds this game's folder.
    pub fn location(&self, host: &Host) -> PathBuf {
        let mut folder = launch::data_dir(host, &self.setup);
        folder.pop();
        folder
    }

    pub fn plan(&self, host: &Host, global: &Global, one_off: &SandboxLayer) -> Result<Plan> {
        launch::plan_installer(host, global, &self.setup, one_off)
    }

    /// Whether the setup program is known to work with `install_silently`.
    pub fn can_be_silent(&self) -> bool {
        let is_gog = self.setup.source.as_ref();
        is_gog.is_some_and(|s| s.store == Store::Gog) && !self.is_archive()
    }

    /// Run the setup program without its questions. Returns the ID of the game if
    /// it is in the library then, or `None` if the user has to choose one of the
    /// `programs`. After an error, `plan` can still work.
    pub fn install_silently(
        &self,
        host: &Host,
        one_off: &SandboxLayer,
        progress: &Progress,
    ) -> Result<Option<String>> {
        let stop = &progress.transfer.stop;
        let file = self.setup.exe.as_ref().context("no setup file")?;
        let mut setup = self.setup.clone();
        setup.args = gog::SILENT.map(String::from).into();
        let global = Library::new(host).global()?;
        let plan = launch::plan_installer(host, &global, &setup, one_off)?;
        let status = setup_progress::watch(file, &progress.percent, || plan.run_until(stop))?;
        ensure!(!stop.load(Ordering::Relaxed), "stopped");
        ensure!(status.success(), "the setup ended with an error ({status})");
        let programs = self.programs(host);
        ensure!(
            !programs.is_empty(),
            "the setup ended without installing it"
        );
        // Updates need this later. The ID can be another one than that of the
        // product, and the game works without it.
        gog::wait_for_registry(&self.prefix(host), |found| !found.is_empty());
        match known_game(&programs) {
            Some(program) => Ok(Some(self.finish(host, program)?)),
            None => Ok(None),
        }
    }

    /// Installed programs, the most likely game first.
    pub fn programs(&self, host: &Host) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let drive = self.prefix(host).join("drive_c");
        collect_programs(&drive, &drive, &mut found);
        let wanted = letters(&self.name);
        found.sort_by_key(|(path, size)| {
            let stem = letters(&path.file_stem().unwrap_or_default().to_string_lossy());
            let matches = !stem.is_empty() && (wanted.contains(&stem) || stem.contains(&wanted));
            let known = gog::start_arguments(path).is_some();
            (!known, !matches, Reverse(*size), path.clone())
        });
        found.into_iter().map(|(path, _)| path).collect()
    }

    pub fn finish(&self, host: &Host, program: &Path) -> Result<String> {
        Library::new(host).add(NewGame {
            exe: program.to_path_buf(),
            name: Some(self.name.clone()),
            id: Some(self.setup.id.clone()),
            runner: Some(self.setup.runner),
            folder: self.setup.folder.clone(),
            args: gog::start_arguments(program).unwrap_or_default(),
            source: self.setup.source.clone(),
            installed: self.installed.clone(),
            ..Default::default()
        })
    }

    /// Folders this install created, for discarding it.
    pub fn created(&self, host: &Host) -> Vec<PathBuf> {
        let mut folders = vec![launch::data_dir(host, &self.setup)];
        folders.retain(|f| f.is_dir());
        folders
    }
}

/// The only one that GOG says is the game.
fn known_game(programs: &[PathBuf]) -> Option<&PathBuf> {
    let mut known = programs
        .iter()
        .filter(|p| gog::start_arguments(p).is_some());
    let first = known.next();
    first.filter(|_| known.next().is_none())
}

/// The folder in which new games get their own; `None` for the default.
pub fn check_location(host: &Host, location: Option<PathBuf>) -> Result<PathBuf> {
    let location = match location {
        Some(location) => host.expand(&location),
        None => Library::new(host).games_folder()?,
    };
    if location != host.data_dir.join("games") {
        sandbox::check_path(host, &location, false)?;
    }
    Ok(location)
}

/// Folders that Wine, Proton or runtime installers fill, but games don't.
const SKIP_TOP: &[&str] = &["openxr", "vrclient", "windows"];
const SKIP_PROGRAM_FILES: &[&str] = &[
    "common files",
    "internet explorer",
    "steam",
    "windows media player",
    "windows nt",
];
const SKIP_ANYWHERE: &[&str] = &[
    "__installer",
    "__redist",
    "__support",
    "_commonredist",
    "_redist",
    "commonredist",
    "directx",
    "dotnet",
    "dotnetcore",
    "package cache",
    "redist",
    "temp",
    "vcredist",
];
/// Helpers that come with games.
const SKIP_PROGRAM: &[&str] = &[
    "crashhandler",
    "crashpad",
    "crashreport",
    "dotnet",
    "dxsetup",
    "dxwebsetup",
    "setup",
    "unins",
    "vc_redist",
    "vcredist",
];

/// The same for a game's own folder, where nothing is Wine's.
pub(crate) fn windows_programs(folder: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    // No folder is the drive then.
    collect_programs(Path::new(""), folder, &mut found);
    found
}

fn collect_programs(drive: &Path, dir: &Path, found: &mut Vec<(PathBuf, u64)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy().to_lowercase();
        // Neither branch is true for symlinks, so this never leaves the prefix.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            let in_program_files = dir.parent() == Some(drive)
                && dir
                    .file_name()
                    .is_some_and(|d| d.to_string_lossy().starts_with("Program Files"));
            let skip = SKIP_ANYWHERE.contains(&name.as_str())
                || dir == drive && SKIP_TOP.contains(&name.as_str())
                || in_program_files && SKIP_PROGRAM_FILES.contains(&name.as_str());
            if !skip {
                collect_programs(drive, &path, found);
            }
        } else if kind.is_file()
            && name.ends_with(".exe")
            && !SKIP_PROGRAM.iter().any(|s| name.contains(s))
        {
            found.push((path, entry.metadata().map_or(0, |m| m.len())));
        }
    }
}

pub(crate) fn letters(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// "setup_hollow_knight_1.5.78_(64bit).exe" -> "Hollow Knight"
pub fn name_from_setup(setup: &Path) -> String {
    if let Some(name) = gog::name(setup) {
        return name;
    }
    const NOISE: &[&str] = &[
        "gog",
        "install",
        "installer",
        "setup",
        "win",
        "win32",
        "win64",
        "windows",
        "x64",
        "x86",
    ];
    let stem = setup.file_stem().unwrap_or_default().to_string_lossy();
    let mut words = Vec::new();
    for word in stem.split(['_', '-', ' ']).filter(|w| !w.is_empty()) {
        let digits = word.trim_start_matches(['v', 'V']);
        let version = digits.starts_with(|c: char| c.is_ascii_digit()) && digits.contains('.');
        if version || word.starts_with(['(', '[']) {
            break;
        }
        if !NOISE.contains(&word.to_lowercase().as_str()) {
            words.push(word);
        }
    }
    match (words.is_empty(), setup.parent()) {
        // Just "setup.exe": the folder says more.
        (true, Some(folder)) => guess_name(&folder.join("game.exe")),
        _ => guess_name(Path::new(&format!("{}.exe", words.join(" ")))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Store;

    #[test]
    fn names() {
        let name = |p: &str| name_from_setup(Path::new(p));
        assert_eq!(
            name("/d/setup_hollow_knight_1.5.78.11833_(64bit)_(51247).exe"),
            "Hollow Knight"
        );
        assert_eq!(
            name("/d/setup_divinity_original_sin_2_3.6.117.exe"),
            "Divinity Original Sin 2"
        );
        assert_eq!(name("/d/itch-setup.exe"), "Itch");
        assert_eq!(name("/d/Some Game/setup.exe"), "Some Game");
        assert_eq!(name("/d/FooBarInstaller-v2.0.msi"), "FooBarInstaller");
    }

    #[test]
    fn unpacks_linux_games_into_one_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let setup = tmp.path().join("foo_the_bar_1_0_123.sh");
        gog::tests::installer(&setup, "data.txt");
        let origin = Origin {
            store: Store::Gog,
            id: "123".into(),
        };
        let install = Install::new(&host, &setup, None, None, None).unwrap();
        let install = install.from_store(origin.clone(), Installed::default());
        assert!(install.is_archive() && !install.can_be_silent());
        assert_eq!(
            (install.id(), &*install.name),
            ("foo-the-bar", "Foo: The Bar")
        );
        let id = install.unpack(&host, &AtomicBool::new(false)).unwrap();
        let game = Library::new(&host).get(&id).unwrap();
        assert_eq!(game.runner, Runner::Native);
        assert!(game.is_from(&origin));
        assert!(
            game.exe
                .as_ref()
                .unwrap()
                .ends_with("foo-the-bar/game/start.sh")
        );
        // Nothing is left to move together.
        assert!(crate::gather::is_gathered(&host, &game));

        std::fs::write(&setup, "#!/bin/sh\n").unwrap();
        assert!(Install::new(&host, &setup, None, None, None).is_err());
    }

    #[test]
    fn only_adds_a_game_that_is_certain() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let folder = tmp.path().join("drive_c/GOG Games/Foo");
        std::fs::create_dir_all(&folder).unwrap();
        let programs = ["foo.exe", "config.exe"].map(|name| folder.join(name));
        assert_eq!(known_game(&programs), None);
        let info = |id: &str, exe: &str| {
            let text = format!(
                r#"{{ "gameId": "{id}", "playTasks": [{{ "isPrimary": true, "path": "{exe}" }}] }}"#
            );
            std::fs::write(folder.join(format!("goggame-{id}.info")), text).unwrap();
        };
        info("1", "foo.exe");
        assert_eq!(known_game(&programs), Some(&programs[0]));
        info("2", "config.exe");
        assert_eq!(known_game(&programs), None);

        // Nothing is known about other setup programs.
        let setup = tmp.path().join("setup_foo.exe");
        std::fs::write(&setup, "").unwrap();
        let install = Install::new(&host, &setup, None, Some(Runner::Wine), None).unwrap();
        assert!(!install.can_be_silent());
        let origin = Origin {
            store: Store::Gog,
            id: "1".into(),
        };
        let install = install.from_store(origin, Installed::default());
        assert!(install.can_be_silent());
    }

    #[test]
    fn finds_the_game_and_only_the_game() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let file = |path: &Path, size: usize| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; size]).unwrap();
        };
        let setup = tmp.path().join("dl/setup_foo_bar_1.0.exe");
        file(&setup, 1);
        let location = tmp.path().join("ssd");
        std::fs::create_dir(&location).unwrap();
        let install = Install::new(&host, &setup, None, None, Some(location.clone())).unwrap();
        assert_eq!((install.id(), install.created(&host)), ("foo-bar", vec![]));

        let drive = location.join("foo-bar/prefix/drive_c");
        for (path, size) in [
            ("GOG Games/Foo Bar/FooBar.exe", 10),
            ("GOG Games/Foo Bar/tools/Editor.EXE", 50),
            ("GOG Games/Foo Bar/unins000.exe", 90),
            ("GOG Games/Foo Bar/UnityCrashHandler64.exe", 90),
            ("GOG Games/Foo Bar/__redist/x.exe", 90),
            ("Program Files (x86)/Steam/steam.exe", 90),
            ("Program Files/Internet Explorer/iexplore.exe", 90),
            ("windows/notepad.exe", 90),
        ] {
            file(&drive.join(path), size);
        }
        std::os::unix::fs::symlink(tmp.path().join("dl"), drive.join("outside")).unwrap();
        let game = drive.join("GOG Games/Foo Bar");
        let expected = [game.join("FooBar.exe"), game.join("tools/Editor.EXE")];
        assert_eq!(install.programs(&host), expected);
        // GOG knows better than a guess.
        let info =
            r#"{"playTasks":[{"isPrimary":true,"path":"tools\\Editor.exe","arguments":"-x"}]}"#;
        std::fs::write(game.join("goggame-1.info"), info).unwrap();
        assert_eq!(install.programs(&host)[0], expected[1]);
        std::fs::remove_file(game.join("goggame-1.info")).unwrap();

        let id = install.finish(&host, &expected[0]).unwrap();
        let saved = Library::new(&host).get(&id).unwrap();
        assert_eq!(saved.folder, Some(location.join("foo-bar")));
        // Installing again must not reuse the folder.
        let again = Install::new(&host, &setup, None, None, Some(location)).unwrap();
        assert_eq!(again.id(), "foo-bar-2");
    }
}
