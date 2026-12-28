# Asterism

<img src="crates/asterism-gui/data/banner.svg" alt="Asterism, with a small pixel scorpion" width="570">

A small game launcher for Linux: native, Wine, Proton and Steam games in one
library, sandboxed by default.

An asterism is a pattern of stars that isn't an official constellation, and its
stars can come from several. This is the same idea for games from many stores.

**Status:** early. There is a CLI and a GUI. GOG support is planned.

## Build

Needs a recent stable Rust, plus `bubblewrap` 0.11 or newer at run time. Proton
games also need `umu-launcher`.

    cargo build --release        # target/release/asterism
    cargo test                   # includes tests that run real sandboxes

## Use

    asterism add ~/Games/Foo/foo.x86_64          # native
    asterism add ~/Games/Bar/Bar.exe             # Windows, through Proton
    asterism install ~/Downloads/setup_baz.exe   # Windows setup file
    asterism import-steam
    asterism list
    asterism run bar
    asterism run bar --dry-run                   # show exactly what would run

If umu has never been used on this machine, run `asterism setup-proton` once.
Sandboxed games are not allowed to install its runtime themselves.

### Where files go

By default, a game stays where it is, and its prefix and private home go to
`~/.local/share/asterism/games/<id>`. A game can also have everything in one folder:

    /mnt/games/bar/game
    /mnt/games/bar/home
    /mnt/games/bar/prefix

Games installed from a setup file always get this layout. For others, choose it
when adding them, use "Keep everything together" on the game's page, or run:

    asterism gather bar                          # where the game is now
    asterism gather bar --into /mnt/games

To use one place for all new games, put this at the top of
`~/.config/asterism/config.toml`:

```toml
folder = "/mnt/games"
```

### Tags, programs and play time

    asterism tag bar --add rpg --add co-op
    asterism add ~/tools/modmanager.exe --program

In the GUI, tags are created, renamed, hidden and deleted in Preferences. Add them
to a game on its page or by right-clicking it. The sidebar lists
them; select several to see only what has all of them. The games of a hidden
tag are left out until you select it. Programs, such as launchers and mod
tools, are listed apart from games.

Play time is counted while a game runs and kept in
`~/.local/share/asterism/playtime`, even if the game is removed. For Steam games,
Asterism shows what Steam last saved on this computer.

### GUI

Needs GTK 4 and libadwaita 1.5 or newer, and `glib-compile-resources` to build.
Some distributions have these in packages for development, with names ending in
`-dev` or `-devel`; `glib-compile-resources` belongs to GLib.

    cargo run -p asterism-gui

The + button adds a game, installs one from a Windows setup file, or imports your
installed Steam games. Right-click a game to
run it once with other sandbox rules. Select a game to change it: its page has a tab each for
general things, launching, Wine or Proton, performance, the sandbox and storage. Changes are saved to its file
right away, keeping your comments. Hooks are only in the file.

Preferences (Ctrl+,) holds the folder for new games, artwork options, and defaults
for all games or for one runner. Games follow the defaults until you change
something on their own page; "Default" in a menu goes back to following them. The About tab shows
the version and which of the programs Asterism can use are installed.

The library shows covers, or a table. Click a table header to sort, drag its edge to
resize it, and right-click it or use the ⋮ button to choose the columns. Steam games use the images
Steam has already downloaded. For others, select "Change…" next to Artwork on the
game's page to search by name or to use your own image. Searching sends the name
to Steam and, if you enter a free API key, to SteamGridDB, which also has games
that aren't on Steam. Nothing is searched by itself unless you turn on "Find
artwork for new games". Images are kept in `~/.local/share/asterism/art`.

Colors follow your GTK theme. Text and icons are drawn in a pixel style, in front of
a night sky with a constellation of your choice; Preferences > Appearance switches back to your own font and icons, or to a
plain background. To restyle only Asterism, put GTK CSS in
`~/.config/asterism/style.css`. Closing the window while a game runs only hides
it, and Asterism quits once the game does.

To start it from your app menu:

    cargo install --path crates/asterism-gui     # puts it in ~/.cargo/bin
    install -Dm644 -t ~/.local/share/applications data/dev.asterism.Asterism.desktop
    install -Dm644 -t ~/.local/share/icons/hicolor/scalable/apps data/dev.asterism.Asterism.svg

`~/.cargo/bin` must be in your session's `PATH` for the menu entry to work.

## When a game doesn't work

    asterism run bar --allow network             # try something once
    asterism run bar --mode relaxed
    asterism run bar --mode off                  # no protection

    asterism sandbox bar --allow network         # keep it
    asterism sandbox bar                         # show what is allowed

See [docs/sandbox.md](docs/sandbox.md) for every permission and the known limits.

If a Windows game misses a font or a library, install it into the game's prefix:

    asterism tricks bar                          # what there is; * is installed
    asterism tricks bar vcrun2022 corefonts

In the GUI, this is under Wine or Proton on the game's page. `winetricks` does the work,
or `protontricks` for Steam games, without showing its own windows. Install the
one you need.

With the `wine` runner, a new prefix waits at a prompt if Wine Mono is missing. Let
Wine download it, install it if your distribution has it, or skip it for one game with
`dll_overrides = { mscoree = "", mshtml = "" }`. Proton includes its own.

## Configure

Each game is one file, `~/.config/asterism/games/<id>.toml`. Three lines are enough:

```toml
name = "Bar"
runner = "proton"            # native, wine, proton or steam
exe = "/home/me/Games/Bar/Bar.exe"
```

Everything else is optional:

```toml
args = ["-windowed"]
dir = "/home/me/Games/Bar"   # default: the directory holding exe
prefix = "/home/me/pfx/bar"  # default: a separate prefix for each game
folder = "/mnt/games/bar"    # holds home and prefix, and maybe the game
umu_id = "umu-12345"         # selects protonfixes
tags = ["rpg"]
program = true               # not a game; listed separately
proton = "proton-ge-custom"  # name from `asterism proton`, or a path
wrappers = ["strace"]        # programs put in front of the game
locale = "ja_JP.UTF-8"       # language and region; must be installed (locale -a)
timezone = "Asia/Tokyo"      # both only change what the game sees
gamemode = true
env = { DXVK_HUD = "fps" }
dll_overrides = { dinput8 = "n,b" }

[mangohud]
enabled = true
preset = 1                   # 1 to 4; default: your MangoHud settings

[gamescope]
enabled = true
window = "fullscreen"        # or borderless, window
output = "2560x1440"         # default: the largest screen
game = "1920x1080"           # default: the same as output
fps = 60
filter = "fsr"               # linear, nearest, pixel, fsr, nis, sgsr
sharpness = 2                # for the last three: 0 (strongest) to 20
scaler = "auto"              # auto, integer, fit, fill, stretch
vrr = true
hdr = true
args = ["--grab"]            # anything else gamescope accepts

[hooks]                      # run on the host, outside the sandbox
pre = ["notify-send starting"]
post = []

[sandbox]
mode = "strict"
allow = ["network"]
read = ["~/Games/shared-mods"]
```

Settings in `~/.config/asterism/config.toml` apply to more than one game:

```toml
[defaults]
gamemode = true

[runner.proton.sandbox]
allow = ["network"]
```

GameMode, MangoHud and gamescope have to be installed. They don't apply to Steam
games, which Steam starts itself.

The order is defaults, then runner, then game, then command-line flags; later
ones win. Unknown keys are errors, so a typo can't silently weaken a sandbox.

## License

[MIT](LICENSE). The font Jersey 20 is under the
[SIL Open Font License](crates/asterism-gui/data/fonts/OFL.txt).
