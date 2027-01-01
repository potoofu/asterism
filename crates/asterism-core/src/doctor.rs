//! Looks for reasons why games can't start, before or after they fail.

use crate::config::{Game, Runner, resolve};
use crate::host::Host;
use crate::library::{Library, Scope};
use crate::proton::{Family, Problem};
use crate::sandbox::{Mode, Permission, Policy, SandboxLayer};
use crate::{gather, launch, prefix, proton, proton_builds, steam};
use anyhow::Result;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Less than this can already be too little for a new prefix.
const LITTLE_SPACE: u64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Good,
    /// It can still work.
    Warning,
    Problem,
}

/// What the app can do about a problem. Only offered if it can work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repair {
    /// Of the game with this ID.
    FinishMove(String),
    /// For the game with this ID.
    ChooseProgram(String),
    /// Of this kind, or of any.
    DownloadProton(Option<Family>),
    /// Among those that are installed, in these settings.
    ChooseProton(Scope),
    /// For this build.
    SetUpRuntime(PathBuf),
}

impl Repair {
    /// The same on the command line.
    pub fn command(&self) -> String {
        match self {
            Self::FinishMove(id) => format!("asterism gather {id}"),
            Self::ChooseProgram(id) => format!("asterism edit {id}"),
            Self::DownloadProton(None) => "asterism proton --download".into(),
            Self::DownloadProton(Some(family)) => {
                format!("asterism proton --download --from {}", family.key())
            }
            Self::ChooseProton(Scope::Game(id)) => {
                format!("asterism proton --choose <NAME> --game {id}")
            }
            Self::ChooseProton(_) => "asterism proton --choose <NAME>".into(),
            Self::SetUpRuntime(build) => {
                let build = steam::quote(&build.display().to_string());
                format!("asterism setup-proton --proton {build}")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub state: State,
    pub title: String,
    /// What it means, or what to do about it if there is no `repair`.
    pub detail: String,
    pub repair: Option<Repair>,
}

impl Check {
    fn repaired_by(mut self, repair: Option<Repair>) -> Self {
        self.repair = repair;
        self
    }
}

fn check(state: State, title: &str, detail: impl Into<String>) -> Check {
    Check {
        state,
        title: title.into(),
        detail: detail.into(),
        repair: None,
    }
}

/// What all games need.
pub fn computer(host: &Host) -> Vec<Check> {
    let library = Library::new(host);
    let mut out = vec![sandbox(host), graphics()];
    let games = library.all().unwrap_or_else(|e| {
        out.push(check(State::Problem, "Games", format!("{e:#}")));
        Default::default()
    });
    let uses = |runner| games.values().flatten().any(|g| g.runner == runner);
    let scope = Scope::Runner(Runner::Proton);
    match library.scoped(&scope) {
        // Nobody knows which Proton games use then.
        Err(e) => out.push(check(State::Problem, "Settings", format!("{e:#}"))),
        // Whoever has no Windows games needs none of this.
        Ok(settings) if uses(Runner::Proton) => {
            let wanted = settings.effective.proton;
            let build = proton::select(host, wanted.as_deref());
            out.extend(proton_checks(host, build, wanted.as_deref(), scope));
        }
        Ok(_) => {}
    }
    if uses(Runner::Wine) {
        out.push(wine(host));
    }
    let broken = games.iter().filter(|(_, game)| game.is_err());
    out.extend(broken.map(|(id, game)| {
        let error = game.as_ref().err().map(|e| format!("{e:#}"));
        check(
            State::Problem,
            &format!("The settings of {id}"),
            error.unwrap_or_default(),
        )
    }));
    out
}

/// What one game needs, besides its files.
pub fn game(host: &Host, game: &Game) -> Vec<Check> {
    let mut out = Vec::new();
    if game.runner == Runner::Steam {
        out.push(match host.find_program("steam") {
            Some(_) => check(State::Good, "Steam", "Installed. It starts this game"),
            None => check(
                State::Problem,
                "Steam",
                "Not installed, but starts this game",
            ),
        });
        return out;
    }
    // Until that is finished, its files can be in two places. So the program may
    // seem to be missing, but choosing another one would be wrong.
    if gather::is_interrupted(host, &game.id) {
        let text = "Moving this game to another folder isn't finished";
        let moving = check(State::Problem, "Files", text);
        out.push(moving.repaired_by(Some(Repair::FinishMove(game.id.clone()))));
        return out;
    }
    out.push(program(host, game));
    let settings = Library::new(host).global().and_then(|global| {
        let settings = resolve(&global, game, &SandboxLayer::default());
        Ok((Policy::resolve(&settings.sandbox)?, settings.proton, global))
    });
    let (policy, wanted, global) = match settings {
        Ok(settings) => settings,
        Err(e) => {
            out.push(check(State::Problem, "Settings", format!("{e:#}")));
            return out;
        }
    };
    if policy.mode != Mode::Off {
        out.push(sandbox(host));
    }
    if policy.allows(Permission::Gpu) {
        out.push(graphics());
    }
    match game.runner {
        Runner::Proton => {
            let build = proton::select(host, wanted.as_deref());
            // Without its own choice, the one for all games is what has to change.
            let scope = match game.settings.proton {
                Some(_) => Scope::Game(game.id.clone()),
                None => Scope::Runner(Runner::Proton),
            };
            out.extend(proton_checks(host, build, wanted.as_deref(), scope));
        }
        Runner::Wine => out.push(wine(host)),
        _ => {}
    }
    if let Ok(Some(rebuild)) = prefix::rebuild(host, game) {
        let older = check(
            State::Warning,
            "Prefix",
            format!(
                "Made by Proton {}, but {} is older and would rebuild it",
                rebuild.made_by, rebuild.build
            ),
        );
        out.push(older.repaired_by(Some(match rebuild.has_newer {
            // Only for this game: others may need the older one.
            true => Repair::ChooseProton(Scope::Game(game.id.clone())),
            false => Repair::DownloadProton(None),
        })));
    }
    out.extend(space(&launch::data_dir(host, game)));
    out.push(match (policy.mode, policy.allows(Permission::Network)) {
        (Mode::Off, _) => check(
            State::Warning,
            "Permissions",
            "The sandbox is off, so the game can do anything you can",
        ),
        (_, true) => check(State::Good, "Network", "Allowed"),
        (_, false) => check(
            State::Good,
            "Network",
            "Not allowed. Online games and launchers need it",
        ),
    });
    // This finds everything else, such as missing programs. Not if there is
    // something above already, because it would only say the same.
    if out.iter().all(|c| c.state != State::Problem)
        && let Err(e) = launch::plan(host, &global, game, &SandboxLayer::default())
    {
        out.push(check(State::Problem, "Settings", format!("{e:#}")));
    }
    out
}

fn program(host: &Host, game: &Game) -> Check {
    let title = "Program";
    let Some(exe) = game.exe.as_ref().map(|exe| host.expand(exe)) else {
        return check(State::Problem, title, "The game's settings don't name one");
    };
    let problem = |text: String| check(State::Problem, title, text);
    match exe.metadata() {
        Ok(data) if data.is_file() => {
            return check(State::Good, title, exe.display().to_string());
        }
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return problem(format!("{} can't be read: {e}", exe.display()));
        }
        _ => {}
    }
    // `Library::set_exe` only takes a program in this folder.
    let folder = game.dir.as_ref().map(|dir| host.expand(dir));
    let folder = folder.or(exe.parent().map(Path::to_path_buf));
    match folder.filter(|folder| !folder.is_dir()) {
        Some(folder) => problem(format!(
            "Its folder isn't there: {}. If it is on another drive, connect that",
            folder.display()
        )),
        None => problem(format!("There is no program at {}", exe.display()))
            .repaired_by(Some(Repair::ChooseProgram(game.id.clone()))),
    }
}

fn sandbox(host: &Host) -> Check {
    let title = "Sandbox";
    let Some(bwrap) = host.find_program("bwrap") else {
        return check(State::Problem, title, "bubblewrap is not installed");
    };
    let version = Command::new(&bwrap).arg("--version").output();
    let version = version.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let version = version.unwrap_or_default();
    if parse_version(&version).is_some_and(|v| v < (0, 11)) {
        let text = format!("{version} is too old. Asterism needs 0.11");
        return check(State::Problem, title, text);
    }
    let works = Command::new(bwrap)
        .args([
            "--unshare-user",
            "--unshare-pid",
            "--ro-bind",
            "/",
            "/",
            "true",
        ])
        .stdin(Stdio::null())
        .output();
    match works {
        Ok(output) if output.status.success() => check(State::Good, title, version),
        Ok(output) => {
            let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let text = format!("Your system may not allow user namespaces: {error}");
            check(State::Problem, title, text)
        }
        Err(e) => check(State::Problem, title, e.to_string()),
    }
}

/// "bubblewrap 0.11.0" -> (0, 11)
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let mut numbers = text.split_whitespace().last()?.split('.');
    Some((numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?))
}

fn graphics() -> Check {
    let title = "Graphics card";
    let devices = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten();
    let devices: Vec<_> = devices
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().contains("renderD"))
        .collect();
    let open = |path: &Path| std::fs::File::options().read(true).write(true).open(path);
    match devices.iter().any(|d| open(d).is_ok()) {
        true => check(State::Good, title, "Available"),
        false if devices.is_empty() => check(
            State::Warning,
            title,
            "Found none, so games may be slow or not start",
        ),
        false => check(
            State::Problem,
            title,
            "You may not use it. On many systems, your user has to be in the group “render”",
        ),
    }
}

