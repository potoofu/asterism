# The sandbox

Asterism starts games through [bubblewrap](https://github.com/containers/bubblewrap).
A game sees a new, nearly empty system, and only what it was granted is added.
If the sandbox can't be set up, the game doesn't start.

## Always the case (strict and relaxed)

- `$HOME` is a private directory for that game, in
  `~/.local/share/asterism/games/<id>/home`. Saves written there persist.
- The game's own directory and its Wine prefix are writable.
- `/usr` and selected parts of `/etc` are read-only.
- Other processes and other games are invisible.
- Only known-harmless environment variables are passed on.
- umu's shared runtime is a throwaway copy: a game can't change what others run.

## Modes

| Mode | Meaning |
|---|---|
| `strict` | The default: the permissions marked below, and no network |
| `relaxed` | Adds `network` and `all-input` |
| `off` | No sandbox; the game can do anything you can |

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

## Known limits

- **Steam games are not sandboxed.** The Steam client starts them, not Asterism.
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
