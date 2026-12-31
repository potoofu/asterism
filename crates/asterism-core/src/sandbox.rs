//! Sandbox policy, and its translation to bubblewrap arguments.
//!
//! The rule for this module: anything not explicitly granted is absent. When
//! something cannot be enforced, fail instead of launching with less isolation.

use crate::host::Host;
use crate::paths;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Only what nearly every game needs. No network.
    #[default]
    Strict,
    /// Every permission except the ones that defeat the sandbox.
    Relaxed,
    /// No sandbox at all.
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    Network,
    Gpu,
    Audio,
    Wayland,
    X11,
    /// Controllers connected at launch.
    Gamepads,
    /// All of /dev/input: hotplugging works, but keyboards may be readable.
    AllInput,
    /// The unfiltered D-Bus session bus, which allows escaping the sandbox.
    SessionBus,
}

use Permission::*;

impl Permission {
    pub const ALL: [Permission; 8] = [
        Network, Gpu, Audio, Wayland, X11, Gamepads, AllInput, SessionBus,
    ];
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Network => "network",
            Gpu => "gpu",
            Audio => "audio",
            Wayland => "wayland",
            X11 => "x11",
            Gamepads => "gamepads",
            AllInput => "all-input",
            SessionBus => "session-bus",
        })
    }
}

impl FromStr for Permission {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|p| p.to_string() == s)
            .ok_or_else(|| {
                let all: Vec<_> = Self::ALL.iter().map(|p| p.to_string()).collect();
                format!("expected one of: {}", all.join(", "))
            })
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Mode::Strict => "strict",
            Mode::Relaxed => "relaxed",
            Mode::Off => "off",
        })
    }
}

impl FromStr for Mode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        [Mode::Strict, Mode::Relaxed, Mode::Off]
            .into_iter()
            .find(|m| m.to_string() == s)
            .ok_or_else(|| "expected strict, relaxed or off".into())
    }
}

impl Mode {
    pub fn preset(self) -> BTreeSet<Permission> {
        let mut permissions = BTreeSet::from([Gpu, Audio, Wayland, X11, Gamepads]);
        if self == Mode::Relaxed {
            permissions.extend([Network, AllInput]);
        }
        permissions
    }
}

/// How a sandbox is presented: a mode, or a selection of one's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Strict,
    Relaxed,
    Custom,
    Off,
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Profile::Strict => "strict",
            Profile::Relaxed => "relaxed",
            Profile::Custom => "custom",
            Profile::Off => "off",
        })
    }
}

/// `[sandbox]` as written in one settings layer.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SandboxLayer {
    pub mode: Option<Mode>,
    pub allow: Vec<Permission>,
    pub deny: Vec<Permission>,
    /// Extra paths the game may read.
    pub read: Vec<PathBuf>,
    /// Extra paths the game may read and write.
    pub write: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Policy {
    pub mode: Mode,
    pub permissions: BTreeSet<Permission>,
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
}

impl Policy {
    /// The last layer naming a mode picks the base permissions. The allow and
    /// deny lists of every layer then apply on top, in order.
    pub fn resolve(layers: &[SandboxLayer]) -> Result<Self> {
        let mode = layers.iter().rev().find_map(|l| l.mode).unwrap_or_default();
        let mut permissions = mode.preset();
        let mut policy = Policy {
            mode,
            ..Default::default()
        };
        for layer in layers {
            if let Some(p) = layer.allow.iter().find(|p| layer.deny.contains(p)) {
                bail!("sandbox permission '{p}' is both allowed and denied");
            }
            permissions.extend(&layer.allow);
            permissions.retain(|p| !layer.deny.contains(p));
            policy.read.extend(layer.read.clone());
            policy.write.extend(layer.write.clone());
        }
        policy.permissions = permissions;
        Ok(policy)
    }

    /// What to call this policy: a preset's name only if it is exactly that.
    pub fn profile(&self) -> Profile {
        match self.mode {
            Mode::Off => Profile::Off,
            mode if self.permissions != mode.preset() => Profile::Custom,
            Mode::Strict => Profile::Strict,
            Mode::Relaxed => Profile::Relaxed,
        }
    }

    /// Whether both allow exactly the same.
    pub fn is_same(&self, other: &Policy) -> bool {
        self == other || (self.mode == Mode::Off && other.mode == Mode::Off)
    }

    pub fn allows(&self, p: Permission) -> bool {
        self.permissions.contains(&p)
    }
}

