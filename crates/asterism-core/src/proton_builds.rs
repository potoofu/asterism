//! Downloading and deleting builds of Proton, and which one is the default.
//! These builds go to Asterism's own folder and not to Steam's, so they neither
//! show up in Steam nor depend on it.

use crate::config::{Runner, resolve};
use crate::download::{Checksum, DOWNLOADS, check_space, download_file, with_pauses};
use crate::host::Host;
use crate::launch;
use crate::library::{Library, Scope};
use crate::proton::{self, Family, Problem};
use crate::sandbox::SandboxLayer;
use crate::source::Transfer;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Where a family is published on GitHub.
fn project(family: Family) -> &'static str {
    match family {
        Family::Ge => "GloriousEggroll/proton-ge-custom",
        Family::CachyOs | Family::CachyOsV3 => "CachyOS/proton-cachyos",
        // Its own website has the same files, but no checksums in its answers.
        Family::Dw => "dawn-winery/dwproton-mirror",
    }
}

/// How the address of each file starts.
fn files(family: Family) -> String {
    format!("https://github.com/{}/releases/download/", project(family))
}

/// A version that can be downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Like "GE-Proton11-20".
    pub name: String,
    pub size: u64,
    url: String,
    sha256: String,
}

impl Release {
    /// How much more space a build takes than its download, at most.
    fn unpacked(&self) -> u64 {
        if self.is_xz() { 6 } else { 4 }
    }

    fn is_xz(&self) -> bool {
        self.url.ends_with(".xz")
    }

    /// Where it is until it is unpacked.
    fn archive(&self, host: &Host) -> PathBuf {
        let end = if self.is_xz() { "xz" } else { "gz" };
        proton::own_folder(host).join(format!(".{}.tar.{end}", self.name))
    }
}

