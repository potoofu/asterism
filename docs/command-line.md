# The command line

`asterism` does what the app does, for scripts and terminals. Only downloading from stores
needs the app. `asterism help` lists every command.

    asterism add ~/Games/Foo/foo.x86_64          # native
    asterism add ~/Games/Bar/Bar.exe             # Windows, through Proton
    asterism install ~/Downloads/setup_baz.exe   # Windows setup file
    asterism install ~/Downloads/qux_1_0_123.sh  # GOG's installer for Linux
    asterism import-steam
    asterism import-lutris --dry-run             # without it, really import
    asterism list
    asterism run bar
    asterism run bar --dry-run                   # show exactly what would run

If umu has never been used on this computer, run `asterism setup-proton` once. It gets what the
default Proton needs, or another one with `--proton GE-Proton11-20`.
Sandboxed games are not allowed to install its runtime themselves.

## Tags and programs

    asterism tag bar --add rpg --add co-op
    asterism tag bar baz qux --add finished      # several at once
    asterism add ~/tools/modmanager.exe --program

Programs, such as launchers and mod tools, are listed apart from games.

Tags can have an icon, a category that is their heading in the sidebar, and your own order.
`asterism help tags` lists the icons:

    asterism tags                                # all of them, and how many games have them
    asterism tags rpg --icon sword --category Genre
    asterism tags rpg --icon robot.png           # a file in ~/.config/asterism/icons
    asterism tags co-op --up                     # or --down
    asterism category Genre --rename Kind        # or --up, --down, --remove
    asterism category Status --single on         # select only one of its tags at a time

In the app, this is in **Preferences → Tags**. Tags are sorted by name until you move one.
Putting a tag into a category doesn't change the order of those without one.
A category exists for as long as a tag is in it, and removing it keeps its tags. With
`--single on`, selecting one of its tags in the sidebar deselects the others, as with the stores. A
game can still have several of them. In the app, this is in the menu of the category.

In the app, Ctrl+click games, or right-click one and choose **Select**, to change the tags of
several at once. The bar on top also removes them from the library, as does
`asterism remove bar baz`. Both keep saves and all other files of the games. To delete those as
well, remove a game on its own page in the app.

## Proton

```sh
asterism proton                               # what is installed, and which one is the default
asterism proton --choose GE-Proton11-20       # the default for all games
asterism proton --choose latest-ge            # always the latest GE-Proton that is installed
asterism proton --choose latest-ge --game bar # only for this game
asterism proton --available --from cachyos    # versions to download
asterism proton --download --from cachyos     # the latest one, or add a name
asterism proton --delete GE-Proton11-20       # only those that Asterism downloaded
```

There are four kinds. Without `--from`, it is GE-Proton:

| `--from` | |
|---|---|
| `ge` | GE-Proton, with fixes for many games. Take this one if you aren't sure |
| `cachyos` | Proton-CachyOS, with improvements by the makers of CachyOS |
| `cachyos-v3` | The same for newer processors, from about 2015 on. Not offered if yours is too old |
| `dw` | DW-Proton, made from Proton-CachyOS, with more fixes, mostly for anime games |

All of them come from GitHub. Downloads are checked and go to `~/.local/share/asterism/proton`, not
to Steam.

A newer Proton changes the prefixes of games, and going back can break them. So games keep the
default when you install others. It is the first Proton that you download. If some are installed
already when you first open Asterism, it is the one with the highest main version, such as 11. If
several kinds have that, GE-Proton comes first, then the others in the order above, then Steam's own.
If games may have used Proton before without a saved default, the one that they used becomes the
default.

With `latest-ge`, `latest-cachyos`, `latest-cachyos-v3` or `latest-dw`, games switch to a newer
build of that kind the next time they start. You still download it yourself, in Asterism, with a
program such as ProtonUp-Qt, or as a package. A package like `proton-ge-custom` from the AUR
replaces the old version, so games always use its current one.

## Backups

    asterism backup bar                          # back up now
    asterism backup bar --list                   # what is backed up, and all backups
    asterism backup bar --find                   # suggest folders with saves in the game
    asterism backup bar --add ~/Games/Bar/user   # also back up this folder from now on
    asterism restore bar 2026-12-31_14-05-33Z