/// What a specific launch needs mounted, besides the policy.
#[derive(Debug, Default)]
pub struct Mounts {
    /// Private directory shown to the game as `$HOME`.
    pub private_home: PathBuf,
    /// Trusted choices made by Asterism, e.g. the prefix.
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    /// (host source, path inside): writable, but writes are thrown away.
    pub overlay: Vec<(PathBuf, PathBuf)>,
    /// Folders that start out empty and are thrown away.
    pub empty: Vec<PathBuf>,
    /// (target, path inside)
    pub links: Vec<(PathBuf, PathBuf)>,
    /// Show the host's processes, for games that tell Steam their process ID.
    /// They can see command lines and end programs, but not look into them.
    /// Nothing then ends what is left behind in the sandbox.
    pub host_processes: bool,
}

/// Config that a game commonly needs, instead of all of /etc.
const ETC: &[&str] = &[
    "alternatives",
    "asound.conf",
    "ca-certificates",
    "drirc",
    "egl",
    "fonts",
    "glvnd",
    "group",
    "gtk-3.0",
    "host.conf",
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "locale.conf",
    "localtime",
    "machine-id",
    "nsswitch.conf",
    "openal",
    "OpenCL",
    "os-release",
    "passwd",
    "pki",
    "pulse",
    "ssl",
    "vulkan",
];

/// Host variables passed through. Anything else could hold a secret.
const ENV: &[&str] = &[
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "LOGNAME",
    "TERM",
    "TZ",
    "USER",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
];

