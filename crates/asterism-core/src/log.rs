//! What a game and its runner print, kept for when something goes wrong.
//! Only of the last start.

use crate::config::Game;
use crate::host::Host;
use crate::launch::Plan;
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Some games print without end.
const MOST: u64 = 20_000_000;
/// How much stays when it gets too long. The end tells the most.
const KEEP: u64 = 5_000_000;

pub fn path(host: &Host, id: &str) -> PathBuf {
    // IDs have no dot, so this can't be the log of another one.
    host.data_dir.join("logs").join(format!("{id}.game.log"))
}

/// Start a new log with everything that matters for finding a problem.
pub fn start(host: &Host, game: &Game, plan: &Plan, date: &str) -> Result<PathBuf> {
    let mut text = format!(
        "Asterism {}, {date}\nGame: {} ({})\nRunner: {}\nSandbox: {}\n",
        env!("CARGO_PKG_VERSION"),
        game.name,
        game.id,
        game.runner,
        plan.policy.profile()
    );
    text += "Variables:\n";
    for (name, value) in &plan.env {
        text += &format!("  {name}={value}\n");
    }
    text += "Command:\n ";
    for arg in &plan.argv {
        text += &format!(" {:?}", arg.to_string_lossy());
    }
    text += "\n\n";
    let path = path(host, &game.id);
    std::fs::create_dir_all(path.parent().context("no folder")?)?;
    std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

/// Make Wine and Proton tell more. That can slow a game down, so it is only for
/// a single start. What the user has set by hand stays.
pub fn add_details(game: &mut Game) {
    // The same that Proton uses for its own logs.
    const WINE: &str = "+timestamp,+pid,+tid,+seh,+unwind,+debugstr,+loaddll,+mscoree";
    for (name, value) in [
        ("WINEDEBUG", WINE),
        ("DXVK_LOG_LEVEL", "info"),
        ("VKD3D_DEBUG", "warn"),
    ] {
        let env = &mut game.settings.env;
        env.entry(name.into()).or_insert_with(|| value.into());
    }
}

/// Add a line of our own.
pub fn note(path: &Path, text: &str) -> Result<()> {
    Ok(writeln!(open(path)?, "\n[Asterism] {text}")?)
}

/// Everything is added at the end, also after `shorten`.
pub(crate) fn open(path: &Path) -> Result<File> {
    let file = OpenOptions::new().append(true).create(true).open(path);
    file.with_context(|| format!("cannot write {}", path.display()))
}

/// Remove the beginning of a log that has become too long. The game keeps
/// writing to the same file meanwhile.
pub(crate) fn shorten(path: &Path) -> Result<()> {
    shorten_to(path, MOST, KEEP)
}

fn shorten_to(path: &Path, most: u64, keep: u64) -> Result<()> {
    let size = path.metadata()?.len();
    if size <= most {
        return Ok(());
    }
    let mut end = Vec::new();
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(size - keep))?;
    file.take(keep).read_to_end(&mut end)?;
    let mut file = open(path)?;
    file.set_len(0)?;
    file.write_all(b"[Asterism] The log was too long, so its beginning is missing.\n")?;
    Ok(file.write_all(&end)?)
}

/// The last part of a log as text, to show it.
pub fn end(path: &Path, most: u64) -> Result<String> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(most)))?;
    let mut bytes = Vec::new();
    file.take(most).read_to_end(&mut bytes)?;
    // GTK can't show text with a zero in it.
    Ok(String::from_utf8_lossy(&bytes).replace('\0', "\u{fffd}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_end_of_a_long_log() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log");
        let mut game = open(&path).unwrap();
        game.write_all(b"0123456789").unwrap();
        shorten_to(&path, 10, 4).unwrap();
        assert_eq!(end(&path, 100).unwrap(), "0123456789");
        game.write_all(b"!").unwrap();
        shorten_to(&path, 10, 4).unwrap();
        // The game still has the file open, and goes on at its new end.
        game.write_all(b"?\0").unwrap();
        let text = end(&path, 1000).unwrap();
        assert!(text.starts_with("[Asterism]"));
        assert!(text.ends_with("\n789!?\u{fffd}"));
        assert_eq!(end(&path, 3).unwrap(), "!?\u{fffd}");
    }
}
