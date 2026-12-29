//! Programs that help a game along: GameMode, MangoHud and gamescope.

use crate::config::Runner;
use crate::variables::Variable;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

/// The settings for all of them, in one layer or with all layers merged.
/// `None` means that a layer says nothing about it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tools {
    pub gamemode: Option<bool>,
    pub mangohud: Mangohud,
    pub gamescope: Gamescope,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Mangohud {
    pub enabled: Option<bool>,
    /// One of MangoHud's own layouts, 1 to 4, instead of your configuration.
    pub preset: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Gamescope {
    pub enabled: Option<bool>,
    pub window: Option<WindowMode>,
    /// What gamescope draws at; the screen's resolution unless set.
    pub output: Option<Size>,
    /// What the game sees and draws at; the same as `output` unless set.
    pub game: Option<Size>,
    /// 0 for no limit.
    pub fps: Option<u32>,
    pub filter: Option<Filter>,
    /// For the filters that sharpen: 0 is the strongest, 20 the weakest.
    #[serde(deserialize_with = "sharpness")]
    pub sharpness: Option<u32>,
    pub scaler: Option<Scaler>,
    pub hdr: Option<bool>,
    /// Variable refresh rate.
    pub vrr: Option<bool>,
    /// Keep the mouse in the game, even if the game doesn't ask for it.
    pub lock_cursor: Option<bool>,
    /// More arguments for gamescope itself.
    pub args: Option<Vec<String>>,
}

pub const WEAKEST_SHARPNESS: u32 = 20;

fn sharpness<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u32>, D::Error> {
    let value = u32::deserialize(input)?;
    if value > WEAKEST_SHARPNESS {
        return Err(D::Error::custom("sharpness goes from 0 to 20"));
    }
    Ok(Some(value))
}

/// Written as "2560x1440".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowMode {
    Fullscreen,
    Borderless,
    Window,
}

/// How a picture is enlarged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Filter {
    Linear,
    Nearest,
    Pixel,
    Fsr,
    Nis,
    Sgsr,
}

/// What size a picture is enlarged to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scaler {
    Auto,
    Integer,
    Fit,
    Fill,
    Stretch,
}

impl FromStr for Size {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let parse = || {
            let (width, height) = text.split_once(['x', '×'])?;
            Some(Size {
                width: width.trim().parse().ok()?,
                height: height.trim().parse().ok()?,
            })
        };
        parse()
            .filter(|size| size.width > 0 && size.height > 0)
            .ok_or_else(|| format!("'{text}' is not a resolution; write it like 2560x1440"))
    }
}

/// For serde.
impl TryFrom<String> for Size {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

// The names below are both what settings files and gamescope use.

impl fmt::Display for WindowMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            WindowMode::Fullscreen => "fullscreen",
            WindowMode::Borderless => "borderless",
            WindowMode::Window => "window",
        })
    }
}

impl fmt::Display for Filter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Filter::Linear => "linear",
            Filter::Nearest => "nearest",
            Filter::Pixel => "pixel",
            Filter::Fsr => "fsr",
            Filter::Nis => "nis",
            Filter::Sgsr => "sgsr",
        })
    }
}

impl fmt::Display for Scaler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Scaler::Auto => "auto",
            Scaler::Integer => "integer",
            Scaler::Fit => "fit",
            Scaler::Fill => "fill",
            Scaler::Stretch => "stretch",
        })
    }
}

impl Tools {
    /// Put a layer on top: whatever it sets wins.
    pub fn apply(&mut self, layer: &Tools) {
        let (hud, scope) = (&layer.mangohud, &layer.gamescope);
        let old = std::mem::take(self);
        *self = Tools {
            gamemode: layer.gamemode.or(old.gamemode),
            mangohud: Mangohud {
                enabled: hud.enabled.or(old.mangohud.enabled),
                preset: hud.preset.or(old.mangohud.preset),
            },
            gamescope: Gamescope {
                enabled: scope.enabled.or(old.gamescope.enabled),
                window: scope.window.or(old.gamescope.window),
                output: scope.output.or(old.gamescope.output),
                game: scope.game.or(old.gamescope.game),
                fps: scope.fps.or(old.gamescope.fps),
                filter: scope.filter.or(old.gamescope.filter),
                sharpness: scope.sharpness.or(old.gamescope.sharpness),
                scaler: scope.scaler.or(old.gamescope.scaler),
                hdr: scope.hdr.or(old.gamescope.hdr),
                vrr: scope.vrr.or(old.gamescope.vrr),
                lock_cursor: scope.lock_cursor.or(old.gamescope.lock_cursor),
                args: scope.args.clone().or(old.gamescope.args),
            },
        };
    }

    pub fn uses_gamemode(&self) -> bool {
        self.gamemode == Some(true)
    }

    pub fn uses_mangohud(&self) -> bool {
        self.mangohud.enabled == Some(true)
    }

    pub fn uses_gamescope(&self) -> bool {
        self.gamescope.enabled == Some(true)
    }

    /// Whether gamescope uses a filter that `sharpness` applies to.
    pub fn sharpens(&self) -> bool {
        let filter = self.gamescope.filter;
        let sharpening = matches!(filter, Some(Filter::Fsr | Filter::Nis | Filter::Sgsr));
        self.uses_gamescope() && sharpening
    }