[What is in a backup](configuration.md#backups) lists what they contain.

## Shortcuts

    asterism shortcut bar --menu on              # in the app menu
    asterism shortcut bar --desktop on
    asterism shortcut bar                        # show which ones it has

The app has switches for this on the game's page. A shortcut starts the game through the app,
whose window stays hidden unless something goes wrong. It follows the game's name and artwork,
and is deleted together with the game.

Its icon is the one you chose under **Artwork** on the game's page, or else the one inside of the
Windows program, or else the cover.

## Where files go

By default, a game stays where it is, and its prefix and private home go to
`~/.local/share/asterism/games/<id>`. A game can also have everything in one folder:

    /mnt/games/bar/game
    /mnt/games/bar/home
    /mnt/games/bar/prefix

Games installed from a setup file always get this layout. For others, choose it
when adding them, use "Keep everything together" on the game's page, or run:

    asterism gather bar                          # where the game is now
    asterism gather bar --into /mnt/games

A game that was installed on drive C of its prefix stays there, and `game` is a link to it. So
deleting the prefix deletes the game, too, and the prefix can't be reset.

Up to version 0.7.2, such games were moved out of the prefix, with a link on drive C instead.
Some of them then can't update themselves: they download the update, but can't unpack it. To
fix that, use "Put the game back where it was installed" in the game's Storage tab, or run
`asterism gather bar`.

If moving a game is interrupted, for example by a power cut, the game doesn't start until that is
finished. Use "Finish moving this game" in its Storage tab, or run `asterism gather bar` again.
Asterism first puts back what it had moved, then starts over. If that can't work, because a drive
is gone for good, you can still remove the game from the library: it lists the folders that may
have files of the game, and deletes none of them.

If the game was being copied to another drive, and that drive is gone when the move is undone, part
of the copy may stay on it. Asterism tells you in which folder.

To use one place for all new games, put this at the top of
`~/.config/asterism/config.toml`:

```toml
folder = "/mnt/games"
```

## When a game doesn't work

`asterism doctor <id>` checks what a game needs: its program, the sandbox, the graphics card,
Proton and its permissions. Without an ID, it checks what all games need.

If Asterism can help with a problem, such as a missing Proton or program, it names the command for
that. In the app, **Check for problems** on the game's page has a button for it instead.

    asterism run bar --allow network             # try something once
    asterism run bar --mode relaxed
    asterism run bar --mode off                  # no protection

    asterism sandbox bar --allow network         # keep it
    asterism sandbox bar                         # show what is allowed

See [The sandbox](sandbox.md) for every permission and the known limits.

    asterism log bar                             # what it printed when started from the app
    asterism run bar --details                   # Wine and Proton print more

The app shows the same log on the game's page, and can start a game **With Detailed Log**
under **Run Once**. The log is only of the last start. It contains the game's variables and
file paths, so look through it before you share it.

## Steam games

Steam starts its games itself. To use a game's settings from Asterism, such as gamescope,
MangoHud, GameMode, variables, language, time zone, wrappers and hooks, open its **Properties**
in Steam and put this under **General → Launch Options**:

    asterism steam-run %command%

The **Steam** tab of the game in Asterism has this line to copy, together with the launch
options the game already has, and shows whether it is set. Asterism only reads Steam's files and
never changes them. While the line is missing, the Launch and Performance tabs warn that Steam
doesn't use their settings. Steam may take until it closes to save a change, so all of this can
be behind.

If your launch options already contain something that Asterism has a setting for, such as
`gamemoderun`, `mangohud`, `gamescope` or variables, the **Steam** tab lists it. You can keep it in
Steam. If you set it in Asterism instead, the line to copy leaves it out, so that it isn't used
twice.

You need the line once per game. Later changes in Asterism apply the next time the game starts,
no matter whether you start it in Steam or in Asterism. The Proton build is still chosen in
Steam.

These games can also have a [sandbox](sandbox.md#games-that-steam-starts), which
is experimental. It is off until you turn it on, on the game's **Sandbox** tab or with:

    asterism sandbox bar --mode strict

Then Asterism only starts the game if it finds the line in Steam's files.

Native games often save in your home folder, which the sandbox hides. This shows the folders that
Asterism finds, and shares one with the game:

    asterism saves bar
    asterism saves bar --share ~/.local/share/Bar

If something is missing, such as gamescope, the game doesn't start, and Asterism tells you why:
in its window if it is open, or else with a desktop notification (this needs `notify-send`).
If you install Asterism somewhere else, the Steam tab tells you to copy the line again.

A game that isn't in Asterism's library starts as usual. Take the line out before you uninstall
Asterism, because the game can't start without it.

### Without Steam, in the sandbox

Some games on Steam don't need it. Asterism can start those itself, like any other game, with
the sandbox, a private home and, for Windows games, a prefix of its own. Turn on **Start
without Steam** on the game's **Steam** tab, or run:

    asterism without-steam bar                   # takes the most likely program
    asterism without-steam bar --program ~/.local/share/Steam/steamapps/common/Bar/bar.sh
    asterism without-steam bar --off             # Steam starts it again

- Steam still installs and updates the game. Asterism never moves or deletes those files.
- There are no achievements, overlay, cloud saves, Workshop or Steam Input. Games with Steam's
  copy protection or multiplayer won't work. Asterism doesn't try to get around that. It warns if
  the program has Steam's copy protection, but games can also need Steam in ways it can't see.
- The game starts without its current saves, which stay where Steam or the game keeps them.
- This only counts for starting it in Asterism. If you start the game in Steam, it runs without
  the sandbox.

## Coming from Lutris

In the app, the import is in **Preferences → Import**. It reads Lutris' library and
changes nothing in it. After that, Asterism doesn't need Lutris anymore.
Games and prefixes stay where they are, unless you choose to move them. It takes over arguments,
Proton build, variables, DLL overrides, language, gamescope, GameMode, MangoHud, play time,
categories, covers and icons.
Commands that Lutris runs before, around or after a game are left out, because they would run
outside of the sandbox. So are Steam games; use the Steam import for them.

To have all games in one place, turn on **Move the games** in the dialog, or run:

    asterism import-lutris --into /mnt/games             # game, prefix, home and extras
    asterism import-lutris --into /mnt/games --no-split  # each prefix as it is

Shortcuts that Lutris made, in the app menu or on the desktop, stay as they are. To have them
start the games in Asterism instead, turn on **Replace Lutris' shortcuts**, or use
`--replace-shortcuts`.

Lutris won't find moved games anymore. Close all games first, and have a backup of saves you
can't lose. A game that can't be moved stays where it was.

## Components

If a Windows game misses a font or a library, install it into the game's prefix:

    asterism tricks bar                          # what there is; * is installed
    asterism tricks bar vcrun2022 corefonts

In the GUI, this is under Wine or Proton on the game's page. Steam games have that tab once
Steam has started them with Proton. `winetricks` does the work,
or `protontricks` for Steam games, without showing its own windows. Install the
one you need.

With the `wine` runner, a new prefix waits at a prompt if Wine Mono is missing. Let
Wine download it, install it if your distribution has it, or skip it for one game with
`dll_overrides = { mscoree = "", mshtml = "" }`. Proton includes its own.
