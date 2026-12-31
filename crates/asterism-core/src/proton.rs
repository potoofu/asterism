//! Finding installed Proton builds.

use crate::config::Runner;
use crate::host::Host;
use crate::library::Library;
use crate::{play, steam};
use anyhow::{Context, Result, bail};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::str::FromStr;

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

/// Who makes a build. Their versions can't be compared with each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Ge,
    CachyOs,
    /// The same for newer processors. On others, it crashes.
    CachyOsV3,
    Dw,
}

impl Family {
    pub const ALL: [Self; 4] = [Self::Ge, Self::CachyOs, Self::CachyOsV3, Self::Dw];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ge => "GE-Proton",
            Self::CachyOs => "Proton-CachyOS",
            Self::CachyOsV3 => "Proton-CachyOS v3",
            Self::Dw => "DW-Proton",
        }
    }

    /// For the command line and in settings.
    pub fn key(self) -> &'static str {
        match self {
            Self::Ge => "ge",
            Self::CachyOs => "cachyos",
            Self::CachyOsV3 => "cachyos-v3",
            Self::Dw => "dw",
        }
    }

    /// In settings instead of the name of a build: always the highest version.
    pub fn latest_key(self) -> String {
        format!("latest-{}", self.key())
    }

    pub fn from_latest(wanted: &str) -> Option<Self> {
        wanted.strip_prefix("latest-")?.parse().ok()
    }

    /// Whether this computer can run it.
    pub fn works_here(self) -> bool {
        self != Self::CachyOsV3 || has_v3()
    }

    /// From a name like "GE-Proton11-20" or "dwproton-11.0-20-x86_64".
    pub fn from_name(name: &str) -> Option<Self> {
        Some(read_name(name)?.0)
    }
}

impl FromStr for Family {
    type Err = String;
    fn from_str(key: &str) -> Result<Self, String> {
        let found = Self::ALL.into_iter().find(|family| family.key() == key);
        found.ok_or_else(|| {
            let all = Self::ALL.map(Self::key);
            format!("expected one of: {}", all.join(", "))
        })
    }
}

