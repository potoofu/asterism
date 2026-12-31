//! Updates, add-ons and extras for a game that is already installed.
//!
//! For Linux games they are unpacked over the game. Windows ones are setup
//! programs again, which run in the game's own sandbox and prefix.

use crate::backup::{self, Reason};
use crate::config::{Game, Installed, Runner};
use crate::gog;
use crate::host::Host;
use crate::launch;
use crate::library::Library;
use crate::prefix;
use crate::sandbox::SandboxLayer;
use crate::setup_progress;
use crate::source::{Account, Extra, Installer, Origin, Product, Transfer};
use crate::unfinished::{self, Rest};
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// One thing to download, and to install unless it is an extra.
#[derive(Debug, Clone)]
pub enum Job {
    Install {
        /// The ID of the game itself or of an add-on.
        product: String,
        name: String,
        installer: Installer,
        /// It is one of `Product::patches`.
        patch: bool,
    },
    Extra(Extra),
    /// Run a setup program that was an extra; see `extra_setup`.
    Setup {
        name: String,
        file: PathBuf,
    },
}

impl Job {
    pub fn name(&self) -> &str {
        match self {
            Job::Install { name, .. } | Job::Setup { name, .. } => name,
            Job::Extra(extra) => &extra.name,
        }
    }

    pub fn size(&self) -> u64 {
        match self {
            Job::Install { installer, .. } => installer.size,
            Job::Extra(extra) => extra.size,
            Job::Setup { .. } => 0,
        }
    }
}

/// Connects running jobs with whoever waits for them.
#[derive(Debug, Default)]
pub struct Progress {
    /// The number of the current job.
    pub job: AtomicUsize,
    /// The download is done, and is being installed.
    pub installing: AtomicBool,
    /// How far the installation is, or 0 if that isn't known.
    pub percent: AtomicU64,
    /// Of the current job. Its `stop` ends everything.
    pub transfer: Transfer,
}

/// How an installed product compares with the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Missing,
    Current,
    /// Installed, but as this other version.
    Old(String),
    /// Installed, but nobody knows which version.
    Unknown,
}

/// What is installed of a game, with versions by ID.
pub fn installed(host: &Host, game: &Game) -> BTreeMap<String, String> {
    let mut all: BTreeMap<String, String> = match game.runner {
        Runner::Wine | Runner::Proton => gog::registered(&launch::prefix_dir(host, game))
            .into_iter()
            .map(|(id, found)| (id, found.version))
            .collect(),
        _ => BTreeMap::new(),
    };
    if let Some(origin) = &game.source {
        // Surely installed, even if nobody knows the version.
        let version = root(host, game)
            .ok()
            .and_then(|r| gog::unpacked_version(&r));
        all.entry(origin.id.clone())
            .or_insert(version.unwrap_or_default());
    }
    // What we installed ourselves is spelled the way the store does it.
    all.extend(game.installed.versions.clone());
    all
}

/// Ask the store for the version of a game that was installed without its setup
/// program, for example by another launcher.
pub fn find_version(host: &Host, game: &Game, account: &dyn Account) -> Option<String> {
    let origin = game.source.as_ref()?;
    let windows = matches!(game.runner, Runner::Wine | Runner::Proton);
    let known = installed(host, game);
    if !windows || known.get(&origin.id).is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let build = gog::build(&host.expand(game.exe.as_ref()?), &origin.id)?;
    account.version_of_build(&origin.id, &build).ok().flatten()
}

/// The installer that fits an installed game.
pub fn installer<'a>(game: &Game, product: &'a Product) -> Option<&'a Installer> {
    let windows = game.runner != Runner::Native;
    product.installers.iter().find(|i| i.windows == windows)
}

pub fn state(game: &Game, product: &Product, installed: &BTreeMap<String, String>) -> State {
    let Some(version) = installed.get(&product.id) else {
        return State::Missing;
    };
    let latest = installer(game, product).and_then(|i| i.version.as_ref());
    match latest {
        Some(_) if version.is_empty() => State::Unknown,
        Some(latest) if latest != version => State::Old(version.clone()),
        _ => State::Current,
    }
}

