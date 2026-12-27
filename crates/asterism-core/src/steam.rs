//! Reading Steam's library files. Nothing here writes to Steam's directories.

use crate::host::Host;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub appid: u32,
    pub name: String,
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

/// Every string value stored under `key`, at any depth, in file order.
fn values(text: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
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
                    Some(k) if k.eq_ignore_ascii_case(key) => out.push(s),
                    Some(_) => {}
                    None => pending = Some(s),
                }
            }
            '{' | '}' => pending = None,
            _ => {}
        }
    }
    out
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
