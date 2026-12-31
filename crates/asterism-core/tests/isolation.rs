//! Runs real processes in the real sandbox and checks what they can reach.
//! These fail, rather than skip, when bubblewrap is missing.

use asterism_core::config::{Game, Global};
use asterism_core::host::Host;
use asterism_core::launch::{default_data_dir, plan, plan_installer, plan_steam_command};
use asterism_core::play;
use asterism_core::sandbox::{Permission, SandboxLayer};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct Fixture {
    _tmp: tempfile::TempDir,
    host: Host,
    game_dir: PathBuf,
}

/// A fake home holding a secret, Asterism's config, and one game.
fn fixture() -> Fixture {
    let tmp = tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let home = tmp.path().canonicalize().unwrap().join("home");
    let game_dir = home.join("Games/test");
    fs::create_dir_all(&game_dir).unwrap();
    fs::create_dir_all(home.join(".config/asterism")).unwrap();
    fs::write(home.join("secret"), "hunter2").unwrap();
    let env = [
        ("HOME", home.to_str().unwrap()),
        ("XDG_RUNTIME_DIR", "/run/user/12345"),
        ("PATH", "/usr/local/bin:/usr/bin:/bin"),
        ("API_TOKEN", "hunter2"),
    ];
    let env = env.map(|(k, v)| (k.to_string(), v.to_string())).into();
    Fixture {
        host: Host::from_env(env).unwrap(),
        game_dir,
        _tmp: tmp,
    }
}

impl Fixture {
    fn game(&self, script: &str, extra: &str) -> Game {
        let exe = self.game_dir.join("run.sh");
        write_program(&exe, script);
        let text = format!(
            "name='T'\nrunner='native'\nexe='{}'\n{extra}",
            exe.display()
        );
        Game::parse("test", &text).unwrap()
    }

    /// Run a script as the game; true if it exits with 0.
    fn ok(&self, script: &str, extra: &str) -> bool {
        let game = self.game(script, extra);
        let plan = plan(
            &self.host,
            &Global::default(),
            &game,
            &SandboxLayer::default(),
        )
        .unwrap();
        plan.run().unwrap().success()
    }

    fn plan_error(&self, extra: &str) -> String {
        let game = self.game("true", extra);
        match plan(
            &self.host,
            &Global::default(),
            &game,
            &SandboxLayer::default(),
        ) {
            Ok(_) => panic!("expected an error"),
            Err(e) => format!("{e:#}"),
        }
    }
}

#[test]
fn hides_the_real_home() {
    let f = fixture();
    let secret = f.host.home.join("secret");
    let script = format!("test ! -e '{}'", secret.display());
    assert!(f.ok(&script, ""));
    // Prove that the check can fail: without the sandbox the file is there.
    assert!(!f.ok(&script, "[sandbox]\nmode='off'"));
}

#[test]
fn the_game_keeps_its_files_and_its_private_home() {
    let f = fixture();
    assert!(f.ok("echo save > save.dat && echo cfg > \"$HOME/cfg\"", ""));
    assert!(f.game_dir.join("save.dat").exists());
    assert!(!f.host.home.join("cfg").exists());
    assert!(default_data_dir(&f.host, "test").join("home/cfg").exists());
}

/// Put the game on drive C, like a setup program does.
fn on_drive_c(f: &mut Fixture) -> String {
    let base = f.host.home.join("Games/c");
    f.game_dir = base.join("prefix/drive_c/Foo");
    fs::create_dir_all(&f.game_dir).unwrap();
    let prefix = base.join("prefix");
    let write = format!("[sandbox]\nwrite=['{}']", prefix.display());
    format!("folder='{}'\n{write}", base.display())
}

#[test]
fn a_game_on_drive_c_can_move_folders_into_its_own() {
    let mut f = fixture();
    let extra = on_drive_c(&mut f);
    // `mv` would copy instead, but Wine can't do that for folders.
    let script = "mkdir ../tmp && perl -e 'rename(\"../tmp\", \"new\") or exit 1'";
    assert!(f.ok(script, &extra));
    assert!(f.game_dir.join("new").is_dir());
}

