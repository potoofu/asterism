use anyhow::{Context, Result, bail};
use asterism_core::config::{Runner, resolve};
use asterism_core::host::Host;
use asterism_core::library::{Library, SandboxEdit, slug};
use asterism_core::sandbox::{Mode, Permission, Policy, SandboxLayer};
use asterism_core::{launch, proton};
use clap::{Args, Parser, Subcommand};
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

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
        /// Arguments for the game, after `--`
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// List all games
    #[command(alias = "ls")]
    List,
    /// Launch a game
    Run {
        id: String,
        #[command(flatten)]
        sandbox: SandboxFlags,
        /// Print the command instead of running it
        #[arg(long)]
        dry_run: bool,
    },
    /// Show a game's sandbox, or change it permanently
    Sandbox {
        id: String,
        #[command(flatten)]
        flags: SandboxFlags,
    },
    /// Open a game's file in $EDITOR
    Edit { id: String },
    /// Remove a game from the library, keeping its saves and prefix
    Remove { id: String },
    /// Add all installed Steam games that are not in the library yet
    ImportSteam {
        #[arg(long)]
        dry_run: bool,
    },
    /// List installed Proton builds; the first one is the default
    Proton,
    /// Download the runtime Proton games need (once, outside the sandbox)
    SetupProton {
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
            args,
        } => {
            let exe = std::path::absolute(exe)?;
            if !exe.is_file() {
                bail!("{} does not exist", exe.display());
            }
            let windows = exe.extension().is_some_and(|e| {
                ["exe", "msi", "bat"]
                    .iter()
                    .any(|w| e.eq_ignore_ascii_case(w))
            });
            let runner = runner.unwrap_or(if windows {
                Runner::Proton
            } else {
                Runner::Native
            });
            let name = match name {
                Some(n) => n,
                None => exe
                    .file_stem()
                    .context("no file name")?
                    .to_string_lossy()
                    .into_owned(),
            };
            let id = id.unwrap_or_else(|| slug(&name));
            let mut doc = new_game(&name, runner, &exe)?;
            if let Some(dir) = dir {
                let dir = std::path::absolute(dir)?;
                doc["dir"] = toml_edit::value(dir.to_str().context("path is not UTF-8")?);
            }
            if !args.is_empty() {
                let args: toml_edit::Array = args.into_iter().collect();
                doc["args"] = toml_edit::value(args);
            }
            let path = library.create(&id, &doc)?;
            say!("Added '{name}' as {id} ({})", path.display());
        }
        Cmd::List => {
            let global = library.global()?;
            let games = library.all()?;
            let width = games.keys().map(String::len).max().unwrap_or(0).max(4);
            if !games.is_empty() {
                say!("{:width$}  {:7}  {:8}  NAME", "ID", "RUNNER", "SANDBOX");
            }
            for (id, game) in games {
                match game {
                    Ok(g) => {
                        let layers = resolve(&global, &g, &SandboxLayer::default()).sandbox;
                        let mode = Policy::resolve(&layers)
                            .map_or_else(|_| "invalid".into(), |p| p.mode.to_string());
                        say!("{id:width$}  {:7}  {mode:8}  {}", g.runner, g.name);
                    }
                    Err(e) => say!("{id:width$}  broken: {e:#}"),
                }
            }
        }
        Cmd::Run {
            id,
            sandbox,
            dry_run,
        } => {
            let game = library.get(&id)?;
            let plan = launch::plan(&host, &library.global()?, &game, &sandbox.layer())?;
            if dry_run {
                for (key, value) in &plan.env {
                    say!("{key}={value}");
                }
                for arg in &plan.argv {
                    say!("{}", arg.display());
                }
                return Ok(ExitCode::SUCCESS);
            }
            let status = plan.run()?;
            if !status.success() && plan.policy.mode != Mode::Off {
                eprintln!(
                    "\n{} exited with an error ({status}). If the sandbox may be the cause, try:\n  \
                     asterism run {id} --allow network\n  \
                     asterism run {id} --mode relaxed\n  \
                     asterism run {id} --mode off      (no protection)",
                    game.name
                );
            }
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
            return Ok(ExitCode::from(code as u8));
        }
        Cmd::Sandbox { id, flags } => {
            let edit = SandboxEdit {
                mode: flags.mode,
                allow: flags.allow,
                deny: flags.deny,
                read: absolute(flags.read)?,
                write: absolute(flags.write)?,
                ..Default::default()
            };
            let changed = edit.mode.is_some()
                || !(edit.allow.is_empty()
                    && edit.deny.is_empty()
                    && edit.read.is_empty()
                    && edit.write.is_empty());
            if changed {
                library.edit_sandbox(&id, &edit)?;
            }
            show_sandbox(&library, &id)?;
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
        Cmd::Remove { id } => {
            library.remove(&id)?;
            say!("Removed {id}.");
            let data = launch::game_data(&host, &id);
            if data.exists() {
                say!(
                    "Its private home and prefix are still in {}",
                    data.display()
                );
            }
        }
        Cmd::ImportSteam { dry_run } => {
            let games = library.new_steam_games()?;
            for (id, app) in &games {
                if !dry_run {
                    library.import_steam(id, app)?;
                }
                say!("{id}  ({})", app.name);
            }
            let verb = if dry_run { "Would import" } else { "Imported" };
            say!("{verb} {} games. Steam games run unsandboxed.", games.len());
        }
        Cmd::Proton => {
            for build in proton::installed(&host) {
                say!("{}  ({})", proton::name(&build), build.display());
            }
        }
        Cmd::SetupProton { proton } => launch::setup_proton(&host, proton.as_deref())?,
    }
    Ok(ExitCode::SUCCESS)
}

fn new_game(name: &str, runner: Runner, exe: &std::path::Path) -> Result<toml_edit::DocumentMut> {
    let mut doc = toml_edit::DocumentMut::new();
    doc["name"] = toml_edit::value(name);
    doc["runner"] = toml_edit::value(runner.to_string());
    doc["exe"] = toml_edit::value(exe.to_str().context("path is not UTF-8")?);
    Ok(doc)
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
    say!("mode: {}", policy.mode);
    if policy.mode == Mode::Off {
        say!("The game has the same access as any program you start.");
        return Ok(());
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
