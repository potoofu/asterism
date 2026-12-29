//! Finding the programs in a game's folder that may start it.

use crate::config::{Game, Runner};
use crate::gog;
use crate::host::Host;
use crate::install::{letters, windows_programs};
use anyhow::{Context, Result};
use std::cmp::Reverse;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The programs that a game could start with instead, the most likely one
/// first: those that `Library::set_exe` accepts.
pub fn of_game(host: &Host, game: &Game) -> Result<Vec<PathBuf>> {
    let exe = game.exe.as_ref().filter(|_| game.runner != Runner::Steam);
    let exe = exe.context("Steam chooses the program of this game")?;
    let folder = game.dir.as_deref().or(exe.parent());
    let folder = host.expand(folder.context("the program has no folder")?);
    let (native, windows) = in_folder(&folder, &game.name);
    Ok(match game.runner {
        Runner::Native => native,
        _ => windows,
    })
}

/// Programs for Linux and for Windows, the most likely ones first.
pub(crate) fn in_folder(folder: &Path, name: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let wanted = letters(name);
    let matches = |path: &Path| {
        let stem = letters(&path.file_stem().unwrap_or_default().to_string_lossy());
        !stem.is_empty() && (wanted.contains(&stem) || stem.contains(&wanted))
    };
    let mut native = Vec::new();
    native_programs(folder, 0, &mut native);
    // Games often have a script at the top that prepares something first.
    native.sort_by_key(|(path, depth, size)| (*depth, !matches(path), Reverse(*size)));
    let mut windows = windows_programs(folder);
    // What Unreal calls the game itself.
    let shipping = |path: &Path| {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        stem.to_lowercase().ends_with("-shipping")
    };
    windows.sort_by_cached_key(|(path, size)| {
        let known = gog::start_arguments(path).is_some();
        let likely = matches(path) || shipping(path);
        (!known, !likely, Reverse(*size), path.clone())
    });
    (
        native.into_iter().map(|(path, ..)| path).collect(),
        windows.into_iter().map(|(path, _)| path).collect(),
    )
}

/// Steam marks nearly every file as executable, so look into them.
fn native_programs(folder: &Path, depth: usize, found: &mut Vec<(PathBuf, usize, u64)>) {
    /// Deeper ones are parts of an engine or of tools.
    const DEEPEST: usize = 4;
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy().to_lowercase();
        // Symlinks are neither, so this never leaves the folder.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth < DEEPEST {
            native_programs(&path, depth + 1, found);
        } else if kind.is_file()
            && may_be_program(&name)
            && !["crash", "setup", "install"]
                .iter()
                .any(|s| name.contains(s))
            && let Ok(meta) = entry.metadata()
            && meta.permissions().mode() & 0o111 != 0
            && is_native(&path)
        {
            found.push((path, depth, meta.len()));
        }
    }
}

/// By its name, because looking into every file of a large game takes long.
fn may_be_program(name: &str) -> bool {
    const ENDINGS: &[&str] = &["bin", "run", "sh", "x64", "x86", "x86_64"];
    match name.rsplit_once('.') {
        Some((_, ending)) => ENDINGS.contains(&ending),
        None => true,
    }
}

pub(crate) fn is_native(path: &Path) -> bool {
    let mut start = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| f.take(4).read_to_end(&mut start));
    read.is_ok() && (start == b"\x7fELF" || start.starts_with(b"#!"))
}