/// The complete environment for a sandboxed game, before its own settings.
pub fn environment(host: &Host, policy: &Policy) -> Vec<(String, String)> {
    let mut keys = ENV.to_vec();
    if policy.allows(Wayland) {
        keys.push("WAYLAND_DISPLAY");
    }
    if policy.allows(X11) {
        keys.extend(["DISPLAY", "XAUTHORITY"]);
    }
    if policy.allows(Wayland) || policy.allows(X11) {
        // Without a size, games derive one from the screen, which can be huge.
        keys.extend(["XCURSOR_THEME", "XCURSOR_SIZE"]);
    }
    if policy.allows(SessionBus) {
        keys.push("DBUS_SESSION_BUS_ADDRESS");
    }
    let mut env: Vec<(String, String)> = keys
        .into_iter()
        .filter_map(|k| Some((k.to_string(), host.var(k)?.to_string())))
        .collect();
    env.push(("HOME".into(), host.home.display().to_string()));
    env.push((
        "XDG_RUNTIME_DIR".into(),
        host.runtime_dir.display().to_string(),
    ));
    env.push(("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()));
    env
}

struct Args(Vec<OsString>);

impl Args {
    fn add<const N: usize>(&mut self, args: [&dyn AsRef<std::ffi::OsStr>; N]) {
        self.0.extend(args.iter().map(|a| (*a).as_ref().to_owned()));
    }
    /// Mount a path at the same place inside.
    fn same(&mut self, flag: &str, path: &Path) {
        self.add([&flag, &path, &path]);
    }
}

/// Runs its arguments, then waits until nothing else is left in the sandbox.
///
/// Many launchers start the game and exit. bubblewrap ends the whole sandbox
/// when its first program does, which would take the game with it. PID 1 is
/// bubblewrap itself. Desktop helpers that never exit are not waited for, and
/// neither is gamescope, which runs around this.
const WAIT_FOR_ALL: &str = r#"
"$@"
code=$?
while :; do
    busy=
    for dir in /proc/[0-9]*; do
        case ${dir#/proc/} in 1 | $$) continue ;; esac
        name=
        read -r name 2>/dev/null <"$dir/comm"
        case $name in
            '' | gamescope* | Xwayland | xkbcomp | mangoapp | at-spi* | dbus-daemon | dbus-launch | dconf-service | gpg-agent | gvfs*) ;;
            *) busy=1 ;;
        esac
    done
    [ "$busy" ] || exit "$code"
    sleep 0.5
done"#;

/// Arguments for `bwrap`, up to where the program to run follows.
pub fn bwrap_args(
    host: &Host,
    policy: &Policy,
    mounts: &Mounts,
    cwd: &Path,
) -> Result<Vec<OsString>> {
    let mut a = Args(Vec::new());
    a.add([
        &"--die-with-parent",
        &"--new-session",
        &"--unshare-user",
        &"--unshare-cgroup-try",
    ]);
    if !mounts.host_processes {
        a.add([&"--unshare-pid"]);
    }
    if !policy.allows(X11) {
        // X11's shared-memory extension needs the host's IPC namespace.
        a.add([&"--unshare-ipc"]);
    }
    if !policy.allows(Network) {
        a.add([&"--unshare-net"]);
    }

    // System files, read-only.
    a.same("--ro-bind", Path::new("/usr"));
    for dir in ["/bin", "/sbin", "/lib", "/lib32", "/lib64"].map(Path::new) {
        match std::fs::read_link(dir) {
            Ok(target) => a.add([&"--symlink", &target, &dir]),
            Err(_) => a.same("--ro-bind-try", dir),
        }
    }
    for name in ETC {
        a.same("--ro-bind-try", &Path::new("/etc").join(name));
    }
    a.add([&"--proc", &"/proc", &"--dev", &"/dev", &"--tmpfs", &"/tmp"]);
    a.add([&"--dir", &"/var/tmp"]);
    a.add([&"--perms", &"0700", &"--dir", &host.runtime_dir]);
    a.same("--dev-bind-try", Path::new("/dev/ntsync"));
    if policy.allows(Network) {
        a.same("--ro-bind-try", Path::new("/etc/resolv.conf"));
        a.same("--ro-bind-try", Path::new("/etc/hosts"));
    }

    devices(&mut a, policy);
    sockets(&mut a, host, policy);

    // The private home goes first, so that later mounts can sit inside it.
    let mut writable = Vec::new();
    for path in mounts.write.iter().chain(&policy.write) {
        writable.push(existing(host, path)?);
    }
    let private_home = &settled(host, &mounts.private_home, &writable)?;
    a.add([&"--bind", private_home, &host.home]);
    for path in &mounts.empty {
        refuse_symlinked_mountpoint(host, private_home, path)?;
        a.add([&"--tmpfs", path]);
    }
    for (target, path) in &mounts.links {
        if let Some(folder) = path.parent() {
            refuse_symlinked_mountpoint(host, private_home, folder)?;
        }
        a.add([&"--symlink", target, path]);
    }
    let mut binds: Vec<(PathBuf, &str)> = Vec::new();
    for path in mounts.read.iter().chain(&policy.read) {
        binds.push((settled(host, path, &writable)?, "--ro-bind"));
    }
    for path in mounts.write.iter().chain(&policy.write) {
        let path = settled(host, path, &writable)?;
        refuse_broad_write(host, &path)?;
        binds.push((path, "--bind"));
    }
    // Parents before children, or a parent mount would cover its children.
    // Read-only sorts last on a tie, so the stricter rule wins.
    binds.sort_by_key(|(p, flag)| (p.components().count(), *flag == "--ro-bind"));
    for (i, (path, flag)) in binds.iter().enumerate() {
        refuse_symlinked_mountpoint(host, private_home, path)?;
        // Already there with its parent. As a mount of its own, nothing could be
        // moved from the parent into it, which some games do to update themselves.
        let parent = binds[..i].iter().rev().find(|(p, _)| path.starts_with(p));
        if *flag == "--bind" && parent.is_some_and(|(_, flag)| *flag == "--bind") {
            continue;
        }
        a.same(flag, path);
    }
    if policy.allows(Wayland) || policy.allows(X11) {
        for path in cursor_files(host) {
            // A game can do without its cursor, so this is no reason to fail.
            if let Ok(source) = settled(host, &path, &writable)
                && refuse_symlinked_mountpoint(host, private_home, &path).is_ok()
            {
                a.add([&"--ro-bind", &source, &path]);
            }
        }
    }
    for (source, dest) in &mounts.overlay {
        refuse_symlinked_mountpoint(host, private_home, dest)?;
        a.add([&"--overlay-src", source, &"--tmp-overlay", dest]);
    }

    a.add([&"--chdir", &cwd, &"--"]);
    Ok(a.0)
}

/// What to put in front of the game inside the sandbox; see `WAIT_FOR_ALL`.
pub fn wait_args() -> Vec<OsString> {
    ["/usr/bin/sh", "-c", WAIT_FOR_ALL, "asterism"]
        .map(OsString::from)
        .into()
}

/// The files of the user's cursor theme, and of the themes it builds on, that
/// are in the home folder. Those of the system are in /usr.
fn cursor_files(host: &Host) -> Vec<PathBuf> {
    let folders = [host.xdg_data.join("icons"), host.home.join(".icons")];
    let theme = host.var("XCURSOR_THEME").unwrap_or("default");
    // Programs fall back to `default`.
    let mut themes = vec![theme.to_string(), "default".into()];
    let mut files = Vec::new();
    let mut next = 0;
    while let Some(theme) = themes.get(next).cloned() {
        next += 1;
        // Themes are downloads: a name must not lead to another folder.
        let mut parts = Path::new(&theme).components();
        if !matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        ) {
            continue;
        }
        for folder in &folders {
            let index = folder.join(&theme).join("index.theme");
            let text = std::fs::read_to_string(&index).unwrap_or_default();
            let inherits = text.lines().filter_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "Inherits").then_some(value)
            });
            for name in inherits.flat_map(|names| names.split([',', ';'])) {
                let name = name.trim().to_string();
                if !themes.contains(&name) {
                    themes.push(name);
                }
            }
            let cursors = folder.join(&theme).join("cursors");
            files.extend(index.is_file().then_some(index));
            files.extend(cursors.is_dir().then_some(cursors));
        }
    }
    files.dedup();
    files
}

