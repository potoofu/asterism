//! Turning a game and its settings into a running process.

use crate::config::{Game, Global, Resolved, Runner, resolve};
use crate::gather;
use crate::history;
use crate::host::Host;
use crate::library::Library;
use crate::locale;
use crate::log;
use crate::paths;
use crate::play::{self, Session};
use crate::proton;
use crate::proton_builds;
use crate::sandbox::{self, Mode, Mounts, Permission, Policy, SandboxLayer};
use crate::steam::{self, LineProgram};
use crate::steam_relay::Relay;
use crate::tools;
use crate::{steam_error, steam_process, steam_sandbox};
use crate::{timezone, umu_database, variables};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A fully decided launch. Building one touches nothing except creating the
/// game's own data directories.
#[derive(Debug)]
pub struct Plan {
    pub argv: Vec<OsString>,
    pub env: BTreeMap<String, String>,
    /// Start from an empty environment instead of inheriting the host's.
    pub clear_env: bool,
    pub cwd: PathBuf,
    pub policy: Policy,
    lock: PathBuf,
    /// Where to count the play time, if it can be measured.
    playtime: Option<PathBuf>,
    /// What to record about this start, if it is one of a game.
    history: Option<history::Start>,
    /// `gamemoded`, if the game is to be registered with it.
    gamemode: Option<OsString>,
    /// Add all output to this file instead of showing it in the terminal.
    pub log: Option<PathBuf>,
    pre: Vec<String>,
    post: Vec<String>,
    /// The socket file for `steam_relay`, if the game needs that.
    relay: Option<PathBuf>,
    /// Nobody has chosen a Proton build, so this one is used.
    pub(crate) unchosen: Option<Unchosen>,
}

/// A build that Asterism has picked itself. See `keep_proton`.
#[derive(Debug)]
pub(crate) struct Unchosen {
    host: Host,
    build: String,
}

impl Unchosen {
    /// `None` if the build in `settings` was chosen.
    pub(crate) fn new(host: &Host, settings: &Resolved) -> Option<Self> {
        if settings.proton.is_some() {
            return None;
        }
        let builds = proton::installed(host);
        // Not of what a link leads to, which can have another name.
        let build = proton::pick(host, &builds).map(|build| proton::name(build))?;
        let host = host.clone();
        Some(Self { host, build })
    }
}

/// Where a game's private home and prefix are, unless configured otherwise.
pub fn data_dir(host: &Host, game: &Game) -> PathBuf {
    match &game.folder {
        Some(f) => host.expand(f),
        None => default_data_dir(host, &game.id),
    }
}

pub fn default_data_dir(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("games").join(id)
}

pub fn prefix_dir(host: &Host, game: &Game) -> PathBuf {
    match &game.prefix {
        Some(p) => host.expand(p),
        None => data_dir(host, game).join("prefix"),
    }
}

/// The real path of a folder of the game. The game can change its prefix and its
/// private home, so a link in there must not lead out, for example to `~/.ssh`.
pub(crate) fn real_folder(host: &Host, game: &Game, folder: &Path) -> Result<PathBuf> {
    let real = real_path(host, game, folder)?;
    real.metadata()
        .with_context(|| format!("cannot find {}", folder.display()))?;
    Ok(real)
}

/// The same for a path that may not exist.
pub(crate) fn real_path(host: &Host, game: &Game, path: &Path) -> Result<PathBuf> {
    let path = host.expand(path);
    if !path.is_absolute() {
        bail!("{} is not an absolute path", path.display());
    }
    // Up to version 0.7.2, Asterism itself left a link on drive C that leads to
    // this folder, which has nothing but the game.
    let common = data_dir(host, game).join("game");
    if common.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        let real = paths::real(&path);
        if real.starts_with(paths::real(&common)) {
            return Ok(real);
        }
    }
    let own = own_folders(host, game).map(|folder| paths::real(&folder));
    sandbox::not_redirected(&path, &own)
}

