use anyhow::{Context, Result, bail, ensure};
use asterism_core::backup::{Found, NoBackup, Outcome, Reason, WouldEmpty};
use asterism_core::config::{Game, Runner, resolve};
use asterism_core::doctor::State;
use asterism_core::host::Host;
use asterism_core::install::Install;
use asterism_core::library::{Library, NewGame, SandboxEdit, Scope, check_tag};
use asterism_core::proton::Family;
use asterism_core::proton_builds::Release;
use asterism_core::sandbox::{Mode, Permission, Policy, Profile, SandboxLayer};
use asterism_core::shortcut::{self, Place};
use asterism_core::source::{Store, Transfer};
use asterism_core::tags::IconSource;
use asterism_core::{
    backup, doctor, exe, gather, launch, log, lutris, prefix, proton, proton_builds, saves, steam,
    steam_error, steam_relay, tags, tricks, variables, without_steam,
};
use clap::{Args, Parser, Subcommand};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, ExitCode, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// `println!` without the panic when the reader goes away (`asterism list | head`).
macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// A small game launcher that sandboxes by default.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Add a game. Windows executables use Proton unless --runner says otherwise
    Add {
        exe: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        id: Option<String>,
        /// native, wine or proton
        #[arg(long, value_parser = parse_runner)]
        runner: Option<Runner>,
        /// Install directory, if it is not the one holding the executable
        #[arg(long)]
        dir: Option<PathBuf>,
        /// It is a program, not a game
        #[arg(long)]
        program: bool,
        /// Arguments for the game, after `--`
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Install a game from a Windows setup program or GOG's Linux installer, then add it
    Install {
        setup: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// wine or proton
        #[arg(long, value_parser = parse_runner)]
        runner: Option<Runner>,
        /// Install below this folder instead of Asterism's own data folder
        #[arg(long)]
        location: Option<PathBuf>,
        #[command(flatten)]
        sandbox: SandboxFlags,
    },
    /// List all games
    #[command(alias = "ls")]
    List,
    /// Launch a game
    Run {
        id: String,
        #[command(flatten)]
        sandbox: SandboxFlags,
        /// Start even if an older Proton will delete the registry
        #[arg(long)]
        allow_older_proton: bool,
        /// Go on if the backup before that fails
        #[arg(long, requires = "allow_older_proton")]
        without_backup: bool,
        /// Make Wine and Proton print more, to find out why a game fails
        #[arg(long)]
        details: bool,
        /// Print the command instead of running it
        #[arg(long)]
        dry_run: bool,
    },
    /// For Steam's launch options: start a Steam game with its settings from Asterism
    ///
    /// Paste this into Steam, under Properties > General > Launch Options:
    /// asterism steam-run %command%
    #[command(verbatim_doc_comment)]
    SteamRun {
        /// Print the command instead of running it
        #[arg(long)]
        dry_run: bool,
        /// What Steam puts in place of %command%
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<OsString>,
    },
    /// Used in the sandbox of Steam games without network
    #[command(hide = true)]
    SteamConnect {
        socket: PathBuf,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<OsString>,
    },
    /// Start a Steam game without Steam, in the sandbox. Many games need Steam, though
    WithoutSteam {
        id: String,
        /// The program to start, if the first guess is wrong
        #[arg(long, value_name = "PATH", conflicts_with = "off")]
        program: Option<PathBuf>,
        /// Let Steam start it again
        #[arg(long)]
        off: bool,
    },
    /// Show what a game printed the last time it was started from the app
    Log {
        id: String,
        /// Print where the file is instead
        #[arg(long)]
        path: bool,
    },
    /// Install Windows components with winetricks, or protontricks for Steam games
    Tricks {
        id: String,
        /// What to install, for example vcrun2022; lists everything if empty
        verbs: Vec<String>,
    },
    /// Show a game's sandbox, or change it permanently
    Sandbox {
        id: String,
        #[command(flatten)]
        flags: SandboxFlags,
    },
    /// Show where a native Steam game saves, or share those folders with it in the sandbox
    Saves {
        id: String,
        /// Let the game use this folder. Moves what it saved in its private home there
        #[arg(long, value_name = "FOLDER")]
        share: Vec<PathBuf>,
    },
    /// Look for problems: with one game, or with what all games need
    Doctor { id: Option<String> },
    /// Back up a game's saves and settings
    Backup {
        id: String,
        /// Show its backups and what they contain instead
        #[arg(long)]
        list: bool,
        /// Look for other folders in the game that may have saves
        #[arg(long)]
        find: bool,
        /// Also back up this folder from now on
        #[arg(long, value_name = "FOLDER")]
        add: Vec<PathBuf>,
        /// Delete the backup with this name
        #[arg(long, value_name = "NAME")]
        delete: Option<String>,
    },
    /// Bring back the saves of a backup. What is there now gets a backup first
    Restore {
        id: String,
        /// As shown by `asterism backup <ID> --list`
        name: String,
        /// Go on if this deletes everything in a folder that has no files in the backup
        #[arg(long)]
        empty_folders: bool,
    },
    /// Show the tags of games, or change them
    Tag {
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
        #[arg(long, value_name = "TAG")]
        add: Vec<String>,
        #[arg(long, value_name = "TAG")]
        remove: Vec<String>,
    },
    /// Show all tags, or change the icon, category and place of one
    Tags {
        tag: Option<String>,
        #[arg(long, requires = "tag", long_help = icon_help())]
        icon: Option<String>,
        #[arg(long, requires = "tag", conflicts_with = "icon")]
        no_icon: bool,
        /// Show it under this heading, which is created if needed
        #[arg(long, requires = "tag", value_name = "NAME")]
        category: Option<String>,
        #[arg(long, requires = "tag", conflicts_with = "category")]
        no_category: bool,
        /// Swap it with the one above
        #[arg(long, requires = "tag")]
        up: bool,
        /// Swap it with the one below
        #[arg(long, requires = "tag", conflicts_with = "up")]
        down: bool,
    },
    /// Move, rename, change or remove a category of tags
    #[command(arg_required_else_help = true)]
    Category {
        name: String,
        /// Swap it with the one above
        #[arg(long)]
        up: bool,
        /// Swap it with the one below
        #[arg(long, conflicts_with = "up")]
        down: bool,
        #[arg(long, value_name = "NEW NAME")]
        rename: Option<String>,
        /// Whether only one of its tags can be selected in the sidebar at a time
        #[arg(long, value_name = "on|off", value_parser = parse_switch)]
        single: Option<bool>,
        /// Its tags stay, without a category
        #[arg(long, conflicts_with_all = ["up", "down", "rename", "single"])]
        remove: bool,
    },
    /// Show whether a game has shortcuts, or create and delete them
    Shortcut {
        id: String,
        /// In the app menu
        #[arg(long, value_name = "on|off", value_parser = parse_switch)]
        menu: Option<bool>,
        /// On the desktop
        #[arg(long, value_name = "on|off", value_parser = parse_switch)]
        desktop: Option<bool>,
    },
    /// Open a game's file in $EDITOR
    Edit { id: String },
    /// Remove games from the library, keeping their saves and prefixes
    Remove {
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
    },
    /// Move a game, its prefix and its private home into one folder. A game on drive C stays there
    Gather {
        id: String,
        /// Folder in which the game gets its own folder
        #[arg(long, value_name = "FOLDER")]
        into: Option<PathBuf>,
    },
    /// Add all installed Steam games that are not in the library yet
    ImportSteam {
        #[arg(long)]
        dry_run: bool,
    },
    /// Add games from Lutris that are not in the library yet, with their settings.
    ImportLutris {
        #[arg(long)]
        dry_run: bool,
        /// Also move the games into this folder, each with its prefix and home. Lutris won't
        /// find them there
        #[arg(long, value_name = "FOLDER")]
        into: Option<PathBuf>,
        /// Move a game and its prefix as they are, without new subfolders
        #[arg(long, requires = "into")]
        no_split: bool,
        /// Replace the shortcuts that Lutris made for these games by ones that start Asterism
        #[arg(long)]
        replace_shortcuts: bool,
    },
    /// List installed Proton builds, or choose the one that games use
    Proton {
        /// Show which versions can be downloaded
        #[arg(long)]
        available: bool,
        /// Use this build for all games that have no other: a name, a path, or
        /// "latest-ge", "latest-cachyos", "latest-cachyos-v3" or "latest-dw" for
        /// the latest one of these that is installed
        #[arg(long, value_name = "NAME", conflicts_with_all = ["available", "download", "delete"])]
        choose: Option<String>,
        /// Only choose it for this game
        #[arg(long, value_name = "ID", requires = "choose")]
        game: Option<String>,
        /// Which kind to download: ge, cachyos, cachyos-v3 or dw
        #[arg(long, value_name = "KIND", conflicts_with_all = ["choose", "delete"])]
        from: Option<Family>,
        /// Download this version, or the latest one
        #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "")]
        download: Option<String>,
        /// Delete one that Asterism has downloaded
        #[arg(long, value_name = "NAME")]
        delete: Option<String>,
    },
    /// Download the runtime Proton games need (once, outside the sandbox)
    SetupProton {
        /// For this build instead of the default: a name or a path
        #[arg(long)]
        proton: Option<String>,
    },
}

