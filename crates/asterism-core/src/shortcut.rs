//! Shortcuts to games in the app menu and on the desktop. The files are the
//! only record of them: a game has a shortcut if its file is there.

use crate::APP_ID;
use crate::art::{self, Kind};
use crate::config::Game;
use crate::host::Host;
use crate::library::Library;
use anyhow::{Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Menu,
    Desktop,
}

impl Place {
    pub const ALL: [Place; 2] = [Place::Menu, Place::Desktop];
}

/// The folder for shortcuts. Not everybody has one for the desktop.
pub fn folder(host: &Host, place: Place) -> Option<PathBuf> {
    match place {
        Place::Menu => Some(host.xdg_data.join("applications")),
        Place::Desktop => {
            let file = host.config_dir.parent()?.join("user-dirs.dirs");
            let text = std::fs::read_to_string(file).unwrap_or_default();
            // The home folder itself means that there is none.
            desktop(host, &text).filter(|d| d.is_dir() && *d != host.home)
        }
    }
}

/// Reads lines like `XDG_DESKTOP_DIR="$HOME/Desktop"`.
fn desktop(host: &Host, settings: &str) -> Option<PathBuf> {
    let mut lines = settings.lines().map(str::trim);
    let Some(value) = lines.find_map(|l| l.strip_prefix("XDG_DESKTOP_DIR=")) else {
        return Some(host.home.join("Desktop"));
    };
    let value = value.trim_matches('"');
    match value.strip_prefix("$HOME") {
        Some(rest) => Some(host.home.join(rest.trim_matches('/'))),
        None => Some(PathBuf::from(value)).filter(|p| p.is_absolute()),
    }
}

fn file(host: &Host, id: &str, place: Place) -> Option<PathBuf> {
    Some(folder(host, place)?.join(format!("asterism-{id}.desktop")))
}

pub fn exists(host: &Host, id: &str, place: Place) -> bool {
    file(host, id, place).is_some_and(|f| f.is_file())
}

/// Create or delete a shortcut.
pub fn set(host: &Host, id: &str, place: Place, on: bool) -> Result<()> {
    let game = Library::new(host).get(id)?;
    let path = file(host, id, place).context("there is no desktop folder")?;
    if on {
        return write(host, &game, &path);
    }
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Bring the shortcuts of a game in line with its name and artwork. What was
/// changed in the library is saved already, so problems are only printed.
pub(crate) fn refresh(host: &Host, id: &str) {
    for place in Place::ALL {
        if exists(host, id, place)
            && let Err(e) = set(host, id, place, true)
        {
            eprintln!("cannot update the shortcut of {id}: {e:#}");
        }
    }
}

/// For a game that is no longer in the library.
pub(crate) fn remove(host: &Host, id: &str) {
    for path in Place::ALL.iter().filter_map(|p| file(host, id, *p)) {
        let _ = std::fs::remove_file(path);
    }
}

fn write(host: &Host, game: &Game, path: &Path) -> Result<()> {
    let icon = [Kind::Icon, Kind::Cover];
    let icon = icon.iter().find_map(|kind| art::find(host, game, *kind));
    let icon = icon.and_then(|i| i.to_str().map(String::from));
    let text = entry(game, &program(host, "asterism-gui"), icon.as_deref());
    std::fs::create_dir_all(path.parent().context("no folder")?)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    // Some desktops only start files that are marked as programs.
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
}

/// One of Asterism's programs: the one that belongs to this one. Only its name
/// if it is installed, so that shortcuts survive when it is installed somewhere
/// else.
pub(crate) fn program(host: &Host, name: &str) -> String {
    let own = std::env::current_exe().ok();
    let own = own.map(|e| e.with_file_name(name)).filter(|e| e.is_file());
    let installed = host.find_program(name).and_then(|p| p.canonicalize().ok());
    match own.and_then(|o| o.canonicalize().ok()) {
        Some(own) if Some(&own) != installed.as_ref() => own.to_string_lossy().into(),
        _ => name.into(),
    }
}

fn entry(game: &Game, program: &str, icon: Option<&str>) -> String {
    let category = if game.program { "Utility" } else { "Game" };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={}\n\
         Exec={} --launch {}\n\
         TryExec={}\n\
         Icon={}\n\
         Categories={category};\n",
        escape(&game.name),
        escape(&quote(program)),
        game.id,
        escape(program),
        escape(icon.unwrap_or(APP_ID)),
    )
}

/// For any value: a line break would start a new key.
pub(crate) fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// For a part of a command.
pub(crate) fn quote(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '"' | '`' | '$' | '\\' => out.extend(['\\', c]),
            '%' => out += "%%",
            c => out.push(c),
        }
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || "/-_.".contains(c);
    match text.chars().all(plain) {
        true => out,
        false => format!("\"{out}\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::NewGame;

    #[test]
    fn follows_the_game() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), root.display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let library = Library::new(&host);
        let id = library
            .add(NewGame {
                exe: "/usr/bin/env".into(),
                name: Some("Foo".into()),
                ..Default::default()
            })
            .unwrap();
        let menu = root.join(".local/share/applications/asterism-foo.desktop");
        // Nothing appears by itself.
        library.set_name(&id, "Bar").unwrap();
        assert!(!menu.exists());
        assert!(set(&host, &id, Place::Desktop, true).is_err());

        std::fs::create_dir(root.join("Desktop")).unwrap();
        for place in Place::ALL {
            set(&host, &id, place, true).unwrap();
        }
        library.set_name(&id, "Baz\\ \u{e4}").unwrap();
        let text = std::fs::read_to_string(&menu).unwrap();
        assert!(text.contains("\nName=Baz\\\\ \u{e4}\n"), "{text}");
        assert!(text.contains(" --launch foo\n"), "{text}");
        assert!(
            text.contains("\nIcon=io.github.potoofu.Asterism\n"),
            "{text}"
        );

        set(&host, &id, Place::Desktop, false).unwrap();
        assert!(!exists(&host, &id, Place::Desktop) && menu.exists());
        library.remove(&id).unwrap();
        assert!(!menu.exists());
    }

    #[test]
    fn finds_the_desktop() {
        let env = [("HOME", "/nowhere"), ("XDG_RUNTIME_DIR", "/run")];
        let env = env.map(|(k, v)| (k.to_string(), v.to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let find = |text| desktop(&host, text).unwrap();
        assert_eq!(find(""), Path::new("/nowhere/Desktop"));
        assert_eq!(
            find("#a\nXDG_DESKTOP_DIR=\"$HOME/b c\""),
            Path::new("/nowhere/b c")
        );
        assert_eq!(find("XDG_DESKTOP_DIR=\"$HOME/\""), Path::new("/nowhere"));
        assert_eq!(find("XDG_DESKTOP_DIR=\"/mnt/d\""), Path::new("/mnt/d"));
    }

    #[test]
    fn quotes_commands() {
        assert_eq!(quote("/opt/a-b/c"), "/opt/a-b/c");
        assert_eq!(quote("/my games/5%$"), "\"/my games/5%%\\$\"");
    }
}
