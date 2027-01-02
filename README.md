<div align="center">

<img src="crates/asterism-gui/data/banner.svg" width="570" alt="Asterism">

**A small game launcher for Linux, sandboxed by default.**<br>
Native, Wine, Proton and Steam games in one library.

[![Tests](https://img.shields.io/github/actions/workflow/status/potoofu/asterism/ci.yml?style=flat-square&labelColor=1c1c1c&color=c98552&label=tests)](https://github.com/potoofu/asterism/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/potoofu/asterism?style=flat-square&labelColor=1c1c1c&color=c98552)](https://github.com/potoofu/asterism/releases)
[![License](https://img.shields.io/badge/license-MIT-c98552?style=flat-square&labelColor=1c1c1c&color=c98552)](LICENSE)

<img src="docs/images/library.png" alt="The library: covers of games, tags in a sidebar with a small scorpion, and a night sky behind them">

</div>

## <img src="docs/images/icon-features.svg" width="24" height="24" alt=""> Features

- **Sandboxed by default.** A game only sees its own files, and has no network until you
  allow it. Games that Steam starts are the exception: [their
  sandbox](docs/sandbox.md#games-that-steam-starts) is experimental, and off until you turn it on.
- **One library.** Add native and Windows games, install from setup files, log in to GOG to
  download the games you own, with updates, DLC and extras, and import your
  games from Steam and Lutris.
- **Simple first, deep when needed.** Most games just run. Each has its own page for Proton
  builds, gamescope, MangoHud, GameMode, language, time zone and more.
- **Steam games, too.** With one line in Steam, they use the same settings. Games that don't need
  Steam can start without it.
- **Help with Proton.** Download GE-Proton, Proton-CachyOS or DW-Proton in the app, and check why
  a game doesn't start.
- **Backups of saves** after playing and before anything risky, as plain folders.
- **Windows components** from winetricks and protontricks, in a list you can search.
- **Tidy.** Tags with icons and categories, also for several games at once, filters by store,
  play time, artwork from SteamGridDB and stores, covers or a table, and optionally everything
  of a game in one folder.
- **Part of your desktop.** Shortcuts to games in the app menu or on the desktop, a tray icon
  that shows what is running, and starting when you log in, if you want that.
- **Its own look.** Pixel font and icons, nine constellations, and colors from your GTK theme.
  Covers can become pixel art, too, and Asterism has four app icons to choose from. Each part of
  the pixel style can be turned off, and everything can be made larger or smaller.

| Covers or a table | Permissions for each game |
|:---:|:---:|
| <img src="docs/images/table.png" alt="The library as a table with play time"> | <img src="docs/images/sandbox.png" alt="Switches for network, graphics card, audio and more"> |

> [!NOTE]
> Asterism is young. The games in the pictures are examples. Their names and covers belong to their
> publishers, who have nothing to do with Asterism.

<p align="center"><img src="docs/images/stars.svg" width="570" alt=""></p>

## <img src="docs/images/icon-install.svg" width="24" height="24" alt=""> Install

Asterism needs `bubblewrap` 0.11, GTK 4.10 and libadwaita 1.5, or newer. Proton games also
need `umu-launcher`, and WebKitGTK 6.0 makes logging in to GOG easier. **Preferences → About**
shows what else it can use, and can check for a newer version when you ask it to.

[A script](install.sh) installs it. To update, run it again:

```bash
curl -fsSL https://raw.githubusercontent.com/potoofu/asterism/main/install.sh | bash
```

On Arch Linux it builds and installs the package, with what it needs. On other distributions it
puts the latest release into `~/.local`, for x86-64 only, and tells you if something is missing or
too old. Ubuntu 24.04, for example, has a `bubblewrap` that is too old.

You can also do the same by hand:

### Arch Linux

Not in the AUR yet, but the package is ready to build. This also installs what it needs:

```bash
mkdir -p asterism && cd asterism
curl -fLO https://raw.githubusercontent.com/potoofu/asterism/main/packaging/aur/PKGBUILD
makepkg -si
```

To update, run the last two commands in that folder again.

### Other distributions

Download the `.tar.gz` for x86-64 and `sha256sums.txt` from the
[latest release](https://github.com/potoofu/asterism/releases/latest), then:

```bash
sha256sum --check sha256sums.txt
tar -xf asterism-*-x86_64-linux.tar.gz
cd asterism-*-x86_64-linux
install -Dm755 -t ~/.local/bin asterism asterism-gui asterism-login
install -Dm644 -t ~/.local/share/applications *.desktop
install -Dm644 -t ~/.local/share/icons/hicolor/scalable/apps *.svg
```

`~/.local/bin` must be in your session's `PATH`.

### From source

Needs a recent stable Rust, a C compiler, `glib-compile-resources`, and the development files
of GTK 4, libadwaita and fontconfig.

```bash
cargo build --release --workspace   # asterism and asterism-gui in target/release
cargo test --workspace              # includes tests that run real sandboxes
```

The login window for stores is a separate program, `asterism-login`. It also needs the
development files of WebKitGTK 6.0. Without it, you log in with your browser and copy an
address by hand.

```bash
cargo build --release -p asterism-login --features window
```

### Uninstall

If you made shortcuts to games or let Asterism start when you log in, turn that off in the app
first. If you chose another app icon, go back to the original one.

On Arch Linux:

```bash
sudo pacman -Rns asterism
```

On other distributions:

```bash
rm -f ~/.local/bin/asterism{,-gui,-login} ~/.local/share/applications/io.github.potoofu.Asterism.desktop \
  ~/.local/share/icons/hicolor/scalable/apps/io.github.potoofu.Asterism.svg
```

Both keep your settings in `~/.config/asterism` and the data of your games in
`~/.local/share/asterism`. **That can include saves**, so look into it before you delete it.

## <img src="docs/images/icon-start.svg" width="24" height="24" alt=""> First steps

1. Open **Asterism** from your app menu, or run `asterism-gui`.
2. Press **+** to add a game, install one from a setup file or from GOG, or import your Steam
   games. Games from Lutris can be imported in **Preferences → Import**.
3. Press play. If a game doesn't start or needs the internet, right-click it and choose
   **Run Once** to try other sandbox rules. **Log** shows what the game printed.
4. Click a game to change its settings for good. For a game from Steam, first copy the line on
   its **Steam** tab into its launch options in Steam.

With the keyboard: type to search, press Down to get to the games, and use the arrow keys.
Enter opens a game, and the Menu key or Shift+F10 shows its menu. Ctrl+F goes back to the search.

## <img src="docs/images/icon-sandbox.svg" width="24" height="24" alt=""> The sandbox

Games run with your permissions, so normally each one can read your documents, your browser
profile and your SSH keys. In Asterism, a game gets a private home folder and only what you
allow. You can loosen this for each game, or switch it off.

Steam starts its games itself, so those are **not** sandboxed by default. With
[a line in Steam](docs/command-line.md#steam-games), they can use gamescope, MangoHud and other
settings, and an experimental sandbox with weaker protection. Asterism can share the save folders
of native games with it, so your saves stay the same. Games that don't need
Steam can also start without it, in the sandbox.
[The details](docs/sandbox.md) list every permission and the known limits.

## <img src="docs/images/icon-more.svg" width="24" height="24" alt=""> More

- [The command line](docs/command-line.md): everything without the app, and help when a game
  doesn't work
- [Configuration files](docs/configuration.md): every setting, for one game or for all
- [Making a release](docs/releasing.md)

**Why "Asterism"?** An asterism is a pattern of stars that isn't an official constellation, and
its stars can come from several. This is the same idea for games from many stores.

## <img src="docs/images/icon-license.svg" width="24" height="24" alt=""> License

[MIT](LICENSE). The font Jersey 20 is under the
[SIL Open Font License](crates/asterism-gui/data/fonts/OFL.txt). The Rust libraries built into
the programs have their own licenses, which come with each release.
