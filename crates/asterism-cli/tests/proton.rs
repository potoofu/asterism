//! Which Proton games start with when others are installed.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

/// What it prints, and whether it worked.
fn asterism(home: &Path, args: &[&str]) -> (String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_asterism"))
        .env_clear()
        .env("HOME", home)
        .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
        .env("XDG_RUNTIME_DIR", home)
        .args(args)
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    (String::from_utf8(text).unwrap(), output.status.success())
}

fn install(home: &Path, name: &str) {
    // This folder comes first, so what is installed on this computer doesn't matter.
    let build = home
        .join(".local/share/Steam/compatibilitytools.d")
        .join(name);
    fs::create_dir_all(&build).unwrap();
    for file in ["proton", "toolmanifest.vdf"] {
        fs::write(build.join(file), "").unwrap();
    }
}

/// Start a game with a umu that only tells which build it got.
fn start(home: &Path, id: &str) -> String {
    let (text, worked) = asterism(home, &["run", id, "--mode", "off"]);
    assert!(worked, "{text}");
    let used = text.lines().find_map(|l| l.strip_prefix("used "));
    let used = Path::new(used.unwrap_or_else(|| panic!("{text}")));
    used.file_name().unwrap().to_str().unwrap().into()
}

fn home() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let umu = home.join("umu-run");
    fs::write(&umu, "#!/bin/sh\necho used $PROTONPATH\n").unwrap();
    fs::set_permissions(&umu, fs::Permissions::from_mode(0o755)).unwrap();
    let games = home.join(".config/asterism/games");
    fs::create_dir_all(&games).unwrap();
    fs::create_dir(home.join("game")).unwrap();
    fs::write(home.join("game/g.exe"), "").unwrap();
    for id in ["g", "h"] {
        let text = format!("name='{id}'\nrunner='proton'\nexe='~/game/g.exe'\n");
        fs::write(games.join(format!("{id}.toml")), text).unwrap();
    }
    tmp
}

#[test]
fn a_newer_build_only_changes_games_if_the_user_wants_that() {
    let tmp = home();
    let home = tmp.path();
    // Of several, a new user gets the most recent one.
    install(home, "GE-Proton900-2");
    install(home, "GE-Proton900-1");
    // Looking at what would run saves nothing.
    assert!(asterism(home, &["run", "g", "--mode", "off", "--dry-run"]).1);
    assert!(!home.join(".config/asterism/config.toml").exists());
    assert_eq!(start(home, "g"), "GE-Proton900-2");

    install(home, "GE-Proton900-10");
    assert_eq!(start(home, "g"), "GE-Proton900-2");
    // Also for games that have not started before.
    assert_eq!(start(home, "h"), "GE-Proton900-2");

    assert!(asterism(home, &["proton", "--choose", "latest-ge", "--game", "h"]).1);
    assert_eq!(start(home, "h"), "GE-Proton900-10");
    assert_eq!(start(home, "g"), "GE-Proton900-2");
    assert!(asterism(home, &["proton", "--choose", "latest-ge"]).1);
    install(home, "GE-Proton901-1");
    assert_eq!(start(home, "g"), "GE-Proton901-1");

    // A choice stays, also if it can't be used anymore.
    assert!(asterism(home, &["proton", "--choose", "GE-Proton900-2"]).1);
    fs::remove_dir_all(home.join(".local/share/Steam/compatibilitytools.d/GE-Proton900-2"))
        .unwrap();
    let (text, worked) = asterism(home, &["run", "g", "--mode", "off"]);
    assert!(!worked && text.contains("choose another one"), "{text}");
    assert!(!asterism(home, &["proton", "--choose", "GE-Proton1-1"]).1);
}

#[test]
fn a_default_that_cannot_be_saved_keeps_no_game_from_starting() {
    let tmp = home();
    let home = tmp.path();
    install(home, "GE-Proton900-2");
    let config = home.join(".config/asterism");
    let allow = |mode| fs::set_permissions(&config, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o500);
    let (text, worked) = asterism(home, &["run", "g", "--mode", "off"]);
    allow(0o700);
    assert!(worked && text.contains("used "), "{text}");
    assert!(text.contains("couldn't be saved"), "{text}");
}

/// It happens without a sandbox, so nothing of the build may run.
#[test]
fn setting_up_the_runtime_does_not_run_the_build() {
    let tmp = home();
    let home = tmp.path();
    install(home, "GE-Proton900-2");
    // Like the real one: with this variable, it only looks at the build. It
    // still runs the program that it is given.
    let umu = "#!/bin/sh\necho \"set up for $PROTONPATH\"\necho \"with $*.\"\n\
               [ \"$UMU_NO_PROTON\" = 1 ] || echo \"ran $PROTONPATH\"\n";
    fs::write(home.join("umu-run"), umu).unwrap();
    let set_up = |args: &[&str], name: &str| {
        let (text, worked) = asterism(home, &[&["setup-proton"], args].concat());
        assert!(worked && text.contains("set up for /"), "{text}");
        assert!(text.contains(&format!("{name}\n")), "{text}");
        assert!(text.contains("with true."), "{text}");
        assert!(!text.contains("ran "), "{text}");
    };
    set_up(&[], "GE-Proton900-2");
    // Builds can need different runtimes, so it is for the one that games use.
    install(home, "GE-Proton900-1");
    assert!(asterism(home, &["proton", "--choose", "GE-Proton900-1"]).1);
    set_up(&[], "GE-Proton900-1");
    set_up(&["--proton", "GE-Proton900-2"], "GE-Proton900-2");
}

/// Without a saved default, games used the first build that was found.
#[test]
fn games_that_may_have_a_prefix_keep_their_build() {
    let first = |prepare: &dyn Fn(&Path)| {
        let tmp = home();
        let home = tmp.path();
        // Comes before the newer one, which is in the second folder.
        install(home, "GE-Proton900-1");
        let newer = home.join(".local/share/umu/compatibilitytools/GE-Proton900-2");
        fs::create_dir_all(&newer).unwrap();
        for file in ["proton", "toolmanifest.vdf"] {
            fs::write(newer.join(file), "").unwrap();
        }
        prepare(home);
        start(home, "g")
    };
    let write = |home: &Path, file: &str, text: &str| {
        let file = home.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    };
    let (old, new) = ("GE-Proton900-1", "GE-Proton900-2");
    let data = ".local/share/asterism";
    assert_eq!(first(&|_| {}), new);
    // Only looking at what would run makes an empty folder for the prefix.
    let look = |home: &Path| {
        assert!(asterism(home, &["run", "h", "--mode", "off", "--dry-run"]).1);
        assert!(home.join(data).join("games/h/prefix").is_dir());
    };
    assert_eq!(first(&look), new);
    // Made by an installer or winetricks, which don't count as playing.
    let prefix = format!("{data}/games/h/prefix/version");
    assert_eq!(first(&|home| write(home, &prefix, "11.0-100")), old);
    let time = format!("{data}/playtime/h.toml");
    assert_eq!(first(&|home| write(home, &time, "last_played = 1")), old);
    assert_eq!(first(&|home| write(home, &time, "last_played = ")), old);
    let game = ".config/asterism/games/h.toml";
    assert_eq!(first(&|home| write(home, game, "name = ")), old);
}
