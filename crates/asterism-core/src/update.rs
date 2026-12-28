//! Looking for a newer version of Asterism. Only done when somebody asks for
//! it, and it never installs anything.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/potoofu/asterism/releases/latest";

/// Where to read about the newest version and download it.
pub const RELEASE_PAGE: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

/// The newest version, or `None` if this is already it.
pub fn check() -> Result<Option<String>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    let mut response = match agent.get(LATEST).call() {
        Err(ureq::Error::StatusCode(403 | 429)) => bail!("too many requests, try again later"),
        Err(ureq::Error::StatusCode(code)) => bail!("GitHub answered with error {code}"),
        other => other?,
    };
    let text = response.body_mut().read_to_string()?;
    let release: Release = serde_json::from_str(&text).context("unexpected answer")?;
    newer(env!("CARGO_PKG_VERSION"), &release.tag_name)
}

/// The version of a tag like "v1.2.3", if it is newer than ours.
fn newer(ours: &str, tag: &str) -> Result<Option<String>> {
    let latest = tag.strip_prefix('v').unwrap_or(tag);
    let is_newer = parse(latest)? > parse(ours)?;
    Ok(is_newer.then(|| latest.to_string()))
}

/// The numbers, and whether it is final: "1.2.3-beta" comes before "1.2.3".
fn parse(version: &str) -> Result<([u32; 3], bool)> {
    let (numbers, is_final) = match version.split_once('-') {
        Some((numbers, _)) => (numbers, false),
        None => (version, true),
    };
    let numbers: Option<Vec<u32>> = numbers.split('.').map(|n| n.parse().ok()).collect();
    let numbers = numbers.and_then(|n| n.try_into().ok());
    let numbers = numbers.with_context(|| format!("unexpected version '{version}'"))?;
    Ok((numbers, is_final))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        let newer = |ours, tag| newer(ours, tag).unwrap();
        assert_eq!(newer("0.3.0", "v0.3.1"), Some("0.3.1".into()));
        assert_eq!(newer("0.9.0", "v0.10.0"), Some("0.10.0".into()));
        assert_eq!(newer("0.4.0-beta", "v0.4.0"), Some("0.4.0".into()));
        assert_eq!(newer("0.3.0", "v0.3.0"), None);
        // Built from source, ahead of the last release.
        assert_eq!(newer("0.4.0", "v0.3.0"), None);
        assert_eq!(newer("0.4.0-beta", "v0.3.0"), None);
        for tag in ["nightly", "v1.2", "v1.2.3.4", ""] {
            assert!(super::newer("0.3.0", tag).is_err(), "{tag}");
        }
    }

    #[test]
    fn understands_our_own_version() {
        parse(env!("CARGO_PKG_VERSION")).unwrap();
    }

    #[test]
    #[ignore = "needs the internet"]
    fn asks_github() {
        check().unwrap();
    }
}
