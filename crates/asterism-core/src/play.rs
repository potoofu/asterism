//! Play time: when a game last ran, and for how long in total. Also when it was
//! added. `history` has the single starts.
//!
//! This is data, not configuration, so it is not in the game's settings file.
//! It stays when a game is removed, in case it is added again.

use crate::host::Host;
use crate::lock::{self, Lock};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Play {
    pub seconds: u64,
    /// Seconds since 1970; 0 means never.
    pub last_played: u64,
    /// The same, but 0 means that it was before Asterism recorded this.
    pub added: u64,
}

impl Play {
    /// Such as "3 h 20 min", or `None` if there is nothing to tell.
    pub fn total(&self) -> Option<String> {
        let minutes = self.seconds / 60;
        Some(match (minutes / 60, minutes % 60) {
            (0, 0) if self.seconds == 0 => return None,
            (0, 0) => "less than a minute".into(),
            (0, m) => format!("{m} min"),
            (h, 0) => format!("{h} h"),
            (h, m) => format!("{h} h {m} min"),
        })
    }
}

fn path(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("playtime").join(format!("{id}.toml"))
}

pub fn load(host: &Host, id: &str) -> Play {
    read(&path(host, id)).unwrap_or_default()
}

/// Also true if the record can't be read.
pub(crate) fn may_have_played(host: &Host, id: &str) -> bool {
    read(&path(host, id)).map_or(true, |play| play.last_played > 0)
}

fn read(path: &Path) -> Result<Play> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("in {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Play::default()),
        Err(e) => Err(e.into()),
    }
}

/// Hold this from reading a record until the new one is written.
fn lock(path: &Path) -> Result<Lock> {
    lock::wait(&path.with_file_name(".lock"))
}

fn write(path: &Path, play: &Play) -> Result<()> {
    std::fs::create_dir_all(path.parent().context("no folder")?)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, toml::to_string(play)?)?;
    Ok(std::fs::rename(&tmp, path)?)
}

/// Take over what another launcher has counted, unless there is a record here.
pub(crate) fn import(host: &Host, id: &str, play: &Play) -> Result<()> {
    let path = path(host, id);
    let _lock = lock(&path)?;
    // A damaged record is still one.
    let Ok(before) = read(&path) else {
        return Ok(());
    };
    if before.seconds > 0 || before.last_played > 0 || *play == Play::default() {
        return Ok(());
    }
    let added = before.added;
    write(&path, &Play { added, ..*play })
}

/// Remember that a game was added right now.
pub(crate) fn added(host: &Host, id: &str) -> Result<()> {
    let path = path(host, id);
    let _lock = lock(&path)?;
    let mut play = read(&path)?;
    play.added = now()?;
    write(&path, &play)
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

/// Adds to the total while a game runs. `Instant` doesn't advance while the
/// computer sleeps, so that time isn't counted.
pub(crate) struct Session {
    path: PathBuf,
    since: Instant,
}

impl Session {
    pub fn start(path: PathBuf) -> Self {
        Self {
            path,
            since: Instant::now(),
        }
    }

    /// Save now and then, so that a crash loses little.
    pub fn tick(&mut self) {
        if self.since.elapsed() >= Duration::from_secs(60) {
            self.save();
        }
    }

    /// Never a reason to end a game, so problems are only printed.
    pub fn save(&mut self) {
        let elapsed = self.since.elapsed();
        // Keep the part of a second that isn't counted for the next time.
        let seconds = elapsed.as_secs();
        self.since += Duration::from_secs(seconds);
        if let Err(e) = add(&self.path, seconds) {
            eprintln!("cannot save the play time: {e:#}");
        }
    }
}

fn add(path: &Path, seconds: u64) -> Result<()> {
    // Read again each time: the same game may run twice. A damaged file is an
    // error here, so that it isn't replaced by one that starts from zero.
    let _lock = lock(path)?;
    let mut play = read(path)?;
    play.seconds += seconds;
    play.last_played = now()?;
    write(path, &play)
}

pub(crate) fn session(host: &Host, id: &str) -> PathBuf {
    path(host, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_up_and_keeps_damaged_files() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("playtime/g.toml");
        add(&file, 50).unwrap();
        add(&file, 3 * 3600 + 20 * 60).unwrap();
        let play = read(&file).unwrap();
        assert_eq!(play.seconds, 12_050);
        assert!(play.last_played > 1_700_000_000);

        std::fs::write(&file, "seconds = ").unwrap();
        assert!(add(&file, 1).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "seconds = ");
    }

    #[test]
    fn reads_well() {
        let total = |seconds| {
            Play {
                seconds,
                ..Default::default()
            }
            .total()
        };
        assert_eq!(total(0), None);
        assert_eq!(total(30).unwrap(), "less than a minute");
        assert_eq!(total(12 * 60).unwrap(), "12 min");
        assert_eq!(total(3600).unwrap(), "1 h");
        assert_eq!(total(12_050).unwrap(), "3 h 20 min");
    }

    #[test]
    fn remembers_when_a_game_was_added() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        added(&host, "g").unwrap();
        let first = load(&host, "g").added;
        assert!(first > 1_700_000_000);
        // Being added isn't being played, so this is still taken over.
        assert!(!may_have_played(&host, "g"));
        let from_lutris = Play {
            seconds: 50,
            last_played: 7,
            added: 0,
        };
        import(&host, "g", &from_lutris).unwrap();
        add(&path(&host, "g"), 10).unwrap();
        import(&host, "g", &from_lutris).unwrap();
        let play = load(&host, "g");
        assert_eq!((play.seconds, play.added), (60, first));
        // Added again after it was removed.
        added(&host, "g").unwrap();
        assert_eq!(load(&host, "g").seconds, 60);
    }

    #[test]
    fn counts_every_copy_of_a_game() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("playtime/g.toml");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| (0..20).for_each(|_| add(&file, 1).unwrap()));
            }
        });
        assert_eq!(read(&file).unwrap().seconds, 160);
    }
}