#[derive(Deserialize)]
struct Answer {
    tag_name: String,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

/// The newest versions. Goes online.
pub fn releases(family: Family) -> Result<Vec<Release>> {
    ensure!(
        family.works_here(),
        "{} needs a newer processor. Take {} instead",
        family.label(),
        Family::CachyOs.label()
    );
    let project = project(family);
    let url = format!("https://api.github.com/repos/{project}/releases?per_page=10");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    let mut response = match agent.get(url).call() {
        Err(ureq::Error::StatusCode(403 | 429)) => bail!("too many requests, try again later"),
        Err(ureq::Error::StatusCode(code)) => bail!("GitHub answered with error {code}"),
        other => other?,
    };
    let text = response.body_mut().read_to_string()?;
    let found = read(family, &text)?;
    ensure!(!found.is_empty(), "found no version for this computer");
    Ok(found)
}

fn read(family: Family, text: &str) -> Result<Vec<Release>> {
    let answers: Vec<Answer> = serde_json::from_str(text).context("unexpected answer")?;
    let answers = answers.into_iter().filter(|a| !a.prerelease);
    Ok(answers.filter_map(|a| read_one(family, a)).collect())
}

/// `None` if there is nothing for this computer, or no checksum.
fn read_one(family: Family, answer: Answer) -> Option<Release> {
    let tag = answer.tag_name;
    // It becomes the name of a folder.
    let valid = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    if !tag.chars().all(valid) {
        return None;
    }
    let (name, archives) = match family {
        // Older versions only existed for x86-64, and didn't say so.
        Family::Ge => {
            let archives = vec![format!("{tag}-x86_64.tar.gz"), format!("{tag}.tar.gz")];
            (tag, archives)
        }
        Family::CachyOs => one_file(format!("proton-{tag}-x86_64")),
        Family::CachyOsV3 => one_file(format!("proton-{tag}-x86_64_v3")),
        Family::Dw => one_file(format!("{tag}-x86_64")),
    };
    // Also makes sure that it doesn't start with a dot.
    if Family::from_name(&name) != Some(family) {
        return None;
    }
    let mut assets = answer.assets.into_iter();
    let asset = assets.find(|a| archives.contains(&a.name))?;
    let sha256 = asset.digest?.strip_prefix("sha256:")?.to_lowercase();
    let is_ours = asset.browser_download_url.starts_with(&files(family));
    is_ours.then_some(Release {
        name,
        size: asset.size,
        url: asset.browser_download_url,
        sha256,
    })
}

fn one_file(name: String) -> (String, Vec<String>) {
    let file = format!("{name}.tar.xz");
    (name, vec![file])
}

/// Only this release's archive offsets the download. Extraction always
/// needs its own space alongside all installed builds.
fn space_needed(archive: &Path, size: u64, unpacked: u64) -> u64 {
    let have = archive
        .metadata()
        .or_else(|_| part(archive).metadata())
        .map_or(0, |m| m.len());
    size.saturating_mul(unpacked)
        .saturating_add(size.saturating_sub(have))
}

/// What `download_file` has so far.
fn part(archive: &Path) -> PathBuf {
    let mut part = archive.as_os_str().to_owned();
    part.push(".part");
    PathBuf::from(part)
}

/// Download and unpack a version. `installing` is set once it is unpacked. An
/// interrupted download continues the next time.
pub fn install(
    host: &Host,
    release: &Release,
    transfer: &Transfer,
    installing: &AtomicBool,
) -> Result<()> {
    let folder = proton::own_folder(host);
    let target = folder.join(&release.name);
    ensure!(!target.exists(), "{} is already there", release.name);
    std::fs::create_dir_all(&folder)?;
    if release.is_xz() {
        let xz = host.find_program("xz");
        ensure!(
            xz.is_some(),
            "xz is not installed. It is needed to unpack this"
        );
    }
    let archive = release.archive(host);
    // It can take several GB, which are free again then.
    delete_unpacked(&unpack_folder(&target))?;
    check_space(
        &folder,
        space_needed(&archive, release.size, release.unpacked()),
    )?;
    let checksum = Checksum::Sha256(release.sha256.clone());
    with_pauses(transfer, || {
        download_file(
            &DOWNLOADS,
            &release.url,
            &archive,
            Some(&checksum),
            transfer,
        )
    })?;
    installing.store(true, Ordering::Relaxed);
    let result = unpack(&archive, &target, &transfer.stop);
    // It is checked, so another try with it would not be better.
    let _ = std::fs::remove_file(&archive);
    result?;
    keep_default_after(host, proton::installed(host), &target)
}

/// Delete what is left of a download that was stopped.
pub fn forget(host: &Host, release: &Release) {
    let archive = release.archive(host);
    let _ = std::fs::remove_file(part(&archive));
    let _ = std::fs::remove_file(archive);
}

/// Where a build is until it is complete.
fn unpack_folder(target: &Path) -> PathBuf {
    let mut new = target.as_os_str().to_owned();
    new.push(".new");
    PathBuf::from(new)
}

/// Such a folder is left if Asterism was killed while unpacking.
fn delete_unpacked(new: &Path) -> Result<()> {
    match std::fs::remove_dir_all(new) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot delete {}", new.display()))
        }
        _ => Ok(()),
    }
}

