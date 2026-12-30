//! The icon of Asterism itself, in app menus, docks and the tray. Another one
//! needs its file in the user's icon folder, and an entry for the app menu that
//! names it. The user's entry comes before the installed one, so this needs
//! neither root nor changes to the installed files.

use crate::APP_ID;
use crate::host::Host;
use crate::library::Library;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppIcon {
    #[default]
    Original,
    Scorpion,
    NightSky,
    Constellation,
}

impl AppIcon {
    pub const ALL: [AppIcon; 4] = [
        AppIcon::Original,
        AppIcon::Scorpion,
        AppIcon::NightSky,
        AppIcon::Constellation,
    ];

    /// As written in config.toml.
    pub fn key(self) -> &'static str {
        match self {
            AppIcon::Original => "original",
            AppIcon::Scorpion => "scorpion",
            AppIcon::NightSky => "night-sky",
            AppIcon::Constellation => "constellation",
        }
    }

    pub fn svg(self) -> &'static str {
        match self {
            AppIcon::Original => include_str!("../../../data/io.github.potoofu.Asterism.svg"),
            AppIcon::Scorpion => include_str!("../../../data/icons/scorpion.svg"),
            AppIcon::NightSky => include_str!("../../../data/icons/night-sky.svg"),
            AppIcon::Constellation => include_str!("../../../data/icons/constellation.svg"),
        }
    }
}

/// In the menu entries that Asterism made itself, so that it may delete them.
const MARK: &str = "X-Asterism-Icon=true";

/// The name that the desktop finds the icon by. Each has its own: if two folders
/// have an icon of the same name, Qt takes the wrong one on scaled screens. If
/// the file is missing, desktops leave out the last part and find the original.
pub fn name(icon: AppIcon) -> String {
    match icon {
        AppIcon::Original => APP_ID.into(),
        _ => format!("{APP_ID}-{}", icon.key()),
    }
}

/// `data` is a folder such as `/usr/share`.
fn icon_file(data: &Path, icon: AppIcon) -> PathBuf {
    let folder = data.join("icons/hicolor/scalable/apps");
    folder.join(format!("{}.svg", name(icon)))
}

/// The entry in the app menu.
fn menu_file(data: &Path) -> PathBuf {
    data.join("applications").join(format!("{APP_ID}.desktop"))
}

/// Save the choice and show it on the desktop.
pub fn set(host: &Host, icon: AppIcon) -> Result<()> {
    Library::new(host).set_app_icon(icon)?;
    apply(host, icon)
}

/// Bring back the chosen icon. The install script replaces the menu entry with
/// each update, and a package may have a new one.
pub fn refresh(host: &Host, icon: AppIcon) -> Result<()> {
    match icon {
        AppIcon::Original => Ok(()),
        _ => apply(host, icon),
    }
}

fn apply(host: &Host, icon: AppIcon) -> Result<()> {
    if icon != AppIcon::Original {
        write(&icon_file(&host.xdg_data, icon), icon.svg())?;
    }
    let own = menu_file(&host.xdg_data);
    let current = std::fs::read_to_string(&own).ok();
    let ours = |text: &String| text.lines().any(|line| line == MARK);
    if let Some(text) = current.as_ref().filter(|text| !ours(text)) {
        // From the install script or the user, so only change the icon.
        write(&own, &with_icon(text, icon, &[]))?;
    } else if icon == AppIcon::Original {
        remove(&own)?;
    } else if let Some(text) = installed_menu_entry(host) {
        // This one comes before the installed one. Without the program, desktops
        // hide it, so nothing is left in the menu after uninstalling.
        let mut more = vec![MARK];
        if !text.lines().any(|line| line.starts_with("TryExec=")) {
            more.push("TryExec=asterism-gui");
        }
        write(&own, &with_icon(&text, icon, &more))?;
    }
    for other in AppIcon::ALL {
        if other != icon && other != AppIcon::Original {
            remove(&icon_file(&host.xdg_data, other))?;
        }
    }
    Ok(())
}

