# Asterism

A small game launcher for Linux, sandboxed by default. Rust, GTK4/libadwaita. This file only has
what the code doesn't show; features and settings are in `docs/`.

## Layout

- `crates/asterism-core`: everything that isn't display. Nothing here may depend on GTK.
- `crates/asterism-cli`: the program `asterism`. What the app can do should also work here.
- `crates/asterism-gui`: the program `asterism-gui`. Slow work goes through `Window::work` or
  `gio::spawn_blocking`, never on the main thread.
- `crates/asterism-login`: the optional login window, which needs WebKitGTK.

## Checks

    cargo fmt --check
    cargo clippy --locked --workspace --all-targets --features asterism-login/window -- -D warnings
    cargo test --locked --workspace --features asterism-login/window

Never test with the real library: set `HOME` and `XDG_RUNTIME_DIR` to an empty folder, and unset
`XDG_CONFIG_HOME` and `XDG_DATA_HOME`, which would still lead to the real one. A real Proton start
needs a display, or it hangs.

## Decisions

- **The sandbox is the point.** If it can't be set up, the game doesn't start. Games have no
  network until the user allows it.
- **Games are not trusted.** They can write to their own folder, prefix and private home, so
  anything there can be a link that leads elsewhere. Look with `symlink_metadata`, and never follow
  links when copying, restoring or deleting.
- **Other launchers stay untouched.** Never change files of Steam or Lutris unless the user has
  turned that on. Steam launch options are shown for copying, never written.
- **Go online only for what the user does or has turned on,** and send no more than needed. Look
  things up locally if possible.
- **A new Proton never becomes the default by itself,** because it changes the prefixes.
- **Tags instead of new kinds of groups.** Favorites, or playing and finished, are tags. If tags
  can't do something, extend them.
- **Changing several games at once never deletes their files.** That is only on a game's own page,
  where it shows what has saves.
- **Guesses are suggestions.** The user confirms them, for example folders that may have saves.

## Mistakes that happened before

- **Reading before locking.** To change a list or setting, take the lock, read, change and write,
  all while holding it. Locking only the write loses changes made at the same time.
  `lock::wait` can be taken again by the same thread; `launch::lock_out` can't, so whoever holds
  it calls the `_locked` functions.
- **Assuming that files are intact.** Before anything replaces or deletes saves, check that what
  replaces them is complete. Size and date don't prove that a file is the same.
- **Treating "can't read" as "not there".** Only `ErrorKind::NotFound` means that. Empty, missing
  and unreadable are three different things.
- **Hiding errors in the terminal.** Nobody sees `eprintln!` in the app. If it matters to the user,
  return the error or show it. A failed precaution, such as a backup, must be visible, and the
  user needs a way to go on.
- **Claiming what wasn't checked.** Only say "there is a backup" if there is one.
- **Fixing one case.** After a bug, search the rest of the code for the same pattern. Before
  using a function in a new place, check that its assumptions hold there.

## Code that can lose files

This is about `backup`, `prefix`, `delete`, `gather`, `addons` and `library`.

1. Write a test that fails first.
2. Test what goes wrong as well: a missing, damaged or unreadable file, an empty folder, a full or
   missing drive, a link in the way, two changes at once, and being stopped in the middle.
3. Copy next to the target, then rename. Delete last.
4. Before a release, try to break it in a throwaway home, with the real program.

## Style

- Simple Rust that somebody new to it can read: no clever generics or macros, few dependencies.
- Comments are short, in plain English, and say why.
- Texts for users have no jargon, and say what to do next.
- Commit messages are one sentence, like "Tell when a download from GOG has no checksum".
- Update `docs/` together with the behavior. Making a release: `docs/releasing.md`.
