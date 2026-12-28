//! Why a game that Steam started through Asterism didn't start.
//!
//! Steam hides what `asterism steam-run` prints. So the reason goes into a file
//! for the app, which looks for it. Whoever shows it, takes it away.

use crate::host::Host;
use std::path::PathBuf;

fn folder(host: &Host) -> PathBuf {
    host.data_dir.join("steam-errors")
}

pub fn report(host: &Host, appid: u32, text: &str) -> std::io::Result<()> {
    let folder = folder(host);
    std::fs::create_dir_all(&folder)?;
    // Never seen half written.
    let tmp = folder.join(format!("{appid}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, folder.join(appid.to_string()))
}

/// The error of a game, if there is one. Only one caller ever gets it.
pub fn take(host: &Host, appid: u32) -> Option<String> {
    let file = folder(host).join(appid.to_string());
    let mine = folder(host).join(format!("{appid}.{}", std::process::id()));
    std::fs::rename(file, &mine).ok()?;
    let text = std::fs::read_to_string(&mine).ok();
    let _ = std::fs::remove_file(mine);
    text
}

/// The games that have one.
pub fn waiting(host: &Host) -> Vec<u32> {
    let entries = std::fs::read_dir(folder(host)).into_iter().flatten();
    let names = entries.flatten().map(|e| e.file_name());
    names.filter_map(|n| n.to_str()?.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_shown_once() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        assert!(waiting(&host).is_empty() && take(&host, 4).is_none());
        report(&host, 4, "old").unwrap();
        report(&host, 4, "new").unwrap();
        assert_eq!(waiting(&host), [4]);
        assert_eq!(take(&host, 4).as_deref(), Some("new"));
        assert!(waiting(&host).is_empty() && take(&host, 4).is_none());
    }
}
