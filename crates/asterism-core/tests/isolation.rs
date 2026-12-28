//! Runs real processes in the real sandbox and checks what they can reach.
//! These fail, rather than skip, when bubblewrap is missing.

use asterism_core::config::{Game, Global};
use asterism_core::host::Host;
use asterism_core::launch::{default_data_dir, plan, plan_installer};
use asterism_core::play;
use asterism_core::sandbox::SandboxLayer;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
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
        fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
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

#[test]
fn steam_games_never_pretend_to_be_sandboxed() {
    let f = fixture();
    let game = Game::parse("s", "name='S'\nrunner='steam'\nappid=1").unwrap();
    let result = plan(&f.host, &Global::default(), &game, &SandboxLayer::default());
    assert!(result.unwrap_err().to_string().contains("cannot sandbox"));
}

/// Put a script called `name` first in the `PATH` of a new fixture.
fn with_program(name: &str, script: &str) -> Fixture {
    let mut f = fixture();
    let bin = f.host.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let program = bin.join(name);
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let env = [
        ("HOME", f.host.home.display().to_string()),
        ("XDG_RUNTIME_DIR", "/run/user/12345".into()),
        ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
    ];
    f.host = Host::from_env(env.map(|(k, v)| (k.to_string(), v)).into()).unwrap();
    f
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
    assert!(args.starts_with("-W 1920 -H 1080 -r 60 -f -- "), "{args}");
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