/// The folders in which a game can change everything, also the folders above
/// its files.
pub(crate) fn own_folders(host: &Host, game: &Game) -> [PathBuf; 2] {
    [prefix_dir(host, game), data_dir(host, game).join("home")]
}

pub fn plan(host: &Host, global: &Global, game: &Game, one_off: &SandboxLayer) -> Result<Plan> {
    build(host, global, game, one_off, false)
}

/// Like `plan`, for a setup program: it can read the folder it is in, but not
/// change it, and nothing meant for games (wrappers, tools and hooks) applies.
pub fn plan_installer(
    host: &Host,
    global: &Global,
    setup: &Game,
    one_off: &SandboxLayer,
) -> Result<Plan> {
    build(host, global, setup, one_off, true)
}

fn build(
    host: &Host,
    global: &Global,
    game: &Game,
    one_off: &SandboxLayer,
    installer: bool,
) -> Result<Plan> {
    // Before this creates any folders.
    gather::check_finished(host, &game.id)?;
    let mut settings = resolve(global, game, one_off);
    if installer {
        settings.wrappers.clear();
        settings.tools = Default::default();
        settings.hooks = Default::default();
    }
    let policy = Policy::resolve(&settings.sandbox)?;
    if game.runner == Runner::Steam {
        // The sandbox is set up later, by what Steam starts, which only knows
        // the saved settings.
        let saved = Policy::resolve(&resolve(global, game, &SandboxLayer::default()).sandbox)?;
        if !policy.is_same(&saved) {
            bail!(
                "Steam starts '{}' itself, so its sandbox can't be different just once. Change \
                 its settings instead",
                game.id
            );
        }
        return steam_plan(host, game, settings, policy);
    }

    let exe = locate(host, game.exe.as_deref().context("game has no `exe`")?)?;
    let exe_dir = exe.parent().context("`exe` has no parent directory")?;
    let dir = match &game.dir {
        Some(d) => host.expand(d),
        None => exe_dir.to_path_buf(),
    };
    if !installer && policy.mode != Mode::Off {
        // `exe_dir` no longer shows whether a link has led there.
        let folder = host.expand(game.exe.as_deref().unwrap_or(&exe));
        real_folder(host, game, folder.parent().unwrap_or(exe_dir))?;
    }
    let data = data_dir(host, game);
    if !data.is_absolute() {
        bail!("`folder` must be an absolute path");
    }
    let tools = &settings.tools;
    check_region(host, &settings)?;
    let variables = variables::all(&settings, game.runner).into_iter();
    let mut env: BTreeMap<_, _> = variables.map(|v| (v.name.into(), v.value)).collect();
    let mut argv: Vec<OsString> = settings.wrappers.iter().map(OsString::from).collect();
    if tools.uses_mangohud() && !tools.uses_gamescope() {
        argv.push(helper(host, "mangohud", &policy)?);
    }
    let mut mounts = Mounts {
        private_home: data.join("home"),
        ..Default::default()
    };
    if installer {
        if host.home.starts_with(dir.canonicalize()?) {
            bail!(
                "the installer could read everything in {}. Move it into a folder of its own",
                dir.display()
            );
        }
        mounts.read.push(dir);
    } else if !dir.starts_with("/usr") {
        mounts.write.push(dir);
    }

    let hud_config = host.home.join(".config/MangoHud");
    if tools.uses_mangohud() && hud_config.is_dir() {
        mounts.read.push(hud_config);
    }

    if matches!(game.runner, Runner::Wine | Runner::Proton) {
        let prefix = prefix_dir(host, game);
        if !prefix.is_absolute() {
            bail!("`prefix` must be an absolute path");
        }
        std::fs::create_dir_all(&prefix)
            .with_context(|| format!("cannot create prefix {}", prefix.display()))?;
        env.insert("WINEPREFIX".into(), utf8(&prefix.canonicalize()?)?);
        mounts.write.push(prefix);
    }
    let unchosen = match game.runner {
        Runner::Proton => Unchosen::new(host, &settings),
        _ => None,
    };

    if let Some(appid) = game.appid {
        // Without it, some games would ask Steam to start them again.
        for name in ["SteamAppId", "SteamGameId"] {
            env.insert(name.into(), appid.to_string());
        }
    }

    match game.runner {
        Runner::Native => {}
        Runner::Wine => argv.push(program(host, "wine")?),
        Runner::Proton => {
            let build = proton::select(host, settings.proton.as_deref())?;
            env.insert("PROTONPATH".into(), utf8(&build)?);
            let fixes = umu_database::fixes(game, &build);
            let id = fixes.id.unwrap_or("umu-default".into());
            env.insert("GAMEID".into(), id);
            if let Some(store) = fixes.store {
                env.insert("STORE".into(), store.into());
            }
            argv.push(program(host, "umu-run")?);
            if policy.mode != Mode::Off {
                if !build.starts_with("/usr") {
                    mounts.read.push(build);
                }
                // umu writes locks and scratch files into its shared runtime.
                // Give it a throwaway view, so a game cannot alter the copy
                // that other games will run.
                let umu = host.xdg_data.join("umu");
                if !has_runtime(&umu) {
                    bail!(
                        "umu's runtime is not installed yet, and a sandboxed game may not \
                         install it. Set it up in the preferences under Proton, or with: asterism \
                         setup-proton"
                    );
                }
                mounts
                    .overlay
                    .push((umu, host.home.join(".local/share/umu")));
                env.insert("UMU_RUNTIME_UPDATE".into(), "0".into());
            }
        }
        Runner::Steam => unreachable!("handled above"),
    }
    if is_msi(&exe) && game.runner != Runner::Native {
        argv.extend(["msiexec".into(), "/i".into()]);
    }
    argv.push(exe.clone().into());
    argv.extend(game.args.iter().map(OsString::from));
    add_by_hand(&mut env, settings.env);
    let proton = match game.runner {
        Runner::Proton => history::Proton::from_env(&env),
        _ => None,
    };
    let history = (!installer).then(|| history::Start::new(host, game, proton, &policy));

    let clear_env = policy.mode != Mode::Off;
    // From the outside in: sandbox, gamescope, waiting for the game, the game.
    // gamescope ends everything once its first program exits, so the waiting
    // has to happen inside of it.
    if clear_env {
        argv.splice(0..0, sandbox::wait_args());
    }
    if tools.uses_gamescope() {
        let mut full = gamescope(host, tools, &policy)?;
        full.append(&mut argv);
        argv = full;
    }
    let gamemode = match tools.uses_gamemode() {
        true => Some(program(host, "gamemoded")?),
        false => None,
    };
    if clear_env {
        (argv, env) = sandboxed(host, &policy, &mounts, exe_dir, argv, env)?;
        check_visible(host, &exe, &mounts, &policy)?;
    }
    Ok(Plan {
        argv,
        env,
        clear_env,
        cwd: exe_dir.to_path_buf(),
        policy,
        lock: lock_path(host, &game.id),
        playtime: (!installer).then(|| play::session(host, &game.id)),
        history,
        gamemode,
        log: None,
        pre: settings.hooks.pre,
        post: settings.hooks.post,
        relay: None,
        unchosen,
    })
}

