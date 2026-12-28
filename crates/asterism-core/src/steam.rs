//! Reading Steam's library files. Nothing here writes to Steam's directories.

use crate::host::Host;
use crate::play::Play;
use crate::source::{Found, Origin, Source, Store};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table, value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub appid: u32,
    pub name: String,
}

/// Games that the Steam client has installed. It also starts them.
pub struct Steam;

impl Source for Steam {
    fn name(&self) -> &'static str {
        "Steam"
    }

    fn about(&self) -> &'static str {
        "Import games that Steam has installed"
    }

    fn note(&self) -> Option<&'static str> {
        Some("Steam starts these games itself, so Asterism can't sandbox them.")
    }

    fn problem(&self, host: &Host) -> Option<String> {
        libraries(host)
            .is_empty()
            .then(|| "No Steam library found on this computer".into())
    }

    fn games(&self, host: &Host) -> Result<Vec<Found>> {
        let found = installed(host).into_iter().map(|app| Found {
            name: app.name,
            origin: Origin {
                store: Store::Steam,
                id: app.appid.to_string(),
            },
        });
        Ok(found.collect())
    }

    fn describe(&self, game: &Found, file: &mut DocumentMut) -> Result<()> {
        let appid: u32 = game.origin.id.parse().context("not a Steam app ID")?;
        file["runner"] = value("steam");
        file["appid"] = value(i64::from(appid));
        let mut sandbox = Table::new();
        sandbox
            .decor_mut()
            .set_prefix("\n# Steam starts its games itself, so Asterism cannot sandbox them.\n");
        sandbox["mode"] = value("off");
        file["sandbox"] = Item::Table(sandbox);
        Ok(())
    }
}

pub fn libraries(host: &Host) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for root in [host.xdg_data.join("Steam"), host.home.join(".steam/root")] {
        let listed = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf"))
            .map(|t| values(&t, "path").into_iter().map(PathBuf::from).collect())
            .unwrap_or_else(|_| Vec::new());
        for lib in std::iter::once(root).chain(listed) {
            if let Ok(lib) = lib.canonicalize()
                && lib.join("steamapps").is_dir()
                && !out.contains(&lib)
            {
                out.push(lib);
            }
        }
    }
    out
}

/// Installed games, without Steam's own runtimes and Proton builds.
pub fn installed(host: &Host) -> Vec<App> {
    let mut apps: Vec<App> = libraries(host)
        .iter()
        .flat_map(|lib| {
            std::fs::read_dir(lib.join("steamapps"))
                .into_iter()
                .flatten()
        })
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_manifest(p))
        .filter_map(|p| parse_manifest(&std::fs::read_to_string(p).ok()?))
        .filter(|a| !is_tool(a))
        .collect();
    apps.sort_by_key(|a| (a.name.to_lowercase(), a.appid));
    apps.dedup_by_key(|a| a.appid);
    apps
}

fn is_manifest(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf"))
}

fn is_tool(app: &App) -> bool {
    app.appid == 228980
        || app.name.starts_with("Steam Linux Runtime")
        || app.name == "Proton Experimental"
        || app.name == "Proton Hotfix"
        || app
            .name
            .strip_prefix("Proton ")
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
}

fn parse_manifest(text: &str) -> Option<App> {
    Some(App {
        appid: values(text, "appid").first()?.parse().ok()?,
        name: values(text, "name").first()?.clone(),
    })
}

/// What Steam itself counted, per app. Several accounts are added up.
pub fn play_times(host: &Host) -> BTreeMap<u32, Play> {
    let roots = [host.xdg_data.join("Steam"), host.home.join(".steam/root")];
    let mut roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
    roots.dedup();
    let mut out = BTreeMap::new();
    for root in roots {
        let users = std::fs::read_dir(root.join("userdata"));
        for user in users.into_iter().flatten().flatten() {
            let file = user.path().join("config/localconfig.vdf");
            if let Ok(text) = std::fs::read_to_string(file) {
                read_play_times(&text, &mut out);
            }
        }
    }
    out
}

fn read_play_times(text: &str, out: &mut BTreeMap<u32, Play>) {
    walk(text, |path, key, value| {
        let [.., steam, apps, id] = path else { return };
        if !steam.eq_ignore_ascii_case("steam") || !apps.eq_ignore_ascii_case("apps") {
            return;
        }
        let (Ok(id), Ok(number)) = (id.parse::<u32>(), value.parse::<u64>()) else {
            return;
        };
        if key.eq_ignore_ascii_case("playtime") {
            // In minutes.
            out.entry(id).or_default().seconds += number * 60;
        } else if key.eq_ignore_ascii_case("lastplayed") {
            let play = out.entry(id).or_default();
            play.last_played = play.last_played.max(number);
        }
    });
}

/// Every string value stored under `key`, at any depth, in file order.
fn values(text: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    walk(text, |_, k, value| {
        if k.eq_ignore_ascii_case(key) {
            out.push(value.to_string());
        }
    });
    out
}

/// Go through a file in Valve's format, calling `found` with the names of the
/// surrounding sections, the key and the value.
fn walk(text: &str, mut found: impl FnMut(&[String], &str, &str)) {
    let mut path: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => s.extend(chars.next()),
                        c => s.push(c),
                    }
                }
                match pending.take() {
                    Some(key) => found(&path, &key, &s),
                    None => pending = Some(s),
                }
            }
            '{' => path.push(pending.take().unwrap_or_default()),
            '}' => {
                pending = None;
                path.pop();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_values() {
        let vdf = r#""libraryfolders" { "0" { "path" "/a" "apps" { "1" "2" } } "1" { "path" "/b \"q\"" } }"#;
        assert_eq!(values(vdf, "path"), ["/a", "/b \"q\""]);
    }

    #[test]
    fn adds_up_play_times_of_all_accounts() {
        let one = |n: u32| {
            format!(
                r#""U" {{ "Steam" {{ "apps" {{ "400" {{ "LastPlayed" "{n}" "Playtime" "2" }} }} }}
                "other" {{ "apps" {{ "400" {{ "Playtime" "99" }} }} }} }}"#
            )
        };
        let mut out = BTreeMap::new();
        read_play_times(&one(7), &mut out);
        read_play_times(&one(5), &mut out);
        let expected = Play {
            seconds: 240,
            last_played: 7,
        };
        assert_eq!(out, BTreeMap::from([(400, expected)]));
    }

    #[test]
    fn a_value_equal_to_the_key_is_not_a_key() {
        assert_eq!(values(r#""x" "name" "name" "Real""#, "name"), ["Real"]);
    }

    #[test]
    fn hides_tools_but_not_games() {
        let app = |name: &str| App {
            appid: 1,
            name: name.into(),
        };
        assert!(is_tool(&app("Proton 9.0")));
        assert!(is_tool(&app("Steam Linux Runtime 4.0")));
        assert!(!is_tool(&app("Proton Pulse")));
    }
}
