//! Installing Windows components such as fonts and runtimes into a game's
//! prefix, with winetricks, or with protontricks for Steam games. Both take
//! the same verbs, as they call their components.

use crate::config::{Game, Global, Runner, resolve};
use crate::host::Host;
use crate::launch::{self, Plan, Unchosen};
use crate::sandbox::{self, Mode, Mounts, Permission, Policy, SandboxLayer};
use crate::{gather, prefix, proton, steam, variables};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The tool for a game's prefix; also the name of its package.
pub fn tool(runner: Runner) -> Option<&'static str> {
    match runner {
        Runner::Native => None,
        Runner::Wine | Runner::Proton => Some("winetricks"),
        Runner::Steam => Some("protontricks"),
    }
}

/// Whether a game can have Windows components at all. Only Steam knows which of
/// its games use Proton, but those have a prefix after their first start.
pub fn applies(host: &Host, game: &Game) -> bool {
    match game.runner {
        Runner::Native => false,
        Runner::Wine | Runner::Proton => true,
        Runner::Steam => steam_prefix(host, game).is_some(),
    }
}

/// Why the tool can't be used for a game right now, if so.
pub fn problem(host: &Host, game: &Game) -> Option<String> {
    // protontricks runs winetricks, which also provides the list.
    for tool in [tool(game.runner)?, "winetricks"] {
        if host.find_program(tool).is_none() {
            return Some(format!("Not installed. Install “{tool}” to use this"));
        }
    }
    // Would delete most of the prefix, which the user has to allow first.
    if let Ok(Some(_)) = prefix::rebuild(host, game) {
        return Some("Start the game once first, because it uses an older Proton now".into());
    }
    let ready = match game.runner {
        Runner::Steam => steam_prefix(host, game).is_some(),
        // Proton sets up its prefix in its own way, and Wine asks questions
        // in windows of its own. Both belong to the first start of the game.
        _ => launch::prefix_dir(host, game).join("system.reg").is_file(),
    };
    (!ready).then(|| match game.runner {
        Runner::Steam => {
            "Only for games that Steam runs with Proton, after their first start".into()
        }
        _ => "Start the game once first, so that its prefix is set up".into(),
    })
}

/// Steam also creates this folder for native games, but without a registry.
fn steam_prefix(host: &Host, game: &Game) -> Option<PathBuf> {
    let appid = game.appid?;
    let prefix = format!("steamapps/compatdata/{appid}/pfx");
    steam::libraries(host)
        .iter()
        .map(|library| library.join(&prefix))
        .find(|prefix| prefix.join("system.reg").is_file())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Library,
    Font,
    Setting,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    pub verb: String,
    pub title: String,
    /// Who made it and when, if known.
    pub origin: Option<String>,
    pub kind: Kind,
}

impl Component {
    /// Whether games often need it.
    pub fn is_common(&self) -> bool {
        COMMON.contains(&self.verb.as_str())
    }

    /// `line` is like `andale   MS Andale Mono font (Microsoft, 2008) [downloadable]`.
    fn parse(line: &str, kind: Kind) -> Option<Self> {
        let (verb, rest) = line.trim().split_once(char::is_whitespace)?;
        // Those without this would ask for files that one has to find first.
        if kind != Kind::Setting && !rest.contains("[downloadable") {
            return None;
        }
        let useless = verb.ends_with('=') || verb.ends_with("=mac") || SKIP.contains(&verb);
        if useless || verb.starts_with("mackeyremap") {
            return None;
        }
        let mut title = rest.split(" [").next()?.trim();
        let mut origin = None;
        if kind != Kind::Setting
            && let Some((before, last)) = title.rsplit_once(" (")
        {
            title = before;
            // Some have no year, or a placeholder.
            let last = last.trim_end_matches(')').replace(", FIXME", "");
            origin = Some(last.trim_end_matches([',', ' ']).to_string());
        }
        // Some titles go on with every file they contain.
        if let Some((before, files)) = title.split_once(" (")
            && files.contains(".dll,")
        {
            title = before;
        }
        Some(Self {
            verb: verb.into(),
            title: title.into(),
            origin,
            kind,
        })
    }
}