#[test]
fn a_game_cannot_replace_its_own_folder_with_a_link() {
    let mut f = fixture();
    let extra = on_drive_c(&mut f);
    let other = f.host.home.join("other");
    fs::create_dir(&other).unwrap();
    f.game("true", &extra);
    fs::rename(f.game_dir.join("run.sh"), other.join("run.sh")).unwrap();
    fs::remove_dir(&f.game_dir).unwrap();
    symlink(&other, &f.game_dir).unwrap();
    let error = f.plan_error(&extra);
    assert!(error.contains("leads out of"), "{error}");
}

#[test]
fn the_cursor_theme_is_there_but_nothing_next_to_it() {
    let mut f = fixture();
    let icons = f.host.home.join(".local/share/icons");
    for theme in ["mine", "base", "other"] {
        fs::create_dir_all(icons.join(theme).join("cursors")).unwrap();
        fs::write(icons.join(theme).join("cursors/left_ptr"), "x").unwrap();
    }
    let index = "[Icon Theme]\nInherits=base,../../../.ssh\n";
    fs::write(icons.join("mine/index.theme"), index).unwrap();
    fs::create_dir_all(f.host.home.join(".ssh/cursors")).unwrap();
    for (name, value) in [("XCURSOR_THEME", "mine"), ("XCURSOR_SIZE", "24")] {
        f.host.env.insert(name.into(), value.into());
    }
    let script = r#"
        test "$XCURSOR_THEME $XCURSOR_SIZE" = "mine 24" || exit 1
        cd ~/.local/share/icons || exit 1
        test -f mine/index.theme && test -f mine/cursors/left_ptr || exit 1
        test -f base/cursors/left_ptr && test ! -e other || exit 1
        test ! -e ~/.ssh && ! touch mine/cursors/new 2>/dev/null"#;
    assert!(f.ok(script, ""));
    // The second start finds the mount points of the first.
    assert!(f.ok(script, ""));
    let hidden = r#"test -z "$XCURSOR_THEME" && test ! -s ~/.local/share/icons/mine/index.theme"#;
    assert!(f.ok(hidden, "[sandbox]\ndeny=['wayland','x11']"));
}

#[test]
fn asterism_config_is_out_of_reach() {
    let f = fixture();
    let config = f.host.config_dir.join("config.toml");
    f.ok(
        "mkdir -p ~/.config/asterism; echo x > ~/.config/asterism/config.toml",
        "",
    );
    assert!(!config.exists());
}

#[test]
fn environment_secrets_are_dropped() {
    let f = fixture();
    assert!(f.ok("test -z \"$API_TOKEN\"", ""));
}

#[test]
fn network_needs_permission() {
    let f = fixture();
    // Only loopback exists in a fresh network namespace.
    let script = "test \"$(tail -n +3 /proc/net/dev | grep -vc ' *lo:')\" = 0";
    let same_as_host = format!(
        "test \"$(readlink /proc/self/ns/net)\" = '{}'",
        fs::read_link("/proc/self/ns/net").unwrap().display()
    );
    assert!(f.ok(script, ""));
    assert!(!f.ok(&same_as_host, ""));
    assert!(f.ok(&same_as_host, "[sandbox]\nallow=['network']"));
}

#[test]
fn host_processes_are_invisible() {
    let f = fixture();
    let script = format!("test ! -e /proc/{}/root/etc", std::process::id());
    assert!(f.ok(&script, ""));
}

#[test]
fn extra_paths_are_read_only_unless_writable() {
    let f = fixture();
    let shared = f.host.home.join("mods");
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("a"), "").unwrap();
    let script = "test -e ~/mods/a && touch ~/mods/b";
    assert!(!f.ok(script, "[sandbox]\nread=['~/mods']"));
    assert!(!shared.join("b").exists());
    assert!(f.ok(script, "[sandbox]\nwrite=['~/mods']"));
    assert!(shared.join("b").exists());
}

#[test]
fn refuses_write_access_that_would_undo_the_sandbox() {
    let f = fixture();
    for path in ["~", "~/.config", "~/.config/asterism", "/"] {
        let error = f.plan_error(&format!("[sandbox]\nwrite=['{path}']"));
        assert!(error.contains("refusing"), "{path}: {error}");
    }
    // The same goes for an install directory that is too broad.
    let home = f.host.home.display().to_string();
    assert!(f.plan_error(&format!("dir='{home}'")).contains("refusing"));
}

