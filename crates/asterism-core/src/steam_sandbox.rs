//! The sandbox for games that Steam starts itself, with Proton.
//!
//! Steam runs `reaper SteamLaunch AppId=1 -- container -- proton -- game.exe`,
//! and follows the game through its reaper. So the reaper stays outside, and
//! everything behind it goes into the sandbox.

use crate::host::Host;
use crate::sandbox::Mounts;
use crate::steam;
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Parts of the Steam client that games and Proton load. Its settings and the
/// data of its accounts are next to them, and stay hidden.
const CLIENT: &[&str] = &["legacycompat", "linux32", "linux64"];

/// Variables with these beginnings are passed on: what Steam says about the
/// game, and options that are commonly set in the launch options.
const ENV: &[&str] = &[
    "DXVK_",
    "MANGOHUD",
    "MESA_",
    "PRESSURE_VESSEL_",
    "PROTON_",
    "RADV_",
    "SDL_",
    "STEAM_COMPAT_",
    "STEAM_LINUX_RUNTIME",
    "Steam",
    "VKD3D_",
    "WINE",
    "__GL",
    "__NV",
];

/// Inside the sandbox, for games without network; see `steam_relay`.
const RELAY_PROGRAM: &str = "/run/asterism/asterism";
const RELAY_SOCKET: &str = "/run/asterism/steam";

/// What to put in front of the game so that it can reach Steam without network.
pub fn relay_command() -> [OsString; 4] {
    [RELAY_PROGRAM, "steam-connect", RELAY_SOCKET, "--"].map(OsString::from)
}

/// Arguments for `bwrap` that make `relay_command` work. `asterism` is the
/// program itself, which may be somewhere that the sandbox hides.
pub fn relay_args(asterism: &Path, socket: &Path) -> [OsString; 6] {
    [
        "--ro-bind".into(),
        asterism.into(),
        RELAY_PROGRAM.into(),
        "--ro-bind".into(),
        socket.into(),
        RELAY_SOCKET.into(),
    ]
}

/// Separate what Steam starts around the game from what belongs inside.
pub fn split(mut command: Vec<OsString>) -> Result<(Vec<OsString>, Vec<OsString>)> {
    let reaper = command.iter().position(|a| a == "SteamLaunch");
    let end = reaper.and_then(|start| {
        let end = command[start..].iter().position(|a| a == "--")?;
        Some(start + end + 1)
    });
    let inside = command.split_off(end.context(
        "Steam started this game in a way that Asterism doesn't know, so it can't be sandboxed",
    )?);
    let is_proton = |a: &OsString| Path::new(a).file_name().is_some_and(|n| n == "proton");
    if !inside.iter().any(is_proton) {
        bail!(
            "Asterism can only sandbox Steam games that run with Proton so far. Turn off the \
             sandbox for this game, or choose a Proton build for it in Steam"
        );
    }
    Ok((command, inside))
}

/// The variables of Steam's that the game gets. This leaves out its overlay,
/// which can't find the game from outside of the sandbox.
pub fn environment(host: &Host) -> impl Iterator<Item = (String, String)> {
    let known = |name: &str| ENV.iter().any(|start| name.starts_with(start));
    let vars = host.env.iter().filter(move |(name, _)| known(name));
    vars.map(|(name, value)| (name.clone(), value.clone()))
}

