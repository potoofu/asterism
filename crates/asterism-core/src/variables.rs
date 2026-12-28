//! Environment variables that options set, and what happens if the same ones
//! are also set by hand.

use crate::config::{Resolved, Runner};
use crate::locale;

#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub name: &'static str,
    pub value: String,
    /// The option that sets it, as it is called in the GUI.
    pub option: &'static str,
}

const LANGUAGE: &str = "Language and region";

/// Language, region and time zone.
pub fn region(settings: &Resolved) -> Vec<Variable> {
    let mut out = Vec::new();
    if let Some(name) = &settings.locale {
        let values = [
            ("LANG", name.as_str()),
            ("LC_ALL", name),
            // Proton ignores LC_ALL and wants this one instead.
            ("HOST_LC_ALL", name),
            // A list of preferred languages, which would win over the others.
            ("LANGUAGE", ""),
        ];
        out.extend(values.map(|(name, value)| Variable {
            name,
            value: value.into(),
            option: LANGUAGE,
        }));
    }
    if let Some(zone) = &settings.timezone {
        out.push(Variable {
            name: "TZ",
            value: zone.clone(),
            option: "Time zone",
        });
    }
    out
}

/// Everything that options set.
pub fn all(settings: &Resolved, runner: Runner) -> Vec<Variable> {
    let mut out = region(settings);
    out.extend(settings.tools.variables(runner));
    let windows = matches!(runner, Runner::Wine | Runner::Proton);
    if windows && !settings.dll_overrides.is_empty() {
        let overrides = settings.dll_overrides.iter();
        let list: Vec<_> = overrides
            .map(|(dll, order)| format!("{dll}={order}"))
            .collect();
        out.push(Variable {
            name: "WINEDLLOVERRIDES",
            value: list.join(";"),
            option: "DLL Overrides",
        });
    }
    out
}

/// A variable that is set by hand and gets in the way of an option, or the
/// other way around.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    pub name: String,
    pub by_hand: String,
    /// What comes of it, as a sentence.
    pub effect: String,
}

pub fn conflicts(settings: &Resolved, runner: Runner) -> Vec<Conflict> {
    // Steam doesn't pass any of this on to its games.
    if runner == Runner::Steam {
        return Vec::new();
    }
    let mut out = Vec::new();
    for v in all(settings, runner) {
        let Some(by_hand) = settings.env.get(v.name) else {
            continue;
        };
        let equal = *by_hand == v.value || v.option == LANGUAGE && locale::same(by_hand, &v.value);
        // LANG comes below. LANGUAGE is only emptied to stay out of the way.
        if !equal && !["LANG", "LANGUAGE"].contains(&v.name) {
            out.push(Conflict {
                name: v.name.into(),
                by_hand: by_hand.clone(),
                effect: format!("Used instead of {} from “{}”", v.value, v.option),
            });
        }
    }
    // LC_ALL, which the option sets, beats LANG and those for single topics.
    if let Some(locale) = &settings.locale {
        for (name, by_hand) in &settings.env {
            let weaker = name == "LANG" || name.starts_with("LC_") && name != "LC_ALL";
            if weaker && !locale::same(by_hand, locale) {
                out.push(Conflict {
                    name: name.clone(),
                    by_hand: by_hand.clone(),
                    effect: format!("Has no effect while “{LANGUAGE}” is set"),
                });
            }
        }
    }
    // Always set by Asterism, whatever the options are.
    let fixed: &[(&str, &str)] = match runner {
        Runner::Wine => &[("WINEPREFIX", "the game's own prefix")],
        Runner::Proton => &[
            ("WINEPREFIX", "the game's own prefix"),
            ("PROTONPATH", "the choice in “Proton build”"),
        ],
        _ => &[],
    };
    for (name, replaces) in fixed {
        if let Some(by_hand) = settings.env.get(*name) {
            out.push(Conflict {
                name: name.to_string(),
                by_hand: by_hand.clone(),
                effect: format!("Used instead of {replaces}"),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Game, Global, resolve};
    use crate::sandbox::SandboxLayer;

    fn found(runner: Runner, text: &str) -> Vec<String> {
        let base = format!("name='G'\nrunner='{runner}'\nexe='/g'\nappid=1\n{text}");
        let game = Game::parse("g", &base).unwrap();
        let settings = resolve(&Global::default(), &game, &SandboxLayer::default());
        let found = conflicts(&settings, runner).into_iter();
        found.map(|c| format!("{}={}", c.name, c.by_hand)).collect()
    }

    #[test]
    fn only_real_differences_are_conflicts() {
        let region = "locale='ja_JP.UTF-8'\ntimezone='Asia/Tokyo'\n";
        let with = |env: &str| found(Runner::Wine, &format!("{region}env={{{env}}}"));
        assert_eq!(with("LC_ALL='C',TZ='UTC'"), ["LC_ALL=C", "TZ=UTC"]);
        assert!(with("LC_ALL='ja_JP.utf8',TZ='Asia/Tokyo',LANGUAGE='ja',A='1'").is_empty());
        assert_eq!(
            with("LANG='C',LC_TIME='C',LC_ALL='ja_JP.UTF-8'"),
            ["LANG=C", "LC_TIME=C"]
        );
        // Without the options, there is nothing to conflict with.
        assert!(found(Runner::Wine, "env={LC_ALL='C'}").is_empty());
    }

    #[test]
    fn other_options_count_too() {
        let text = "env={WINEDLLOVERRIDES='x=n',PROTONPATH='/p',MANGOHUD_CONFIG='fps'}\n\
                    mangohud={preset=2,enabled=true}\ndll_overrides={d='b'}";
        let expected = [
            "MANGOHUD_CONFIG=fps",
            "WINEDLLOVERRIDES=x=n",
            "PROTONPATH=/p",
        ];
        assert_eq!(found(Runner::Proton, text), expected);
        assert!(found(Runner::Steam, text).is_empty());
    }
}
