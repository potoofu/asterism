//! Finding installed Proton builds.

use crate::config::Runner;
use crate::host::Host;
use crate::library::Library;
use crate::{play, steam};
use anyhow::{Result, bail};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};

/// Installed builds: user-installed, distro packages, then
/// Steam's own, and those that Asterism downloaded. Newer versions come first
/// within each group.
pub fn installed(host: &Host) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in [
        host.xdg_data.join("Steam/compatibilitytools.d"),
        host.xdg_data.join("umu/compatibilitytools"),
        PathBuf::from("/usr/share/steam/compatibilitytools.d"),
    ] {
        found.extend(builds_in(&dir));
    }
    for library in steam::libraries(host) {
        found.extend(builds_in(&library.join("steamapps/common")));
    }
    // Last, so that downloading one doesn't change what games use.
    found.extend(builds_in(&own_folder(host)));
    found
}

/// Where Asterism puts builds that it downloads.
pub fn own_folder(host: &Host) -> PathBuf {
    host.data_dir.join("proton")
}

pub(crate) fn is_build(path: &Path) -> bool {
    path.join("proton").is_file() && path.join("toolmanifest.vdf").is_file()
}

fn builds_in(dir: &Path) -> Vec<PathBuf> {
    let mut builds: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_build(p))
        .collect();
    builds.sort_by_key(|p| Reverse(version_key(&name(p))));
    builds
}

/// The numbers in a name, so that 10 sorts after 9.
fn version_key(name: &str) -> Vec<u32> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect()
}

pub fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Instead of the name of a build: the GE-Proton with the highest version.
pub const LATEST: &str = "latest";

/// Like [11, 20], or `None` if it isn't GE-Proton. Packages of distributions can
/// have another name, but the build itself knows its version.
fn ge_version(build: &Path) -> Option<Vec<u32>> {
    // "1798252491 GE-Proton11-20"
    let text = std::fs::read_to_string(build.join("version")).unwrap_or_default();
    let inside = text.split_whitespace().nth(1).unwrap_or_default();
    [name(build).as_str(), inside].into_iter().find_map(|name| {
        let version = name.strip_prefix("GE-Proton")?;
        let is_version = version.starts_with(|c: char| c.is_ascii_digit());
        is_version.then(|| version_key(version.trim_end_matches("-x86_64")))
    })
}

pub fn latest(builds: &[PathBuf]) -> Option<&PathBuf> {
    let builds = builds.iter().filter(|build| ge_version(build).is_some());
    // The first one, if there are several with the same version.
    builds.min_by_key(|build| Reverse(ge_version(build)))
}

/// Which of these builds to use if the user hasn't chosen one: the most recent
/// one. But if games have used Proton before, it was the first one, and another
/// one would change their prefixes.
pub fn pick<'a>(host: &Host, builds: &'a [PathBuf]) -> Option<&'a PathBuf> {
    // If the games can't be read, there may be some.
    let was_used = Library::new(host).all().map_or(true, |games| {
        let mut games = games.into_values().flatten();
        games.any(|g| g.runner == Runner::Proton && play::load(host, &g.id).last_played > 0)
    });
    // Those for testing, such as "Proton - Experimental", have no version.
    let version = |build: &Path| ge_version(build).unwrap_or_else(|| version_key(&name(build)));
    match was_used {
        true => builds.first(),
        false => builds.iter().min_by_key(|build| Reverse(version(build))),
    }
}

/// `wanted` is a name, a path or `LATEST`.
pub fn select(host: &Host, wanted: Option<&str>) -> Result<PathBuf> {
    if let Some(w) = wanted.filter(|w| w.starts_with(['/', '~'])) {
        let path = host.expand(Path::new(w));
        if !path.join("proton").is_file() {
            bail!("{} is not a Proton build", path.display());
        }
        return Ok(path.canonicalize()?);
    }
    let builds = installed(host);
    let pick = match wanted {
        Some(LATEST) => latest(&builds),
        Some(w) => builds.iter().find(|p| name(p) == w),
        None => pick(host, &builds),
    };
    match (pick, wanted) {
        (Some(p), _) => Ok(p.canonicalize()?),
        (None, Some(LATEST)) => bail!(
            "there is no GE-Proton yet. Download it in the preferences under Proton, or with: asterism proton --download"
        ),
        (None, Some(w)) => bail!(
            "the Proton build '{w}' is not installed. Install it again, or choose another one in \
             the game's settings, or for all games in the preferences under Defaults"
        ),
        (None, None) => bail!(
            "there is no Proton yet. Download it in the preferences under Proton, or with: asterism proton --download"
        ),
    }
}

/// Which version of a prefix a build makes, like [11, 0].
pub(crate) fn prefix_version(build: &Path) -> Option<Vec<u32>> {
    let script = std::fs::read(build.join("proton")).ok()?;
    let script = String::from_utf8_lossy(&script);
    let mut lines = script.lines();
    let version = lines.find_map(|l| l.strip_prefix("CURRENT_PREFIX_VERSION="))?;
    parse_version(version.trim_matches('"'))
}

/// "11.0-100" -> [11, 0]. What follows the dash doesn't matter to Proton here.
pub(crate) fn parse_version(text: &str) -> Option<Vec<u32>> {
    let (version, _) = text.trim().split_once('-')?;
    version.split('.').map(|n| n.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_sort_numerically() {
        assert!(version_key("Proton 10.0") > version_key("Proton 9.0 (Beta)"));
        assert!(version_key("GE-Proton9-27") > version_key("GE-Proton9-3"));
        assert!(version_key("Proton 8.0") > version_key("Proton Hotfix"));
    }

    #[test]
    fn latest_is_the_highest_version_of_ge_proton() {
        let builds = |names: &[&str]| -> Vec<PathBuf> { names.iter().map(PathBuf::from).collect() };
        let all = builds(&[
            "/steam/GE-Proton9-27",
            "/usr/proton-ge-custom",
            "/usr/Proton 99.0",
            "/own/GE-Proton10-3",
            "/own/GE-Proton10-12",
            "/other/GE-Proton10-12",
            "/other/GE-Proton-test-99",
        ]);
        assert_eq!(latest(&all).unwrap(), Path::new("/own/GE-Proton10-12"));
        assert_eq!(latest(&all[1..3]), None);
    }

    #[test]
    fn packages_tell_their_version_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let build = |name: &str, version: &str| {
            let folder = tmp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("version"), version).unwrap();
            folder
        };
        let package = build("proton-ge-custom", "1798252491 GE-Proton11-20\n");
        let older = build("GE-Proton11-3", "1790000000 GE-Proton11-3-x86_64\n");
        let steam = build("Proton 11.0", "1795447021 proton-11.0-3-x86_64\n");
        let testing = build(
            "Proton - Experimental",
            "1797844437 experimental-11.0-20261221\n",
        );
        let mut all = [testing, steam.clone(), older.clone(), package.clone()];
        assert_eq!(latest(&all), Some(&package));

        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        assert_eq!(pick(&host, &all), Some(&package));
        assert_eq!(pick(&host, &all[..2]), Some(&steam));
        // Whoever has played with the first one keeps it.
        let game = host.config_dir.join("games/g.toml");
        let play = host.data_dir.join("playtime/g.toml");
        for (file, text) in [
            (game, "name='G'\nrunner='proton'\nexe='/g'"),
            (play, "last_played=1"),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        all.swap(0, 2);
        assert_eq!(pick(&host, &all), Some(&older));
    }
}
