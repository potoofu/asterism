//! umu's list of games with known fixes. Which game is in it is only looked up
//! on this computer, so nobody learns what is in the library.

use crate::config::Game;
use crate::host::Host;
use crate::source::Store;
use anyhow::{Result, ensure};
use std::path::PathBuf;
use std::time::Duration;

const LIST: &str =
    "https://raw.githubusercontent.com/Open-Wine-Components/umu-database/main/umu-database.csv";
/// How long a downloaded list is good enough.
const FRESH: Duration = Duration::from_secs(24 * 60 * 60);

fn path(host: &Host) -> PathBuf {
    host.data_dir.join("umu-database.csv")
}

/// Get the newest list in the background. Games also start without it, so
/// problems don't matter.
pub(crate) fn refresh(host: &Host) {
    let path = path(host);
    let age = path.metadata().and_then(|m| m.modified()).ok();
    if age
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|a| a < FRESH)
    {
        return;
    }
    std::thread::spawn(move || {
        let get = || -> Result<()> {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .https_only(true)
                .timeout_global(Some(Duration::from_secs(20)))
                .build()
                .into();
            let text = agent.get(LIST).call()?.body_mut().read_to_string()?;
            ensure!(
                text.starts_with("TITLE,STORE,CODENAME,UMU_ID"),
                "unknown format"
            );
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, text)?;
            Ok(std::fs::rename(&tmp, &path)?)
        };
        if let Err(e) = get() {
            eprintln!("cannot get umu's list of fixes: {e:#}");
        }
    });
}

/// The ID that makes umu use the fixes for a game.
pub(crate) fn find(host: &Host, game: &Game) -> Option<String> {
    let origin = game.origin().filter(|o| o.store == Store::Gog)?;
    let list = std::fs::read_to_string(path(host)).ok()?;
    find_in(&list, "gog", &origin.id)
}

fn find_in(list: &str, store: &str, id: &str) -> Option<String> {
    list.lines().skip(1).map(columns).find_map(|line| {
        let [_, its_store, its_id, umu_id, ..] = line.as_slice() else {
            return None;
        };
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let found = its_store == store && its_id == id && umu_id.starts_with("umu-");
        (found && umu_id.chars().all(valid)).then(|| umu_id.clone())
    })
}

/// Titles with a comma are in quotes.
fn columns(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(String::new()),
            c => out.last_mut().expect("never empty").push(c),
        }
    }
    for column in &mut out {
        *column = column.trim().to_string();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_games_by_their_store() {
        let list = "TITLE,STORE,CODENAME,UMU_ID,COMMON ACRONYM (Optional),NOTE (Optional)\n\
            Foo,egs,1,umu-1,,\n\
            \"Foo, the \"\"Game\"\"\",gog,1,umu-22,f,\n\
            Bad,gog,2,umu-1; rm,,\n\
            Short,gog\n";
        assert_eq!(find_in(list, "gog", "1").as_deref(), Some("umu-22"));
        for missing in ["2", "3", ""] {
            assert_eq!(find_in(list, "gog", missing), None);
        }
    }
}
