//! Time zones to run a game in. Some games check it along with the language.

use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where the system keeps its time zones; the second one is for NixOS.
fn folder() -> Option<PathBuf> {
    let folders = ["/usr/share/zoneinfo", "/etc/zoneinfo"];
    folders
        .map(PathBuf::from)
        .into_iter()
        .find(|p| p.join("zone.tab").is_file())
}

/// All time zones with a label, for example `Asia/Tokyo` and "Japan · Tokyo".
pub fn known() -> Vec<(String, String)> {
    let Some(folder) = folder() else {
        return Vec::new();
    };
    let read = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap_or_default();
    parse(&read("zone.tab"), &read("iso3166.tab"))
}

/// Both files have columns separated by tabs, and comments.
fn parse(zones: &str, countries: &str) -> Vec<(String, String)> {
    let rows = |text: &str| -> Vec<Vec<String>> {
        text.lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.split('\t').map(String::from).collect())
            .collect()
    };
    // Country code to name.
    let countries: BTreeMap<String, String> = rows(countries)
        .into_iter()
        .filter_map(|row| Some((row.first()?.clone(), row.get(1)?.clone())))
        .collect();
    let mut out = Vec::new();
    for row in rows(zones) {
        // Country code, coordinates, name, and sometimes a comment.
        if let (Some(code), Some(name)) = (row.first(), row.get(2)) {
            let country = countries.get(code).unwrap_or(code);
            let place = name
                .split_once('/')
                .map_or(name.as_str(), |(_, place)| place);
            let place = place.replace('_', " ");
            out.push((name.clone(), format!("{country} · {place}")));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    if !out.is_empty() {
        out.insert(0, ("UTC".into(), "UTC".into()));
    }
    out
}

/// An unknown time zone would silently become UTC.
pub fn check(name: &str) -> Result<()> {
    let bad = Path::new(name).is_absolute() || name.contains("..");
    if let Some(folder) = folder()
        && (bad || !folder.join(name).is_file())
    {
        bail!("there is no time zone {name}; they are named like Asia/Tokyo");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_get_their_country() {
        let zones = "# comment\nUS\t+40\tAmerica/New_York\tEastern\nJP\t+35\tAsia/Tokyo\n";
        let known = parse(zones, "#c\nJP\tJapan\nUS\tUnited States\n");
        let labels: Vec<_> = known.iter().map(|(_, label)| label.as_str()).collect();
        assert_eq!(labels, ["UTC", "Japan · Tokyo", "United States · New York"]);
        assert_eq!(known[1].0, "Asia/Tokyo");
    }
}
