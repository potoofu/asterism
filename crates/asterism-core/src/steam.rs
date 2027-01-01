//! Reading Steam's library files. Nothing here writes to Steam's directories.

use crate::host::Host;
use crate::launch_options;
use crate::play::Play;
use crate::shortcut;
use crate::source::{Found, Origin, Source, Store};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table, value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub appid: u32,
    pub name: String,
}

/// Games that the Steam client has installed. It also starts them.
pub struct Steam;

impl Source for Steam {
    fn name(&self) -> &'static str {
        "Steam"
    }

    fn about(&self) -> &'static str {
        "Import games that Steam has installed"
    }

    fn note(&self) -> Option<&'static str> {
        Some(
            "Steam starts these games itself, without a sandbox at first. A game's Steam tab has a \
             line for Steam to use gamescope and other settings, and the sandbox. It can also \
             start the game without Steam.",
        )
    }

    fn problem(&self, host: &Host) -> Option<String> {
        libraries(host)
            .is_empty()
            .then(|| "No Steam library found on this computer".into())
    }

    fn games(&self, host: &Host) -> Result<Vec<Found>> {
        let found = installed(host).into_iter().map(|app| Found {
            name: app.name,
            origin: Origin {
                store: Store::Steam,
                id: app.appid.to_string(),
            },
        });
        Ok(found.collect())
    }

    fn describe(&self, game: &Found, file: &mut DocumentMut) -> Result<()> {
        let appid: u32 = game.origin.id.parse().context("not a Steam app ID")?;
        file["runner"] = value("steam");
        file["appid"] = value(i64::from(appid));
        let mut sandbox = Table::new();
        sandbox
            .decor_mut()
            .set_prefix("\n# These games can have a sandbox. It needs a line in Steam.\n");
        sandbox["mode"] = value("off");
        file["sandbox"] = Item::Table(sandbox);
        Ok(())
    }
}

pub fn libraries(host: &Host) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for root in [host.xdg_data.join("Steam"), host.home.join(".steam/root")] {
        let listed = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf"))
            .map(|t| values(&t, "path").into_iter().map(PathBuf::from).collect())
            .unwrap_or_else(|_| Vec::new());
        for lib in std::iter::once(root).chain(listed) {
            if let Ok(lib) = lib.canonicalize()
                && lib.join("steamapps").is_dir()
                && !out.contains(&lib)
            {
                out.push(lib);
            }
        }
    }
    out
}

/// Installed games, without Steam's own runtimes and Proton builds.
pub fn installed(host: &Host) -> Vec<App> {
    let mut apps: Vec<App> = libraries(host)
        .iter()
        .flat_map(|lib| {
            std::fs::read_dir(lib.join("steamapps"))
                .into_iter()
                .flatten()
        })
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_manifest(p))
        .filter_map(|p| parse_manifest(&std::fs::read_to_string(p).ok()?))
        .filter(|a| !is_tool(a))
        .collect();
    apps.sort_by_key(|a| (a.name.to_lowercase(), a.appid));
    apps.dedup_by_key(|a| a.appid);
    apps
}

/// Where Steam installed a game.
pub fn game_folder(host: &Host, appid: u32) -> Result<PathBuf> {
    let folder = libraries(host).into_iter().find_map(|library| {
        let apps = library.join("steamapps");
        let manifest = apps.join(format!("appmanifest_{appid}.acf"));
        let text = std::fs::read_to_string(manifest).ok()?;
        let name = values(&text, "installdir").into_iter().next()?;
        // Only ever a folder in there.
        let common = apps.join("common");
        let folder = common.join(name).canonicalize().ok()?;
        (folder.parent() == Some(&common) && folder.is_dir()).then_some(folder)
    });
    folder.context("Steam has not installed this game")
}

fn is_manifest(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf"))
}

fn is_tool(app: &App) -> bool {
    app.appid == 228980
        || app.name.starts_with("Steam Linux Runtime")
        || app.name == "Proton Experimental"
        || app.name == "Proton Hotfix"
        || app
            .name
            .strip_prefix("Proton ")
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
}