fn wine(host: &Host) -> Check {
    match host.find_program("wine") {
        Some(path) => check(State::Good, "Wine", path.display().to_string()),
        None => check(State::Problem, "Wine", "Not installed"),
    }
}

/// `build` is the one that is used, or why there is none. `wanted` is what the
/// settings say, and `scope` is where to change that.
fn proton_checks(
    host: &Host,
    build: Result<PathBuf>,
    wanted: Option<&str>,
    scope: Scope,
) -> Vec<Check> {
    let has_umu = host.find_program("umu-run").is_some();
    let mut out = vec![match has_umu {
        true => check(State::Good, "umu-launcher", "Installed"),
        false => check(
            State::Problem,
            "umu-launcher",
            "Not installed, but Proton needs it",
        ),
    }];
    out.push(match &build {
        Ok(build) => check(State::Good, "Proton", proton::name(build)),
        Err(e) => {
            let installed = proton::installed(host);
            let has_choice = installed.iter().any(|build| proton::works_here(build));
            let problem = wanted.and_then(|wanted| {
                let name = proton::label(wanted);
                Some(match proton::problem(host, wanted)? {
                    Problem::NotInstalled => format!("{name} is not installed"),
                    Problem::OldProcessor => format!("{name} needs a newer processor"),
                })
            });
            let problem = problem.unwrap_or_else(|| match has_choice {
                true => format!("{e:#}"),
                false => "There is none yet that works here".into(),
            });
            check(State::Problem, "Proton", problem)
                .repaired_by(proton_repair(wanted, has_choice, scope))
        }
    });
    let title = "Proton's runtime";
    out.push(match (proton_builds::needs_runtime(host), build) {
        (false, _) => check(State::Good, title, "Ready"),
        (true, Ok(build)) => check(
            State::Problem,
            title,
            "Not set up yet, but all builds need it",
        )
        // Only umu can do that.
        .repaired_by(has_umu.then_some(Repair::SetUpRuntime(build))),
        (true, Err(_)) => check(
            State::Problem,
            title,
            "Not set up yet. That needs Proton, so solve the problem with it first",
        ),
    });
    out
}

