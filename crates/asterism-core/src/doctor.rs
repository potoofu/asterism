//! Looks for reasons why games can't start, before or after they fail.

use crate::config::{Game, Runner, resolve};
use crate::host::Host;
use crate::library::Library;
use crate::sandbox::{Mode, Permission, Policy, SandboxLayer};
use crate::{launch, prefix, proton, proton_builds};
use anyhow::Result;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub state: State,
    pub title: String,
    /// What it means, or what to do about it.
    pub detail: String,
}

fn check(state: State, title: &str, detail: impl Into<String>) -> Check {
    Check {
        state,
        title: title.into(),
        detail: detail.into(),
    }
}

/// What all games need.
pub fn computer(host: &Host) -> Vec<Check> {
    let games = Library::new(host).all().unwrap_or_default();
    let uses = |runner| games.values().flatten().any(|g| g.runner == runner);
    let mut out = vec![sandbox(host), graphics()];
    // Whoever has no Windows games needs none of this.
    if uses(Runner::Proton) {
        out.extend(proton_checks(host, proton_builds::default(host)));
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
    let exe = game.exe.as_ref().map(|exe| host.expand(exe));
    out.push(match exe.filter(|exe| exe.is_file()) {
        Some(exe) => check(State::Good, "Program", exe.display().to_string()),
        None => check(
            State::Problem,
            "Program",
            "It isn't there anymore. If its drive is connected, choose it again under Launch",
        ),
    });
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
            out.extend(proton_checks(host, build));
        }
        Runner::Wine => out.push(wine(host)),
        _ => {}
    }
    if let Ok(Some(rebuild)) = prefix::rebuild(host, game) {
        out.push(check(
            State::Warning,
            "Prefix",
            format!(
                "Made by Proton {}, but {} is older and would rebuild it",
                rebuild.made_by, rebuild.build
            ),
        ));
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

/// `build` is the one that is used, or why there is none.
fn proton_checks(host: &Host, build: Result<PathBuf>) -> Vec<Check> {
    let mut out = vec![match host.find_program("umu-run") {
        Some(_) => check(State::Good, "umu-launcher", "Installed"),
        None => check(
            State::Problem,
            "umu-launcher",
            "Not installed, but Proton needs it",
        ),
    }];
    out.push(match build {
        Ok(build) => check(State::Good, "Proton", proton::name(&build)),
        Err(e) => check(State::Problem, "Proton", format!("{e:#}")),
    });
    out.push(match proton_builds::needs_runtime(host) {
        false => check(State::Good, "Proton's runtime", "Ready"),
        true => check(
            State::Problem,
            "Proton's runtime",
            "Set it up in the preferences under Proton, or with: asterism setup-proton",
        ),
    });
    out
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

    #[test]
    fn finds_a_missing_program() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let text = "name='G'\nrunner='native'\nexe='~/gone'\n[sandbox]\nmode='off'";
        let found = game(&host, &Game::parse("g", text).unwrap());
        let of = |title: &str| found.iter().find(|c| c.title == title).unwrap().state;
        assert_eq!(of("Program"), State::Problem);
        assert_eq!(of("Permissions"), State::Warning);
    }
}