fn parse_manifest(text: &str) -> Option<App> {
    Some(App {
        appid: values(text, "appid").first()?.parse().ok()?,
        name: values(text, "name").first()?.clone(),
    })
}

/// The settings of every account that has used Steam here.
fn account_files(host: &Host) -> Vec<PathBuf> {
    let roots = [host.xdg_data.join("Steam"), host.home.join(".steam/root")];
    let mut roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
    roots.dedup();
    let users = roots
        .iter()
        .filter_map(|root| std::fs::read_dir(root.join("userdata")).ok());
    users
        .flatten()
        .flatten()
        .map(|user| user.path().join("config/localconfig.vdf"))
        .filter(|file| file.is_file())
        .collect()
}

/// What Steam itself counted, per app. Several accounts are added up.
pub fn play_times(host: &Host) -> BTreeMap<u32, Play> {
    let mut out = BTreeMap::new();
    for file in account_files(host) {
        if let Ok(text) = std::fs::read_to_string(file) {
            read_play_times(&text, &mut out);
        }
    }
    out
}

/// The launch options of a game as Steam last saved them, for the account that
/// was used last. Empty if it has none; `None` if no account is known.
///
/// Asterism only ever reads them. Changing them is up to the user, in Steam.
pub fn launch_options(host: &Host, appid: u32) -> Option<String> {
    let changed = |file: &PathBuf| file.metadata().and_then(|m| m.modified()).ok();
    let file = account_files(host).into_iter().max_by_key(changed)?;
    let text = std::fs::read_to_string(file).ok()?;
    Some(read_launch_options(&text, appid).unwrap_or_default())
}

fn read_launch_options(text: &str, appid: u32) -> Option<String> {
    let mut out = None;
    walk(text, |path, key, value| {
        if let [.., steam, apps, id] = path
            && steam.eq_ignore_ascii_case("steam")
            && apps.eq_ignore_ascii_case("apps")
            && *id == appid.to_string()
            && key.eq_ignore_ascii_case("LaunchOptions")
        {
            out = Some(value.to_string());
        }
    });
    out
}

/// Stands for Steam's own command in launch options.
pub(crate) const COMMAND: &str = "%command%";

/// Whether these launch options start the game through Asterism.
pub fn uses_asterism(options: &str) -> bool {
    match (options.find(" steam-run "), options.find(COMMAND)) {
        (Some(ours), Some(command)) => ours < command,
        _ => false,
    }
}

/// The launch options with which a game uses its settings from Asterism. What
/// is already there is kept.
pub fn launch_line(host: &Host, current: &str) -> String {
    let program = shortcut::program(host, "asterism");
    let current = current.trim();
    match (
        line_program(host, current),
        launch_options::asterism(current),
    ) {
        (LineProgram::Missing(_) | LineProgram::Other, Some((_, range))) => {
            let mut line = current.to_string();
            line.replace_range(range, &quote(&program));
            line
        }
        _ => add_asterism(&program, current),
    }
}

/// What the line in a game's launch options starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineProgram {
    /// This Asterism, or there is no line, or it can't be told.
    Fine,
    /// Another copy, which works for as long as it is there.
    Other,
    /// It is gone, so the game can't start.
    Missing(String),
}

pub fn line_program(host: &Host, options: &str) -> LineProgram {
    let find = |program: &str| match program.contains('/') {
        true => Path::new(program).canonicalize().ok(),
        false => host.find_program(program)?.canonicalize().ok(),
    };
    let set = launch_options::asterism(options).filter(|_| uses_asterism(options));
    let Some((program, _)) = set else {
        return LineProgram::Fine;
    };
    match find(&program) {
        None => LineProgram::Missing(program),
        Some(found) => match find(&shortcut::program(host, "asterism")) {
            Some(own) if own != found => LineProgram::Other,
            _ => LineProgram::Fine,
        },
    }
}

