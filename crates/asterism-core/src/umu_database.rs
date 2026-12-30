//! Proton builds such as GE-Proton contain fixes for single games. Outside of
//! Steam, somebody has to tell Proton which game it runs: umu passes that on,
//! and the list of IDs that comes with the build says what to pass.

use crate::config::Game;
use crate::source::Store;
use std::path::Path;

pub struct Fixes {
    /// The ID of the game, if it is known.
    pub(crate) id: Option<String>,
    /// What to tell umu, so that Proton looks in the right folder.
    pub(crate) store: Option<&'static str>,
    /// Whether the build has a fix for this very game, and will use it.
    pub found: bool,
}

/// The fixes for a game in a build of Proton.
pub fn fixes(game: &Game, build: &Path) -> Fixes {
    let folder = build.join("protonfixes");
    let is_gog = game.origin().is_some_and(|o| o.store == Store::Gog);
    let by_appid = game.appid.map(|id| format!("umu-{id}"));
    let id = game.umu_id.clone().or(by_appid);
    let id = id.or_else(|| find(game, &folder));
    let has = |store: &str| {
        let file = |id| folder.join(format!("gamefixes-{store}/{id}.py"));
        id.as_ref().is_some_and(|id| file(id).is_file())
    };
    let in_gog = is_gog && has("gog");
    let in_umu = has("umu");
    // Proton only looks in one folder. The one for GOG also has a fix for all
    // of its games, but one for this very game is more important.
    let store = (is_gog && (in_gog || !in_umu)).then_some("gog");
    Fixes {
        found: in_gog || in_umu,
        id,
        store,
    }
}

fn find(game: &Game, folder: &Path) -> Option<String> {
    let origin = game.origin().filter(|o| o.store == Store::Gog)?;
    let list = std::fs::read_to_string(folder.join("umu-database.csv")).ok()?;
    find_in(&list, "gog", &origin.id)
}

/// It becomes a part of the name of a file.
fn is_valid(id: &str) -> bool {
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
        let build = tempfile::tempdir().unwrap();
        let get = |text: &str| {
            let text = format!("name='G'\nrunner='proton'\nexe='/g'\n{text}");
            let fixes = fixes(&Game::parse("g", &text).unwrap(), build.path());
            (fixes.found, fixes.store)
        };
        let gog = |id: &str| get(&format!("source={{store='gog',id='{id}'}}"));
        // Valve's builds have none.
        assert_eq!(gog("1"), (false, Some("gog")));

        let folder = build.path().join("protonfixes");
        for file in ["gog/umu-1", "umu/umu-2", "steam/3"] {
            let file = folder.join(format!("gamefixes-{file}.py"));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let list = (1..5).map(|i| format!("G,gog,{i},umu-{i},,\n"));
        let list = format!("TITLE\n{}", list.collect::<String>());
        std::fs::write(folder.join("umu-database.csv"), list).unwrap();
        assert_eq!(gog("1"), (true, Some("gog")));
        assert_eq!(gog("2"), (true, None));
        assert_eq!(gog("4"), (false, Some("gog")));
        assert_eq!(gog("5"), (false, Some("gog")));
        // Those for Steam are only used if Steam starts the game.
        assert_eq!(get("appid=3"), (false, None));
        assert_eq!(get("umu_id='umu-2'"), (true, None));
        assert_eq!(get(""), (false, None));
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