/// A small download that updates exactly this version to the latest one.
pub fn patch<'a>(game: &Game, product: &'a Product, version: &str) -> Option<&'a Installer> {
    let full = installer(game, product)?;
    let mut patches = product.patches.iter();
    let fits = |(from, patch): &&(String, Installer)| {
        from == version
            && patch.windows == full.windows
            && patch.version == full.version
            && patch.language == full.language
    };
    patches.find(fits).map(|(_, patch)| patch)
}

/// Where an extra is once it has been downloaded.
pub fn extra_folder(host: &Host, game: &Game, extra: &Extra) -> PathBuf {
    launch::data_dir(host, game)
        .join("extras")
        .join(&extra.name)
}

/// Whether an extra has been downloaded. An empty folder doesn't count, because
/// its files were moved somewhere else. A link does: the user has put it there.
pub fn has_extra(host: &Host, game: &Game, extra: &Extra) -> bool {
    let folder = extra_folder(host, game, extra);
    let has_files = || std::fs::read_dir(&folder).is_ok_and(|mut files| files.next().is_some());
    folder.is_symlink() || has_files()
}

/// Some extras are setup programs that change the game, such as better sound.
pub fn extra_setup(game: &Game, folder: &Path) -> Option<PathBuf> {
    if !matches!(game.runner, Runner::Wine | Runner::Proton) {
        return None;
    }
    let files = std::fs::read_dir(folder).ok()?.flatten().map(|e| e.path());
    let is_setup = |file: &PathBuf| {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let name = name.to_lowercase();
        name.ends_with(".exe") && ["setup", "patch"].iter().any(|s| name.starts_with(s))
    };
    files.filter(is_setup).min()
}

/// Do all jobs for a game, one after the other. The error can be a `NoBackup`,
/// unless `skip_backup`; `progress` tells which job it was.
pub fn run(
    host: &Host,
    id: &str,
    account: &dyn Account,
    jobs: &[Job],
    skip_backup: bool,
    progress: &Progress,
) -> Result<()> {
    let back_up = || back_up(host, id, skip_backup);
    for (number, job) in jobs.iter().enumerate() {
        progress.installing.store(false, Ordering::Relaxed);
        progress.transfer.done.store(0, Ordering::Relaxed);
        progress.job.store(number, Ordering::Relaxed);
        // Read again each time, because the job before has changed it.
        let game = Library::new(host).get(id)?;
        let result = match job {
            Job::Extra(extra) => download_extra(host, &game, account, extra, &progress.transfer),
            Job::Install {
                product,
                installer,
                patch,
                ..
            } => {
                let name = match job.name() == game.name {
                    true => game.name.clone(),
                    false => format!("{}: {}", game.name, job.name()),
                };
                // Better to fail now than after a large download.
                let result = back_up()
                    .and_then(|()| {
                        download_update(host, &game, account, product, name, installer, progress)
                    })
                    .and_then(|download| {
                        // The saves may have changed meanwhile.
                        let result = back_up();
                        let transfer = &progress.transfer;
                        if transfer.stop.load(Ordering::Relaxed) {
                            delete_stopped(host, &download.0, transfer);
                            bail!("stopped");
                        }
                        result?;
                        install_update(host, &game, product, installer, &download, progress)
                    });
                let stopped = progress.transfer.stop.load(Ordering::Relaxed);
                // GOG's patches fail when the game isn't exactly as they expect.
                if *patch && !stopped && progress.installing.load(Ordering::Relaxed) {
                    result
                        .context("installing only the changes failed. Update again with everything")
                } else {
                    result
                }
            }
            Job::Setup { file, .. } => {
                back_up()?;
                ensure!(!progress.transfer.stop.load(Ordering::Relaxed), "stopped");
                progress.installing.store(true, Ordering::Relaxed);
                run_setup(host, &game, None, file, progress)
            }
        };
        result.with_context(|| job.name().to_string())?;
    }
    Ok(())
}

fn back_up(host: &Host, id: &str, skip: bool) -> Result<()> {
    // Outside of `before`: that the game is running has nothing to do with it.
    let _lock = launch::lock_out(host, id)?;
    backup::before(skip, || backup::automatic_locked(host, id, Reason::Update))
}

fn part_folder(host: &Host, game: &Game, extra: &Extra) -> PathBuf {
    extra_folder(host, game, extra).with_file_name(format!(".{}.part", extra.name))
}