/// For a shell, which Steam also hands the line to.
pub(crate) fn quote(program: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/-_.".contains(c);
    match program.chars().all(plain) {
        true => program.to_string(),
        false => format!("'{}'", program.replace('\'', r"'\''")),
    }
}

fn add_asterism(program: &str, current: &str) -> String {
    if uses_asterism(current) {
        return current.into();
    }
    let ours = format!("{} steam-run {COMMAND}", quote(program));
    if current.contains(COMMAND) {
        return current.replacen(COMMAND, &ours, 1);
    }
    // Without the placeholder, they are arguments for the game.
    format!("{ours} {current}").trim_end().into()
}

/// The app ID of the game that Steam is starting with `command`.
pub fn started_app(host: &Host, command: &[OsString]) -> Option<u32> {
    let from_command = || {
        let mut args = command.iter().filter_map(|a| a.to_str());
        args.find_map(|a| a.strip_prefix("AppId="))
    };
    let id = host.var("SteamAppId").or_else(from_command)?;
    // Programs that were added to Steam by hand have 0.
    id.parse().ok().filter(|id| *id != 0)
}

fn read_play_times(text: &str, out: &mut BTreeMap<u32, Play>) {
    walk(text, |path, key, value| {
        let [.., steam, apps, id] = path else { return };
        if !steam.eq_ignore_ascii_case("steam") || !apps.eq_ignore_ascii_case("apps") {
            return;
        }
        let (Ok(id), Ok(number)) = (id.parse::<u32>(), value.parse::<u64>()) else {
            return;
        };
        if key.eq_ignore_ascii_case("playtime") {
            // In minutes.
            out.entry(id).or_default().seconds += number * 60;
        } else if key.eq_ignore_ascii_case("lastplayed") {
            let play = out.entry(id).or_default();
            play.last_played = play.last_played.max(number);
        }
    });
}

/// Every string value stored under `key`, at any depth, in file order.
fn values(text: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    walk(text, |_, k, value| {
        if k.eq_ignore_ascii_case(key) {
            out.push(value.to_string());
        }
    });
    out
}