pub(crate) fn check_region(host: &Host, settings: &Resolved) -> Result<()> {
    if let Some(locale) = &settings.locale {
        locale::check(host, locale)?;
    }
    if let Some(zone) = &settings.timezone {
        timezone::check(zone)?;
    }
    Ok(())
}

/// Variables set by hand win over those from options.
pub(crate) fn add_by_hand(env: &mut BTreeMap<String, String>, by_hand: BTreeMap<String, String>) {
    // Proton only looks at the second one, which nobody would expect.
    if let Some(locale) = by_hand.get("LC_ALL") {
        env.insert("HOST_LC_ALL".into(), locale.clone());
    }
    env.extend(by_hand);
}

/// Put bubblewrap in front of a command, and complete its environment.
pub(crate) fn sandboxed(
    host: &Host,
    policy: &Policy,
    mounts: &Mounts,
    cwd: &Path,
    argv: Vec<OsString>,
    env: BTreeMap<String, String>,
) -> Result<(Vec<OsString>, BTreeMap<String, String>)> {
    let bwrap = host.find_program("bwrap").context(
        "bubblewrap (bwrap) is not installed, so the sandbox cannot be set up. Install \
         it, or launch with sandbox mode \"off\"",
    )?;
    std::fs::create_dir_all(&mounts.private_home)?;
    let mut full = vec![bwrap.into_os_string()];
    full.extend(sandbox::bwrap_args(host, policy, mounts, cwd)?);
    full.extend(argv);
    let mut all: BTreeMap<_, _> = sandbox::environment(host, policy).into_iter().collect();
    all.extend(env);
    Ok((full, all))
}