fn unpack(archive: &Path, target: &Path, stop: &AtomicBool) -> Result<()> {
    let new = unpack_folder(target);
    delete_unpacked(&new)?;
    std::fs::create_dir(&new)?;
    let compression = match archive.extension().is_some_and(|end| end == "xz") {
        true => "--xz",
        false => "--gzip",
    };
    let unpack = || -> Result<()> {
        let mut child = Command::new("tar")
            .args(["--extract", compression, "--no-same-owner", "--file"])
            .arg(archive)
            .arg("--directory")
            .arg(&new)
            .spawn()
            .context("cannot start tar")?;
        let status = loop {
            if stop.load(Ordering::Relaxed) {
                child.kill()?;
                child.wait()?;
                bail!("stopped");
            }
            match child.try_wait()? {
                Some(status) => break status,
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        ensure!(status.success(), "cannot unpack it ({status})");
        // Everything is in one folder.
        let entries = std::fs::read_dir(&new)?.flatten().map(|e| e.path());
        let mut builds = entries.filter(|p| proton::is_build(p));
        let build = builds.next().context("there is no Proton in it")?;
        Ok(std::fs::rename(build, target)?)
    };
    let result = unpack();
    let _ = std::fs::remove_dir_all(&new);
    result
}

/// Save which build games use, unless the user has chosen one. Another Proton
/// can change their prefixes, so it must not depend on what else is installed.
pub fn save_default(host: &Host) -> Result<()> {
    keep_default(host, &proton::installed(host))
}

fn keep_default(host: &Host, builds: &[PathBuf]) -> Result<()> {
    let library = Library::new(host);
    let settings = library.scoped(&Scope::Runner(Runner::Proton))?;
    if settings.effective.proton.is_some() {
        return Ok(());
    }
    match proton::pick(host, builds) {
        Some(build) => library
            .keep_proton(&proton::name(build))
            .context("the default Proton couldn't be saved"),
        None => Ok(()),
    }
}

/// `new` is only the default if there was nothing else that works.
fn keep_default_after(host: &Host, builds: Vec<PathBuf>, new: &Path) -> Result<()> {
    let others = builds.iter().filter(|build| *build != new);
    let others: Vec<PathBuf> = others.cloned().collect();
    match proton::pick(host, &others) {
        Some(_) => keep_default(host, &others),
        None => keep_default(host, &builds),
    }
}

/// The build of games that don't have their own setting.
pub fn default(host: &Host) -> Result<PathBuf> {
    let settings = Library::new(host).scoped(&Scope::Runner(Runner::Proton))?;
    proton::select(host, settings.effective.proton.as_deref())
}

/// All installed builds, and how to mark those that are special. Only a saved
/// default counts: what is called a default must not change by itself.
pub fn marked(host: &Host) -> Vec<(PathBuf, Option<&'static str>)> {
    let wanted = saved_default(host);
    let default = wanted.as_deref();
    let default = default.and_then(|wanted| proton::select(host, Some(wanted)).ok());
    let is_latest = wanted.is_some_and(|wanted| Family::from_latest(&wanted).is_some());
    let mark = |build: &Path| {
        if !proton::works_here(build) {
            return Some("Needs a newer processor");
        }
        let is_default = build.canonicalize().ok()? == *default.as_ref()?;
        is_default.then_some(match is_latest {
            true => "Default (latest)",
            false => "Default",
        })
    };
    let builds = proton::installed(host).into_iter();
    builds.map(|b| (b.clone(), mark(&b))).collect()
}

/// What to tell the user if games can't start with the saved default.
pub fn default_problem(host: &Host) -> Option<String> {
    let wanted = saved_default(host)?;
    let problem = match proton::problem(host, &wanted)? {
        Problem::NotInstalled => "is not installed",
        Problem::OldProcessor => "needs a newer processor",
    };
    let name = proton::label(&wanted);
    Some(format!(
        "The default, {name}, {problem}. Choose another one"
    ))
}

fn saved_default(host: &Host) -> Option<String> {
    let settings = Library::new(host).scoped(&Scope::Runner(Runner::Proton));
    settings.ok()?.effective.proton
}

/// The names of the games that start with this build.
pub fn users(host: &Host, build: &Path) -> Result<Vec<String>> {
    let library = Library::new(host);
    let global = library.global()?;
    let games = library.all()?.into_values().flatten();
    let games = games.filter(|g| g.runner == Runner::Proton);
    let mut names: Vec<String> = games
        .filter(|game| {
            let wanted = resolve(&global, game, &SandboxLayer::default()).proton;
            let used = proton::select(host, wanted.as_deref());
            used.is_ok_and(|used| build.canonicalize().is_ok_and(|b| b == used))
        })
        .map(|game| game.name)
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    Ok(names)
}

/// Whether Asterism has downloaded it, and so may delete it.
pub fn is_own(host: &Host, build: &Path) -> bool {
    // Something that ends in ".." has no name, but can have this parent.
    build.file_name().is_some() && build.parent() == Some(&proton::own_folder(host))
}

pub fn delete(host: &Host, build: &Path) -> Result<()> {
    ensure!(is_own(host, build), "Asterism didn't download this one");
    let users = users(host, build)?;
    if let Some(first) = users.first() {
        let more = match users.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        };
        bail!("{first}{more} would no longer start with the same Proton. Choose another one first");
    }
    let library = Library::new(host);
    let scope = Scope::Runner(Runner::Proton);
    let default = library.scoped(&scope)?.own.proton;
    let default = default.filter(|wanted| is_meant(host, wanted, build));
    std::fs::remove_dir_all(build).context("cannot delete it")?;
    // Or else new games would look for it. But the same one can be installed
    // somewhere else, too.
    if let Some(default) = default
        && proton::find(host, Some(&default)).is_err()
    {
        library.forget_proton(&default)?;
        save_default(host)?;
    }
    Ok(())
}

/// Whether `wanted` is the name of this build or a path to it.
fn is_meant(host: &Host, wanted: &str, build: &Path) -> bool {
    if !proton::is_path(wanted) {
        return wanted == proton::name(build);
    }
    let wanted = host.expand(Path::new(wanted)).canonicalize();
    wanted.is_ok_and(|wanted| build.canonicalize().is_ok_and(|build| build == wanted))
}

/// Whether umu still has to download what all builds need.
pub fn needs_runtime(host: &Host) -> bool {
    !launch::has_runtime(&host.xdg_data.join("umu"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (tempfile::TempDir, Host) {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        (tmp, host)
    }

    fn make(folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        for file in ["proton", "toolmanifest.vdf"] {
            std::fs::write(folder.join(file), "").unwrap();
        }
    }

    #[test]
    fn only_the_same_download_counts_towards_free_space() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join(".new-1.0.tar.gz");
        std::fs::write(tmp.path().join("old"), [0; 1000]).unwrap();
        assert_eq!(space_needed(&archive, 100, 4), 500);
        std::fs::write(part(&archive), [0; 12]).unwrap();
        assert_eq!(space_needed(&archive, 100, 4), 488);
        std::fs::write(&archive, [0; 100]).unwrap();
        assert_eq!(space_needed(&archive, 100, 4), 400);
    }

    #[test]
    fn leftovers_make_room_before_the_space_is_checked() {
        let (tmp, host) = host();
        let folder = proton::own_folder(&host);
        let left = folder.join("GE-Proton1-1.new");
        make(&left.join("GE-Proton1-1"));
        make(&folder.join("GE-Proton1-0"));
        let release = Release {
            name: "GE-Proton1-1".into(),
            // Never fits, so this doesn't go online.
            size: u64::MAX,
            url: String::new(),
            sha256: String::new(),
        };
        let install = || {
            let (transfer, installing) = (Transfer::default(), AtomicBool::new(false));
            let error = install(&host, &release, &transfer, &installing).unwrap_err();
            assert!(error.to_string().contains("not enough space"), "{error:#}");
        };
        install();
        assert!(!left.exists());
        assert!(folder.join("GE-Proton1-0/proton").exists());
        // Only the link goes, not what it leads to.
        make(&tmp.path().join("other"));
        std::os::unix::fs::symlink(tmp.path().join("other"), &left).unwrap();
        install();
        assert!(!left.is_symlink() && tmp.path().join("other/proton").exists());
    }

    #[test]
    fn reads_releases() {
        let start = files(Family::Ge);
        let release = |name: &str, digest: &str, url: &str| {
            format!(
                r#"{{ "tag_name": "{name}", "prerelease": false, "assets": [
                {{ "name": "{name}-aarch64.tar.gz", "size": 1, "digest": "sha256:aa",
                   "browser_download_url": "{start}a" }},
                {{ "name": "{name}-x86_64.tar.gz", "size": 2, "digest": {digest},
                   "browser_download_url": "{url}" }}] }}"#
            )
        };
        let good = format!("{start}b");
        let text = [
            release("GE-Proton11-20", "\"sha256:BB\"", &good),
            release("GE-Proton11-19", "null", &good),
            release("GE-Proton11-18", "\"sha256:bb\"", "https://example.com/b"),
            release("GE-Proton/../x", "\"sha256:bb\"", &good),
        ];
        let found = read(Family::Ge, &format!("[{}]", text.join(","))).unwrap();
        let expected = Release {
            name: "GE-Proton11-20".into(),
            size: 2,
            url: good,
            sha256: "bb".into(),
        };
        assert_eq!(found, [expected]);
    }

    #[test]
    fn reads_releases_of_the_others() {
        let text = |family, tag: &str, names: &[&str]| {
            let start = files(family);
            let asset = |name: &&str| {
                format!(
                    r#"{{ "name": "{name}", "size": 5, "digest": "sha256:AA",
                       "browser_download_url": "{start}{name}" }}"#
                )
            };
            let assets: Vec<String> = names.iter().map(asset).collect();
            format!(
                r#"[{{ "tag_name": "{tag}", "prerelease": true, "assets": [] }},
                {{ "tag_name": "{tag}", "prerelease": false, "assets": [{}] }}]"#,
                assets.join(",")
            )
        };
        let cachy = [
            "proton-cachyos-11.0-1-slr-arm64.tar.xz",
            "proton-cachyos-11.0-1-slr-x86_64-llvm.tar.xz",
            "proton-cachyos-11.0-1-slr-x86_64.sha512sum",
            "proton-cachyos-11.0-1-slr-x86_64.tar.xz",
            "proton-cachyos-11.0-1-slr-x86_64_v3.tar.xz",
        ];
        let cachy = text(Family::CachyOs, "cachyos-11.0-1-slr", &cachy);
        let dw = [
            "dwproton-11.0-20-x86_64.tar.xz.torrent",
            "dwproton-11.0-20-x86_64.tar.xz",
        ];
        let dw = text(Family::Dw, "dwproton-11.0-20", &dw);
        for (family, text, name) in [
            (Family::CachyOs, &cachy, "proton-cachyos-11.0-1-slr-x86_64"),
            (
                Family::CachyOsV3,
                &cachy,
                "proton-cachyos-11.0-1-slr-x86_64_v3",
            ),
            (Family::Dw, &dw, "dwproton-11.0-20-x86_64"),
        ] {
            let expected = Release {
                name: name.into(),
                size: 5,
                url: format!("{}{name}.tar.xz", files(family)),
                sha256: "aa".into(),
            };
            assert_eq!(read(family, text).unwrap(), [expected]);
        }
        // Not from somewhere else.
        assert_eq!(read(Family::Dw, &cachy).unwrap(), []);
        assert_eq!(read(Family::Ge, &dw).unwrap(), []);
    }

    #[test]
    fn unpacks_only_a_proton() {
        let (tmp, host) = host();
        let pack = |folder: &str, end: &str| {
            let archive = tmp.path().join(format!("a.tar.{end}"));
            let mut tar = Command::new("tar");
            tar.arg("--auto-compress")
                .arg("-cf")
                .arg(&archive)
                .arg("-C")
                .arg(tmp.path());
            assert!(tar.arg(folder).status().unwrap().success());
            archive
        };
        make(&tmp.path().join("inside"));
        let target = proton::own_folder(&host).join("GE-Proton1-1");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let stop = AtomicBool::new(false);
        for end in ["xz", "gz"] {
            let _ = std::fs::remove_dir_all(&target);
            unpack(&pack("inside", end), &target, &stop).unwrap();
            assert!(proton::is_build(&target));
        }
        std::fs::create_dir(tmp.path().join("other")).unwrap();
        let other = target.with_file_name("GE-Proton1-2");
        assert!(unpack(&pack("other", "xz"), &other, &stop).is_err());
        assert!(!other.exists());
        let left = std::fs::read_dir(target.parent().unwrap()).unwrap();
        assert_eq!(left.count(), 1);
    }

    #[test]
    fn a_new_build_changes_nothing_by_itself() {
        let (_tmp, host) = host();
        let library = Library::new(&host);
        let own = proton::own_folder(&host);
        let chosen = || {
            let settings = library.scoped(&Scope::Runner(Runner::Proton)).unwrap();
            settings.effective.proton
        };
        // Without those that are installed on this computer.
        let (old, new) = (own.join("GE-Proton1-1"), own.join("GE-Proton1-2"));
        make(&old);
        make(&new);
        let scope = Scope::Runner(Runner::Proton);
        let default_mark = |host: &Host, build: &Path| {
            let builds = marked(host).into_iter();
            builds
                .filter(|(b, _)| b == build)
                .find_map(|(_, mark)| mark)
        };
        // What would be used is not a default before it is saved.
        assert_eq!(default_mark(&host, &new), None);
        assert_eq!(default_problem(&host), None);
        library.set_proton(&scope, Some("GE-Proton1-2")).unwrap();
        assert_eq!(default_mark(&host, &new), Some("Default"));
        assert_eq!(default_mark(&host, &old), None);
        library.set_proton(&scope, Some("GE-Proton1-3")).unwrap();
        assert_eq!(default_mark(&host, &new), None);
        assert!(default_problem(&host).unwrap().contains("GE-Proton1-3"));
        library.set_proton(&scope, None).unwrap();
        // If one was there before, the new one is not the default.
        keep_default_after(&host, vec![new.clone(), old.clone()], &new).unwrap();
        assert_eq!(chosen().as_deref(), Some("GE-Proton1-1"));
        library.set_proton(&scope, None).unwrap();
        // The first one is.
        keep_default_after(&host, vec![old.clone()], &old).unwrap();
        assert_eq!(chosen().as_deref(), Some("GE-Proton1-1"));
        // A choice is never replaced.
        keep_default(&host, std::slice::from_ref(&new)).unwrap();
        assert_eq!(chosen().as_deref(), Some("GE-Proton1-1"));

        let games = host.config_dir.join("games");
        std::fs::create_dir_all(&games).unwrap();
        std::fs::write(games.join("g.toml"), "name='G'\nrunner='proton'\nexe='/g'").unwrap();
        assert_eq!(users(&host, &old).unwrap(), ["G"]);
        assert!(delete(&host, &old).is_err());
        let scope = Scope::Game("g".into());
        library.set_proton(&scope, Some("GE-Proton1-2")).unwrap();
        delete(&host, &old).unwrap();
        assert!(!old.exists() && new.exists());
        // Another one that is installed, which can be one of this computer.
        assert!(chosen().is_some_and(|name| name != "GE-Proton1-1"));
        assert!(delete(&host, Path::new("/usr")).is_err());
    }

    #[test]
    fn the_first_download_that_works_is_the_default() {
        let (_tmp, host) = host();
        let own = proton::own_folder(&host);
        let v3 = own.join("proton-cachyos-11.0-2-slr-x86_64_v3");
        let new = own.join("GE-Proton10-1");
        let builds = vec![v3.clone(), new.clone()];
        proton::on_old_processor(|| keep_default_after(&host, builds, &new).unwrap());
        assert_eq!(saved_default(&host).as_deref(), Some("GE-Proton10-1"));
    }

    #[test]
    fn deleting_a_build_only_replaces_a_default_that_is_gone() {
        let scope = Scope::Runner(Runner::Proton);
        let after = |wanted: &str, elsewhere: bool| {
            let (_tmp, host) = host();
            let steam = host.xdg_data.join("Steam/compatibilitytools.d");
            // Comes first, so what is installed on this computer doesn't matter.
            make(&steam.join("GE-Proton900-2"));
            if elsewhere {
                make(&steam.join("GE-Proton10-1"));
            }
            let own = proton::own_folder(&host).join("GE-Proton10-1");
            make(&own);
            let library = Library::new(&host);
            library.set_proton(&scope, Some(wanted)).unwrap();
            delete(&host, &own).unwrap();
            assert!(!own.exists());
            library.scoped(&scope).unwrap().own.proton.unwrap()
        };
        let (old, new) = ("GE-Proton10-1", "GE-Proton900-2");
        assert_eq!(after(old, false), new);
        // The same one is still in Steam's folder.
        assert_eq!(after(old, true), old);
        let path = "~/.local/share/asterism/proton/GE-Proton10-1";
        assert_eq!(after(path, false), new);
        assert_eq!(after(&format!("{path}/"), true), new);
        // Not about this build.
        for other in ["latest-ge", "latest-dw", "GE-Proton1-1", "~/gone"] {
            assert_eq!(after(other, false), other);
        }
    }

    #[test]
    fn deletes_nothing_outside_of_its_folder() {
        let (_tmp, host) = host();
        let own = proton::own_folder(&host);
        make(&own.join("GE-Proton1-1"));
        let save = host.data_dir.join("games/g/home/save");
        std::fs::create_dir_all(&save).unwrap();
        for name in ["", ".", "..", "../games", "GE-Proton1-1/.."] {
            assert!(!is_own(&host, &own.join(name)), "{name}");
        }
        assert!(delete(&host, &own.join("..")).is_err());
        assert!(save.exists() && own.join("GE-Proton1-1/proton").exists());
    }

    #[test]
    fn a_stopped_download_leaves_nothing() {
        let (_tmp, host) = host();
        let folder = proton::own_folder(&host);
        std::fs::create_dir_all(&folder).unwrap();
        let release = Release {
            name: "dwproton-1.0-1-x86_64".into(),
            size: 1,
            url: "https://example.com/dwproton-1.0-1-x86_64.tar.xz".into(),
            sha256: String::new(),
        };
        for end in ["", ".part"] {
            let file = format!(".dwproton-1.0-1-x86_64.tar.xz{end}");
            std::fs::write(folder.join(file), "").unwrap();
        }
        forget(&host, &release);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    /// Needs internet: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn github_answers() {
        for family in Family::ALL {
            println!("{:?}", releases(family).unwrap());
        }
    }
}