fn devices(a: &mut Args, policy: &Policy) {
    if policy.allows(Gpu) {
        a.same("--dev-bind-try", Path::new("/dev/dri"));
        a.same("--dev-bind-try", Path::new("/dev/kfd"));
        // NVIDIA's driver finds no GPU without the folders of its modules.
        for (flag, dir) in [("--dev-bind-try", "/dev"), ("--ro-bind-try", "/sys/module")] {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.file_name().to_string_lossy().starts_with("nvidia") {
                    a.same(flag, &entry.path());
                }
            }
        }
    }
    let input = policy.allows(Gamepads) || policy.allows(AllInput);
    if policy.allows(Gpu) || input {
        for dir in ["bus", "class", "dev", "devices"] {
            a.same("--ro-bind-try", &Path::new("/sys").join(dir));
        }
    }
    if input {
        a.same("--ro-bind-try", Path::new("/run/udev"));
    }
    if policy.allows(AllInput) {
        a.same("--dev-bind-try", Path::new("/dev/input"));
    } else if policy.allows(Gamepads) {
        for node in gamepads() {
            a.same("--dev-bind-try", &node);
        }
    }
}

/// Input nodes udev has tagged as joysticks. Keyboards and mice are left out:
/// a game that can read their nodes can log everything typed.
fn gamepads() -> Vec<PathBuf> {
    let is_joystick = |sys: &Path| -> Option<bool> {
        let dev = std::fs::read_to_string(sys.join("dev")).ok()?;
        let data = std::fs::read_to_string(format!("/run/udev/data/c{}", dev.trim())).ok()?;
        let has = |key: &str| data.lines().any(|l| l == format!("E:{key}=1"));
        Some(has("ID_INPUT_JOYSTICK") && !has("ID_INPUT_KEYBOARD"))
    };
    std::fs::read_dir("/sys/class/input")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| is_joystick(&e.path()).unwrap_or(false))
        .map(|e| Path::new("/dev/input").join(e.file_name()))
        .collect()
}

fn sockets(a: &mut Args, host: &Host, policy: &Policy) {
    if policy.allows(Wayland)
        && let Some(display) = host.var("WAYLAND_DISPLAY")
    {
        // join() keeps an absolute WAYLAND_DISPLAY as it is.
        a.same("--ro-bind-try", &host.runtime_dir.join(display));
    }
    if policy.allows(X11) {
        if let Some(number) = host.var("DISPLAY").and_then(display_number) {
            let socket = format!("/tmp/.X11-unix/X{number}");
            a.same("--ro-bind-try", Path::new(&socket));
        }
        if let Some(auth) = host.var("XAUTHORITY") {
            a.same("--ro-bind-try", Path::new(auth));
        }
    }
    if policy.allows(Audio) {
        // Prefer the PulseAudio socket: PipeWire's own also lists cameras and
        // screen captures.
        let pulse = host.runtime_dir.join("pulse/native");
        if pulse.exists() {
            a.same("--ro-bind-try", &pulse);
        } else {
            a.same("--ro-bind-try", &host.runtime_dir.join("pipewire-0"));
        }
    }
    if policy.allows(SessionBus)
        && let Some(path) = host
            .var("DBUS_SESSION_BUS_ADDRESS")
            .and_then(|a| a.strip_prefix("unix:path="))
            .and_then(|a| a.split(',').next())
    {
        a.same("--ro-bind-try", Path::new(path));
    }
}