#[derive(Args)]
struct SandboxFlags {
    /// strict, relaxed or off
    #[arg(long, value_name = "MODE")]
    mode: Option<Mode>,
    #[arg(long, value_name = "PERMISSION", value_delimiter = ',')]
    allow: Vec<Permission>,
    #[arg(long, value_name = "PERMISSION", value_delimiter = ',')]
    deny: Vec<Permission>,
    /// Extra path the game may read
    #[arg(long, value_name = "PATH")]
    read: Vec<PathBuf>,
    /// Extra path the game may read and write
    #[arg(long, value_name = "PATH")]
    write: Vec<PathBuf>,
}

impl SandboxFlags {
    fn layer(self) -> SandboxLayer {
        let SandboxFlags {
            mode,
            allow,
            deny,
            read,
            write,
        } = self;
        SandboxLayer {
            mode,
            allow,
            deny,
            read,
            write,
        }
    }
}

fn parse_runner(s: &str) -> Result<Runner, String> {
    [Runner::Native, Runner::Wine, Runner::Proton]
        .into_iter()
        .find(|r| r.to_string() == s)
        .ok_or_else(|| "expected native, wine or proton".into())
}

fn icon_help() -> String {
    format!(
        "One of: {}.\nOr the name of an SVG or PNG file in ~/.config/asterism/icons, such as \
         robot.png.\nOr an icon of your icon theme, such as folder, or of another one that is \
         installed, such as Adwaita:folder",
        tags::ICONS.join(", ")
    )
}