const COMMON: &[&str] = &[
    "corefonts",
    "cjkfonts",
    "d3dcompiler_43",
    "d3dcompiler_47",
    "d3dx9",
    "d3dx10",
    "d3dx11_43",
    "directplay",
    "dotnet40",
    "dotnet48",
    "dotnetdesktop6",
    "dotnetdesktop8",
    "lavfilters",
    "openal",
    "physx",
    "quartz",
    "vcrun2005",
    "vcrun2008",
    "vcrun2010",
    "vcrun2012",
    "vcrun2013",
    "vcrun2022",
    "vcrun6",
    "win10",
    "win11",
    "win7",
    "xact",
    "xact_x64",
    "xna40",
];

/// For testing winetricks, or in need of variables set by hand.
const SKIP: &[&str] = &["bad", "good", "set_mididevice", "set_userpath"];

/// Everything that can be installed. Takes a second or two.
pub fn components(host: &Host) -> Result<Vec<Component>> {
    let kinds = [
        ("dlls", Kind::Library),
        ("fonts", Kind::Font),
        ("settings", Kind::Setting),
    ];
    let mut lists = Vec::new();
    // Start all three before waiting for the first.
    for (name, kind) in kinds {
        let child = Command::new(launch::program(host, "winetricks")?)
            .args([name, "list"])
            .env("WINETRICKS_LATEST_VERSION_CHECK", "disabled")
            // It tidies up in the prefix afterwards; keep it out of ~/.wine.
            .env("WINEPREFIX", host.data_dir.join("no-prefix"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        lists.push((child, kind));
    }
    let mut out = Vec::new();
    for (child, kind) in lists {
        let output = child.wait_with_output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        out.extend(text.lines().filter_map(|line| Component::parse(line, kind)));
    }
    if out.is_empty() {
        bail!("winetricks listed nothing to install");
    }
    Ok(out)
}

/// The verbs that were run in a game's prefix.
pub fn installed(host: &Host, game: &Game) -> BTreeSet<String> {
    let prefix = match game.runner {
        Runner::Steam => steam_prefix(host, game),
        _ => Some(launch::prefix_dir(host, game)),
    };
    let log = prefix.map(|p| read_verbs(&p.join("winetricks.log")));
    log.unwrap_or_default()
}

/// The game can change this list. A link could lead to a file that the game may
/// not read, and what is in the list gets written into the next prefix.
fn read_verbs(path: &Path) -> BTreeSet<String> {
    const MOST: u64 = 100_000;
    let is_list = |m: std::fs::Metadata| m.is_file() && m.len() <= MOST;
    if !path.symlink_metadata().is_ok_and(is_list) {
        return BTreeSet::new();
    }
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let verbs = text.lines().map(|line| line.trim().to_string());
    verbs.filter(|verb| !verb.is_empty()).collect()
}

/// In a prefix: the verbs that were run in the one before it.
const DELETED: &str = "asterism-components.txt";

/// What was deleted along with the old prefix, and is still missing. Games can
/// change this list, so only use verbs that `components` has, too.
pub fn deleted(host: &Host, game: &Game) -> BTreeSet<String> {
    if !matches!(game.runner, Runner::Wine | Runner::Proton) {
        return BTreeSet::new();
    }
    let list = read_verbs(&launch::prefix_dir(host, game).join(DELETED));
    &list - &installed(host, game)
}

/// Proton is about to delete the registry, so everything has to be installed again.
pub(crate) fn mark_deleted(host: &Host, game: &Game) -> Result<()> {
    let mut verbs = installed(host, game);
    verbs.extend(deleted(host, game));
    let prefix = launch::prefix_dir(host, game);
    remember(&prefix, &verbs)?;
    let log = prefix.join("winetricks.log");
    if log.exists() {
        std::fs::remove_file(log)?;
    }
    Ok(())
}

/// Write the list for `deleted` into a new prefix.
pub(crate) fn remember(prefix: &Path, verbs: &BTreeSet<String>) -> Result<()> {
    if verbs.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(prefix)?;
    let lines: Vec<&str> = verbs.iter().map(String::as_str).collect();
    // Neither of these follows a link that the game may have put there.
    let new = prefix.join(format!("{DELETED}.new"));
    if new.symlink_metadata().is_ok() {
        std::fs::remove_file(&new)?;
    }
    std::fs::File::create_new(&new)?.write_all(lines.join("\n").as_bytes())?;
    std::fs::rename(&new, prefix.join(DELETED))?;
    Ok(())
}

/// Where the output goes, for `Plan::log`.
pub fn log_path(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("logs").join(format!("{id}-tricks.log"))
}

/// How many of these verbs have been started, according to the output so far.
pub fn started(log: &str, verbs: &[String]) -> usize {
    // winetricks says "Executing w_do_call csmt=on" before each one. Verbs may
    // use others that weren't asked for, so look for the last one that was.
    let mut started = 0;
    for line in log.lines() {
        if let Some(verb) = line.trim().strip_prefix("Executing w_do_call ")
            && let Some(i) = verbs.iter().position(|v| v == verb.trim())
        {
            started = started.max(i + 1);
        }
    }
    started
}

/// The reason why it failed, if winetricks gave one.
pub fn failure(log: &str) -> Option<String> {
    let reason = log
        .lines()
        .rev()
        .filter_map(|line| line.trim().strip_prefix("warning: "))
        // It "warns" that it waits for Wine to end, which says nothing.
        .find(|warning| !warning.contains("wineserver -w"))?;
    let reason = reason.trim_start_matches("error: ");
    // Followed by a command that would not reach the game's prefix.
    let reason = reason.split(" You can run `").next()?;
    Some(reason.trim().to_string())
}

/// Install these verbs without asking anything.
///
/// winetricks gets the game's own sandbox. It has to download what it
/// installs, so it may use the network even if the game may not.
pub fn plan(host: &Host, global: &Global, game: &Game, verbs: &[String]) -> Result<Plan> {
    let Some(tool) = tool(game.runner) else {
        bail!("only Windows games have components to install");
    };
    if let Some(problem) = problem(host, game) {
        bail!("{problem}");
    }
    if verbs.is_empty() {
        bail!("nothing to install");
    }
    gather::check_finished(host, &game.id)?;
    // Unattended, and therefore without windows of its own.
    let mut args: Vec<OsString> = vec!["-q".into()];
    args.extend(verbs.iter().map(OsString::from));
    if game.runner == Runner::Steam {
        let appid = game.appid.context("game has no `appid`")?;
        let mut argv = vec![launch::program(host, tool)?, appid.to_string().into()];
        argv.append(&mut args);
        // Like Steam's games themselves, this isn't sandboxed.
        let policy = Policy {
            mode: Mode::Off,
            ..Default::default()
        };
        let home = host.home.clone();
        return Ok(Plan::helper(
            host,
            game,
            policy,
            home,
            argv,
            BTreeMap::new(),
        ));
    }

    let network = SandboxLayer {
        allow: vec![Permission::Network],
        ..Default::default()
    };
    let settings = resolve(global, game, &network);
    let policy = Policy::resolve(&settings.sandbox)?;
    let prefix = launch::prefix_dir(host, game);
    if !prefix.is_absolute() {
        bail!("`prefix` must be an absolute path");
    }
    std::fs::create_dir_all(&prefix)?;
    let mut mounts = Mounts {
        private_home: launch::data_dir(host, game).join("home"),
        write: vec![prefix.clone()],
        ..Default::default()
    };
    let unchosen = match game.runner {
        Runner::Proton => Unchosen::new(host, &settings),
        _ => None,
    };
    // Without the DLL overrides: they are meant for the game, and could keep
    // a component's setup program from working.
    launch::check_region(host, &settings)?;
    let region = variables::region(&settings).into_iter();
    let mut env: BTreeMap<_, _> = region.map(|v| (v.name.into(), v.value)).collect();
    launch::add_by_hand(&mut env, settings.env);
    let real = prefix.canonicalize()?;
    env.insert("WINEPREFIX".into(), launch::utf8(&real)?);
    if game.runner == Runner::Proton {
        let build = proton::select(host, settings.proton.as_deref())?;
        let bin = ["files/bin", "dist/bin"]
            .map(|dir| build.join(dir))
            .into_iter()
            .find(|dir| dir.join("wine").is_file())
            .with_context(|| format!("found no Wine in {}", build.display()))?;
        env.insert("WINE".into(), launch::utf8(&bin.join("wine"))?);
        env.insert("WINESERVER".into(), launch::utf8(&bin.join("wineserver"))?);
        if !build.starts_with("/usr") {
            mounts.read.push(build);
        }
    }
    let mut argv = vec![launch::helper(host, tool, &policy)?];
    argv.append(&mut args);
    if policy.mode != Mode::Off {
        argv.splice(0..0, sandbox::wait_args());
        (argv, env) = launch::sandboxed(host, &policy, &mounts, &real, argv, env)?;
    }
    let mut plan = Plan::helper(host, game, policy, real, argv, env);
    plan.unchosen = unchosen;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(home: &std::path::Path) -> Host {
        for tool in ["winetricks", "protontricks", "steam"] {
            use std::os::unix::fs::PermissionsExt;
            let path = home.join(tool);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        }
        let env = [("HOME", home), ("PATH", home), ("XDG_RUNTIME_DIR", home)];
        let env = env.map(|(k, v)| (k.to_string(), v.display().to_string()));
        Host::from_env(env.into()).unwrap()
    }

    fn game(text: &str) -> Game {
        Game::parse("g", &format!("name='G'\n{text}")).unwrap()
    }

    #[test]
    fn lists_are_tidied_up() {
        let parse = |line, kind| Component::parse(line, kind);
        let files =
            "vcrun2022   Visual C++ libraries (a.dll,b.dll) (Microsoft, 2022) [downloadable]";
        let c = parse(files, Kind::Library).unwrap();
        assert_eq!((&*c.verb, &*c.title), ("vcrun2022", "Visual C++ libraries"));
        assert_eq!(c.origin.as_deref(), Some("Microsoft, 2022"));
        assert!(c.is_common());
        let c = parse(
            "x  X (32-bit) (Me, FIXME) [downloadable,cached]",
            Kind::Font,
        )
        .unwrap();
        assert_eq!((&*c.title, c.origin.as_deref()), ("X (32-bit)", Some("Me")));
        let c = parse("csmt=on   Enable it (default) ", Kind::Setting).unwrap();
        assert_eq!((&*c.title, c.origin), ("Enable it (default)", None));
        assert!(parse("y  Y (Me, 2001)", Kind::Library).is_none());
        assert!(parse("graphics=mac  For macOS", Kind::Setting).is_none());
    }

    #[test]
    fn output_tells_progress_and_reason() {
        let verbs = ["andale", "csmt=on", "win7"].map(String::from);
        assert_eq!(started("", &verbs), 0);
        let log = "Executing w_do_call andale\nExecuting w_do_call other\n\
                   Executing w_do_call csmt=on\n----\nwarning: broken\n----\n\
                   warning: Running /usr/bin/wineserver -w. This will hang\n";
        assert_eq!(started(log, &verbs), 2);
        assert_eq!(failure(log).as_deref(), Some("broken"));
        assert_eq!(failure("fine"), None);
        let log = "warning: error: a conflicts with b. You can run `x --force a` to try.";
        assert_eq!(failure(log).as_deref(), Some("a conflicts with b."));
    }

    #[test]
    fn steam_games_need_a_proton_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(tmp.path());
        let game = game("runner='steam'\nappid=42\n[sandbox]\nmode='off'");
        assert!(problem(&host, &game).unwrap().contains("Proton"));
        let library = host.home.join(".local/share/Steam/steamapps");
        let prefix = library.join("compatdata/42/pfx");
        std::fs::create_dir_all(prefix.join("drive_c")).unwrap();
        assert!(problem(&host, &game).unwrap().contains("Proton"));
        assert!(!applies(&host, &game));
        std::fs::write(prefix.join("system.reg"), "").unwrap();
        assert!(applies(&host, &game));
        let verbs = ["andale".to_string()];
        let plan = plan(&host, &Global::default(), &game, &verbs).unwrap();
        let args: Vec<_> = plan.argv[1..].iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args, ["42", "-q", "andale"]);
    }

    #[test]
    fn winetricks_ignores_the_games_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(tmp.path());
        let text = "runner='wine'\nexe='/g.exe'\nenv={A='1'}\ndll_overrides={mscoree=''}\n\
                    [sandbox]\nmode='off'";
        let prefix = launch::prefix_dir(&host, &game(text));
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(prefix.join("system.reg"), "").unwrap();
        let verbs = ["andale".to_string()];
        let plan = plan(&host, &Global::default(), &game(text), &verbs).unwrap();
        assert_eq!(plan.argv.last().unwrap(), "andale");
        assert!(plan.env.contains_key("WINEPREFIX") && plan.env["A"] == "1");
        assert!(!plan.env.contains_key("WINEDLLOVERRIDES"));
    }

    #[test]
    fn links_in_a_prefix_lead_nowhere() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let host = host(tmp.path());
        let game = game("runner='wine'\nexe='/g.exe'");
        let prefix = launch::prefix_dir(&host, &game);
        std::fs::create_dir_all(&prefix).unwrap();
        let (secret, script) = (tmp.path().join("secret"), tmp.path().join(".bashrc"));
        std::fs::write(&secret, "hunter2").unwrap();
        std::fs::write(&script, "mine").unwrap();

        // The game must not get to read a file through the list.
        symlink(&secret, prefix.join("winetricks.log")).unwrap();
        assert_eq!(installed(&host, &game), BTreeSet::new());
        std::fs::remove_file(prefix.join("winetricks.log")).unwrap();

        // Nor to write one.
        std::fs::write(prefix.join("winetricks.log"), "evil").unwrap();
        symlink(&script, prefix.join(DELETED)).unwrap();
        assert_eq!(deleted(&host, &game), BTreeSet::new());
        mark_deleted(&host, &game).unwrap();
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "mine");
        assert_eq!(deleted(&host, &game), BTreeSet::from(["evil".into()]));
    }

    #[test]
    fn unusable_without_the_tool_or_a_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(tmp.path());
        let native = game("runner='native'\nexe='/g'");
        assert!(plan(&host, &Global::default(), &native, &[]).is_err());
        let proton = game("runner='proton'\nexe='/g.exe'");
        assert!(problem(&host, &proton).unwrap().contains("once first"));
        // The other tool doesn't help, and Steam games need both.
        let steam = game("runner='steam'\nappid=42\n[sandbox]\nmode='off'");
        std::fs::remove_file(tmp.path().join("winetricks")).unwrap();
        assert!(problem(&host, &proton).unwrap().contains("“winetricks”"));
        assert!(problem(&host, &steam).unwrap().contains("“winetricks”"));
        std::fs::remove_file(tmp.path().join("protontricks")).unwrap();
        assert!(problem(&host, &steam).unwrap().contains("“protontricks”"));
        assert_eq!(problem(&host, &native), None);
    }
}