/// `:1.0` -> `1`. Remote displays have no local socket.
fn display_number(display: &str) -> Option<&str> {
    let number = display.strip_prefix(':')?.split('.').next()?;
    (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then_some(number)
}

fn existing(host: &Host, path: &Path) -> Result<PathBuf> {
    let path = host.expand(path);
    if !path.is_absolute() {
        bail!("sandbox path '{}' must be absolute", path.display());
    }
    path.canonicalize()
        .with_context(|| format!("sandbox path '{}'", path.display()))
}

/// Like `existing`, but refuse a path that a game may have redirected: one that
/// passes through a folder the game can write to, yet ends up outside of it.
/// Otherwise a game could replace its own prefix with a link to `~/.ssh`.
pub(crate) fn settled(host: &Host, path: &Path, writable: &[PathBuf]) -> Result<PathBuf> {
    existing(host, path)?;
    not_redirected(&host.expand(path), writable)
}

/// The same for a path that may not exist.
pub(crate) fn not_redirected(path: &Path, writable: &[PathBuf]) -> Result<PathBuf> {
    // A link can lead through such a folder, too.
    let steps = paths::steps(path);
    let real = steps.last().cloned().unwrap_or_default();
    for w in writable {
        if !real.starts_with(w) && steps.iter().any(|step| step.starts_with(w)) {
            bail!(
                "{} leads out of {}, which the game can change, to {}. Use the real path if \
                 this is intended",
                path.display(),
                w.display(),
                real.display()
            );
        }
    }
    Ok(real)
}

/// Whether a path could be granted, to report problems when it is added
/// instead of at the next launch.
pub fn check_path(host: &Host, path: &Path, writable: bool) -> Result<()> {
    let path = existing(host, path)?;
    if writable {
        refuse_broad_write(host, &path)?;
    }
    Ok(())
}

/// A game able to write to the real home or to Asterism's own files could
/// simply switch its sandbox off for the next launch.
fn refuse_broad_write(host: &Host, path: &Path) -> Result<()> {
    let real = |p: &PathBuf| p.canonicalize().unwrap_or_else(|_| p.clone());
    let (config, data) = (real(&host.config_dir), real(&host.data_dir));
    let contains_protected = [&host.home, &config, &data]
        .into_iter()
        .any(|p| p.starts_with(path));
    if contains_protected || path.starts_with(&config) {
        bail!(
            "refusing to give a sandboxed game write access to {}: it contains your home \
             directory or Asterism's own files. Set a narrower `dir`/`write` path, or use \
             sandbox mode \"off\" if that is really what you want",
            path.display()
        );
    }
    Ok(())
}

/// bubblewrap creates missing mount points inside the private home, which the
/// game controls. Don't let a planted symlink redirect that onto the host.
fn refuse_symlinked_mountpoint(host: &Host, private_home: &Path, dest: &Path) -> Result<()> {
    let Ok(relative) = dest.strip_prefix(&host.home) else {
        return Ok(());
    };
    let mut path = private_home.to_path_buf();
    for part in relative.components() {
        if let Component::Normal(name) = part {
            path.push(name);
        }
        if path.is_symlink() {
            bail!(
                "{} is a symlink where the sandbox needs a mount point; remove it to continue",
                path.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(text: &str) -> SandboxLayer {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn strict_is_the_default_and_has_no_network() {
        let p = Policy::resolve(&[]).unwrap();
        assert_eq!(p.mode, Mode::Strict);
        for denied in [Network, AllInput, SessionBus] {
            assert!(!p.allows(denied), "{denied}");
        }
    }

    #[test]
    fn relaxed_never_includes_the_session_bus() {
        let p = Policy::resolve(&[layer("mode='relaxed'")]).unwrap();
        assert!(p.allows(Network) && !p.allows(SessionBus));
    }

    #[test]
    fn later_layers_override_earlier_ones() {
        let p = Policy::resolve(&[
            layer("mode='relaxed'\ndeny=['audio','gpu']"),
            layer("mode='strict'\nallow=['audio','network']"),
        ])
        .unwrap();
        assert_eq!(p.mode, Mode::Strict);
        assert!(p.allows(Audio) && p.allows(Network) && !p.allows(Gpu));
    }

    #[test]
    fn contradictions_are_errors() {
        assert!(Policy::resolve(&[layer("allow=['gpu']\ndeny=['gpu']")]).is_err());
    }

    #[test]
    fn display_numbers() {
        assert_eq!(display_number(":0"), Some("0"));
        assert_eq!(display_number(":12.0"), Some("12"));
        assert_eq!(display_number("remote:0"), None);
        assert_eq!(display_number(":../x"), None);
    }
}