/// Go through a file in Valve's format, calling `found` with the names of the
/// surrounding sections, the key and the value.
fn walk(text: &str, mut found: impl FnMut(&[String], &str, &str)) {
    let mut path: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => s.extend(chars.next()),
                        c => s.push(c),
                    }
                }
                match pending.take() {
                    Some(key) => found(&path, &key, &s),
                    None => pending = Some(s),
                }
            }
            '{' => path.push(pending.take().unwrap_or_default()),
            '}' => {
                pending = None;
                path.pop();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_values() {
        let vdf = r#""libraryfolders" { "0" { "path" "/a" "apps" { "1" "2" } } "1" { "path" "/b \"q\"" } }"#;
        assert_eq!(values(vdf, "path"), ["/a", "/b \"q\""]);
    }

    #[test]
    fn adds_up_play_times_of_all_accounts() {
        let one = |n: u32| {
            format!(
                r#""U" {{ "Steam" {{ "apps" {{ "400" {{ "LastPlayed" "{n}" "Playtime" "2" }} }} }}
                "other" {{ "apps" {{ "400" {{ "Playtime" "99" }} }} }} }}"#
            )
        };
        let mut out = BTreeMap::new();
        read_play_times(&one(7), &mut out);
        read_play_times(&one(5), &mut out);
        let expected = Play {
            seconds: 240,
            last_played: 7,
            added: 0,
        };
        assert_eq!(out, BTreeMap::from([(400, expected)]));
    }

    #[test]
    fn reads_launch_options_of_the_account_used_last() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        assert_eq!(launch_options(&host, 400), None);
        for (user, options, time) in [("1", "-old", 1000), ("2", r#"A=\"b c\" %command%"#, 2000)] {
            let dir = host.xdg_data.join("Steam/userdata").join(user);
            std::fs::create_dir_all(dir.join("config")).unwrap();
            let file = dir.join("config/localconfig.vdf");
            let text = format!(
                r#""U" {{ "Software" {{ "Valve" {{ "Steam" {{ "apps" {{
                "40" {{ "LaunchOptions" "-no" }} "400" {{ "LaunchOptions" "{options}" }} }} }} }} }} }}"#
            );
            std::fs::write(&file, text).unwrap();
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(time);
            let file = std::fs::File::options().write(true).open(&file).unwrap();
            file.set_modified(time).unwrap();
        }
        assert_eq!(launch_options(&host, 400).unwrap(), r#"A="b c" %command%"#);
        assert_eq!(launch_options(&host, 7).unwrap(), "");
    }

    #[test]
    fn the_line_keeps_what_is_there() {
        let line = |current| add_asterism("asterism", current);
        assert_eq!(line(""), "asterism steam-run %command%");
        assert_eq!(line("-novid"), "asterism steam-run %command% -novid");
        let mixed = line("A=1 mangohud %command% -novid");
        assert_eq!(mixed, "A=1 mangohud asterism steam-run %command% -novid");
        assert_eq!(line(&mixed), mixed);
        assert!(uses_asterism(&mixed) && !uses_asterism("mangohud %command%"));
        assert_eq!(
            add_asterism("/my games/it's", ""),
            r"'/my games/it'\''s' steam-run %command%"
        );
    }

    #[test]
    fn notices_a_line_with_an_old_program() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().display().to_string();
        let env = ["HOME", "XDG_RUNTIME_DIR", "PATH"].map(|k| (k.into(), root.clone()));
        let host = Host::from_env(env.into()).unwrap();
        let add = |name: &str| std::fs::write(tmp.path().join(name), "").unwrap();
        add("asterism");
        add("other copy");
        let check = |options: &str| line_program(&host, options);
        for fine in ["", "-novid", "asterism steam-run %command%"] {
            assert_eq!(check(fine), LineProgram::Fine, "{fine}");
        }
        let other = format!("A=1 '{root}/other copy' steam-run %command% -x");
        assert_eq!(check(&other), LineProgram::Other);
        assert_eq!(
            launch_line(&host, &other),
            "A=1 asterism steam-run %command% -x"
        );
        let gone = "/gone/asterism steam-run gamemoderun %command%";
        assert_eq!(check(gone), LineProgram::Missing("/gone/asterism".into()));
        assert_eq!(
            launch_line(&host, gone),
            "asterism steam-run gamemoderun %command%"
        );
        // Too complicated to change.
        let script = "cd /x; /gone/asterism steam-run %command%";
        assert_eq!(launch_line(&host, script), script);
    }

    #[test]
    fn finds_the_app_that_is_started() {
        let host = |id: Option<&str>| {
            let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.to_string(), "/x".to_string()));
            let id = id.map(|id| ("SteamAppId".to_string(), id.to_string()));
            Host::from_env(env.into_iter().chain(id).collect()).unwrap()
        };
        let command = ["reaper", "SteamLaunch", "AppId=400", "--", "g"].map(OsString::from);
        assert_eq!(started_app(&host(Some("7")), &command), Some(7));
        assert_eq!(started_app(&host(None), &command), Some(400));
        assert_eq!(started_app(&host(Some("0")), &command), None);
        assert_eq!(started_app(&host(None), &[]), None);
    }

    #[test]
    fn a_value_equal_to_the_key_is_not_a_key() {
        assert_eq!(values(r#""x" "name" "name" "Real""#, "name"), ["Real"]);
    }

    #[test]
    fn hides_tools_but_not_games() {
        let app = |name: &str| App {
            appid: 1,
            name: name.into(),
        };
        assert!(is_tool(&app("Proton 9.0")));
        assert!(is_tool(&app("Steam Linux Runtime 4.0")));
        assert!(!is_tool(&app("Proton Pulse")));
    }
}