#[test]
fn installers_cannot_change_their_folder() {
    let f = fixture();
    let run = |script: &str| {
        let setup = f.game(script, "");
        let none = SandboxLayer::default();
        let plan = plan_installer(&f.host, &Global::default(), &setup, &none).unwrap();
        plan.run().unwrap().success()
    };
    assert!(run("test -r run.sh && touch ~/installed"));
    assert!(!run("touch changed"));
    assert!(!f.game_dir.join("changed").exists());
}

#[test]
fn installers_run_without_wrappers_and_hooks() {
    let f = fixture();
    let setup = f.game("exit 0", "wrappers=['false']\n[hooks]\npre=['false']");
    let none = SandboxLayer::default();
    let game = plan(&f.host, &Global::default(), &setup, &none).unwrap();
    assert!(game.run().is_err());
    let installer = plan_installer(&f.host, &Global::default(), &setup, &none).unwrap();
    assert!(installer.run().unwrap().success());
    // Installing doesn't count as playing.
    assert_eq!(play::load(&f.host, &setup.id), Default::default());
    assert_eq!(f.history(), "");
}

#[test]
fn counts_play_time() {
    let f = fixture();
    let game = f.game("sleep 1.2", "");
    let plan = plan(&f.host, &Global::default(), &game, &SandboxLayer::default()).unwrap();
    assert!(plan.run().unwrap().success());
    let play = play::load(&f.host, &game.id);
    assert_eq!(play.seconds, 1);
    assert!(play.last_played > 0);
}

impl Fixture {
    fn history(&self) -> String {
        fs::read_to_string(self.host.data_dir.join("history/test.jsonl")).unwrap_or_default()
    }
}