/// What helps if the wanted Proton can't be used. `has_choice` is whether there
/// is another one.
fn proton_repair(wanted: Option<&str>, has_choice: bool, scope: Scope) -> Option<Repair> {
    // Then the settings are fine, and only the build is missing.
    let family = wanted.and_then(Family::from_latest);
    match family.filter(|family| family.works_here()) {
        Some(family) => Some(Repair::DownloadProton(Some(family))),
        None if !has_choice => Some(Repair::DownloadProton(None)),
        // Without a choice, one of these would have been used. So it is something else.
        None => wanted.map(|_| Repair::ChooseProton(scope)),
    }
}

/// Only worth mentioning if there is little.
fn space(folder: &Path) -> Option<Check> {
    let there = folder.ancestors().find(|p| p.is_dir())?;
    let drive = rustix::fs::statvfs(there).ok()?;
    let free = drive.f_bavail.saturating_mul(drive.f_frsize);
    let text = format!(
        "Only {:.1} GB are free in {}",
        free as f64 / 1e9,
        there.display()
    );
    (free < LITTLE_SPACE).then(|| check(State::Warning, "Space", text))
}

/// What programs print when they can't reach the internet.
const OFFLINE: &[&str] = &[
    "could not resolve host",
    "err_internet_disconnected",
    "err_name_not_resolved",
    "name or service not known",
    "network is unreachable",
    "no address associated with hostname",
    "temporary failure in name resolution",
];