fn update_folder(host: &Host, game: &Game, product: &str) -> Result<(Origin, PathBuf)> {
    let origin = Origin {
        store: game.source.as_ref().context("not from a store")?.store,
        id: product.into(),
    };
    let data = launch::data_dir(host, game);
    let location = data.parent().context("no parent folder")?;
    let folder = unfinished::folder_for_update(host, location, &origin)?;
    Ok((origin, folder))
}

/// Where these jobs download to.
pub fn folders(host: &Host, game: &Game, jobs: &[Job]) -> Vec<PathBuf> {
    let folder = |job: &Job| match job {
        Job::Install { product, .. } => Some(update_folder(host, game, product).ok()?.1),
        Job::Extra(extra) => Some(part_folder(host, game, extra)),
        Job::Setup { .. } => None,
    };
    jobs.iter().filter_map(folder).collect()
}

fn download_extra(
    host: &Host,
    game: &Game,
    account: &dyn Account,
    extra: &Extra,
    transfer: &Transfer,
) -> Result<()> {
    let folder = extra_folder(host, game, extra);
    if has_extra(host, game, extra) {
        return Ok(());
    }
    // Only gets its real name once everything is there. That also replaces an
    // empty folder, but never one with files.
    let part = part_folder(host, game, extra);
    fetch(host, account, (&extra.files, extra.size), &part, transfer)?;
    std::fs::rename(&part, &folder)?;
    Ok(())
}

/// Download, and clean up if the user stops it. After any other error, or when
/// Asterism quits, the files stay, so that the next try can continue.
fn fetch(
    host: &Host,
    account: &dyn Account,
    (files, size): (&[String], u64),
    folder: &Path,
    transfer: &Transfer,
) -> Result<PathBuf> {
    let result = account.download(host, files, size, folder, transfer);
    if result.is_err() && transfer.stop.load(Ordering::Relaxed) {
        delete_stopped(host, folder, transfer);
    }
    result
}

/// The files only stay if Asterism quits.
fn delete_stopped(host: &Host, folder: &Path, transfer: &Transfer) {
    if !transfer.keep.load(Ordering::Relaxed) {
        let _ = unfinished::delete(host, folder);
    }
}

/// Returns the folder of the download, and the file to start in it.
fn download_update(
    host: &Host,
    game: &Game,
    account: &dyn Account,
    product: &str,
    name: String,
    installer: &Installer,
    progress: &Progress,
) -> Result<(PathBuf, PathBuf)> {
    if installer.windows {
        // Better to fail now than after a large download.
        registered_folder(host, game)?;
    }
    let (origin, folder) = update_folder(host, game, product)?;
    let rest = Rest {
        name,
        folder: folder.clone(),
        game: None,
    };
    // Not worth failing for: only its name would be missing in a list.
    let _ = unfinished::save_update(host, &origin, &rest);
    let transfer = &progress.transfer;
    let setup = fetch(
        host,
        account,
        (&installer.files, installer.size),
        &folder,
        transfer,
    )?;
    Ok((folder, setup))
}

fn install_update(
    host: &Host,
    game: &Game,
    product: &str,
    installer: &Installer,
    (folder, setup): &(PathBuf, PathBuf),
    progress: &Progress,
) -> Result<()> {
    progress.installing.store(true, Ordering::Relaxed);
    let result = match installer.windows {
        true => run_setup(host, game, Some(product), setup, progress),
        false => unpack_over(host, game, product, setup, &progress.transfer.stop),
    };
    // It is complete, so starting over with it would not help.
    let _ = unfinished::delete(host, folder);
    result?;
    let new: Installed = installer.as_installed(product);
    Library::new(host).add_installed(&game.id, &new)
}

/// The folder that holds the whole game.
fn root(host: &Host, game: &Game) -> Result<PathBuf> {
    let exe = game.exe.as_ref().context("the game has no program")?;
    let folder = match &game.dir {
        Some(dir) => host.expand(dir),
        None => host.expand(exe).parent().context("no folder")?.into(),
    };
    launch::real_folder(host, game, &folder)
}

// ---- Linux ----

