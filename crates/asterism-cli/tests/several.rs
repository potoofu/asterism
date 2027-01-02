//! Commands that take several games, and those for tags.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A home with the games a, b and c.
fn home() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(games(tmp.path())).unwrap();
    for id in ["a", "b", "c"] {
        let text = format!("name='{id}'\nrunner='native'\nexe='/g'\n");
        fs::write(games(tmp.path()).join(format!("{id}.toml")), text).unwrap();
    }
    tmp
}

fn games(home: &Path) -> PathBuf {
    home.join(".config/asterism/games")
}

fn left(home: &Path) -> Vec<String> {
    let files = fs::read_dir(games(home)).unwrap();
    let names = files.map(|f| f.unwrap().path().file_stem().unwrap().to_owned());
    let mut names: Vec<_> = names.map(|n| n.into_string().unwrap()).collect();
    names.sort();
    names
}

/// Whether it worked, and everything it printed.
fn asterism(home: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_asterism"))
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", home)
        .args(args)
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8(text).unwrap())
}

#[test]
fn naming_a_game_twice_is_fine() {
    let tmp = home();
    let (worked, text) = asterism(tmp.path(), &["remove", "a", "a", "b"]);
    assert!(worked, "{text}");
    assert_eq!(left(tmp.path()), ["c"]);
    let (_, text) = asterism(tmp.path(), &["tag", "c", "c", "--add", "x"]);
    assert_eq!(text, "x\n");
}

#[test]
fn an_interrupted_move_is_only_given_up_for_a_single_game() {
    let tmp = home();
    let record = tmp.path().join(".local/share/asterism/moves/b.json");
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(&record, "{}").unwrap();
    let (worked, text) = asterism(tmp.path(), &["remove", "a", "b"]);
    assert!(!worked && text.contains("asterism gather b"), "{text}");
    assert!(record.exists());
    // Nothing is removed before all of them were checked.
    assert_eq!(left(tmp.path()), ["a", "b", "c"]);
    // This is the way out if the files can't be put back.
    let (worked, text) = asterism(tmp.path(), &["remove", "b"]);
    assert!(worked, "{text}");
    assert!(!record.exists());
}

#[test]
fn taking_off_a_mistyped_tag_creates_none() {
    let tmp = home();
    asterism(tmp.path(), &["tag", "a", "--add", "RPG"]);
    let (worked, _) = asterism(tmp.path(), &["tag", "a", "b", "--remove", "typo"]);
    assert!(worked);
    let config = tmp.path().join(".config/asterism/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    assert!(text.contains("RPG") && !text.contains("typo"), "{text}");
    // One that a game had stays available.
    asterism(tmp.path(), &["tag", "a", "b", "--remove", "rpg"]);
    let text = fs::read_to_string(&config).unwrap();
    assert!(text.contains("RPG") && !text.contains("rpg"), "{text}");
}

#[test]
fn tags_can_be_arranged() {
    let tmp = home();
    let run = |args: &[&str]| asterism(tmp.path(), args);
    run(&["tag", "a", "b", "--add", "rpg"]);
    run(&["tag", "a", "--add", "co-op", "--add", "finished"]);
    let (worked, text) = run(&["tags"]);
    assert!(worked);
    assert_eq!(text, "co-op (1)\nfinished (1)\nrpg (2)\n");

    run(&["tags", "RPG", "--category", "Genre", "--icon", "sword"]);
    run(&["tags", "finished", "--up"]);
    let (_, text) = run(&["tags", "co-op", "--category", "Who"]);
    assert_eq!(
        text,
        "finished (1)\nGenre:\n  rpg (2, sword)\nWho:\n  co-op (1)\n"
    );
    run(&["category", "Who", "--up", "--rename", "Players"]);
    let (_, text) = run(&["category", "genre", "--remove"]);
    assert_eq!(
        text,
        "finished (1)\nrpg (2, sword)\nPlayers:\n  co-op (1)\n"
    );
    let (_, text) = run(&["category", "Players", "--rename", "Who", "--single", "on"]);
    assert!(
        text.ends_with("Who (one at a time):\n  co-op (1)\n"),
        "{text}"
    );
    let (_, text) = run(&["category", "who", "--rename", "Players", "--single", "off"]);
    assert!(text.ends_with("Players:\n  co-op (1)\n"), "{text}");
    // If one part is wrong, the others are not done either.
    let (_, before) = run(&["tags"]);
    for wrong in [
        &["tags", "finished", "--icon", "star", "--category", "a,b"][..],
        &["category", "Players", "--up", "--rename", "a,b"],
        &["tag", "a", "--add", "new", "--add", "a,b"],
        &["tag", "a", "--add", "new", "--remove", "a,b"],
    ] {
        let (worked, text) = run(wrong);
        assert!(!worked, "{wrong:?}: {text}");
        assert_eq!(run(&["tags"]).1, before, "{wrong:?}");
    }
    for wrong in [
        &["tags", "typo", "--up"][..],
        &["tags", "rpg", "--icon", "typo.png"],
        &["tags", "--up"],
        &["category", "typo", "--remove"],
    ] {
        let (worked, text) = run(wrong);
        assert!(!worked, "{wrong:?}: {text}");
    }
}