/// The one that all users have, from a package.
fn installed_menu_entry(host: &Host) -> Option<String> {
    let folders = host.var("XDG_DATA_DIRS");
    let folders = folders.unwrap_or("/usr/local/share:/usr/share");
    let folders = folders.split(':').map(Path::new);
    let mut others = folders.filter(|f| f.is_absolute() && *f != host.xdg_data);
    others.find_map(|f| std::fs::read_to_string(menu_file(f)).ok())
}

/// Replaces the icon of a menu entry and adds lines below it. Only the first
/// icon: others belong to actions, which come later.
fn with_icon(entry: &str, icon: AppIcon, more: &[&str]) -> String {
    let mut out = String::new();
    let mut found = false;
    for line in entry.lines() {
        if !found && line.starts_with("Icon=") {
            found = true;
            out += &format!("Icon={}\n", name(icon));
            more.iter().for_each(|line| out += &format!("{line}\n"));
        } else {
            out += &format!("{line}\n");
        }
    }
    out
}

/// Only if something changes, as desktops load everything again then.
fn write(path: &Path, text: &str) -> Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().context("no folder")?)?;
    // The user may have put a link here, which should stay.
    let path = path.canonicalize().unwrap_or_else(|_| path.into());
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path).with_context(|| format!("cannot write {}", path.display()))?;
    announce(&path);
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Programs look for new icons when the time of the theme's folder changes.
/// Without that they only take longer to notice, so ignore errors.
fn announce(path: &Path) {
    if let Some(theme) = path.ancestors().find(|p| p.ends_with("icons/hicolor")) {
        let _ = File::open(theme).and_then(|f| f.set_modified(SystemTime::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = include_str!("../../../data/io.github.potoofu.Asterism.desktop");

    fn host(root: &Path) -> Host {
        let env = [
            ("HOME", root.join("home")),
            ("XDG_RUNTIME_DIR", root.join("run")),
            ("XDG_DATA_DIRS", root.join("system")),
        ];
        let env = env.map(|(k, v)| (k.to_string(), v.display().to_string()));
        Host::from_env(env.into()).unwrap()
    }

    fn icons(host: &Host) -> Vec<AppIcon> {
        let exists = |icon: &AppIcon| icon_file(&host.xdg_data, *icon).exists();
        AppIcon::ALL.into_iter().filter(exists).collect()
    }

    #[test]
    fn covers_the_installed_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(tmp.path());
        let installed = menu_file(&tmp.path().join("system"));
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, ENTRY).unwrap();
        let own = menu_file(&host.xdg_data);
        // Nothing appears by itself.
        refresh(&host, AppIcon::Original).unwrap();
        assert!(!own.exists());

        for icon in &AppIcon::ALL[1..] {
            set(&host, *icon).unwrap();
            assert_eq!(Library::new(&host).global().unwrap().app_icon, *icon);
            assert_eq!(icons(&host), [*icon]);
            let text = std::fs::read_to_string(&own).unwrap();
            assert!(text.contains(&format!("\nIcon={}\n", name(*icon))));
            assert!(text.contains("\nTryExec=asterism-gui\n"), "{text}");
        }
        // The package has a new one.
        std::fs::write(&installed, ENTRY.replace("Launch", "Start")).unwrap();
        refresh(&host, AppIcon::Constellation).unwrap();
        let text = std::fs::read_to_string(&own).unwrap();
        assert!(text.contains("=Start your games"), "{text}");

        set(&host, AppIcon::Original).unwrap();
        assert!(!own.exists() && icons(&host).is_empty());
    }

    #[test]
    fn keeps_an_entry_of_the_user() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(tmp.path());
        let own = menu_file(&host.xdg_data);
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        let entry = format!("{ENTRY}[Desktop Action a]\nIcon=other\n");
        std::fs::write(&own, &entry).unwrap();

        set(&host, AppIcon::Scorpion).unwrap();
        let changed = entry.replace(APP_ID, &name(AppIcon::Scorpion));
        assert_eq!(std::fs::read_to_string(&own).unwrap(), changed);
        // The install script puts back its own.
        std::fs::write(&own, &entry).unwrap();
        refresh(&host, AppIcon::Scorpion).unwrap();
        assert_eq!(std::fs::read_to_string(&own).unwrap(), changed);

        set(&host, AppIcon::Original).unwrap();
        assert_eq!(std::fs::read_to_string(&own).unwrap(), entry);
    }
}
