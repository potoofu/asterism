//! Finding installed Proton builds.

use crate::{host::Host, steam};
use anyhow::{Result, bail};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};

/// Installed builds, best default first: user-installed, distro packages, then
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
        Some(w) => builds.iter().find(|p| name(p) == w),
        None => builds.first(),
    };
    match (pick, wanted) {
        (Some(p), _) => Ok(p.canonicalize()?),
        (None, Some(w)) => bail!("Proton build '{w}' not found; see `asterism proton`"),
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
    use super::version_key;

    #[test]
    fn versions_sort_numerically() {
        assert!(version_key("Proton 10.0") > version_key("Proton 9.0 (Beta)"));
        assert!(version_key("GE-Proton9-27") > version_key("GE-Proton9-3"));
        assert!(version_key("Proton 8.0") > version_key("Proton Hotfix"));
    }
}