    /// Variables for the game, below its own.
    pub fn variables(&self, runner: Runner) -> Vec<Variable> {
        let mut out = Vec::new();
        if self.uses_mangohud()
            && let Some(preset) = self.mangohud.preset
        {
            out.push(Variable {
                name: "MANGOHUD_CONFIG",
                value: format!("preset={preset}"),
                option: "MangoHud",
            });
        }
        let hdr = self.uses_gamescope() && self.gamescope.hdr == Some(true);
        // Steam may use Proton. Linux games ignore it.
        if hdr && runner != Runner::Native {
            out.push(Variable {
                name: "DXVK_HDR",
                value: "1".into(),
                option: "HDR",
            });
        }
        out
    }

    /// Arguments for gamescope, up to where the program to run follows.
    pub fn gamescope_args(&self, screen: Option<Size>) -> Vec<String> {
        let scope = &self.gamescope;
        let mut args: Vec<String> = Vec::new();
        // On its own, gamescope would use 1280x720.
        if let Some(size) = scope.output.or(screen) {
            args.extend(["-W".into(), size.width.to_string()]);
            args.extend(["-H".into(), size.height.to_string()]);
        }
        if let Some(size) = scope.game {
            args.extend(["-w".into(), size.width.to_string()]);
            args.extend(["-h".into(), size.height.to_string()]);
        }
        if let Some(fps) = scope.fps.filter(|fps| *fps > 0) {
            // The limit is a divisor of the refresh rate, so both are needed: the
            // rate alone doesn't slow down games that draw without VSync.
            args.extend(["-r".into(), fps.to_string()]);
            args.extend(["--framerate-limit".into(), fps.to_string()]);
        }
        if let Some(filter) = scope.filter {
            args.extend(["-F".into(), filter.to_string()]);
        }
        if self.sharpens()
            && let Some(sharpness) = scope.sharpness
        {
            args.extend(["--sharpness".into(), sharpness.to_string()]);
        }
        if let Some(scaler) = scope.scaler {
            args.extend(["-S".into(), scaler.to_string()]);
        }
        match scope.window.unwrap_or(WindowMode::Fullscreen) {
            WindowMode::Fullscreen => args.push("-f".into()),
            WindowMode::Borderless => args.push("-b".into()),
            WindowMode::Window => {}
        }
        if scope.hdr == Some(true) {
            args.push("--hdr-enabled".into());
        }
        if scope.vrr == Some(true) {
            args.push("--adaptive-sync".into());
        }
        if scope.lock_cursor == Some(true) {
            args.push("--force-grab-cursor".into());
        }
        // Drawn by gamescope, instead of by a library loaded into the game.
        if self.uses_mangohud() {
            args.push("--mangoapp".into());
        }
        args.extend(scope.args.iter().flatten().cloned());
        args.push("--".into());
        args
    }
}

/// The resolution of the largest connected screen.
pub fn screen() -> Option<Size> {
    largest_screen(Path::new("/sys/class/drm"))
}

fn largest_screen(folder: &Path) -> Option<Size> {
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let read = |name| std::fs::read_to_string(entry.path().join(name)).ok();
            if read("enabled")?.trim() != "enabled" {
                return None;
            }
            // The preferred mode comes first.
            read("modes")?.lines().next()?.parse::<Size>().ok()
        })
        .max_by_key(|size| u64::from(size.width) * u64::from(size.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolutions() {
        let size = "2560 x 1440".parse::<Size>().unwrap();
        assert_eq!(size.to_string(), "2560x1440");
        for bad in ["", "1080p", "0x0", "1920x", "-1x5", "1920x1080i"] {
            assert!(bad.parse::<Size>().is_err(), "{bad}");
        }
    }

    #[test]
    fn layers_only_change_what_they_set() {
        let layer = |text: &str| Tools {
            gamescope: toml::from_str(text).unwrap(),
            ..Default::default()
        };
        let mut tools = layer("enabled=true\nfps=60\nfilter='fsr'\noutput='3840x2160'");
        let args = tools.gamescope_args(None).join(" ");
        assert!(args.contains("-r 60 --framerate-limit 60"), "{args}");
        tools.apply(&layer("fps=0\ngame='1920x1080'\nwindow='borderless'"));
        assert!(tools.uses_gamescope() && !tools.uses_mangohud());
        assert_eq!(
            tools.gamescope_args(None).join(" "),
            "-W 3840 -H 2160 -w 1920 -h 1080 -F fsr -b --"
        );
        tools.apply(&layer("sharpness=5"));
        let args = tools.gamescope_args(None).join(" ");
        assert!(args.contains("-F fsr --sharpness 5"), "{args}");
        // Not a filter that sharpens.
        tools.apply(&layer("filter='linear'"));
        let args = tools.gamescope_args(None).join(" ");
        assert!(!args.contains("sharpness"), "{args}");
        assert!(toml::from_str::<Gamescope>("sharpness=21").is_err());
        assert!(!args.contains("cursor"), "{args}");
        tools.apply(&layer("lock_cursor=true"));
        let args = tools.gamescope_args(None).join(" ");
        assert!(args.contains("--force-grab-cursor"), "{args}");
        tools.apply(&layer("enabled=false"));
        assert!(!tools.uses_gamescope());
    }

    #[test]
    fn the_largest_enabled_screen_counts() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, enabled, modes) in [
            ("card1-DP-1", "enabled\n", "2560x1440\n1920x1080\n"),
            ("card1-DP-2", "enabled\n", "1920x1200\n"),
            ("card1-HDMI-A-1", "disabled\n", "3840x2160\n"),
        ] {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("enabled"), enabled).unwrap();
            std::fs::write(dir.join("modes"), modes).unwrap();
        }
        let size = largest_screen(tmp.path()).unwrap();
        assert_eq!(size.to_string(), "2560x1440");
    }
}