#[test]
fn records_starts() {
    let f = fixture();
    assert!(!f.ok("exit 3", ""));
    let history = f.history();
    let lines: Vec<&str> = history.lines().collect();
    assert_eq!(lines.len(), 2, "{history}");
    assert!(
        lines[0].contains(r#""event":"started""#) && lines[0].contains(r#""profile":"strict""#)
    );
    assert!(lines[1].contains(r#""event":"ended""#) && lines[1].contains(r#""code":3"#));
    assert!(!history.contains("network"));

    // Allowed just once, which the settings don't show.
    let once = SandboxLayer {
        allow: vec![Permission::Network],
        ..Default::default()
    };
    let plan = plan(&f.host, &Global::default(), &f.game("true", ""), &once).unwrap();
    assert!(plan.run().unwrap().success());
    assert!(f.history().contains(r#""permissions":["network","#));
}

#[test]
fn games_start_even_if_that_cannot_be_recorded() {
    let f = fixture();
    fs::create_dir_all(&f.host.data_dir).unwrap();
    fs::write(f.host.data_dir.join("history"), "not a folder").unwrap();
    assert!(f.ok("true", ""));
}

#[test]
fn a_launcher_may_exit_before_its_game() {
    let f = fixture();
    // Like many launchers: start the game detached, then exit.
    let script = "setsid sh -c 'sleep 1; echo played > result' >/dev/null 2>&1 &\nexit 3";
    let game = f.game(script, "");
    let plan = plan(&f.host, &Global::default(), &game, &SandboxLayer::default()).unwrap();
    assert_eq!(plan.run().unwrap().code(), Some(3));
    assert!(f.game_dir.join("result").exists());
}

#[test]
fn background_helpers_do_not_keep_a_game_running() {
    let f = fixture();
    fs::copy("/usr/bin/sleep", f.game_dir.join("dbus-daemon")).unwrap();
    let start = std::time::Instant::now();
    assert!(f.ok("./dbus-daemon 30 &", ""));
    assert!(start.elapsed().as_secs() < 10);
}

#[test]
fn stopping_ends_everything_in_the_sandbox() {
    let f = fixture();
    // A background process keeps writing; it has to end as well.
    let script = "(while :; do date +%N > beat; sleep 0.05; done) & sleep 60";
    let game = f.game(script, "");
    let plan = plan(&f.host, &Global::default(), &game, &SandboxLayer::default()).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let pause = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    std::thread::scope(|s| {
        let running = s.spawn(|| plan.run_until(&stop).unwrap());
        pause(500);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!running.join().unwrap().success());
    });
    assert!(f.history().contains(r#""stopped":true"#));
    pause(200);
    let beat = || fs::read_to_string(f.game_dir.join("beat")).unwrap();
    let last = beat();
    pause(300);
    assert_eq!(beat(), last);
}

#[test]
fn refuses_a_home_or_prefix_the_game_redirected() {
    let f = fixture();
    let ssh = f.host.home.join(".ssh");
    fs::create_dir(&ssh).unwrap();
    // Home inside the game's own folder, which the game can change.
    let extra = format!("folder='{}'", f.game_dir.display());
    assert!(f.ok("touch ~/saved", &extra));
    fs::remove_dir_all(f.game_dir.join("home")).unwrap();
    symlink(&ssh, f.game_dir.join("home")).unwrap();
    assert!(f.plan_error(&extra).contains("leads out of"));
    // The same through an extra folder.
    symlink(&ssh, f.game_dir.join("mods")).unwrap();
    let extra = format!("[sandbox]\nread=['{}/mods']", f.game_dir.display());
    assert!(f.plan_error(&extra).contains("leads out of"));
}

#[test]
fn refuses_planted_symlinks() {
    let f = fixture();
    let private = default_data_dir(&f.host, "test").join("home");
    fs::create_dir_all(&private).unwrap();
    symlink("/oldroot/tmp", private.join("Games")).unwrap();
    assert!(f.plan_error("").contains("symlink"));
}

#[test]
fn exit_codes_pass_through() {
    let f = fixture();
    let game = f.game("exit 7", "");
    let plan = plan(&f.host, &Global::default(), &game, &SandboxLayer::default()).unwrap();
    assert_eq!(plan.run().unwrap().code(), Some(7));
}

const STEAM_SANDBOX: &str = "[sandbox]\nmode='strict'\nallow=['network']";

fn steam_game(extra: &str) -> Game {
    Game::parse("s", &format!("name='S'\nrunner='steam'\nappid=7\n{extra}")).unwrap()
}

/// Write a program that prints and does whatever `script` says.
fn write_program(path: &std::path::Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Another process writes it. If this one did, what other tests start at
    // the same time could inherit the open file, and Linux doesn't run files
    // that are open for writing.
    let write = r#"printf '#!/bin/sh\n%s\n' "$2" >"$1" && chmod 755 "$1""#;
    let mut command = std::process::Command::new("sh");
    let command = command.args(["-c", write, "sh"]).arg(path).arg(script);
    assert!(command.status().unwrap().success());
}

#[test]
fn steam_games_never_pretend_to_be_sandboxed() {
    let mut f = fixture();
    let error = |f: &Fixture, extra: &str, once: SandboxLayer| {
        let plan = plan(&f.host, &Global::default(), &steam_game(extra), &once);
        format!("{:#}", plan.unwrap_err())
    };
    let none = SandboxLayer::default;
    // Steam would start it without Asterism.
    assert!(error(&f, "", none()).contains("launch options"));
    assert!(error(&f, STEAM_SANDBOX, none()).contains("launch options"));
    // Steam doesn't hear about options for a single start.
    let once = SandboxLayer {
        mode: Some(asterism_core::sandbox::Mode::Relaxed),
        ..none()
    };
    assert!(error(&f, "[sandbox]\nmode='off'", once).contains("just once"));

    // With the line, Steam may start it.
    let bin = f.host.home.join("bin");
    write_program(&bin.join("asterism"), "");
    write_program(&bin.join("steam"), "");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    f.host.env.insert("PATH".into(), path);
    let config = f.host.xdg_data.join("Steam/userdata/1/config");
    fs::create_dir_all(&config).unwrap();
    let line = format!("{}/asterism steam-run %command%", bin.display());
    let options = format!(
        r#""UserLocalConfigStore" {{ "Software" {{ "Valve" {{ "Steam" {{ "apps" {{ "7" {{
        "LaunchOptions" "{line}" }} }} }} }} }} }}"#
    );
    fs::write(config.join("localconfig.vdf"), options).unwrap();
    let game = steam_game(STEAM_SANDBOX);
    plan(&f.host, &Global::default(), &game, &none()).unwrap();
}

