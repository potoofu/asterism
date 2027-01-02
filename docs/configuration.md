# Configuration files

Everything the app can set, and a bit more, is in text files. The app keeps your comments
when it changes them.

## A game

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
umu_id = "umu-12345"         # selects protonfixes; found by itself for GOG games
tags = ["rpg"]
program = true               # not a game; listed separately
save_folders = ["savedata"]  # also back these up; relative to the game's folder
proton = "proton-ge-custom"  # name from `asterism proton`, a path, or "latest-ge"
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
lock_cursor = true           # if the cursor leaves the game
args = ["--grab"]            # anything else gamescope accepts

[hooks]                      # run on the host, outside the sandbox
pre = ["notify-send starting"]
post = []

[source]                     # written when importing from a store
store = "steam"              # or gog
id = "400"

[installed]                  # written when downloading from a store
language = "English"
versions = { 1207658924 = "1.5" }  # the game and its DLC, by the store's ID

[sandbox]
mode = "strict"
allow = ["network"]
read = ["~/Games/shared-mods"]
```

## All games

Settings in `~/.config/asterism/config.toml` apply to more than one game:

```toml
[defaults]
gamemode = true

[runner.proton.sandbox]
allow = ["network"]
```

GameMode, MangoHud and gamescope have to be installed. Steam games only use these settings
with [a line in Steam](command-line.md#steam-games).

The order is defaults, then runner, then game, then command-line flags; later
ones win. Unknown keys are errors, so a typo can't silently weaken a sandbox.

## Tags

Games only have the names of their tags. How these are shown is in `config.toml`, which
**Preferences → Tags** changes for you:

```toml
tags = ["co-op"]             # tags to choose from, besides those that games have
hidden_tags = ["finished"]   # leaves out their games until you select the tag
tag_order = ["favorite"]     # those without a category; what isn't here follows by name

[[tag_categories]]           # headings in the sidebar, in this order
name = "Genre"
tags = ["rpg", "puzzle"]
single = true                # select only one of them at a time, as with the stores