/// The files that the game needs, as Steam names them in its environment.
pub fn mounts(host: &Host, appid: u32, private_home: PathBuf) -> Result<Mounts> {
    let list = |name: &str| -> Vec<PathBuf> {
        let paths = std::env::split_paths(host.var(name).unwrap_or_default());
        paths.filter(|p| p.is_absolute()).collect()
    };
    let one = |name: &str| list(name).into_iter().next();
    let needed = |name: &str| one(name).with_context(|| format!("Steam didn't set {name}"));

    let game = match one("STEAM_COMPAT_INSTALL_PATH") {
        Some(folder) => folder,
        None => steam::game_folder(host, appid)?,
    };
    let prefix = needed("STEAM_COMPAT_DATA_PATH")?;
    let client = needed("STEAM_COMPAT_CLIENT_INSTALL_PATH")?;
    let tools = list("STEAM_COMPAT_TOOL_PATHS");
    if tools.is_empty() {
        bail!("Steam didn't set STEAM_COMPAT_TOOL_PATHS");
    }
    let mut mounts = Mounts {
        private_home,
        // Steam follows the process IDs that the game reports. Those of a
        // sandbox belong to something else outside, which may never end, and
        // then the game would seem to run forever.
        host_processes: true,
        ..Default::default()
    };
    mounts.write.extend([game, prefix]);
    let shaders = one("STEAM_COMPAT_SHADER_PATH").filter(|p| p.is_dir());
    mounts.write.extend(shaders);
    let client = CLIENT.iter().map(|name| client.join(name));
    mounts.read.extend(client.filter(|p| p.exists()));
    // Such as the installers of Windows components. Only what Steam installed:
    // the variable can also be set by hand.
    let libraries = steam::libraries(host);
    let shared = list("STEAM_COMPAT_MOUNTS").into_iter().filter(|path| {
        let real = path.canonicalize().ok();
        let mut common = libraries.iter().map(|l| l.join("steamapps/common"));
        !tools.contains(path) && real.is_some_and(|r| common.any(|c| r.starts_with(&c) && r != c))
    });
    mounts.read.extend(shared);

    // The paths in Steam's command may lead through links.
    let given = mounts.read.iter().chain(&mounts.write).chain(&tools);
    let mut links: Vec<(PathBuf, PathBuf)> = given.flat_map(|p| links_on(p)).collect();
    // Games find the client's libraries through these. The folder also has the
    // pipe that takes commands for Steam, so it isn't shared as a whole.
    let dot_steam = host.home.join(".steam");
    for entry in std::fs::read_dir(&dot_steam)
        .into_iter()
        .flatten()
        .flatten()
    {
        if let Ok(target) = entry.path().read_link() {
            links.push((target, entry.path()));
        }
    }
    links.sort_by(|a, b| a.1.cmp(&b.1));
    links.dedup();
    mounts.links = links;
    mounts.empty.push(dot_steam);

    // Proton and its container write into their own folders, but a game must
    // not change what others run.
    for tool in tools {
        let real = tool
            .canonicalize()
            .with_context(|| format!("cannot find {}", tool.display()))?;
        if !real.starts_with("/usr") {
            mounts.overlay.push((real.clone(), real));
        }
    }
    Ok(mounts)
}

/// The links that a path leads through, as (target, link).
fn links_on(path: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut found = Vec::new();
    let mut path = path.to_path_buf();
    // As many as Linux follows.
    for _ in 0..40 {
        let mut steps: Vec<&Path> = path.ancestors().collect();
        steps.reverse();
        let link = steps
            .into_iter()
            .find_map(|step| Some((step.read_link().ok()?, step.to_path_buf())));
        let Some((target, link)) = link else { break };
        let rest = path.strip_prefix(&link).unwrap_or(Path::new(""));
        let parent = link.parent().unwrap_or(Path::new("/"));
        let next = parent.join(&target).join(rest);
        // The sandbox has its own links for the system's folders.
        if !link.starts_with("/usr") {
            found.push((target, link));
        }
        path = next;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn words(text: &str) -> Vec<OsString> {
        text.split(' ').map(OsString::from).collect()
    }

    #[test]
    fn steams_reaper_stays_outside() {
        let steam = "/s/wrapper -- /s/reaper SteamLaunch AppId=4 --";
        let game = "/rt/_v2-entry-point --verb=run -- /p/proton run /g/a.exe -- -x";
        let (outside, inside) = split(words(&format!("{steam} {game}"))).unwrap();
        assert_eq!((outside, inside), (words(steam), words(game)));
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        let error = |text| split(words(text)).unwrap_err().to_string();
        assert!(error("/p/proton run /g/a.exe").contains("doesn't know"));
        let native = "/s/reaper SteamLaunch AppId=4 -- /rt/_v2-entry-point -- /g/run.sh";
        assert!(error(native).contains("Proton"));
    }

    #[test]
    fn finds_the_links_on_a_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("disk/lib/game")).unwrap();
        symlink("disk", root.join("a")).unwrap();
        symlink(root.join("a/lib"), root.join("b")).unwrap();
        let links = [
            (root.join("a/lib"), root.join("b")),
            (PathBuf::from("disk"), root.join("a")),
        ];
        assert_eq!(links_on(&root.join("b/game")), links);
        assert!(links_on(&root.join("disk/lib/game")).is_empty());
    }
}