fn steam_plan(host: &Host, game: &Game, settings: Resolved, policy: Policy) -> Result<Plan> {
    let appid = game.appid.context("game has no `appid`")?;
    let options = steam::launch_options(host, appid);
    if policy.mode != Mode::Off {
        check_steam_line(host, game, options.as_deref())?;
    }
    let mut argv = vec![
        program(host, "steam")?,
        // Without its window, if it has to be opened first. This has to come
        // before the ID: whatever follows that is for the game.
        "-silent".into(),
        "-applaunch".into(),
        appid.to_string().into(),
    ];
    argv.extend(game.args.iter().map(OsString::from));
    // Then `plan_steam_command` runs the hooks, right around the game.
    let mut hooks = settings.hooks;
    if options.is_some_and(|o| steam::uses_asterism(&o)) {
        hooks = Default::default();
    }
    Ok(Plan {
        argv,
        env: settings.env,
        clear_env: false,
        cwd: host.home.clone(),
        policy,
        lock: lock_path(host, &game.id),
        // Steam returns at once and counts by itself.
        playtime: None,
        history: None,
        gamemode: None,
        log: None,
        pre: hooks.pre,
        post: hooks.post,
        relay: None,
        unchosen: None,
    })
}

/// Fail instead of starting a game with less protection than it should have.
/// `options` are its launch options in Steam, if known.
fn check_steam_line(host: &Host, game: &Game, options: Option<&str>) -> Result<()> {
    let options = options.unwrap_or_default();
    let missing = matches!(steam::line_program(host, options), LineProgram::Missing(_));
    if missing || !steam::uses_asterism(options) {
        bail!(
            "Steam would start '{}' without its sandbox, because the line from Asterism isn't in \
             the game's launch options. Copy it from the game's Steam tab. Steam may take until \
             it closes to save it; if it is there already, start the game in Steam",
            game.id
        );
    }
    Ok(())
}