[tag_icons]
rpg = "sword"                        # one of Asterism's own, see `asterism help tags`
co-op = "robot.png"                  # a file in ~/.config/asterism/icons
puzzle = "applications-games"        # from your icon theme, whichever that is
finished = "Adwaita:starred-symbolic"  # from this installed theme
```

A game with several hidden tags is only shown when all of them are selected. In a category with
`single`, where that isn't possible, one of them is enough.

To add your own icons, put SVG or PNG files into `~/.config/asterism/icons`. An SVG whose name
ends in `-symbolic.svg` gets the color of the text, the others keep theirs.

If you turn off **Pixel icons**, Asterism's own icons are replaced by those of your theme, if it
has them. If an icon is gone, for example after changing the theme, the tag gets a bookmark
instead, and **Preferences → Tags** says what is missing. It comes back with the theme or file.

## Stores

Stores can be turned off in **Preferences → Stores**, or in `config.toml`:

```toml
disabled_stores = ["steam"]
```

Their games are then no longer offered. Games you already added stay and still start.

You log in to GOG in a window that shows GOG's own website, or in your browser. Asterism
doesn't read or store your password. What it gets instead is in
`~/.local/share/asterism/gog-login.json`. Only you can read that file, and sandboxed games
can't see it. Don't share it: it gives access to your account. Logging out
deletes the file.

Windows games from GOG are installed without the setup's questions, with its defaults. If that
doesn't work, Asterism offers the setup's own window. Turn on **Choose the setup's options** before
installing to always get that window, for example to pick a language.

A game from GOG has a **GOG** tab with its version, updates, DLC and extras. Updates
and DLC for Linux games are unpacked over the game. For Windows games, GOG's setup programs
run in the game's own sandbox. Extras, such as soundtracks, go to the folder `extras` next to
the game's prefix and private home, and have a button that moves them to the trash.

Downloads and installations run in the background, also several at once, and so do moving a
game's files and importing from Lutris. A button at the top shows how far they are and can stop
them, except for moving a single game. Downloads can also be paused. Only the game that is being
changed can't be played meanwhile.

Asterism checks that there is enough space for a download before it starts. Installing it needs
more, which isn't checked. If GOG has a checksum for a file, a damaged one is deleted and can be
downloaded again.

Until they are installed, downloads are in the hidden folder `.asterism/downloads` next to the
game's own folder. To use another drive for that, choose a folder in **Preferences → Defaults**, or
in `config.toml`:

```toml
download_folder = "/mnt/fast"   # gets the folder .asterism/downloads
```

A new game that was downloaded but not installed stays in that list, also after a restart, until
you continue or delete it. What was chosen for it is in `~/.local/share/asterism/downloads`. Files
left from updates, DLC and extras are listed, too. If only the files of a new game are left, its name
comes from the setup file, and continuing asks GOG for the rest.

If another launcher installed a Windows game, Asterism asks GOG which version the files are.
GOG only knows this for recent ones. GOG's setup programs can't update such a game, because its
prefix doesn't say where it is; install it again with Asterism for that.

## Backups

Asterism backs up saves after playing, before updates, and before a prefix is reset or rebuilt by
an older Proton. The **Backups** tab of a game shows them, makes one now, or restores one. On the
command line, this is `asterism backup <id>` and `asterism restore <id> <name>`.

```toml
[backups]
automatic = true
keep = 5                     # for each game; those you make yourself always stay
folder = "/mnt/backups"      # default: ~/.local/share/asterism/backups
```

A backup is a normal folder, named by its date in UTC. Files that didn't change are hard links to
the backup before, so they take no extra space. Because of that, don't edit files in a backup. A
backup contains:

- the Windows user folders in the prefix, where most Windows games save
- the private home, without caches
- save folders that are shared with the sandbox
- folders you add yourself

Some older games save in their own folder, which is not included. The magnifying glass in the tab,
or `asterism backup <id> --find`, suggests folders in it with names like `savedata`.

Saves in the Windows registry are not included, and neither are games that Steam starts. If more
than 1 GB is new, only a backup that you make yourself works. If the backup before an update, a
reset or an older Proton fails, Asterism asks whether to continue without one. On the command line,
this is `asterism run <id> --allow-older-proton --without-backup`.

Restoring replaces everything in these folders, but backs up the current state first, even if they
are empty now. Before that, Asterism checks that all files of the backup are still as they were, and
otherwise restores nothing. You can check a backup yourself: run `sha256sum -c checksums.txt` in its
folder. Backups from version 0.7.0 don't have this list, so Asterism can only compare the number and
size of their files. Backups stay when a game is removed.

If a restore is interrupted, for example by a power cut, restore the same backup again.

A backup also remembers which folders were empty. A drive that isn't connected looks the same, so
Asterism asks before a restore empties a folder that has files now. On the command line, this is
`asterism restore <id> <name> --empty-folders`.

## The window

These are in **Preferences → Appearance**, and off by default:

```toml
close_to_tray = true         # closing the window keeps Asterism running
minimize_on_launch = true    # when a game starts
```

"Minimized" means in the tray if your desktop has one, and a normal minimized window
otherwise. Without a tray, closing the window quits as usual. GNOME needs an extension for
tray icons, such as AppIndicator.

**Start when you log in** creates `~/.config/autostart/io.github.potoofu.Asterism.desktop`,
which most desktops read. Small ones such as Hyprland or Sway only do if they are started with
uwsm. Otherwise, start Asterism with `--minimized` in their configuration. In Hyprland:

```lua
hl.on("hyprland.start", function()
    hl.exec_cmd("asterism-gui --minimized")
end)
```

With an older `hyprland.conf`, this is `exec-once = asterism-gui --minimized`.

Starting it normally always shows the window. If no tray appears within 15 seconds,
`--minimized` opens a minimized window instead, which Hyprland shows like any other.

## The look

Colors follow your GTK theme. To restyle only Asterism, put GTK CSS in
`~/.config/asterism/style.css`.

**Preferences** also has four icons for Asterism itself, for your app menu, dock and tray:

```toml
app_icon = "night-sky"       # or "original", "scorpion", "constellation"
```

The chosen one is written to `~/.local/share/icons`, together with an entry for the app menu in
`~/.local/share/applications` that uses it and comes before the installed one. If you have your
own entry there, only its icon changes. Some app menus and docks need a restart to show it.

## Data

Artwork, play time, and the prefix and private home of each game are in
`~/.local/share/asterism`, unless you chose another folder. Play time is kept even if the
game is removed.

Asterism also records each start of a game in `~/.local/share/asterism/history/<id>.jsonl`: when it
was and how long it ran, the versions of Asterism and of Proton or Wine, the fix that Proton looked
for, what the sandbox allowed, also if that was only for this start, the Windows components, and how
it ended. If the game's settings have changed since the start before, a copy of its file is in there,
too, and the same goes for the parts of `config.toml` that it inherits. So you can look up what was
different when a game still worked. The app doesn't show this yet.
Games that Steam starts are only recorded with
[the line in Steam](command-line.md#steam-games). These files never leave your computer,
sandboxed games can't see them, and they stay when a game is removed. You can delete them at any time.

Removing a game keeps its files. In the dialog you can choose what goes to the trash as well:
the game files, the prefix, the private home and the extras, each on its own. If a drive has
no working trash, Asterism asks whether to delete them permanently instead.

"Reset the prefix" in a game's Storage tab starts over with a new prefix. This isn't possible
if the game itself is in the prefix, because it would be deleted, too. Both can keep the
saves in the prefix: all files in its Windows user folder (`drive_c/users`), such as
`Documents` and `AppData`. Saves that a game keeps elsewhere in the prefix or in the registry
are only in the trash then. Windows components are deleted, too; Asterism remembers which.

A newer Proton updates a prefix, but an older one rebuilds it and deletes the registry,
which can break Windows components. Asterism asks before it starts a game that way. On the
command line, this needs `asterism run <id> --allow-older-proton`. Wine and Proton find each
other's saves.