/// What Steam has on the disk and in its environment when it starts a game.
fn steam_fixture() -> Fixture {
    let mut f = fixture();
    let steam = f.host.xdg_data.join("Steam");
    let apps = steam.join("steamapps");
    for folder in [
        "linux64",
        "config",
        "steamapps/common/Game",
        "steamapps/compatdata/7",
    ] {
        fs::create_dir_all(steam.join(folder)).unwrap();
    }
    fs::write(steam.join("linux64/steamclient.so"), "").unwrap();
    fs::write(steam.join("config/config.vdf"), "hunter2").unwrap();
    let dot_steam = f.host.home.join(".steam");
    fs::create_dir(&dot_steam).unwrap();
    symlink(&steam, dot_steam.join("root")).unwrap();
    symlink(steam.join("linux64"), dot_steam.join("sdk64")).unwrap();
    fs::write(dot_steam.join("steam.pipe"), "").unwrap();
    write_program(&steam.join("reaper"), "shift 3\n\"$@\"");
    // Runs the "game", which is its second argument.
    write_program(&apps.join("common/Proton/proton"), "exec sh \"$2\"");
    let root = dot_steam.join("root");
    for (name, path) in [
        ("INSTALL_PATH", "steamapps/common/Game"),
        ("DATA_PATH", "steamapps/compatdata/7"),
        ("TOOL_PATHS", "steamapps/common/Proton"),
        ("CLIENT_INSTALL_PATH", ""),
    ] {
        let path = root.join(path).display().to_string();
        f.host.env.insert(format!("STEAM_COMPAT_{name}"), path);
    }
    f.host.env.insert("LD_PRELOAD".into(), "overlay.so".into());
    f.game_dir = apps.join("common/Game");
    f
}

impl Fixture {
    /// Have "Steam" start a script; true if it exits with 0.
    fn ok_in_steam(&self, script: &str, extra: &str) -> bool {
        let program = self.game_dir.join("game.sh");
        fs::write(&program, script).unwrap();
        let root = self.host.home.join(".steam/root");
        let proton = root.join("steamapps/common/Proton/proton");
        let command = [
            root.join("reaper").into_os_string(),
            "SteamLaunch".into(),
            "AppId=7".into(),
            "--".into(),
            proton.into_os_string(),
            "waitforexitandrun".into(),
            program.into_os_string(),
        ];
        let global = Global::default();
        let game = steam_game(extra);
        let cwd = self.game_dir.clone();
        let plan = plan_steam_command(&self.host, &global, &game, command.into(), cwd, "".as_ref())
            .unwrap();
        plan.run().unwrap().success()
    }
}