/// For a game that Steam is starting right now, with `command` in `cwd`: add
/// the game's settings to it. Without a sandbox, Steam's environment is kept.
/// `asterism` is the program with the command `steam-connect`.
pub fn plan_steam_command(
    host: &Host,
    global: &Global,
    game: &Game,
    command: Vec<OsString>,
    cwd: PathBuf,
    asterism: &Path,
) -> Result<Plan> {
    let settings = resolve(global, game, &SandboxLayer::default());
    let policy = Policy::resolve(&settings.sandbox)?;
    let sandboxed = policy.mode != Mode::Off;
    // Steam decides which Proton it uses, and runs the script in its folder.
    let mut programs = command.iter().map(Path::new);
    let proton = programs.find(|p| p.is_absolute() && p.ends_with("proton"));
    let build = proton
        .and_then(Path::parent)
        .map(history::Proton::in_folder);
    let history = history::Start::new(host, game, build, &policy);
    let (outside, command) = match sandboxed {
        true => steam_sandbox::split(command)?,
        false => (Vec::new(), command),
    };
    check_region(host, &settings)?;
    let tools = &settings.tools;
    let variables = variables::all(&settings, game.runner).into_iter();
    let mut env: BTreeMap<_, _> = variables.map(|v| (v.name.into(), v.value)).collect();
    add_by_hand(&mut env, settings.env);

    let mut argv: Vec<OsString> = settings.wrappers.iter().map(OsString::from).collect();
    if tools.uses_mangohud() && !tools.uses_gamescope() {
        argv.push(helper(host, "mangohud", &policy)?);
    }
    // Steam's reaper waits for everything that the game started.
    argv.extend(command);
    if tools.uses_gamescope() {
        let mut full = gamescope(host, tools, &policy)?;
        // Steam loads its overlay into everything it starts. It belongs into
        // the game, but can make gamescope itself stutter.
        let by_hand = env.get("LD_PRELOAD").cloned();
        let preload = by_hand.or_else(|| host.var("LD_PRELOAD").map(String::from));
        if let Some(preload) = preload.filter(|_| !sandboxed) {
            full.extend(["env".into(), format!("LD_PRELOAD={preload}").into()]);
            env.insert("LD_PRELOAD".into(), String::new());
        }
        full.append(&mut argv);
        argv = full;
    }
    let gamemode = match tools.uses_gamemode() {
        true => Some(program(host, "gamemoded")?),
        false => None,
    };
    let mut relay = None;
    if sandboxed {
        if !policy.allows(Permission::Network) {
            let name = format!("asterism/steam-{}", std::process::id());
            relay = Some(host.runtime_dir.join(name));
            argv.splice(0..0, steam_sandbox::relay_command());
        }
        let appid = game.appid.context("game has no `appid`")?;
        let home = data_dir(host, game).join("home");
        let mut mounts = steam_sandbox::mounts(host, appid, home)?;
        let hud_config = host.home.join(".config/MangoHud");
        if tools.uses_mangohud() && hud_config.is_dir() {
            mounts.read.push(hud_config);
        }
        let mut inside: BTreeMap<_, _> = steam_sandbox::environment(host).collect();
        inside.append(&mut env);
        let (command, inside) = self::sandboxed(host, &policy, &mounts, &cwd, argv, inside)?;
        let (bwrap, rest) = command.split_first().context("no command")?;
        // What stays outside belongs to Steam and keeps its environment.
        argv = outside;
        argv.extend([bwrap.clone(), "--clearenv".into()]);
        for (name, value) in inside {
            argv.extend(["--setenv".into(), name.into(), value.into()]);
        }
        if let Some(socket) = &relay {
            argv.extend(steam_sandbox::relay_args(asterism, socket));
        }
        argv.extend_from_slice(rest);
    }
    Ok(Plan {
        argv,
        env,
        clear_env: false,
        cwd,
        policy,
        lock: lock_path(host, &game.id),
        // Steam counts by itself.
        playtime: None,
        history: Some(history),
        gamemode,
        log: None,
        pre: settings.hooks.pre,
        post: settings.hooks.post,
        relay,
        unchosen: None,
    })
}

