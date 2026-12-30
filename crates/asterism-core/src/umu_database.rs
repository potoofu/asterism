//! umu's list of games with known fixes. Which game is in it is only looked up
//! on this computer, so nobody learns what is in the library.

use crate::config::Game;
use crate::host::Host;
use crate::source::Store;
use anyhow::{Result, ensure};
use std::path::{Path, PathBuf};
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

/// What a build of Proton does for a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// It has a fix, and uses it.
    Used,
    /// It has one, but only uses it if Steam starts the game.
    OnlySteam,
    /// It has none for this ID.
    Nothing,
    /// Nobody knows an ID for this game.
    Unknown,
    /// This build has no fixes at all, like those from Valve.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixes {
    pub id: Option<String>,
    pub state: State,
    /// What to tell umu, so that Proton looks in the right folder.
    pub(crate) store: Option<&'static str>,
}

/// The fixes for a game in a build of Proton.
pub fn fixes(host: &Host, game: &Game, build: &Path) -> Fixes {
    let folder = build.join("protonfixes");
    let by_appid = game.appid.map(|id| format!("umu-{id}"));
    let id = game.umu_id.clone().or(by_appid);
    let id = id.or_else(|| find(host, game, &folder));
    let has = |store: &str, name: &str| {
        let file = folder.join(format!("gamefixes-{store}/{name}.py"));
        file.is_file()
    };
    let is_gog = game.origin().is_some_and(|o| o.store == Store::Gog);
    let in_gog = is_gog && id.as_ref().is_some_and(|id| has("gog", id));
    let in_umu = id.as_ref().is_some_and(|id| has("umu", id));
    let state = match &id {
        _ if !folder.is_dir() => State::Unsupported,
        None => State::Unknown,
        Some(_) if in_gog || in_umu => State::Used,
        Some(id) if has("steam", id.trim_start_matches("umu-")) => State::OnlySteam,
        Some(_) => State::Nothing,
    };
    // Proton only looks in one folder. The one for GOG also has a fix for all
    // of its games, but one for this very game is more important.
    let store = (is_gog && (in_gog || !in_umu)).then_some("gog");
    Fixes { id, state, store }
}

/// Look in the newest list, and in the one that comes with the build.
fn find(host: &Host, game: &Game, folder: &Path) -> Option<String> {
    let origin = game.origin().filter(|o| o.store == Store::Gog)?;
    let lists = [path(host), folder.join("umu-database.csv")];
    lists.iter().find_map(|list| {
        let list = std::fs::read_to_string(list).ok()?;
        find_in(&list, "gog", &origin.id)
    })
}

/// Whether umu could know this ID.
pub(crate) fn is_valid(id: &str) -> bool {
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    id.starts_with("umu-") && id.chars().all(valid)
}

fn find_in(list: &str, store: &str, id: &str) -> Option<String> {
    list.lines().skip(1).map(columns).find_map(|line| {
        let [_, its_store, its_id, umu_id, ..] = line.as_slice() else {
            return None;
        };
        let found = its_store == store && its_id == id && is_valid(umu_id);
        found.then(|| umu_id.clone())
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
    fn looks_where_proton_does() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let build = tmp.path().join("build");
        let get = |text: &str| {
            let text = format!("name='G'\nrunner='proton'\nexe='/g'\n{text}");
            let fixes = fixes(&host, &Game::parse("g", &text).unwrap(), &build);
            (fixes.state, fixes.store)
        };
        let gog = |id: &str| get(&format!("source={{store='gog',id='{id}'}}"));
        assert_eq!(gog("1"), (State::Unsupported, Some("gog")));

        let folder = build.join("protonfixes");
        for file in ["gog/umu-1", "umu/umu-2", "steam/3"] {
            let file = folder.join(format!("gamefixes-{file}.py"));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let list = (1..5).map(|i| format!("G,gog,{i},umu-{i},,\n"));
        let list = format!("TITLE\n{}", list.collect::<String>());
        std::fs::write(folder.join("umu-database.csv"), list).unwrap();
        assert_eq!(gog("1"), (State::Used, Some("gog")));
        assert_eq!(gog("2"), (State::Used, None));
        assert_eq!(gog("4"), (State::Nothing, Some("gog")));
        assert_eq!(gog("5"), (State::Unknown, Some("gog")));
        assert_eq!(get("appid=3"), (State::OnlySteam, None));
        assert_eq!(get("umu_id='umu-2'"), (State::Used, None));
        assert_eq!(get(""), (State::Unknown, None));
    }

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