fn unpack_over(
    host: &Host,
    game: &Game,
    product: &str,
    setup: &Path,
    stop: &AtomicBool,
) -> Result<()> {
    // Not while the game runs.
    let _lock = launch::lock_out(host, &game.id)?;
    // It may have moved during the download.
    let game = &Library::new(host).get(&game.id)?;
    let root = root(host, game)?;
    ensure!(
        root.join(gog::START).is_file(),
        "{} doesn't look like a game from GOG",
        root.display()
    );
    let addon = game.source.as_ref().is_some_and(|s| s.id != product);
    // On the same drive. Unpacking can fail, and should not harm the game then.
    let new = root.with_file_name(format!(".{}-update", game.id));
    if new.exists() {
        std::fs::remove_dir_all(&new)?;
    }
    let result = gog::unpack(setup, &new, addon, stop).and_then(|()| {
        if addon {
            // These two say what the game is and how it starts.
            for file in [gog::START, gog::INFO] {
                let _ = std::fs::remove_file(new.join(file));
            }
        }
        merge(&new, &root)
    });
    let _ = std::fs::remove_dir_all(&new);
    result
}

/// Move everything in `from` to `to`, replacing files that exist. The game can
/// write to its folder, so links in there must never be followed: they could
/// lead anywhere.
fn merge(from: &Path, to: &Path) -> Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let old = target.symlink_metadata().ok();
        let was_folder = old.as_ref().is_some_and(|old| old.is_dir());
        match (entry.file_type()?.is_dir(), was_folder) {
            (true, true) => {
                merge(&entry.path(), &target)?;
                continue;
            }
            (false, true) => bail!("{} is a folder now", target.display()),
            (true, false) if old.is_some() => std::fs::remove_file(&target)?,
            _ => {}
        }
        std::fs::rename(entry.path(), &target)
            .with_context(|| format!("cannot replace {}", target.display()))?;
    }
    Ok(())
}

// ---- Windows ----

/// Where the setup programs have to install to.
fn registered_folder(host: &Host, game: &Game) -> Result<String> {
    let origin = game.source.as_ref().context("not from a store")?;
    let known = gog::registered(&launch::prefix_dir(host, game)).remove(&origin.id);
    let folder = known.map(|g| g.folder).filter(|f| !f.is_empty());
    folder.context(
        "its prefix doesn't say where the game is installed. Install the game again instead",
    )
}