impl Plan {
    /// A program that belongs to a game but isn't the game: no play time,
    /// hooks or tools.
    pub(crate) fn helper(
        host: &Host,
        game: &Game,
        policy: Policy,
        cwd: PathBuf,
        argv: Vec<OsString>,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            argv,
            env,
            clear_env: policy.mode != Mode::Off,
            cwd,
            policy,
            lock: lock_path(host, &game.id),
            playtime: None,
            history: None,
            gamemode: None,
            log: None,
            pre: Vec::new(),
            post: Vec::new(),
            relay: None,
            unchosen: None,
        }
    }

    pub fn run(&self) -> Result<ExitStatus> {
        self.run_until(&AtomicBool::new(false))
    }

    /// Have Steam start a game, and return once it runs. This doesn't wait for
    /// Steam itself, which stays open if this is what opened it.
    pub fn run_in_steam(&self, host: &Host, appid: u32, stop: &AtomicBool) -> Result<ExitStatus> {
        // What Steam last saved, which can be old. So try it anyway.
        let options = steam::launch_options(host, appid).unwrap_or_default();
        let program = steam::line_program(host, &options);
        // Steam may prepare a game first, or ask something.
        let patience = Duration::from_secs(match program {
            LineProgram::Missing(_) => 10,
            _ => 30,
        });
        // From an earlier start.
        steam_error::take(host, appid);
        let mut problem = None;
        let _lock = lock_file(&self.lock, false)?;
        for hook in &self.pre {
            if !shell(hook)?.success() {
                bail!("pre-launch hook failed: {hook}");
            }
        }
        let mut child = Command::new(&self.argv[0])
            .args(&self.argv[1..])
            .current_dir(&self.cwd)
            .envs(&self.env)
            .process_group(0)
            .spawn()
            .with_context(|| format!("cannot start {}", self.argv[0].display()))?;
        let mut handed_over = None;
        let mut status = ExitStatus::default();
        while !stop.load(Ordering::Relaxed) && !steam_process::running().contains_key(&appid) {
            if handed_over.is_none()
                && let Some(ended) = child.try_wait()?
            {
                status = ended;
                handed_over = Some(Instant::now());
            }
            // This can take minutes. The game follows after it.
            if handed_over.is_some() && steam_process::is_preparing(appid) {
                handed_over = Some(Instant::now());
            }
            problem = steam_error::take(host, appid);
            if problem.is_some() || !status.success() {
                break;
            }
            if handed_over.is_some_and(|h| h.elapsed() > patience) {
                if let LineProgram::Missing(program) = &program {
                    problem = Some(format!(
                        "Its launch options in Steam start {program}, which no longer exists. \
                         Copy the line from the game's Steam tab into Steam again"
                    ));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        // Collects it once it ends.
        std::thread::spawn(move || child.wait());
        for hook in &self.post {
            if !shell(hook)?.success() {
                eprintln!("post-exit hook failed: {hook}");
            }
        }
        match problem {
            Some(problem) => bail!(problem),
            None => Ok(status),
        }
    }

    /// The same as `proton_builds::save_default`, for builds that were installed
    /// after the app was opened, and for the command line.
    pub fn keep_proton(&self) -> Result<()> {
        match &self.unchosen {
            Some(Unchosen { host, build }) => Library::new(host)
                .keep_proton(build)
                .context("the default Proton couldn't be saved"),
            None => Ok(()),
        }
    }

    /// Run, but end the program early once `stop` becomes true. In a sandbox
    /// that ends everything it started, too.
    pub fn run_until(&self, stop: &AtomicBool) -> Result<ExitStatus> {
        let _lock = lock_file(&self.lock, false)?;
        // No reason to keep a game from starting. The app shows it as well.
        if let Err(e) = self.keep_proton() {
            eprintln!("asterism: {e:#}");
        }
        for hook in &self.pre {
            if !shell(hook)?.success() {
                bail!("pre-launch hook failed: {hook}");
            }
        }
        let relay = self.relay.as_deref().map(Relay::start);
        let _relay = relay.transpose()?;
        let mut cmd = Command::new(&self.argv[0]);
        cmd.args(&self.argv[1..]).current_dir(&self.cwd);
        if self.clear_env {
            cmd.env_clear();
        }
        if let Some(path) = &self.log {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let file = log::open(path)?;
            cmd.stdin(Stdio::null())
                .stdout(file.try_clone()?)
                .stderr(file)
                // So that stopping it also reaches what it started. Not done
                // in a terminal, where Ctrl+C would no longer work.
                .process_group(0);
        }
        let mut child = cmd
            .envs(&self.env)
            .spawn()
            .with_context(|| format!("cannot start {}", self.argv[0].display()))?;
        if let Some(gamemoded) = &self.gamemode
            && let Err(e) = request_gamemode(gamemoded, child.id())
        {
            eprintln!("GameMode is not active: {e:#}");
        }
        let mut session = self.playtime.clone().map(Session::start);
        let since = Instant::now();
        let started = self.history.as_ref().and_then(|history| {
            let started = history.started();
            started.map_err(|e| self.not_recorded(&e)).ok()
        });
        let mut stopped = false;
        let status = loop {
            if stop.load(Ordering::Relaxed) {
                stopped = true;
                if self.log.is_some() {
                    let group = format!("-{}", child.id());
                    Command::new("kill")
                        .args(["-KILL", "--", &group])
                        .status()?;
                }
                child.kill()?;
                break child.wait()?;
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if let Some(session) = &mut session {
                session.tick();
            }
            if let Some(path) = &self.log {
                // Not worth ending a game for.
                let _ = log::shorten(path);
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if let Some(session) = &mut session {
            session.save();
        }
        if let (Some(history), Some(started)) = (&self.history, started)
            && let Err(e) = history.ended(started, since.elapsed(), status, stopped)
        {
            self.not_recorded(&e);
        }
        for hook in &self.post {
            if !shell(hook)?.success() {
                eprintln!("post-exit hook failed: {hook}");
            }
        }
        Ok(status)
    }

    /// Never a reason to end a game, so this is only in its log.
    fn not_recorded(&self, error: &anyhow::Error) {
        let text = format!("This start was not recorded: {error:#}");
        let noted = self.log.as_deref().map(|path| log::note(path, &text));
        if !matches!(noted, Some(Ok(()))) {
            eprintln!("asterism: {text}");
        }
    }
}

/// Let umu download its runtime. That happens without a sandbox, so neither a
/// game nor the Proton build may run.
pub fn setup_proton(host: &Host, wanted: Option<&str>) -> Result<()> {
    // Without `wanted`, it is for the default.
    let build = match wanted {
        Some(_) => proton::select(host, wanted)?,
        None => proton_builds::default(host)?,
    };
    let status = setup_command(host, &build)?.status()?;
    if !status.success() {
        bail!("umu-run failed: {status}");
    }
    Ok(())
}

/// The same for the app, where it can be stopped.
pub fn setup_proton_until(host: &Host, build: &Path, stop: &AtomicBool) -> Result<()> {
    let mut command = setup_command(host, build)?;
    // So that stopping it also reaches what it started.
    let mut child = command.stdin(Stdio::null()).process_group(0).spawn()?;
    let status = loop {
        if stop.load(Ordering::Relaxed) {
            let group = format!("-{}", child.id());
            Command::new("kill")
                .args(["-KILL", "--", &group])
                .status()?;
            child.wait()?;
            bail!("stopped");
        }
        match child.try_wait()? {
            Some(status) => break status,
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    if !status.success() {
        bail!("umu-run failed: {status}");
    }
    Ok(())
}

fn setup_command(host: &Host, build: &Path) -> Result<Command> {
    let prefix = host.data_dir.join("setup-prefix");
    std::fs::create_dir_all(&prefix)?;
    let mut command = Command::new(program(host, "umu-run")?);
    command
        // umu always runs something. This does nothing.
        .arg("true")
        // It only reads from the build which runtime that needs.
        .env("PROTONPATH", build)
        .env("UMU_NO_PROTON", "1")
        .env("WINEPREFIX", &prefix)
        .env("GAMEID", "umu-default");
    Ok(command)
}

/// Many launches may hold a game's lock together, but nothing may move or
/// remove its files meanwhile.
fn lock_file(path: &Path, exclusive: bool) -> Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = File::create(path)?;
    let try_lock = || match exclusive {
        true => file.try_lock(),
        false => file.try_lock_shared(),
    };
    let mut locked = try_lock();
    // A program that is just being started has copies of all our open files
    // for a moment, and with them a lock that was already given back.
    for _ in 0..20 {
        if !matches!(locked, Err(TryLockError::WouldBlock)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        locked = try_lock();
    }
    match locked {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) if exclusive => bail!("the game is still running"),
        Err(TryLockError::WouldBlock) => bail!("the game's files are being moved"),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn lock_path(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("locks").join(id)
}

/// Keeps a game from starting for as long as the result is held.
pub fn lock_out(host: &Host, id: &str) -> Result<File> {
    let lock = lock_out_unfinished(host, id)?;
    gather::check_finished(host, id)?;
    Ok(lock)
}

/// The same, even if moving the game was interrupted.
pub(crate) fn lock_out_unfinished(host: &Host, id: &str) -> Result<File> {
    lock_file(&lock_path(host, id), true)
}

pub fn is_msi(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("msi"))
}

pub(crate) fn has_runtime(umu: &Path) -> bool {
    std::fs::read_dir(umu)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().join("toolmanifest.vdf").is_file())
}

fn shell(command: &str) -> Result<ExitStatus> {
    Command::new("sh")
        .args(["-c", command])
        .status()
        .with_context(|| format!("cannot run hook: {command}"))
}

/// Done from outside, because in the sandbox a game can't reach GameMode, and
/// must not: that takes the session bus. It ends by itself with the process.
fn request_gamemode(gamemoded: &OsString, pid: u32) -> Result<()> {
    let output = Command::new(gamemoded).arg(format!("-r{pid}")).output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn gamescope(host: &Host, tools: &tools::Tools, policy: &Policy) -> Result<Vec<OsString>> {
    if policy.mode != Mode::Off {
        let screen = policy.allows(Permission::Wayland) || policy.allows(Permission::X11);
        if !policy.allows(Permission::Gpu) || !screen {
            bail!("gamescope needs the sandbox permissions gpu and either wayland or x11");
        }
    }
    let mut args = vec![helper(host, "gamescope", policy)?];
    if tools.uses_mangohud() {
        // gamescope starts it by itself, but would only log that it's missing.
        helper(host, "mangoapp", policy)?;
    }
    let screen = tools::screen();
    args.extend(tools.gamescope_args(screen).into_iter().map(OsString::from));
    Ok(args)
}

/// A program that runs together with the game, so inside the sandbox.
pub(crate) fn helper(host: &Host, name: &str, policy: &Policy) -> Result<OsString> {
    let path = program(host, name)?;
    if policy.mode != Mode::Off && !Path::new(&path).starts_with("/usr") {
        bail!(
            "{} is outside /usr, so the sandbox hides it",
            path.display()
        );
    }
    Ok(path)
}

pub(crate) fn program(host: &Host, name: &str) -> Result<OsString> {
    host.find_program(name)
        .map(PathBuf::into_os_string)
        .with_context(|| match name {
            // The project has another name than its program.
            "umu-run" => "umu-launcher is not installed; Proton games need it".to_string(),
            "gamemoded" => "GameMode is not installed".to_string(),
            _ => format!("{name} is not installed"),
        })
}

pub(crate) fn utf8(path: &Path) -> Result<String> {
    let text = path.to_str();
    Ok(text
        .with_context(|| format!("{} is not valid UTF-8", path.display()))?
        .into())
}

/// Resolve the directory but keep the file name: some programs look at the
/// name they were started with.
fn locate(host: &Host, exe: &Path) -> Result<PathBuf> {
    let exe = host.expand(exe);
    if !exe.is_absolute() {
        bail!("`exe` must be an absolute path");
    }
    if !exe.is_file() {
        bail!("{} does not exist", exe.display());
    }
    let dir = exe.parent().context("`exe` has no parent directory")?;
    let name = exe.file_name().context("`exe` has no file name")?;
    Ok(dir.canonicalize()?.join(name))
}

/// Catch "file not found inside the sandbox" early, with a useful message.
fn check_visible(host: &Host, exe: &Path, mounts: &Mounts, policy: &Policy) -> Result<()> {
    let target = exe.canonicalize()?;
    let visible = |path: &Path| {
        path.starts_with("/usr")
            || [&mounts.read, &mounts.write, &policy.read, &policy.write]
                .into_iter()
                .flatten()
                .filter_map(|p| host.expand(p).canonicalize().ok())
                .any(|p| path.starts_with(p))
    };
    if !visible(exe) || !visible(&target) {
        bail!(
            "{} is outside the game's directory, so the sandbox hides it. Set `dir` to a \
             directory containing it, or add it to `read` under [sandbox]",
            target.display()
        );
    }
    Ok(())
}