/// What the makers of "x86-64-v3" builds expect of a processor.
fn has_v3() -> bool {
    #[cfg(target_arch = "x86_64")]
    return is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("bmi1")
        && is_x86_feature_detected!("bmi2")
        && is_x86_feature_detected!("f16c")
        && is_x86_feature_detected!("fma")
        && is_x86_feature_detected!("lzcnt")
        && is_x86_feature_detected!("movbe");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

fn read_name(name: &str) -> Option<(Family, Vec<u32>)> {
    let (family, version) = if let Some(version) = name.strip_prefix("GE-Proton") {
        (Family::Ge, version)
    } else if let Some(version) = name.strip_prefix("dwproton-") {
        (Family::Dw, version)
    } else {
        let name = name.strip_prefix("proton-").unwrap_or(name);
        let version = name.strip_prefix("cachyos-")?;
        match version.contains("x86_64_v3") {
            true => (Family::CachyOsV3, version),
            false => (Family::CachyOs, version),
        }
    };
    // The kind of processor isn't a part of the version.
    let version = version.split("-x86_64").next()?;
    let is_version = version.starts_with(|c: char| c.is_ascii_digit());
    is_version.then(|| (family, version_key(version)))
}

/// Packages of distributions can have another name, but the build itself knows
/// its version.
fn family_version(build: &Path) -> Option<(Family, Vec<u32>)> {
    // "1798252491 GE-Proton11-20"
    let text = std::fs::read_to_string(build.join("version")).unwrap_or_default();
    let inside = text.split_whitespace().nth(1).unwrap_or_default();
    [name(build).as_str(), inside]
        .into_iter()
        .find_map(read_name)
}

pub fn latest(family: Family, builds: &[PathBuf]) -> Option<&PathBuf> {
    let version = |build: &Path| {
        let (its, version) = family_version(build)?;
        (its == family).then_some(version)
    };
    let builds = builds.iter().filter(|build| version(build).is_some());
    // The first one, if there are several with the same version.
    builds.min_by_key(|build| Reverse(version(build)))
}

/// How to show what `select` takes.
pub fn label(wanted: &str) -> String {
    match Family::from_latest(wanted) {
        Some(family) => format!("Latest {}", family.label()),
        None => wanted.into(),
    }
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
    let version = |build: &Path| {
        let known = family_version(build).map(|(_, version)| version);
        known.unwrap_or_else(|| version_key(&name(build)))
    };
    let works = |build: &&PathBuf| family_version(build).is_none_or(|(f, _)| f.works_here());
    match was_used {
        true => builds.first(),
        false => builds
            .iter()
            .filter(works)
            .min_by_key(|build| Reverse(version(build))),
    }
}

/// `wanted` is a name, a path or a `Family::latest_key`.
pub fn select(host: &Host, wanted: Option<&str>) -> Result<PathBuf> {
    if let Some(w) = wanted.filter(|w| w.starts_with(['/', '~'])) {
        let path = host.expand(Path::new(w));
        if !path.join("proton").is_file() {
            bail!("{} is not a Proton build", path.display());
        }
        return Ok(path.canonicalize()?);
    }
    let builds = installed(host);
    let family = wanted.and_then(Family::from_latest);
    if let Some(family) = family {
        let build = latest(family, &builds).with_context(|| {
            format!(
                "there is no {} yet. Download it in the preferences under Proton, or with: \
                 asterism proton --download --from {}",
                family.label(),
                family.key()
            )
        })?;
        return Ok(build.canonicalize()?);
    }
    let pick = match wanted {
        Some(w) => builds.iter().find(|p| name(p) == w),
        None => pick(host, &builds),
    };
    match (pick, wanted) {
        (Some(p), _) => Ok(p.canonicalize()?),
        (None, Some(w)) => bail!(
            "the Proton build '{w}' is not installed. Install it again, or choose another one in \
             the game's settings, or for all games in the preferences under Defaults"
        ),
        (None, None) => bail!(
            "there is no Proton yet. Download it in the preferences under Proton, or with: asterism proton --download"
        ),
    }
}

/// Which version of a prefix a build makes, like [11, 0]. `None` also if it never
/// rebuilds one: DW-Proton can't compare versions, because of the name in its own.
pub(crate) fn prefix_version(build: &Path) -> Option<Vec<u32>> {
    let script = std::fs::read(build.join("proton")).ok()?;
    let script = String::from_utf8_lossy(&script);
    let mut lines = script.lines();
    let version = lines.find_map(|l| l.strip_prefix("CURRENT_PREFIX_VERSION="))?;
    let version = version.trim_matches('"');
    let is_compared =
        version.starts_with(|c: char| c.is_ascii_digit()) || version.starts_with("GE-");
    is_compared.then(|| parse_version(version))?
}

/// "11.0-100", "dwproton-11.0-20" and "GE-Proton11-20" -> [11, 0]. What follows
/// doesn't matter to Proton here. GE-Proton reads the versions of others, too.
pub(crate) fn parse_version(text: &str) -> Option<Vec<u32>> {
    let (text, _) = text.trim().rsplit_once('-')?;
    let mut parts = text
        .split('-')
        .map(|part| part.trim_start_matches(char::is_alphabetic));
    let version = parts.find(|part| !part.is_empty())?;
    let numbers: Option<Vec<u32>> = version.split('.').map(|n| n.parse().ok()).collect();
    let mut numbers = numbers?;
    if numbers.len() == 1 {
        numbers.push(0);
    }
    Some(numbers)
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
    fn latest_is_the_highest_version_of_proton_builds() {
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
        assert_eq!(
            latest(Family::Ge, &all).unwrap(),
            Path::new("/own/GE-Proton10-12")
        );
        assert_eq!(latest(Family::Ge, &all[1..3]), None);
        assert_eq!(latest(Family::Dw, &all), None);
    }

    #[test]
    fn each_family_has_its_own_latest() {
        let names = [
            "GE-Proton12-1",
            "proton-cachyos-11.0-20261203-slr-x86_64",
            "proton-cachyos-11.0-20261204-slr-x86_64",
            "proton-cachyos-11.0-20261205-slr-x86_64_v3",
            "dwproton-11.0-9-x86_64",
            "dwproton-11.0-20-x86_64",
        ];
        let all = names.map(PathBuf::from);
        let latest = |family| name(latest(family, &all).unwrap());
        assert_eq!(latest(Family::Ge), names[0]);
        assert_eq!(latest(Family::CachyOs), names[2]);
        assert_eq!(latest(Family::CachyOsV3), names[3]);
        assert_eq!(latest(Family::Dw), names[5]);
        // As the packages of CachyOS tell it.
        let inside = Family::from_name("cachyos-11.0-20261204-slr");
        assert_eq!(inside, Some(Family::CachyOs));
        for family in Family::ALL {
            assert_eq!(Family::from_latest(&family.latest_key()), Some(family));
        }
        assert_eq!(Family::from_latest("latest"), None);
        assert_eq!(label("latest-dw"), "Latest DW-Proton");
    }

    #[test]
    fn reads_the_prefix_versions_of_all_families() {
        for (text, version) in [
            ("11.0-100\n", Some([11, 0])),
            ("8.0-GE-3", Some([8, 0])),
            ("dwproton-11.0-20", Some([11, 0])),
            ("GE-Proton10-34", Some([10, 0])),
            ("11.0", None),
            ("a-b", None),
        ] {
            assert_eq!(parse_version(text), version.map(Vec::from), "{text}");
        }
        let tmp = tempfile::tempdir().unwrap();
        let made_by = |version: &str| {
            let script = format!("import os\nCURRENT_PREFIX_VERSION=\"{version}\"\n");
            std::fs::write(tmp.path().join("proton"), script).unwrap();
            prefix_version(tmp.path())
        };
        assert_eq!(made_by("10.0-1"), Some(vec![10, 0]));
        assert_eq!(made_by("GE-Proton10-34"), Some(vec![10, 0]));
        assert_eq!(made_by("dwproton-10.0-1"), None);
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
        assert_eq!(latest(Family::Ge, &all), Some(&package));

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