/// Whether a game that failed has tried to go online, by what it printed.
pub fn wanted_network(log: &str) -> bool {
    log.lines().any(|line| {
        let line = line.to_lowercase();
        // umu and the fixes in Proton try to download things for every game, which
        // the sandbox prevents.
        let own = ["umu", "protonfixes"]
            .iter()
            .any(|name| line.contains(name));
        !own && OFFLINE.iter().any(|text| line.contains(text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_missing_network() {
        assert!(wanted_network(
            "a\ncurl: (6) Could not resolve host: example.com"
        ));
        assert!(!wanted_network("umu: Temporary failure in name resolution"));
        assert!(!wanted_network(
            "ProtonFixes[81] CRIT: <urlopen error [Errno -3] Temporary failure in name resolution>"
        ));
        assert!(!wanted_network("cannot open display"));
    }

    #[test]
    fn reads_versions() {
        assert!(parse_version("bubblewrap 0.9.0").unwrap() < (0, 11));
        assert!(parse_version("bubblewrap 0.11.0").unwrap() >= (0, 11));
        assert_eq!(parse_version("?"), None);
    }

    /// Programs are only looked for in the folder `bin`.
    fn host() -> (tempfile::TempDir, Host) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().display().to_string();
        let env = [
            ("HOME", home.clone()),
            ("XDG_RUNTIME_DIR", home.clone()),
            ("PATH", format!("{home}/bin")),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value));
        let host = Host::from_env(env.into()).unwrap();
        (tmp, host)
    }

    fn write(path: PathBuf) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    fn install(tmp: &Path, name: &str) {
        let build = tmp.join(".local/share/Steam/compatibilitytools.d");
        for file in ["proton", "toolmanifest.vdf"] {
            write(build.join(name).join(file));
        }
    }

    /// Checks a game with these settings, which has no sandbox.
    fn checks(host: &Host, settings: &str) -> Vec<Check> {
        let text = format!("name='G'\n{settings}\n[sandbox]\nmode='off'");
        game(host, &Game::parse("g", &text).unwrap())
    }

    fn find<'a>(checks: &'a [Check], title: &str) -> &'a Check {
        checks.iter().find(|c| c.title == title).unwrap()
    }

    #[test]
    fn finds_a_missing_program() {
        let (tmp, host) = host();
        let settings = "runner='native'\nexe='~/game/gone'";
        let found = checks(&host, settings);
        assert_eq!(find(&found, "Permissions").state, State::Warning);
        // No program can be chosen if the folder is missing, too.
        let program = find(&found, "Program");
        assert_eq!((program.state, &program.repair), (State::Problem, &None));
        assert!(program.detail.contains("folder isn't there"));

        write(tmp.path().join("game/other"));
        let found = checks(&host, settings);
        let program = find(&found, "Program");
        assert_eq!(program.state, State::Problem);
        assert_eq!(program.repair, Some(Repair::ChooseProgram("g".into())));

        write(tmp.path().join("game/gone"));
        let found = checks(&host, settings);
        let program = find(&found, "Program");
        assert_eq!((program.state, &program.repair), (State::Good, &None));
    }

    #[test]
    fn a_program_that_cannot_be_read_is_not_missing() {
        let (tmp, host) = host();
        // A link to itself fails in a way that also works as root.
        let link = tmp.path().join("g");
        std::os::unix::fs::symlink(&link, &link).unwrap();
        let found = checks(&host, "runner='native'\nexe='~/g'");
        let program = find(&found, "Program");
        assert_eq!((program.state, &program.repair), (State::Problem, &None));
        assert!(program.detail.contains("can't be read"));
    }

    /// Its program can seem to be missing then.
    #[test]
    fn an_interrupted_move_has_to_be_finished_first() {
        let (tmp, host) = host();
        write(tmp.path().join("game/other"));
        write(host.data_dir.join("moves/g.json"));
        let found = checks(&host, "runner='native'\nexe='~/game/gone'");
        let repairs: Vec<_> = found.iter().map(|c| c.repair.clone()).collect();
        assert_eq!(repairs, [Some(Repair::FinishMove("g".into()))]);
    }

    #[test]
    fn a_missing_proton_is_repaired_where_it_was_chosen() {
        let (tmp, host) = host();
        install(tmp.path(), "GE-Proton900-1");
        let repair = |settings: &str| {
            let settings = format!("runner='proton'\nexe='~/g.exe'\n{settings}");
            let found = checks(&host, &settings);
            // The runtime can't be set up without a build.
            assert_eq!(find(&found, "Proton's runtime").repair, None);
            find(&found, "Proton").repair.clone()
        };
        let own = Repair::ChooseProton(Scope::Game("g".into()));
        assert_eq!(repair("proton='GE-Proton1-1'"), Some(own));
        // Not with `repair`, because it can be installed for the whole system.
        let latest = proton_repair(Some("latest-dw"), true, Scope::AllGames);
        assert_eq!(latest, Some(Repair::DownloadProton(Some(Family::Dw))));

        let config = host.config_dir.join("config.toml");
        std::fs::create_dir_all(&host.config_dir).unwrap();
        std::fs::write(config, "[runner.proton]\nproton='GE-Proton1-1'").unwrap();
        let all = Repair::ChooseProton(Scope::Runner(Runner::Proton));
        assert_eq!(repair(""), Some(all));
    }

    #[test]
    fn proton_is_downloaded_if_there_is_nothing_to_choose() {
        let repair = |wanted| proton_repair(wanted, false, Scope::AllGames).unwrap();
        assert_eq!(repair(None), Repair::DownloadProton(None));
        assert_eq!(repair(Some("gone")), Repair::DownloadProton(None));
        // The latest one of a kind that doesn't work here never helps.
        proton::on_old_processor(|| {
            let wanted = Some("latest-cachyos-v3");
            assert_eq!(repair(wanted), Repair::DownloadProton(None));
            let chosen = proton_repair(wanted, true, Scope::AllGames);
            assert_eq!(chosen, Some(Repair::ChooseProton(Scope::AllGames)));
        });
    }

    /// Nothing about Proton can be known then, whether one is installed or not.
    #[test]
    fn broken_settings_are_not_taken_for_a_missing_proton() {
        let (tmp, host) = host();
        write(host.config_dir.join("games/g.toml"));
        std::fs::write(host.config_dir.join("config.toml"), "broken").unwrap();
        for runner in ["proton", "native"] {
            let game = format!("name='G'\nrunner='{runner}'\nexe='~/g.exe'");
            std::fs::write(host.config_dir.join("games/g.toml"), game).unwrap();
            let found = computer(&host);
            let settings = find(&found, "Settings");
            assert_eq!(settings.state, State::Problem);
            assert!(settings.detail.contains("config.toml"));
            assert!(
                found
                    .iter()
                    .all(|c| c.repair.is_none() && c.title != "Proton")
            );
            install(tmp.path(), "GE-Proton900-1");
        }
    }

    #[test]
    fn commands_can_be_pasted() {
        let repair = Repair::SetUpRuntime("/mnt/Bob's $HOME/GE-Proton900-1".into());
        let command = repair
            .command()
            .replace("asterism setup-proton --proton", "printf %s");
        let output = Command::new("sh").args(["-c", &command]).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text, "/mnt/Bob's $HOME/GE-Proton900-1");
    }

    #[test]
    fn the_runtime_is_set_up_for_the_build_of_the_game() {
        let (tmp, host) = host();
        install(tmp.path(), "GE-Proton900-1");
        install(tmp.path(), "GE-Proton900-2");
        let settings = "runner='proton'\nexe='~/g.exe'\nproton='GE-Proton900-1'";
        let runtime = || find(&checks(&host, settings), "Proton's runtime").clone();
        // umu is missing, so nothing could set it up.
        assert_eq!((runtime().state, runtime().repair), (State::Problem, None));

        write(tmp.path().join("bin/umu-run"));
        let Some(Repair::SetUpRuntime(build)) = runtime().repair else {
            panic!("no repair");
        };
        assert_eq!(proton::name(&build), "GE-Proton900-1");
        // What the command takes.
        assert!(proton::select(&host, build.to_str()).is_ok());

        write(tmp.path().join(".local/share/umu/any/toolmanifest.vdf"));
        assert_eq!((runtime().state, runtime().repair), (State::Good, None));
    }
}
