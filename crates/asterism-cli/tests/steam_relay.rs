//! Starts a game like Steam does, with the real program and the real sandbox.

use std::fs;
use std::path::Path;
use std::process::Command;

fn write_program(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Another process writes it. If this one did, what other tests start at
    // the same time could inherit the open file, and Linux doesn't run files
    // that are open for writing.
    let write = r#"printf '#!/bin/sh\n%s\n' "$2" >"$1" && chmod 755 "$1""#;
    let mut command = Command::new("sh");
    let command = command.args(["-c", write, "sh"]).arg(path).arg(script);
    assert!(command.status().unwrap().success());
}

/// Have "Steam" start a script; true if it exits with 0.
fn ok(script: &str, sandbox: &str) -> bool {
    let tmp = tempfile::Builder::new()
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let home = tmp.path().canonicalize().unwrap();
    // Not in there, because the path of a socket has to be short.
    let run = tempfile::tempdir_in("/tmp").unwrap();
    let games = home.join(".config/asterism/games");
    fs::create_dir_all(&games).unwrap();
    let text = format!("name='S'\nrunner='steam'\nappid=7\n[sandbox]\n{sandbox}");
    fs::write(games.join("s.toml"), text).unwrap();
    for folder in ["client", "prefix"] {
        fs::create_dir(home.join(folder)).unwrap();
    }
    write_program(&home.join("reaper"), "shift 3\n\"$@\"");
    write_program(&home.join("tool/proton"), "exec sh \"$1\"");
    write_program(&home.join("game/game.sh"), script);
    let status = Command::new(env!("CARGO_BIN_EXE_asterism"))
        .arg("steam-run")
        .arg(home.join("reaper"))
        .args(["SteamLaunch", "AppId=7", "--"])
        .args([home.join("tool/proton"), home.join("game/game.sh")])
        .current_dir(home.join("game"))
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", run.path())
        .env("STEAM_COMPAT_INSTALL_PATH", home.join("game"))
        .env("STEAM_COMPAT_DATA_PATH", home.join("prefix"))
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", home.join("client"))
        .env("STEAM_COMPAT_TOOL_PATHS", home.join("tool"))
        .status()
        .unwrap();
    let left = fs::read_dir(run.path().join("asterism"))
        .into_iter()
        .flatten();
    assert_eq!(left.count(), 0, "the socket should be gone");
    status.success()
}

#[test]
fn only_steams_port_exists_without_network() {
    // 57343 in hexadecimal, listening.
    let port = "grep -q '0100007F:DFFF 00000000:0000 0A' /proc/net/tcp";
    let no_network = "test \"$(tail -n +3 /proc/net/dev | grep -vc ' *lo:')\" = 0";
    assert!(ok(&format!("{port} && {no_network}"), "mode='strict'"));
    assert!(!ok(no_network, "mode='relaxed'"));
}

#[test]
fn shows_that_steam_is_always_allowed() {
    let tmp = tempfile::tempdir().unwrap();
    let games = tmp.path().join(".config/asterism/games");
    fs::create_dir_all(&games).unwrap();
    let show = |runner: &str| {
        let text = format!("name='S'\n{runner}\n[sandbox]\nmode='strict'");
        fs::write(games.join("s.toml"), text).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_asterism"))
            .args(["sandbox", "s"])
            .env_clear()
            .env("HOME", tmp.path())
            .env("XDG_RUNTIME_DIR", tmp.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let line = "steam        always allowed";
    assert!(show("runner='steam'\nappid=7").contains(line));
    assert!(!show("runner='native'\nexe='/x'").contains(line));
}
