//! Games that the Steam client is running right now, no matter who asked for it.
//!
//! Steam puts each game below a process of its own, which exists for as long as
//! anything of the game does: `reaper SteamLaunch AppId=400 -- ...`

use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Process {
    pid: u32,
    /// How long ago it was started.
    pub age: Duration,
}

/// By app ID.
pub fn running() -> BTreeMap<u32, Process> {
    running_in(Path::new("/proc"))
}

/// Whether Steam is installing something that a game needs, which it does right
/// before it starts the game.
pub fn is_preparing(appid: u32) -> bool {
    is_preparing_in(Path::new("/proc"), appid)
}

fn is_preparing_in(proc: &Path, appid: u32) -> bool {
    steam_apps(proc).any(|(_, app)| app == (appid, Purpose::Install))
}

/// The process IDs in `/proc`. Processes may end at any moment, so whatever
/// can't be read is skipped here and below.
fn pids(proc: &Path) -> impl Iterator<Item = u32> {
    let entries = std::fs::read_dir(proc).into_iter().flatten().flatten();
    entries.filter_map(|e| e.file_name().to_str()?.parse().ok())
}

fn running_in(proc: &Path) -> BTreeMap<u32, Process> {
    let mut out = BTreeMap::new();
    for (pid, (appid, purpose)) in steam_apps(proc) {
        if purpose == Purpose::Play {
            let age = age(proc, pid).unwrap_or_default();
            out.insert(appid, Process { pid, age });
        }
    }
    out
}

/// What Steam started a process for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Play,
    /// Has the same app ID, but ends before the game starts.
    Install,
}

/// Steam's processes, by process ID.
fn steam_apps(proc: &Path) -> impl Iterator<Item = (u32, (u32, Purpose))> {
    pids(proc).filter_map(|pid| {
        let command = std::fs::read(proc.join(format!("{pid}/cmdline"))).ok()?;
        Some((pid, steam_app(&command)?))
    })
}

/// Only for the process itself, not for those that have it in their arguments,
/// such as gamescope around it.
fn steam_app(command: &[u8]) -> Option<(u32, Purpose)> {
    let mut args = command.split(|b| *b == 0);
    let program = args.next()?;
    if !program.ends_with(b"/reaper") || args.next()? != b"SteamLaunch" {
        return None;
    }
    let id = args.next()?.strip_prefix(b"AppId=")?;
    // Programs that were added to Steam by hand have 0.
    let id = std::str::from_utf8(id).ok()?.parse().ok()?;
    // What follows `--` belongs to the game.
    let purpose = match args.take_while(|a| *a != b"--").any(|a| a == b"Install=1") {
        true => Purpose::Install,
        false => Purpose::Play,
    };
    (id != 0).then_some((id, purpose))
}

/// A field of `/proc/<pid>/stat`, by its number in `man proc_pid_stat`.
fn stat(proc: &Path, pid: u32, field: usize) -> Option<u64> {
    let text = std::fs::read_to_string(proc.join(format!("{pid}/stat"))).ok()?;
    // The second one is the name in brackets, which may contain anything.
    let (_, rest) = text.rsplit_once(')')?;
    rest.split_whitespace().nth(field - 3)?.parse().ok()
}

fn age(proc: &Path, pid: u32) -> Option<Duration> {
    /// Linux always tells programs this value, whatever it uses itself.
    const TICKS_PER_SECOND: u64 = 100;
    let started = stat(proc, pid, 22)? / TICKS_PER_SECOND;
    let uptime = std::fs::read_to_string(proc.join("uptime")).ok()?;
    let uptime: u64 = uptime.split('.').next()?.parse().ok()?;
    Some(Duration::from_secs(uptime.saturating_sub(started)))
}

/// Everything that a process has started, directly or not.
fn descendants(proc: &Path, pid: u32) -> Vec<u32> {
    let parents = pids(proc).filter_map(|p| Some((p, stat(proc, p, 4)?)));
    let parents: Vec<(u32, u64)> = parents.collect();
    let mut found = vec![pid];
    let mut next = 0;
    while let Some(parent) = found.get(next).copied() {
        let children = parents.iter().filter(|(_, p)| *p == u64::from(parent));
        found.extend(children.map(|(child, _)| *child));
        next += 1;
    }
    found.split_off(1)
}

/// End a game at once. Steam's own process is left alone: it ends by itself
/// after the game, and Steam then knows that the game is over.
pub fn stop(appid: u32) -> Result<()> {
    // Something may be started just before its parent is ended.
    for _ in 0..50 {
        let Some(process) = running().get(&appid).copied() else {
            return Ok(());
        };
        let game = descendants(Path::new("/proc"), process.pid);
        if !game.is_empty() {
            // Fails if one of them has ended meanwhile, which is fine.
            Command::new("kill")
                .arg("-KILL")
                .args(game.iter().map(u32::to_string))
                .output()?;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("it is still running; try to stop it in Steam")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With real processes: a script that calls itself like Steam's does.
    #[test]
    fn stops_everything_below_steams_process() {
        const APPID: u32 = 4_000_000_001;
        let tmp = tempfile::tempdir().unwrap();
        let script = "(sleep 60 & sleep 60) & sleep 60\nwait\ntouch ended";
        std::fs::write(tmp.path().join("SteamLaunch"), script).unwrap();
        let start = format!("exec -a /x/reaper bash SteamLaunch AppId={APPID}");
        let mut child = Command::new("bash")
            .args(["-c", &start])
            .current_dir(tmp.path())
            .spawn()
            .unwrap();
        for _ in 0..50 {
            if running().contains_key(&APPID) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(running()[&APPID].age < Duration::from_secs(30));
        stop(APPID).unwrap();
        assert!(!running().contains_key(&APPID));
        // It was not ended itself.
        assert!(child.wait().unwrap().success());
        assert!(tmp.path().join("ended").exists());
    }

    #[test]
    fn finds_games_and_what_they_started() {
        let tmp = tempfile::tempdir().unwrap();
        let add = |pid: u32, parent: u32, command: &str| {
            let dir = tmp.path().join(pid.to_string());
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("cmdline"), command.replace(' ', "\0")).unwrap();
            let zeros = "0 ".repeat(17);
            let stat = format!("{pid} (a) b) S {parent} {zeros}6000 0");
            std::fs::write(dir.join("stat"), stat).unwrap();
        };
        std::fs::write(tmp.path().join("uptime"), "90.52 11.0").unwrap();
        let steam = "/s/reaper SteamLaunch AppId=400 -- /g/run.sh";
        add(10, 1, &format!("asterism steam-run {steam}"));
        add(11, 10, steam);
        add(12, 11, "/g/run.sh");
        add(13, 12, "/g/game");
        add(14, 1, "/g/other");
        add(15, 1, "/s/reaper SteamLaunch AppId=0 -- /x");
        add(16, 1, "/s/reaper SteamLaunch AppId=500 Install=1 -- /x");
        add(17, 1, "/s/reaper SteamLaunch AppId=600 -- /x Install=1");

        let expected = Process {
            pid: 11,
            age: Duration::from_secs(30),
        };
        let running = running_in(tmp.path());
        assert_eq!(running.keys().collect::<Vec<_>>(), [&400, &600]);
        assert_eq!(running[&400], expected);
        let preparing = [400, 500, 600].map(|id| is_preparing_in(tmp.path(), id));
        assert_eq!(preparing, [false, true, false]);
        assert_eq!(descendants(tmp.path(), 11), [12, 13]);
        assert!(descendants(tmp.path(), 14).is_empty());
    }
}
