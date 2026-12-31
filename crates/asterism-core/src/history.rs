//! What a game was started with and how that ended, to find out later what has
//! changed since it last worked. That can't be found out afterwards, so it is
//! recorded although nothing shows it yet.
//!
//! Every game has a file with one event on each line. Lines are only ever added.
//! Like the play time, it stays when a game is removed.

use crate::config::Game;
use crate::host::Host;
use crate::library::Library;
use crate::lock;
use crate::sandbox::{Mode, Policy};
use crate::{proton, tricks};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Event {
    Started {
        /// Seconds since 1970.
        at: u64,
        /// The name of the build.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proton: Option<String>,
        /// Some builds keep their name when they are updated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proton_version: Option<String>,
        sandbox: Sandbox,
        /// What winetricks has installed.
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        components: BTreeSet<String>,
        /// The game's settings file. Only there if it isn't the same as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<String>,
    },
    /// Missing if the computer crashed, or if the game is still running.
    Ended {
        /// When it started, to find the event that belongs to this one.
        started: u64,
        /// How long it ran, without the time that the computer slept.
        seconds: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
        /// The user has stopped it in Asterism, so the code says nothing.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stopped: bool,
    },
}

/// What the game was really allowed to do. That can be different just once, or
/// come from the settings for all games, so the game's settings don't show it.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Sandbox {
    profile: String,
    /// Missing if the sandbox was off, because then nothing was forbidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permissions: Option<Vec<String>>,
    /// Extra folders. As text, because not every path can be stored otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    read: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    write: Vec<String>,
}

impl Sandbox {
    fn new(host: &Host, policy: &Policy) -> Self {
        let profile = policy.profile().to_string();
        if policy.mode == Mode::Off {
            return Self {
                profile,
                permissions: None,
                read: Vec::new(),
                write: Vec::new(),
            };
        }
        let text = |paths: &[PathBuf]| -> Vec<String> {
            let paths = paths.iter().map(|p| host.expand(p));
            paths.map(|p| p.to_string_lossy().into_owned()).collect()
        };
        Self {
            profile,
            permissions: Some(policy.permissions.iter().map(|p| p.to_string()).collect()),
            read: text(&policy.read),
            write: text(&policy.write),
        }
    }
}

/// What is known about a start before it happens.
#[derive(Debug)]
pub(crate) struct Start {
    host: Host,
    game: Game,
    /// The folder of the build.
    proton: Option<PathBuf>,
    policy: Policy,
}

impl Start {
    pub fn new(host: &Host, game: &Game, proton: Option<PathBuf>, policy: &Policy) -> Self {
        Self {
            host: host.clone(),
            game: game.clone(),
            proton,
            policy: policy.clone(),
        }
    }

    /// Call this once the game runs. The result is for `ended`.
    pub fn started(&self) -> Result<u64> {
        let at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let path = path(&self.host, &self.game.id);
        let _lock = lock(&path)?;
        let settings = self.settings()?;
        let before = read(&path)?;
        let is_new = settings.as_deref() != last_settings(&before).as_deref();
        let version = self.proton.as_deref().and_then(version);
        let event = Event::Started {
            at,
            proton: self.proton.as_deref().map(proton::name),
            proton_version: version,
            sandbox: Sandbox::new(&self.host, &self.policy),
            components: tricks::installed(&self.host, &self.game),
            settings: settings.filter(|_| is_new),
        };
        append(&path, &before, &event)?;
        Ok(at)
    }

    pub fn ended(
        &self,
        started: u64,
        length: Duration,
        status: ExitStatus,
        stopped: bool,
    ) -> Result<()> {
        let path = path(&self.host, &self.game.id);
        let _lock = lock(&path)?;
        let event = Event::Ended {
            started,
            seconds: length.as_secs(),
            code: status.code(),
            signal: status.signal(),
            stopped,
        };
        append(&path, &read(&path)?, &event)
    }

    fn settings(&self) -> Result<Option<String>> {
        let path = Library::new(&self.host).path(&self.game.id)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            // The game was removed just now.
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }
}

fn path(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("history").join(format!("{id}.jsonl"))
}

/// Hold this from reading a history until something was added.
fn lock(path: &Path) -> Result<lock::Lock> {
    lock::wait(&path.with_file_name(".lock"))
}