/// `product` is what it has to install. Without that nothing is known about
/// the setup program, so the user has to click through it.
fn run_setup(
    host: &Host,
    game: &Game,
    product: Option<&str>,
    setup: &Path,
    progress: &Progress,
) -> Result<()> {
    let prefix = launch::prefix_dir(host, game);
    ensure!(
        prefix::rebuild(host, game)?.is_none(),
        "the game uses an older Proton than before. Start it once, or choose a newer one"
    );
    let folder = registered_folder(host, game)?;
    let mut program = game.clone();
    program.exe = Some(setup.into());
    program.dir = None;
    program.args = vec![format!("/DIR={folder}")];
    if product.is_some() {
        program.args.extend(gog::SILENT.map(String::from));
    }
    // The prefix may only have a link to the game.
    let access = SandboxLayer {
        write: vec![root(host, game)?],
        ..Default::default()
    };
    let global = Library::new(host).global()?;
    let plan = launch::plan_installer(host, &global, &program, &access)?;
    let stop = &progress.transfer.stop;
    let run = || plan.run_until(stop);
    let status = match product {
        Some(_) => setup_progress::watch(setup, &progress.percent, run)?,
        None => run()?,
    };
    ensure!(!stop.load(Ordering::Relaxed), "stopped");
    ensure!(status.success(), "the setup ended with an error ({status})");
    let Some(product) = product else {
        return Ok(());
    };
    ensure!(
        gog::wait_for_registry(&prefix, |found| found.contains_key(product)),
        "the setup ended without installing it"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Details, Found, Store};
    use std::os::unix::fs::symlink;

    /// "Downloads" by copying files.
    struct Fake;

    impl Account for Fake {
        fn login_page(&self) -> &'static str {
            ""
        }
        fn last_page(&self) -> &'static str {
            ""
        }
        fn is_logged_in(&self, _: &Host) -> bool {
            true
        }
        fn log_in(&self, _: &Host, _: &str) -> Result<()> {
            Ok(())
        }
        fn log_out(&self, _: &Host) -> Result<()> {
            Ok(())
        }
        fn find(&self, _: &str) -> Result<Found> {
            unreachable!()
        }

        fn installers(&self, _: &Host, _: &Found) -> Result<Vec<Installer>> {
            bail!("not used")
        }
        fn details(&self, _: &Host, _: &str, _: Option<&str>) -> Result<Details> {
            bail!("not used")
        }
        fn version_of_build(&self, _: &str, build: &str) -> Result<Option<String>> {
            Ok((build == "55").then(|| "1.0".into()))
        }
        fn download(
            &self,
            _: &Host,
            files: &[String],
            _: u64,
            folder: &Path,
            transfer: &Transfer,
        ) -> Result<PathBuf> {
            std::fs::create_dir_all(folder)?;
            ensure!(!transfer.stop.load(Ordering::Relaxed), "stopped");
            let from = Path::new(&files[0]);
            let to = folder.join(from.file_name().unwrap());
            std::fs::copy(from, &to)?;
            // As if the user stops it right after the download.
            if from.ends_with("stopped.sh") {
                transfer.stop.store(true, Ordering::Relaxed);
            }
            Ok(to)
        }
    }

    fn offer(file: &Path, version: &str) -> Installer {
        Installer {
            windows: false,
            language: "English".into(),
            version: Some(version.into()),
            size: 1,
            files: vec![file.display().to_string()],
        }
    }

    #[test]
    fn knows_windows_games_from_other_launchers() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let root = tmp.join("games/foo/game");
        std::fs::create_dir_all(&root).unwrap();
        let info = root.join("goggame-1.info");
        std::fs::write(&info, r#"{ "gameId": "1", "buildId": "55" }"#).unwrap();
        let text = format!(
            "name='Foo'\nrunner='proton'\nexe='{}/bin/foo.exe'\nfolder='{}'\n[source]\nstore='gog'\nid='1'",
            root.display(),
            tmp.join("games/foo").display()
        );
        std::fs::create_dir_all(host.config_dir.join("games")).unwrap();
        std::fs::write(host.config_dir.join("games/foo.toml"), text).unwrap();
        let game = Library::new(&host).get("foo").unwrap();

        let setup = tmp.join("setup.exe");
        std::fs::write(&setup, "").unwrap();
        let mut full = offer(&setup, "1.0");
        full.windows = true;
        let product = Product {
            id: "1".into(),
            name: "Foo".into(),
            installers: vec![full.clone()],
            patches: Vec::new(),
        };
        // Not knowing the version doesn't make it an old one.
        let known = installed(&host, &game);
        assert_eq!(state(&game, &product, &known), State::Unknown);
        assert_eq!(find_version(&host, &game, &Fake).as_deref(), Some("1.0"));
        std::fs::write(&info, r#"{ "gameId": "1", "buildId": "54" }"#).unwrap();
        assert_eq!(find_version(&host, &game, &Fake), None);

        // Fails before downloading anything.
        let job = Job::Install {
            product: "1".into(),
            name: "Foo".into(),
            installer: full,
            patch: false,
        };
        let progress = Progress::default();
        let error = run(&host, "foo", &Fake, &[job], false, &progress).unwrap_err();
        assert!(format!("{error:#}").contains("where the game is installed"));
        assert!(!progress.installing.load(Ordering::Relaxed));

        // Stopped during the backup, so the setup doesn't even start.
        let job = Job::Setup {
            name: "Foo".into(),
            file: setup,
        };
        progress.transfer.stop.store(true, Ordering::Relaxed);
        let error = run(&host, "foo", &Fake, &[job], false, &progress).unwrap_err();
        assert!(format!("{error:#}").contains("stopped"), "{error:#}");
        assert!(!progress.installing.load(Ordering::Relaxed));
    }

    #[test]
    fn updates_and_extends_linux_games() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let root = tmp.join("games/foo/game");
        std::fs::create_dir_all(root.join("game/saves")).unwrap();
        for (file, text) in [
            ("start.sh", "old"),
            ("gameinfo", "Foo\n0.9\n"),
            ("game/data.txt", "old"),
            ("game/saves/1", "mine"),
        ] {
            std::fs::write(root.join(file), text).unwrap();
        }
        // The game may have left a trap where the update puts a file.
        let outside = tmp.join("outside");
        std::fs::write(&outside, "untouched").unwrap();
        symlink(&outside, root.join("game/foo")).unwrap();
        let text = format!(
            "name='Foo'\nrunner='native'\nexe='{}/start.sh'\nfolder='{}'\n[source]\nstore='gog'\nid='1'",
            root.display(),
            tmp.join("games/foo").display()
        );
        std::fs::create_dir_all(host.config_dir.join("games")).unwrap();
        std::fs::write(host.config_dir.join("games/foo.toml"), text).unwrap();
        let library = Library::new(&host);
        let game = library.get("foo").unwrap();
        assert_eq!(installed(&host, &game)["1"], "0.9");

        let setup = tmp.join("setup.sh");
        gog::tests::installer(&setup, "data.txt");
        let product = Product {
            id: "1".into(),
            name: "Foo".into(),
            installers: vec![offer(&setup, "1.0")],
            patches: vec![("0.8".into(), offer(&setup, "1.0"))],
        };
        let is = |game: &Game| state(game, &product, &installed(&host, game));
        assert_eq!(is(&game), State::Old("0.9".into()));
        assert_eq!(patch(&game, &product, "0.9"), None);
        assert!(patch(&game, &product, "0.8").is_some());

        let job = |product: &str, version: &str| Job::Install {
            product: product.into(),
            name: "Foo".into(),
            installer: offer(&setup, version),
            patch: false,
        };
        let extra = Extra {
            name: "Manual".into(),
            kind: String::new(),
            size: 0,
            files: vec![outside.display().to_string()],
        };
        let jobs = [job("1", "1.0"), Job::Extra(extra.clone())];
        // An update must stop before unpacking if the backup drive fails.
        backup::add_folder(&host, "foo", &root.join("game/saves")).unwrap();
        std::fs::create_dir_all(&host.data_dir).unwrap();
        let blocked = host.data_dir.join("backups");
        std::fs::write(&blocked, "not a directory").unwrap();
        let error = run(&host, "foo", &Fake, &jobs, false, &Progress::default()).unwrap_err();
        assert!(error.is::<backup::NoBackup>());
        // Nor is anything downloaded for nothing.
        let (_, folder) = update_folder(&host, &game, "1").unwrap();
        assert!(!folder.join("setup.sh").exists());
        assert_eq!(std::fs::read(root.join("start.sh")).unwrap(), b"old");
        std::fs::remove_file(&blocked).unwrap();
        run(&host, "foo", &Fake, &jobs, false, &Progress::default()).unwrap();
        let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        assert_eq!(
            (read("game/data.txt"), read("game/saves/1")),
            ("data".into(), "mine".into())
        );
        assert!(read("start.sh").contains("game/foo"));
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
        assert!(!root.join("game/foo").is_symlink());
        let game = library.get("foo").unwrap();
        assert_eq!(is(&game), State::Current);
        let folder = extra_folder(&host, &game, &extra);
        let has = || has_extra(&host, &game, &extra);
        assert!(folder.join("outside").is_file() && has());
        // Its files were moved away, so it can be downloaded again.
        let moved = tmp.join("moved");
        std::fs::rename(folder.join("outside"), &moved).unwrap();
        assert!(!has());
        let again = || {
            let jobs = [Job::Extra(extra.clone())];
            run(&host, "foo", &Fake, &jobs, false, &Progress::default()).unwrap();
        };
        again();
        assert!(folder.join("outside").is_file() && has());
        // The same if the whole folder was moved. A link to it stays.
        std::fs::remove_file(&moved).unwrap();
        std::fs::rename(&folder, &moved).unwrap();
        assert!(!has());
        symlink(&moved, &folder).unwrap();
        assert!(has());
        again();
        assert!(folder.is_symlink());
        crate::delete::delete(&folder).unwrap();
        assert!(!has() && moved.join("outside").is_file());
        again();
        assert!(folder.join("outside").is_file());

        // An add-on leaves the game's own script alone.
        std::fs::write(root.join("start.sh"), "kept").unwrap();
        run(
            &host,
            "foo",
            &Fake,
            &[job("2", "")],
            false,
            &Progress::default(),
        )
        .unwrap();
        assert_eq!(read("start.sh"), "kept");
        let game = library.get("foo").unwrap();
        assert_eq!(installed(&host, &game)["2"], "");
        assert_eq!(game.installed.language.as_deref(), Some("English"));

        // After "Stop" nothing has changed.
        let progress = Progress::default();
        progress.transfer.stop.store(true, Ordering::Relaxed);
        assert!(run(&host, "foo", &Fake, &[job("1", "2.0")], false, &progress).is_err());
        assert_eq!(installed(&host, &library.get("foo").unwrap())["1"], "1.0");
        let part = tmp.join("games/.asterism/downloads/gog-1");
        assert!(!part.exists());
        // When Asterism quits, the download stays.
        progress.transfer.keep.store(true, Ordering::Relaxed);
        assert!(run(&host, "foo", &Fake, &[job("1", "2.0")], false, &progress).is_err());
        assert!(part.is_dir());
        assert_eq!(unfinished::rest(&host)[0].name, "Foo");
        // The same after the download, during the second backup.
        let stopped = tmp.join("stopped.sh");
        std::fs::copy(&setup, &stopped).unwrap();
        for (keep, skip_backup) in [(true, false), (false, false), (true, true), (false, true)] {
            let mut job = job("1", "2.0");
            if let Job::Install { installer, .. } = &mut job {
                *installer = offer(&stopped, "2.0");
            }
            let progress = Progress::default();
            progress.transfer.keep.store(keep, Ordering::Relaxed);
            assert!(run(&host, "foo", &Fake, &[job], skip_backup, &progress).is_err());
            assert!(!progress.installing.load(Ordering::Relaxed));
            assert_eq!(part.join("stopped.sh").exists(), keep);
            assert_eq!(installed(&host, &library.get("foo").unwrap())["1"], "1.0");
        }
        // A patch that fails changes nothing and says what helps.
        std::fs::write(&setup, "broken").unwrap();
        let mut broken = job("1", "2.0");
        if let Job::Install { patch, .. } = &mut broken {
            *patch = true;
        }
        let error = run(&host, "foo", &Fake, &[broken], false, &Progress::default()).unwrap_err();
        assert!(format!("{error:#}").contains("Update again with everything"));
        assert_eq!(installed(&host, &library.get("foo").unwrap())["1"], "1.0");
        // No downloads or half unpacked files are left.
        let left = std::fs::read_dir(tmp.join("games")).unwrap().count();
        let inside = std::fs::read_dir(tmp.join("games/foo")).unwrap().count();
        assert_eq!((left, inside), (1, 2));
        // Removing the game offers the extras, too.
        let offered = library.leftovers("foo").unwrap();
        assert!(offered.iter().any(|l| l.path.ends_with("foo/extras")));

        // The user can decide to update without a backup.
        gog::tests::installer(&setup, "data.txt");
        crate::delete::delete(&blocked).unwrap();
        std::fs::write(&blocked, "not a directory").unwrap();
        let jobs = [job("1", "3.0")];
        let update = |skip| run(&host, "foo", &Fake, &jobs, skip, &Progress::default());
        assert!(update(false).unwrap_err().is::<backup::NoBackup>());
        update(true).unwrap();
        assert_eq!(installed(&host, &library.get("foo").unwrap())["1"], "3.0");
    }

    #[test]
    fn never_merges_through_links() {
        let tmp = tempfile::tempdir().unwrap();
        let path = |p: &str| tmp.path().join(p);
        for folder in ["new/mods", "game", "home"] {
            std::fs::create_dir_all(path(folder)).unwrap();
        }
        std::fs::write(path("new/mods/a"), "new").unwrap();
        symlink(path("home"), path("game/mods")).unwrap();
        merge(&path("new"), &path("game")).unwrap();
        assert!(!path("home/a").exists());
        assert_eq!(std::fs::read_to_string(path("game/mods/a")).unwrap(), "new");
    }

    #[test]
    fn finds_setup_programs_in_extras() {
        let tmp = tempfile::tempdir().unwrap();
        for file in ["setup_a_2.exe", "setup_a_1.exe", "setup_a_1-1.bin", "b.exe"] {
            std::fs::write(tmp.path().join(file), "").unwrap();
        }
        let game = |runner| {
            let text = format!("name='G'\nrunner='{runner}'\nexe='/g'");
            Game::parse("g", &text).unwrap()
        };
        let expected = Some(tmp.path().join("setup_a_1.exe"));
        assert_eq!(extra_setup(&game("proton"), tmp.path()), expected);
        assert_eq!(extra_setup(&game("native"), tmp.path()), None);
    }

    #[test]
    fn knows_where_games_are_from() {
        let game = Game::parse("g", "name='G'\nrunner='steam'\nappid=400").unwrap();
        let origin = game.origin().unwrap();
        assert_eq!((origin.store, origin.id.as_str()), (Store::Steam, "400"));
    }
}
