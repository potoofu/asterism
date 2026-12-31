# The sandbox

Asterism starts games through [bubblewrap](https://github.com/containers/bubblewrap).
A game sees a new, nearly empty system, and only what it was granted is added.
If the sandbox can't be set up, the game doesn't start.

## Always the case (strict and relaxed)

- `$HOME` is a private directory for that game, in
  `~/.local/share/asterism/games/<id>/home`, or in the game's own folder if it has
  one. Saves written there persist.
- The game's own directory and its Wine prefix are writable.
- `/usr` and selected parts of `/etc` are read-only.
- Other processes and other games are invisible, except for [games that Steam starts](#games-that-steam-starts).
- Only known-harmless environment variables are passed on.
- Your cursor theme is readable, if it is in your home folder. Other themes there are not.
- umu's shared runtime is a throwaway copy: a game can't change what others run.
- Proton builds are programs by others, too. They only run in here with the game, and can't be
  changed by it. Setting up umu's runtime happens outside, but doesn't run them.

### Why native games get a private home, too

Native games need it most: they use your home directory directly, so without
it they could read your SSH keys and browser profile, or change your shell's
startup files. It also keeps their saves and settings in one place.

The catch is that a game can't see saves it made before you added it to
Asterism. Either copy them to the same place inside the private home, or share
the original folder:

    asterism sandbox foo --write ~/.config/unity3d/Studio/Foo

### Installers

A setup program runs in the sandbox of the game it installs, with the same
rules. It can read the folder it is in, but not change it. Wrappers, hooks,
GameMode, MangoHud and gamescope are not used.

GOG's installers for Linux are only unpacked. Nothing in them runs before you start the game,
and then it is in its sandbox.

### winetricks and protontricks

winetricks runs in the sandbox of the game it installs something for. It has to download
what it installs, so it gets `network` while it runs, even if the game doesn't.
protontricks, for Steam games, isn't sandboxed. It runs what is in the prefix, which the game can
change, so don't use it on a game that you don't trust.

### Games that Steam starts

These have no sandbox until you turn it on for a game. It is experimental: some games may not
start or work properly. It needs [the line in Steam](command-line.md#steam-games). If you take
that out and start the game in Steam, it runs without the sandbox.

The game can write to its own folder, its prefix and its shader cache. It can read the client's
libraries, but not Steam's settings and account data. Proton and Steam's runtime are throwaway
copies, which take some memory while the game runs. Saves in the prefix stay where they are, so
Steam Cloud still finds them.

- Unlike other games, it sees which programs you run, with their command lines, and could end
  them. It can't look into them. Steam needs this to notice when the game ends.
- There is no Steam overlay.
- Of the variables that you set in Steam's launch options, only common ones such as `PROTON_*`
  and `DXVK_*` reach the game. Others work if you set them in Asterism.
- Wrappers that you put into Steam's launch options run outside of the sandbox. Those from
  Asterism run inside.
- Without the permission `network`, the game can still reach the Steam client, but nothing else.
  Steam itself is online, so its features keep working, and a game could send data through them.
- The game can always talk to the Steam client, which isn't sandboxed. A game made to attack Steam could
  get out that way. This protects your files from games that only look around.

### Saves of native games from Steam

Native games often save right in your home folder, which the sandbox replaces with a private one.
So when you turn on the sandbox, Asterism offers to share the game's save folders. The game then
uses the same saves with and without the sandbox, and Steam Cloud syncs them as usual.

Asterism finds the folders in Steam's data about its cloud saves, by the game's name, and by what
the game has saved in its private home. This can miss some, so check that your saves are there.
The **Sandbox** tab and `asterism saves` show the folders. If a game has already saved something in
its private home, sharing moves it out. Asterism never replaces other saves: if there are two sets,
you have to choose one yourself.

This also works for native games that [start without Steam](command-line.md#without-steam-in-the-sandbox).
Steam Cloud then only syncs the next time Steam starts the game.

### GameMode, MangoHud and gamescope

- **GameMode** is asked from outside, so the game needs no access to D-Bus.
- **MangoHud** runs inside the sandbox. `~/.config/MangoHud` is readable if it exists.
- **gamescope** runs inside the sandbox and needs `gpu` and `wayland` or `x11`. It
  brings its own X11 server, so X11 games keep working with `deny = ["x11"]`, which
  keeps them away from the other X11 programs on your desktop.
- With mode `off`, gamescope closes as soon as the program it started exits. In the
  sandbox, Asterism waits for games that a launcher started.

## Modes

| Mode | Meaning |
|---|---|
| `strict` | The default: the permissions marked below, and no network |
| `relaxed` | Adds `network` and `all-input` |
| `off` | No sandbox; the game can do anything you can |

Once the permissions differ from a preset, Asterism shows the game as `custom`.
Choosing a preset again resets them to exactly that preset. `custom` is only a
description: in a game's file it is a mode plus `allow` and `deny` lists.

A game without its own mode follows the defaults, even when they change later.
Choosing a preset or permissions in the GUI or with `asterism sandbox` writes a
mode, so from then on new defaults no longer change what the game may do. Extra
folders from the defaults still apply.

## Permissions

| Name | Strict | Relaxed | Grants |
|---|---|---|---|
| `gpu` | yes | yes | Graphics devices |
| `audio` | yes | yes | The PulseAudio socket, which **includes the microphone** |
| `wayland` | yes | yes | The Wayland socket |
| `x11` | yes | yes | The X11 socket and the host's IPC namespace |
| `gamepads` | yes | yes | Controllers connected when the game starts |
| `network` | no | yes | Internet, local network, and services on localhost |
| `all-input` | no | yes | All of `/dev/input`, so hotplugging works |
| `session-bus` | no | no | The whole D-Bus session bus; this allows escaping |

`read` and `write` add paths. Write access to anything that contains your home
directory or Asterism's own files is refused, because a game could then turn
its own sandbox off.

Paths are also refused if they pass through a folder the game can write to and lead
out of it again. Otherwise a game could replace its own prefix with a link to
`~/.ssh` and be given access at its next launch.

## Known limits

- **Steam games are not sandboxed by default.** The Steam client starts them, not Asterism. They
  [can be](#games-that-steam-starts), with weaker protection. Those that don't need Steam can [start without it](command-line.md#without-steam-in-the-sandbox), and
  then are. They can change their own files, which Steam runs without a sandbox if you start
  the game there.
- **X11 isn't isolated.** X11 programs can watch each other's windows and input.
  On Wayland that covers only programs running through XWayland. It is on by
  default because Wine uses X11 by default; use `deny = ["x11"]` where possible.
- **Denying `x11` while allowing `network` doesn't fully block X11**, since X
  servers may also listen on an abstract socket that belongs to the network namespace.
- **A compositor may offer sensitive Wayland protocols**, such as screen capture,
  to every client.
- **There is no seccomp filter yet**, so the full kernel interface is reachable.
- **`all-input` can expose keystrokes** if your user is in the `input` group.
- Controller features that need `hidraw` (e.g. some DualSense ones) don't work.