/// All tags as they are arranged in the app, with how many games have them.
fn show_tags(library: &Library) -> Result<()> {
    let settings = library.global()?;
    let counts = library.tags()?;
    for group in tags::groups(&settings, counts.keys().cloned()) {
        let indent = match &group.category {
            Some(category) => {
                let single = if group.single { " (one at a time)" } else { "" };
                say!("{category}{single}:");
                "  "
            }
            None => "",
        };
        for tag in group.tags {
            let icon = tags::icon(&settings, &tag);
            let icon = icon.map_or(String::new(), |icon| format!(", {icon}"));
            say!("{indent}{tag} ({}{icon})", counts[&tag]);
        }
    }
    Ok(())
}

/// The same IDs in the same order, each of them once.
fn without_repeats(ids: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    ids.into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

fn parse_switch(s: &str) -> Result<bool, String> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("expected on or off".into()),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let host = Host::detect()?;
    let library = Library::new(&host);
    match cli.command {
        Cmd::Add {
            exe,
            name,
            id,
            runner,
            dir,
            program,
            args,
        } => {
            let id = library.add(NewGame {
                exe: std::path::absolute(exe)?,
                name,
                id,
                runner,
                dir: dir.map(std::path::absolute).transpose()?,
                program,
                args,
                ..Default::default()
            })?;
            let game = library.get(&id)?;
            say!(
                "Added '{}' as {id} ({})",
                game.name,
                library.path(&id)?.display()
            );
        }
        Cmd::Install {
            setup,
            name,
            runner,
            location,
            sandbox,
        } => {
            let install = Install::new(
                &host,
                &std::path::absolute(setup)?,
                name,
                runner,
                location.map(std::path::absolute).transpose()?,
            )?;
            if install.is_archive() {
                let folder = install.location(&host).join(install.id());
                let id = install
                    .unpack(&host, &AtomicBool::new(false))
                    .with_context(|| format!("not installed; look into {}", folder.display()))?;
                say!(
                    "Installed '{}' as {id} in {}",
                    install.name,
                    folder.display()
                );
                return Ok(ExitCode::SUCCESS);
            }
            let status = install
                .plan(&host, &library.global()?, &sandbox.layer())?
                .run()?;
            if !status.success() {
                eprintln!("The installer ended with an error ({status}).");
            }
            let programs = install.programs(&host);
            if programs.is_empty() {
                bail!(
                    "found no installed program in {}",
                    install.prefix(&host).display()
                );
            }
            for (i, program) in programs.iter().enumerate() {
                say!("{:3}  {}", i + 1, program.display());
            }
            say!("Which one starts the game? [1]");
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            let number = match answer.trim() {
                "" => 1,
                n => n.parse::<usize>()?,
            };
            let program = number.checked_sub(1).and_then(|i| programs.get(i));
            let id = install.finish(&host, program.context("no such number")?)?;
            say!("Installed '{}' as {id}", install.name);
            let moved = gather::gather(&host, &id, &install.location(&host))
                .context("the game works, but its files could not be moved into one folder")?;
            say!("Everything is in {}", moved.folder.display());
        }
        Cmd::List => {
            let games = library.overview()?;
            let width = games.iter().map(|g| g.id.len()).max().unwrap_or(0).max(4);
            if !games.is_empty() {
                say!(
                    "{:width$}  {:7}  {:8}  {:12}  NAME",
                    "ID",
                    "RUNNER",
                    "SANDBOX",
                    "PLAYED"
                );
            }
            for g in games {
                let (id, played) = (g.id, g.play.total().unwrap_or("-".into()));
                match g.detail {
                    Ok((runner, profile)) => {
                        say!(
                            "{id:width$}  {runner:7}  {profile:8}  {played:12}  {}",
                            g.name
                        );
                    }
                    Err(e) => say!("{id:width$}  broken: {e}"),
                }
            }
        }
        Cmd::Run {
            id,
            sandbox,
            allow_older_proton,
            without_backup,
            details,
            dry_run,
        } => {
            let mut game = library.get(&id)?;
            if details {
                log::add_details(&mut game);
            }
            let (global, one_off) = (library.global()?, sandbox.layer());
            let plan = launch::plan(&host, &global, &game, &one_off)?;
            let settings = resolve(&global, &game, &one_off);
            for c in variables::conflicts(&settings, game.runner) {
                eprintln!(
                    "warning: {}={} was set by hand. {}",
                    c.name, c.by_hand, c.effect
                );
            }
            if dry_run {
                show_plan(&plan);
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(rebuild) = prefix::rebuild(&host, &game)? {
                if !allow_older_proton {
                    bail!(
                        "the prefix was made by Proton {}, and {} is older. It would delete the \
                         Windows registry, which can break components, but no save files. Choose a newer \
                         build, or use --allow-older-proton",
                        rebuild.made_by,
                        rebuild.build
                    );
                }
                if let Err(e) = prefix::allow_rebuild(&host, &game, without_backup) {
                    match e.is::<NoBackup>() {
                        true => bail!("{e:#}. To start without a backup, add --without-backup"),
                        false => return Err(e),
                    }
                }
            }
            let status = plan.run()?;
            if let Err(e) = backup::automatic(&host, &id, Reason::Played) {
                eprintln!("asterism: no backup of the saves: {e:#}");
            }
            let missing = exe::missing_libraries(&host, &game, status);
            if !missing.is_empty() {
                eprintln!(
                    "\n{} needs {}, which is missing.",
                    game.name,
                    missing.join(", ")
                );
                for verb in missing.iter().filter_map(|m| exe::component(m)) {
                    eprintln!("This may help: asterism tricks {id} {verb}");
                }
            } else if !status.success()
                && plan.policy.mode != Mode::Off
                && game.steam_app().is_none()
            {
                eprintln!(
                    "\n{} exited with an error ({status}). If the sandbox may be the cause, try:\n  \
                     asterism run {id} --allow network\n  \
                     asterism run {id} --mode relaxed\n  \
                     asterism run {id} --mode off      (no protection)",
                    game.name
                );
            }
            return Ok(exit_code(status));
        }
        Cmd::SteamRun { dry_run, command } => {
            let appid = steam::started_app(&host, &command);
            let game = match appid.map(|appid| library.steam_game(appid)) {
                Some(Ok(game)) => game,
                Some(Err(e)) => {
                    show_steam_error(&host, appid, "the game", &e);
                    return Err(e);
                }
                None => None,
            };
            let Some(game) = game else {
                eprintln!("asterism: this game is not in the library, so it starts as usual");
                if dry_run {
                    return Ok(ExitCode::SUCCESS);
                }
                // Only returns if it fails.
                let error = Command::new(&command[0]).args(&command[1..]).exec();
                return Err(error)
                    .with_context(|| format!("cannot start {}", command[0].display()));
            };
            let plan = || {
                let cwd = std::env::current_dir()?;
                let global = library.global()?;
                let own = std::env::current_exe()?;
                launch::plan_steam_command(&host, &global, &game, command, cwd, &own)
            };
            if dry_run {
                show_plan(&plan()?);
                return Ok(ExitCode::SUCCESS);
            }
            match plan().and_then(|plan| plan.run()) {
                Ok(status) => return Ok(exit_code(status)),
                Err(e) => {
                    show_steam_error(&host, appid, &game.name, &e);
                    return Err(e);
                }
            }
        }
        Cmd::SteamConnect { socket, command } => steam_relay::connect(&socket, &command)?,
        Cmd::WithoutSteam { id, program, off } => {
            if off {
                without_steam::turn_off(&host, &id)?;
                say!("Steam starts {id} again, without a sandbox.");
                return Ok(ExitCode::SUCCESS);
            }
            let found = without_steam::programs(&host, &library.get(&id)?)?;
            let program = match program {
                Some(program) => std::path::absolute(program)?,
                None => found.first().context("found no program")?.clone(),
            };
            without_steam::turn_on(&host, &id, &program)?;
            say!("{id} now starts without Steam: {}", program.display());
            if exe::is_steam_protected(&program) {
                say!("It probably won't start: it has Steam's copy protection, which needs Steam.");
            }
            let others: Vec<_> = found.iter().filter(|p| **p != program).collect();
            if !others.is_empty() {
                say!("If that is the wrong program, choose another one with --program:");
                for other in others {
                    say!("  {}", other.display());
                }
            }
        }
        Cmd::Tricks { id, verbs } => {
            let game = library.get(&id)?;
            if verbs.is_empty() {
                let installed = tricks::installed(&host, &game);
                for c in tricks::components(&host)? {
                    let mark = if installed.contains(&c.verb) {
                        "*"
                    } else {
                        " "
                    };
                    say!("{mark} {:28}  {}", c.verb, c.title);
                }
                return Ok(ExitCode::SUCCESS);
            }
            let status = tricks::plan(&host, &library.global()?, &game, &verbs)?.run()?;
            if !status.success() {
                bail!("it ended with an error ({status})");
            }
        }
        Cmd::Sandbox { id, flags } => {
            if let Some(p) = flags.allow.iter().find(|p| flags.deny.contains(p)) {
                bail!("cannot both allow and deny '{p}'");
            }
            let scope = Scope::Game(id.clone());
            let edit = SandboxEdit {
                read: absolute(flags.read)?,
                write: absolute(flags.write)?,
                ..Default::default()
            };
            if !(edit.read.is_empty() && edit.write.is_empty()) {
                library.edit_sandbox(&scope, &edit)?;
            }
            // A mode starts over from its preset; the rest changes that.
            if let Some(mode) = flags.mode {
                let profile = match mode {
                    Mode::Strict => Profile::Strict,
                    Mode::Relaxed => Profile::Relaxed,
                    Mode::Off => Profile::Off,
                };
                library.set_profile(&scope, profile)?;
            }
            for p in flags.allow {
                library.set_permission(&scope, p, true)?;
            }
            for p in flags.deny {
                library.set_permission(&scope, p, false)?;
            }
            show_sandbox(&library, &id)?;
            let game = library.get(&id)?;
            if game.steam_app().is_some() && saves::applies(&host, &game) {
                say!("Its saves may be hidden in the sandbox. Check with: asterism saves {id}");
            }
        }
        Cmd::Saves { id, share } => {
            for path in absolute(share)? {
                saves::share(&host, &id, &path)?;
            }
            let game = library.get(&id)?;
            if !saves::applies(&host, &game) {
                bail!("only native games from Steam have saves that the sandbox hides");
            }
            let folders = saves::folders(&host, &game)?;
            if folders.is_empty() {
                say!("Found no folder with saves of this game.");
            }
            for folder in folders {
                let state = match (folder.shared, folder.private) {
                    (true, _) => "shared",
                    (false, true) => "not shared, saves in the private home",
                    (false, false) => "not shared",
                };
                say!("{}  ({state})", folder.path.display());
            }
        }
        Cmd::Doctor { id } => {
            let checks = match id {
                Some(id) => doctor::game(&host, &library.get(&id)?),
                None => doctor::computer(&host),
            };
            for check in &checks {
                let mark = match check.state {
                    State::Good => "ok     ",
                    State::Warning => "warning",
                    State::Problem => "PROBLEM",
                };
                say!("{mark}  {}: {}", check.title, check.detail);
                if let Some(repair) = &check.repair {
                    say!("         Repair it with: {}", repair.command());
                }
            }
            if checks.iter().any(|c| c.state == State::Problem) {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Backup {
            id,
            list,
            find,
            add,
            delete,
        } => {
            let game = library.get(&id)?;
            if !backup::applies(&game) {
                bail!("Steam keeps the saves of this game");
            }
            for folder in absolute(add)? {
                backup::add_folder(&host, &id, &folder)?;
            }
            if let Some(name) = delete {
                backup::delete(&host, &id, &name)?;
                say!("Deleted.");
            } else if find {
                let found = backup::suggestions(&host, &id)?;
                show_folders(&found);
                match found.is_empty() {
                    true => say!("Found no other folders."),
                    false => say!("Add one with: asterism backup {id} --add <FOLDER>"),
                }
            } else if list {
                show_backups(&host, &library.get(&id)?)?;
            } else {
                match backup::create(&host, &id)? {
                    Outcome::Created(new) => say!("{}", new.path.display()),
                    Outcome::Unchanged(old) => say!("Nothing has changed since {}.", old.name),
                    Outcome::NoSaves => bail!(
                        "nothing to back up yet. If the game saves somewhere else, look for it with: \
                         asterism backup {id} --find"
                    ),
                }
            }
        }
        Cmd::Restore {
            id,
            name,
            empty_folders,
        } => {
            if let Err(e) = backup::restore(&host, &id, &name, empty_folders) {
                match e.is::<WouldEmpty>() {
                    true => bail!("{e:#}. If that is right, add --empty-folders"),
                    false => return Err(e),
                }
            }
            say!("Restored. What was there before is in the newest backup.");
        }
        Cmd::Tag { ids, add, remove } => {
            let ids = without_repeats(ids);
            // A mistyped one is noticed before anything changes.
            for id in &ids {
                library.get(id)?;
            }
            for tag in add.iter().chain(&remove) {
                check_tag(tag)?;
            }
            for tag in add {
                library.tag_all(&ids, &tag, true)?;
            }
            for tag in remove {
                library.tag_all(&ids, &tag, false)?;
            }
            for id in &ids {
                let tags = library.get(id)?.tags.join(", ");
                match ids.len() {
                    1 => say!("{tags}"),
                    _ => say!("{id}: {tags}"),
                }
            }
        }
        Cmd::Tags {
            tag,
            icon,
            no_icon,
            category,
            no_category,
            up,
            down,
        } => {
            if let Some(tag) = tag {
                // Before anything changes. The icon is checked below, before it is saved.
                if let Some(category) = &category {
                    check_tag(category)?;
                }
                if icon.is_some() || no_icon {
                    library.set_tag_icon(&tag, icon.as_deref())?;
                }
                if let Some(icon) = icon {
                    match IconSource::of(&icon) {
                        IconSource::Asterism | IconSource::File => {}
                        // Only the app can look into themes.
                        IconSource::Desktop | IconSource::Theme(_) => eprintln!(
                            "note: '{icon}' only shows if an icon theme has it. For Asterism's \
                             own icons, see: asterism help tags"
                        ),
                    }
                }
                if category.is_some() {
                    library.move_tag(&tag, category.as_deref(), None)?;
                }
                if no_category {
                    library.leave_category(&tag)?;
                }
                if up || down {
                    library.shift_tag(&tag, up)?;
                }
            }
            show_tags(&library)?;
        }
        Cmd::Category {
            name,
            up,
            down,
            rename,
            single,
            remove,
        } => {
            // First, because a wrong name must not leave it moved but not renamed.
            if let Some(new) = &rename {
                library.rename_category(&name, new)?;
            }
            let current = rename.as_ref().unwrap_or(&name).trim();
            if up || down {
                library.shift_category(current, up)?;
            }
            if let Some(single) = single {
                library.set_category_single(current, single)?;
            }
            if remove {
                library.remove_category(&name)?;
            }
            show_tags(&library)?;
        }
        Cmd::Shortcut { id, menu, desktop } => {
            library.get(&id)?;
            for (place, new) in [(Place::Menu, menu), (Place::Desktop, desktop)] {
                if let Some(on) = new {
                    shortcut::set(&host, &id, place, on)?;
                }
                let name = match place {
                    Place::Menu => "menu",
                    Place::Desktop => "desktop",
                };
                let state = match shortcut::exists(&host, &id, place) {
                    true => "on",
                    false => "off",
                };
                say!("{name}: {state}");
            }
        }
        Cmd::Edit { id } => {
            let path = library.path(&id)?;
            if !path.exists() {
                bail!("no game '{id}'");
            }
            let editor = host.var("VISUAL").or(host.var("EDITOR")).unwrap_or("vi");
            // Through sh, because EDITOR may contain arguments.
            let status = Command::new("sh")
                .args(["-c", &format!("{editor} \"$1\""), "sh"])
                .arg(&path)
                .status()?;
            if !status.success() {
                bail!("editor failed: {status}");
            }
            library.get(&id)?;
        }
        Cmd::Remove { ids } => {
            let ids = without_repeats(ids);
            // A mistyped one is noticed before anything is removed.
            for id in &ids {
                library.leftovers(id)?;
                // Removing it gives up the move, which should be on purpose.
                if ids.len() > 1 && gather::is_interrupted(&host, id) {
                    bail!(
                        "moving {id} was interrupted, so nothing was removed. Finish that with \
                         `asterism gather {id}`, or remove {id} on its own"
                    );
                }
            }
            for id in ids {
                let leftovers = library.leftovers(&id)?;
                let scattered = gather::scattered(&host, &id);
                library.remove(&id)?;
                say!("Removed {id}.");
                for folder in scattered {
                    say!("Some of its files may be in {}", folder.display());
                }
                for leftover in leftovers {
                    say!("Its files are still in {}", leftover.path.display());
                }
            }
        }
        Cmd::Gather { id, into } => {
            let parent = match into {
                Some(dir) => std::path::absolute(dir)?,
                None => gather::suggest_parent(&host, &id)?,
            };
            let moved = gather::gather(&host, &id, &parent)?;
            say!("Everything is now in {}", moved.folder.display());
            if let Some(folder) = moved.copy_in {
                say!("{}.", gather::copy_text(&folder));
            }
        }
        Cmd::ImportSteam { dry_run } => {
            let games = library.new_games(Store::Steam)?;
            for (id, game) in &games {
                if !dry_run {
                    library.import(id, game)?;
                }
                say!("{id}  ({})", game.name);
            }
            let verb = if dry_run { "Would import" } else { "Imported" };
            say!("{verb} {} games. Steam games run unsandboxed.", games.len());
            say!(
                "To use settings such as gamescope, put this into a game's launch options in \
                 Steam:\n  {}",
                steam::launch_line(&host, "")
            );
        }
        Cmd::Log { id, path } => {
            let game = library.get(&id)?;
            let file = log::path(&host, &game.id);
            if !file.is_file() {
                bail!("{} has not been started from the app yet", game.name);
            }
            match path {
                true => say!("{}", file.display()),
                false => say!("{}", log::end(&file, u64::MAX)?),
            }
        }
        Cmd::ImportLutris {
            dry_run,
            into,
            no_split,
            replace_shortcuts,
        } => {
            let mut count = 0;
            for game in lutris::games(&host)? {
                if let Some(problem) = &game.problem {
                    say!("skipped: {} ({problem})", game.name);
                    continue;
                }
                let mut place = String::new();
                if !dry_run {
                    let id = match lutris::import(&host, &game) {
                        Ok(id) => id,
                        Err(e) => {
                            say!("skipped: {} ({e:#})", game.name);
                            continue;
                        }
                    };
                    if replace_shortcuts
                        && let Err(e) = lutris::replace_shortcuts(&host, &game, &id)
                    {
                        eprintln!("warning: shortcuts of {} not replaced: {e:#}", game.name);
                    }
                    if let Some(into) = &into {
                        place = match gather::move_game(&host, &id, into, !no_split) {
                            Ok(moved) => format!("  -> {}", moved.folder.display()),
                            Err(e) => format!("  (not moved: {e:#})"),
                        };
                    }
                }
                count += 1;
                say!("{}{place}", game.name);
                for setting in &game.left_out {
                    say!("    without {setting}");
                }
            }
            let verb = if dry_run { "Would import" } else { "Imported" };
            say!("{verb} {count} games.");
        }
        Cmd::Proton {
            available,
            choose,
            game,
            from,
            download,
            delete,
        } => {
            if let Some(name) = choose {
                let build = proton::select(&host, Some(&name))?;
                let (scope, who) = match game {
                    Some(id) => {
                        let game = library.get(&id)?;
                        let is_proton = game.runner == Runner::Proton;
                        ensure!(is_proton, "{} doesn't use Proton", game.name);
                        (Scope::Game(id), game.name)
                    }
                    None => (Scope::Runner(Runner::Proton), "The default".into()),
                };
                library.set_proton(&scope, Some(&name))?;
                let label = proton::label(&name);
                match Family::from_latest(&name) {
                    Some(_) => say!("{who}: {label}, now {}", proton::name(&build)),
                    None => say!("{who}: {}", proton::name(&build)),
                }
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(name) = delete {
                proton_builds::delete(&host, &proton::own_folder(&host).join(name))?;
                say!("Deleted.");
                return Ok(ExitCode::SUCCESS);
            }
            if available {
                for release in proton_builds::releases(from.unwrap_or(Family::Ge))? {
                    say!("{}  ({})", release.name, megabytes(release.size));
                }
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(name) = download {
                let from = from.or_else(|| Family::from_name(&name));
                let releases = proton_builds::releases(from.unwrap_or(Family::Ge))?;
                let wanted = |r: &&Release| name.is_empty() || r.name == name;
                let release = releases.iter().find(wanted);
                let release = release.with_context(|| format!("there is no '{name}'"))?;
                download_proton(&host, release)?;
                say!("{} is installed.", release.name);
                if proton_builds::needs_runtime(&host) {
                    say!("Run this once before the first game: asterism setup-proton");
                }
                return Ok(ExitCode::SUCCESS);
            }
            for (build, mark) in proton_builds::marked(&host) {
                let mark = mark.unwrap_or_default();
                let line = format!("{}  ({})  {mark}", proton::name(&build), build.display());
                say!("{}", line.trim_end());
            }
            if let Some(problem) = proton_builds::default_problem(&host) {
                say!("{problem} with: asterism proton --choose <NAME>");
            }
        }
        Cmd::SetupProton { proton } => launch::setup_proton(&host, proton.as_deref())?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Steam hides what is printed here. If the app is open, it shows the error;
/// otherwise the desktop does.
fn show_steam_error(host: &Host, appid: Option<u32>, name: &str, error: &anyhow::Error) {
    /// Longer than the app takes to notice.
    const APP_TIME: Duration = Duration::from_secs(5);
    let Some(appid) = appid else {
        return;
    };
    if let Err(e) = steam_error::report(host, appid, &format!("{error:#}")) {
        eprintln!("cannot pass on the error: {e}");
    }
    // Without it, the app shows the error the next time it is open.
    let Some(notify) = host.find_program("notify-send") else {
        return;
    };
    std::thread::sleep(APP_TIME);
    let Some(text) = steam_error::take(host, appid) else {
        return;
    };
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    let shown = Command::new(notify)
        .args(["--app-name=Asterism", "--icon"])
        .arg(asterism_core::APP_ID)
        .args(["--", &format!("Couldn't Start {name}"), &text])
        // Steam's own libraries, which are for the game.
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("LD_PRELOAD")
        .status();
    if !shown.is_ok_and(|s| s.success()) {
        let _ = steam_error::report(host, appid, &format!("{error:#}"));
    }
}

/// Prints how far it is, on a single line.
fn download_proton(host: &Host, release: &Release) -> Result<()> {
    let (transfer, installing) = (Transfer::default(), AtomicBool::new(false));
    let is_terminal = std::io::stderr().is_terminal();
    std::thread::scope(|scope| {
        let job = scope.spawn(|| proton_builds::install(host, release, &transfer, &installing));
        while !job.is_finished() {
            if is_terminal {
                let done = transfer.done.load(Ordering::Relaxed);
                match installing.load(Ordering::Relaxed) {
                    true => eprint!("\rUnpacking{:30}", ""),
                    false => eprint!("\r{} of {}", megabytes(done), megabytes(release.size)),
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if is_terminal {
            eprintln!();
        }
        job.join().unwrap_or_else(|_| bail!("Asterism hit a bug"))
    })
}

fn show_backups(host: &Host, game: &Game) -> Result<()> {
    say!("Backed up:");
    show_folders(&backup::found(host, game)?);
    say!("Backups:");
    for backup in backup::all(host, &game.id)? {
        let size = megabytes(backup.size);
        say!("  {}  {size}, {}", backup.name, backup.reason.text());
    }
    Ok(())
}

fn show_folders(folders: &[Found]) {
    for found in folders {
        let size = megabytes(found.size);
        say!(
            "  {}  ({} files, {size})",
            found.path.display(),
            found.files
        );
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

fn show_plan(plan: &launch::Plan) {
    for (key, value) in &plan.env {
        say!("{key}={value}");
    }
    for arg in &plan.argv {
        say!("{}", arg.display());
    }
}

/// The same code that a shell would show.
fn exit_code(status: ExitStatus) -> ExitCode {
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    ExitCode::from(code as u8)
}

/// Relative paths on the command line mean "from here"; `~` is kept as is.
fn absolute(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    paths
        .into_iter()
        .map(|p| {
            Ok(if p.starts_with("~") {
                p
            } else {
                std::path::absolute(p)?
            })
        })
        .collect()
}

fn show_sandbox(library: &Library, id: &str) -> Result<()> {
    let game = library.get(id)?;
    let layers = resolve(&library.global()?, &game, &SandboxLayer::default()).sandbox;
    let policy = Policy::resolve(&layers)?;
    say!("mode: {}", policy.profile());
    if policy.mode == Mode::Off {
        say!("The game has the same access as any program you start.");
        return Ok(());
    }
    if game.steam_app().is_some() {
        say!("This is experimental for games that Steam starts. Some may not work.");
        // Not a permission: with network, nothing could take it away.
        say!("  {:12} always allowed", "steam");
    }
    for p in Permission::ALL {
        say!(
            "  {p:12} {}",
            if policy.allows(p) {
                "allowed"
            } else {
                "blocked"
            }
        );
    }
    for path in &policy.read {
        say!("  may read     {}", path.display());
    }
    for path in &policy.write {
        say!("  may write    {}", path.display());
    }
    if policy.allows(Permission::SessionBus) {
        say!("warning: session-bus lets a malicious game escape the sandbox");
    }
    Ok(())
}
