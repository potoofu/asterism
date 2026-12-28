//! Starting Asterism when the user logs in, with a file in the folder that most
//! desktops read then. As with shortcuts, the file is the only record.

use crate::APP_ID;
use crate::host::Host;
use crate::shortcut::{escape, program, quote};
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// These read the folder themselves. Names as in `XDG_CURRENT_DESKTOP`.
const DESKTOPS: [&str; 12] = [
    "GNOME",
    "KDE",
    "XFCE",
    "X-Cinnamon",
    "MATE",
    "LXQt",
    "LXDE",
    "Budgie",
    "COSMIC",
    "Pantheon",
    "Deepin",
    "Unity",
];

fn file(host: &Host) -> Result<PathBuf> {
    let config = host.config_dir.parent().context("no config folder")?;
    Ok(config.join("autostart").join(format!("{APP_ID}.desktop")))
}

pub fn is_on(host: &Host) -> bool {
    let text = file(host).and_then(|f| Ok(std::fs::read_to_string(f)?));
    // Some desktops switch an entry off in the file instead of deleting it.
    let off = ["Hidden=true", "X-GNOME-Autostart-enabled=false"];
    text.is_ok_and(|t| !t.lines().any(|line| off.contains(&line.trim())))
}

pub fn set(host: &Host, on: bool) -> Result<()> {
    let path = file(host)?;
    if on {
        std::fs::create_dir_all(path.parent().context("no folder")?)?;
        return std::fs::write(&path, entry(&program(host, "asterism-gui")))
            .with_context(|| format!("cannot write {}", path.display()));
    }
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn entry(program: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Asterism\n\
         Exec={} --minimized\n\
         TryExec={}\n\
         Icon={APP_ID}\n",
        escape(&quote(program)),
        escape(program),
    )
}

/// Whether this desktop reads the folder. Small ones such as Hyprland don't,
/// unless something like uwsm lets systemd do it.
pub fn is_supported(host: &Host) -> bool {
    let desktop = host.var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if desktop
        .split(':')
        .any(|name| DESKTOPS.iter().any(|d| d.eq_ignore_ascii_case(name)))
    {
        return true;
    }
    let status = Command::new("systemctl")
        .args(["--user", "is-active", "--quiet"])
        .arg("xdg-desktop-autostart.target")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status();
    status.is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut env = ["HOME", "XDG_RUNTIME_DIR"]
            .map(|k| (k.to_string(), root.display().to_string()))
            .to_vec();
        env.push(("XDG_CURRENT_DESKTOP".into(), "ubuntu:GNOME".into()));
        let host = Host::from_env(env.into_iter().collect()).unwrap();
        assert!(is_supported(&host));
        assert!(!is_on(&host));
        set(&host, false).unwrap();

        set(&host, true).unwrap();
        assert!(is_on(&host));
        let path = root.join(".config/autostart/io.github.potoofu.Asterism.desktop");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(" --minimized\n"), "{text}");
        std::fs::write(&path, text + "Hidden=true\n").unwrap();
        assert!(!is_on(&host));

        // Switching it on again replaces that.
        set(&host, true).unwrap();
        assert!(is_on(&host));
        set(&host, false).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn quotes_the_program() {
        let text = entry("/my games/gui");
        assert!(text.contains("\nExec=\"/my games/gui\" --minimized\n"));
        assert!(text.contains("\nTryExec=/my games/gui\n"));
    }
}
