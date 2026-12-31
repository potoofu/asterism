//! Several copies of the program change the library at the same time.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn asterism(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_asterism"));
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", home)
        .stdout(Stdio::null());
    command
}

#[test]
fn no_change_gets_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config = home.join(".config/asterism");
    fs::create_dir_all(config.join("games")).unwrap();
    let game = config.join("games/g.toml");
    fs::write(&game, "name='G'\nrunner='native'\nexe='/g'\n").unwrap();

    let tags: Vec<String> = (10..34).map(|n| format!("tag{n}")).collect();
    let started: Vec<_> = tags
        .iter()
        .map(|tag| asterism(home).args(["tag", "g", "--add", tag]).spawn())
        .collect();
    for child in started {
        assert!(child.unwrap().wait().unwrap().success());
    }
    for file in [game, config.join("config.toml")] {
        let text = fs::read_to_string(&file).unwrap();
        let missing: Vec<_> = tags.iter().filter(|t| !text.contains(*t)).collect();
        assert!(missing.is_empty(), "{} lacks {missing:?}", file.display());
    }
}

#[test]
fn concurrent_save_folders_are_all_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let config = home.join(".config/asterism/games");
    fs::create_dir_all(&config).unwrap();
    let game = config.join("g.toml");
    fs::write(&game, "name='G'\nrunner='native'\nexe='~/game/g'\n").unwrap();
    let folders: Vec<_> = (10..34).map(|n| format!("slot{n}")).collect();
    let children: Vec<_> = folders
        .iter()
        .map(|name| {
            let path = home.join("game").join(name);
            fs::create_dir_all(&path).unwrap();
            asterism(home)
                .args(["backup", "g", "--list", "--add"])
                .arg(path)
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let text = fs::read_to_string(game).unwrap();
    for folder in folders {
        assert!(text.contains(&folder), "{folder} missing from {text}");
    }
}