#[test]
fn steam_games_can_run_in_the_sandbox() {
    let f = steam_fixture();
    let ok = |script: &str| f.ok_in_steam(script, STEAM_SANDBOX);
    // It gets its own files, its prefix and the client's libraries.
    assert!(ok("touch save ../../compatdata/7/pfx.lock"));
    assert!(f.game_dir.join("save").exists());
    let prefix = f.host.xdg_data.join("Steam/steamapps/compatdata/7");
    assert!(prefix.join("pfx.lock").exists());
    // Steam has chosen the build.
    let history = fs::read_to_string(f.host.data_dir.join("history/s.jsonl")).unwrap();
    assert!(history.contains(r#""proton":"Proton""#), "{history}");
    assert!(ok("test -e ~/.steam/sdk64/steamclient.so"));
    assert!(ok(
        "test \"$STEAM_COMPAT_INSTALL_PATH\" -a -z \"$LD_PRELOAD\""
    ));
    // Nothing else.
    for hidden in [
        "secret",
        ".steam/steam.pipe",
        ".steam/root/config",
        ".steam/root/reaper",
    ] {
        let script = format!("test ! -e '{}'", f.host.home.join(hidden).display());
        assert!(ok(&script), "{hidden}");
        // Prove that the check can fail.
        assert!(!f.ok_in_steam(&script, "[sandbox]\nmode='off'"), "{hidden}");
    }
}

#[test]
fn steam_games_cannot_change_what_others_run() {
    let f = steam_fixture();
    let proton = f.host.xdg_data.join("Steam/steamapps/common/Proton");
    let script = "cd ../Proton && touch dist.lock && echo bad > proton";
    assert!(f.ok_in_steam(script, STEAM_SANDBOX));
    assert!(!proton.join("dist.lock").exists());
    assert!(
        fs::read_to_string(proton.join("proton"))
            .unwrap()
            .contains("exec")
    );
    let script = "! touch ~/.steam/sdk64/new";
    assert!(f.ok_in_steam(script, STEAM_SANDBOX));
}

#[test]
fn native_steam_games_use_shared_saves() {
    let mut f = steam_fixture();
    fs::write(f.host.home.join(".steam/steam.pid"), "1").unwrap();
    f.host.env.remove("STEAM_COMPAT_TOOL_PATHS");
    f.host.env.remove("STEAM_COMPAT_DATA_PATH");
    let saves = f.host.home.join(".local/share/G");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("old"), "").unwrap();
    write_program(
        &f.game_dir.join("run.sh"),
        "test -e ~/.steam/steam.pid && test -e ~/.local/share/G/old && touch ~/.local/share/G/new",
    );
    let start = |extra: &str| {
        let steam = f.host.xdg_data.join("Steam");
        let command = [
            steam.join("reaper").into_os_string(),
            "SteamLaunch".into(),
            "AppId=7".into(),
            "--".into(),
            f.game_dir.join("run.sh").into_os_string(),
        ];
        let (global, cwd) = (Global::default(), f.game_dir.clone());
        let game = steam_game(&format!("{STEAM_SANDBOX}\n{extra}"));
        let plan = plan_steam_command(&f.host, &global, &game, command.into(), cwd, "".as_ref());
        plan.unwrap().run().unwrap().success()
    };
    assert!(!start(""));
    assert!(start("write=['~/.local/share/G']"));
    assert!(saves.join("new").exists());
}

#[test]
fn steam_can_follow_its_games() {
    let f = steam_fixture();
    // Steam looks for the process ID that the game tells it.
    let same = fs::read_link("/proc/self/ns/pid").unwrap();
    let script = format!(
        "test \"$(readlink /proc/self/ns/pid)\" = '{}'",
        same.display()
    );
    assert!(f.ok_in_steam(&script, STEAM_SANDBOX));
    // So other processes are visible, but nothing in them.
    let mut other = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let proc = format!("/proc/{}", other.id());
    assert!(f.ok_in_steam(&format!("test -e {proc}"), STEAM_SANDBOX));
    for hidden in ["environ", "root/etc/passwd", "cwd/.", "mem", "fd/0", "maps"] {
        let script = format!("head -c1 {proc}/{hidden} >/dev/null 2>&1");
        assert!(!f.ok_in_steam(&script, STEAM_SANDBOX), "{hidden}");
    }
    let script = format!("cat {proc}/environ >/dev/null");
    let readable = f.ok_in_steam(&script, "[sandbox]\nmode='off'");
    other.kill().unwrap();
    other.wait().unwrap();
    // Prove that the check can fail.
    assert!(readable);
}

#[test]
fn steam_games_keep_a_private_home() {
    let f = steam_fixture();
    // The second start finds the links and folders of the first one.
    assert!(f.ok_in_steam("touch ~/cfg", STEAM_SANDBOX));
    assert!(f.ok_in_steam("test -e ~/cfg", STEAM_SANDBOX));
    assert!(!f.host.home.join("cfg").exists());
}

/// Put a script called `name` first in the `PATH` of a new fixture.
fn with_program(name: &str, script: &str) -> Fixture {
    let mut f = fixture();
    let bin = f.host.home.join("bin");
    write_program(&bin.join(name), script);
    let env = [
        ("HOME", f.host.home.display().to_string()),
        ("XDG_RUNTIME_DIR", "/run/user/12345".into()),
        ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
    ];
    f.host = Host::from_env(env.map(|(k, v)| (k.to_string(), v)).into()).unwrap();
    f
}

#[test]
fn records_the_wine_or_proton_that_really_ran() {
    let start = |f: &Fixture, text: &str| {
        let exe = f.game_dir.join("g.exe");
        fs::write(&exe, "").unwrap();
        let text = format!("name='T'\nexe='{}'\n{text}", exe.display());
        let game = Game::parse("test", &text).unwrap();
        let plan = plan(&f.host, &Global::default(), &game, &SandboxLayer::default()).unwrap();
        assert!(plan.run().unwrap().success());
        f.history().lines().rev().nth(1).unwrap().to_string()
    };
    let f = with_program("wine", "test \"$1\" != --version || echo wine-11.23");
    let line = start(&f, "runner='wine'\n[sandbox]\nmode='off'");
    assert!(line.contains(r#""wine":"wine-11.23""#), "{line}");
    assert!(!line.contains("proton") && !line.contains("umu"), "{line}");

    let f = with_program("umu-run", "exit 0");
    for name in ["One", "Two"] {
        let build = f.host.home.join(name);
        write_program(&build.join("proton"), "exit 0");
        fs::write(build.join("version"), format!("1 {name}-1")).unwrap();
    }
    let home = f.host.home.display();
    let game = format!("runner='proton'\nproton='{home}/One'\numu_id='umu-7'\n");
    let line = start(&f, &format!("{game}[sandbox]\nmode='off'"));
    assert!(
        line.contains(r#""proton":"One","proton_version":"One-1""#),
        "{line}"
    );
    assert!(
        line.contains(r#""umu_id":"umu-7""#) && !line.contains("wine"),
        "{line}"
    );
    // Variables set by hand win, so umu gets this one.
    let by_hand = format!("env={{PROTONPATH='{home}/Two', GAMEID='umu-8'}}");
    let line = start(&f, &format!("{game}{by_hand}\n[sandbox]\nmode='off'"));
    assert!(
        line.contains(r#""proton":"Two","proton_version":"Two-1""#),
        "{line}"
    );
    assert!(line.contains(r#""umu_id":"umu-8""#), "{line}");
}

#[test]
fn a_locale_reaches_the_game_only_if_it_is_installed() {
    let list = "printf 'locale: ja_JP.utf8 archive: /x\\n language | Japanese\\n'";
    let f = with_program("locale", list);
    assert!(f.ok(
        "test \"$LC_ALL,$HOST_LC_ALL,$LANG,$LANGUAGE\" = ja_JP.UTF-8,ja_JP.UTF-8,ja_JP.UTF-8,",
        "locale='ja_JP.UTF-8'"
    ));
    // Variables set by hand win.
    let both = "locale='ja_JP.UTF-8'\nenv={LC_ALL='C'}";
    assert!(f.ok("test \"$LC_ALL,$HOST_LC_ALL\" = C,C", both));
    let zone = "timezone='Asia/Tokyo'";
    assert!(f.ok("test \"$(date +%z)\" = +0900", zone));
    assert!(
        f.plan_error("timezone='Asia/Nowhere'")
            .contains("no time zone")
    );
    assert!(
        f.plan_error("locale='xx_XX.UTF-8'")
            .contains("not installed")
    );
}

#[test]
fn gamemode_is_requested_from_outside_the_sandbox() {
    let f = with_program("gamemoded", "echo \"$1\" > \"$(dirname \"$0\")/request\"");
    assert!(f.ok(
        "test -z \"$DBUS_SESSION_BUS_ADDRESS$LD_PRELOAD\"",
        "gamemode=true"
    ));
    let request = fs::read_to_string(f.host.home.join("bin/request")).unwrap();
    let pid = request.trim().strip_prefix("-r").unwrap();
    assert!(pid.parse::<u32>().is_ok(), "{request}");
}

#[test]
fn a_failing_gamemode_does_not_stop_the_game() {
    let f = with_program("gamemoded", "exit 1");
    assert!(f.ok("true", "gamemode=true"));
}

#[test]
fn gamescope_gets_its_arguments_and_the_game() {
    let f = with_program(
        "gamescope",
        "echo \"$@\" > \"$(dirname \"$0\")/args\"\nwhile [ \"$1\" != -- ]; do shift; done; shift; \"$@\"",
    );
    let settings = "[gamescope]\nenabled=true\noutput='1920x1080'\nfps=60\n";
    let off = format!("{settings}[sandbox]\nmode='off'");
    assert!(f.ok("touch started", &off));
    assert!(f.game_dir.join("started").exists());
    let args = fs::read_to_string(f.host.home.join("bin/args")).unwrap();
    let expected = "-W 1920 -H 1080 -r 60 --framerate-limit 60 -f -- ";
    assert!(args.starts_with(expected), "{args}");
    // The sandbox would hide this one, and gamescope has to draw.
    assert!(f.plan_error(settings).contains("outside /usr"));
    let denied = format!("{settings}[sandbox]\ndeny=['gpu']");
    assert!(f.plan_error(&denied).contains("gpu"));
}

/// Uses the real thing: cargo test -- --ignored
#[test]
#[ignore = "needs gamescope and a GPU"]
fn a_launcher_may_exit_early_inside_gamescope() {
    let f = fixture();
    let settings = "[gamescope]\nenabled=true\nargs=['--backend','headless']\n\
                    [sandbox]\ndeny=['x11']";
    assert!(f.ok("(sleep 2; touch done) >/dev/null 2>&1 &", settings));
    assert!(f.game_dir.join("done").exists());
}