fn read(path: &Path) -> Result<String> {
    match std::fs::read(path) {
        // A damaged line must not keep new ones from being added.
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Without the lines that are damaged, or from a newer Asterism.
fn events(text: &str) -> impl DoubleEndedIterator<Item = Event> {
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
}

fn last_settings(text: &str) -> Option<String> {
    events(text).rev().find_map(|event| match event {
        Event::Started { settings, .. } => settings,
        Event::Ended { .. } => None,
    })
}

/// `before` is what the file has now.
fn append(path: &Path, before: &str, event: &Event) -> Result<()> {
    let mut line = serde_json::to_string(event)? + "\n";
    // If the last line was only written in part, it must not damage this one.
    if !before.is_empty() && !before.ends_with('\n') {
        line.insert(0, '\n');
    }
    let file = OpenOptions::new().append(true).create(true).open(path);
    let mut file = file.with_context(|| format!("cannot write {}", path.display()))?;
    Ok(file.write_all(line.as_bytes())?)
}

/// Such as "GE-Proton11-20" from "1798252491 GE-Proton11-20".
fn version(build: &Path) -> Option<String> {
    let text = std::fs::read_to_string(build.join("version")).ok()?;
    text.split_whitespace().nth(1).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch;
    use crate::sandbox::{Permission, SandboxLayer};
    use std::fs;

    struct Fixture {
        tmp: tempfile::TempDir,
        host: Host,
        file: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        fs::create_dir_all(host.config_dir.join("games")).unwrap();
        let file = path(&host, "g");
        Fixture { tmp, host, file }
    }

    impl Fixture {
        fn start(&self, settings: &str) -> Start {
            fs::write(self.host.config_dir.join("games/g.toml"), settings).unwrap();
            let game = Library::new(&self.host).get("g").unwrap();
            let build = self.tmp.path().join("proton-cachyos");
            fs::create_dir_all(&build).unwrap();
            fs::write(build.join("version"), "1798252491 cachyos-10.0-1\n").unwrap();
            Start::new(&self.host, &game, Some(build), &Policy::default())
        }

        fn events(&self) -> Vec<Event> {
            events(&read(&self.file).unwrap()).collect()
        }

        /// The settings in each start.
        fn settings(&self) -> Vec<Option<String>> {
            let settings = self.events().into_iter().filter_map(|event| match event {
                Event::Started { settings, .. } => Some(settings),
                Event::Ended { .. } => None,
            });
            settings.collect()
        }
    }

    const GAME: &str = "name='G'\nrunner='proton'\nexe='/g.exe'\n";

    #[test]
    fn records_what_it_ran_with_and_how_it_ended() {
        let f = fixture();
        let start = f.start(GAME);
        let prefix = launch::prefix_dir(&f.host, &start.game);
        fs::create_dir_all(&prefix).unwrap();
        fs::write(prefix.join("winetricks.log"), "vcrun2022\nwin10\n").unwrap();
        let at = start.started().unwrap();
        // This is how an exit code of 3 is stored.
        let status = ExitStatus::from_raw(3 << 8);
        let length = Duration::from_millis(61_900);
        start.ended(at, length, status, false).unwrap();
        let started = Event::Started {
            at,
            proton: Some("proton-cachyos".into()),
            proton_version: Some("cachyos-10.0-1".into()),
            sandbox: Sandbox::new(&f.host, &Policy::default()),
            components: ["vcrun2022", "win10"].map(String::from).into(),
            settings: Some(GAME.into()),
        };
        let ended = Event::Ended {
            started: at,
            seconds: 61,
            code: Some(3),
            signal: None,
            stopped: false,
        };
        assert_eq!(f.events(), [started, ended]);
    }

    #[test]
    fn settings_are_only_recorded_when_they_change() {
        let f = fixture();
        let other = format!("{GAME}args=['-dx11']\n");
        for settings in [GAME, GAME, &other, &other, GAME] {
            f.start(settings).started().unwrap();
        }
        let [first, second] = [GAME, &other].map(|text| Some(text.to_string()));
        assert_eq!(f.settings(), [first.clone(), None, second, None, first]);
    }

    #[test]
    fn every_difference_in_the_sandbox_shows() {
        use std::os::unix::ffi::OsStringExt;
        let f = fixture();
        let record = |layer: SandboxLayer| {
            let policy = Policy::resolve(&[layer]).unwrap();
            serde_json::to_string(&Sandbox::new(&f.host, &policy)).unwrap()
        };
        let strange = PathBuf::from(std::ffi::OsString::from_vec(b"/a\xff".into()));
        let layers = [
            SandboxLayer::default(),
            SandboxLayer {
                allow: vec![Permission::Network],
                ..Default::default()
            },
            SandboxLayer {
                deny: vec![Permission::Audio],
                ..Default::default()
            },
            SandboxLayer {
                read: vec!["~/mods".into()],
                ..Default::default()
            },
            SandboxLayer {
                write: vec!["~/mods".into(), strange],
                ..Default::default()
            },
        ];
        let records = layers.map(record);
        let different: BTreeSet<&String> = records.iter().collect();
        assert_eq!(different.len(), records.len(), "{records:#?}");
        assert!(records[1].contains("\"network\""));
        assert!(!records[2].contains("\"audio\""));
        let folder = f.host.home.join("mods").display().to_string();
        assert!(records[3].contains(&folder) && records[4].contains(&folder));

        // Not a list that looks as if something had been forbidden.
        let off = SandboxLayer {
            mode: Some(Mode::Off),
            ..Default::default()
        };
        assert_eq!(record(off), r#"{"profile":"off"}"#);
    }

    #[test]
    fn a_damaged_line_only_loses_itself() {
        let f = fixture();
        let start = f.start(GAME);
        start.started().unwrap();
        let mut bytes = fs::read(&f.file).unwrap();
        // Stopped in the middle of writing, and in the middle of a letter.
        bytes.extend(b"{\"event\":\"started\",\"at\":1,\"sand\xc3");
        fs::write(&f.file, &bytes).unwrap();
        start.started().unwrap();
        assert_eq!(f.settings(), [Some(GAME.into()), None]);
        // What was there is still there.
        assert!(fs::read(&f.file).unwrap().starts_with(&bytes));
    }

    #[test]
    fn an_unreadable_history_is_not_replaced() {
        let f = fixture();
        fs::create_dir_all(&f.file).unwrap();
        assert!(f.start(GAME).started().is_err());
        assert!(f.file.is_dir());
    }

    #[test]
    fn two_copies_of_a_game_can_run() {
        let f = fixture();
        let start = f.start(GAME);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..20 {
                        start.started().unwrap();
                    }
                });
            }
        });
        let settings = f.settings();
        assert_eq!(settings.len(), 160);
        assert_eq!(settings.iter().flatten().count(), 1);
    }
}
