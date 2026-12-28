//! What somebody has put into Steam's launch options by hand, as far as
//! Asterism has a setting for it.
//!
//! This only understands simple commands. Whatever it doesn't is not mentioned
//! and always kept: people may have their reasons.

use crate::config::{Resolved, Runner};
use crate::steam::COMMAND;
use crate::variables;
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// With its name.
    Variable(String),
    GameMode,
    MangoHud,
    Gamescope,
    Wrapper,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub kind: Kind,
    /// As it was written.
    pub text: String,
    /// Asterism does the same already, so it isn't needed in Steam.
    pub covered: bool,
    range: Range<usize>,
}

/// One word of a command.
struct Word {
    /// Without quotes.
    value: String,
    range: Range<usize>,
    /// Depends on something that only the shell knows.
    dynamic: bool,
}

/// `None` if this is more than a simple command.
fn words(text: &str) -> Option<Vec<Word>> {
    let mut out = Vec::new();
    let mut word: Option<Word> = None;
    let mut quote = None;
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        if quote.is_none() && c.is_whitespace() {
            out.extend(word.take());
            continue;
        }
        let word = word.get_or_insert(Word {
            value: String::new(),
            range: at..at,
            dynamic: false,
        });
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (Some('\''), c) => word.value.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (_, '\\') => {
                let (_, next) = chars.next()?;
                // In quotes, it only counts before some characters.
                if quote.is_some() && !['"', '\\', '$', '`'].contains(&next) {
                    word.value.push('\\');
                }
                word.value.push(next);
            }
            (_, '`') => return None,
            (None, ';' | '&' | '|' | '<' | '>' | '(' | ')' | '#') => return None,
            (_, c) => {
                word.dynamic |= c == '$';
                word.value.push(c);
            }
        }
        word.range.end = chars.clone().next().map_or(text.len(), |(next, _)| next);
    }
    out.extend(word);
    quote.is_none().then_some(out)
}

/// `NAME=value`
fn variable(word: &Word) -> Option<(&str, &str)> {
    let (name, value) = word.value.split_once('=')?;
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let starts_well = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    (starts_well && name.chars().all(valid)).then_some((name, value))
}

/// The program in front of `steam-run`, without quotes, and where it is.
pub(crate) fn asterism(options: &str) -> Option<(String, Range<usize>)> {
    let words = words(options)?;
    let at = words.iter().position(|w| w.value == "steam-run")?;
    let program = words.get(at.checked_sub(1)?)?;
    (!program.dynamic).then(|| (program.value.clone(), program.range.clone()))
}

/// The parts of these launch options that Asterism has a setting for.
/// `settings` are those of the game. Arguments for the game itself are fine
/// where they are, and left out.
pub fn parts(options: &str, settings: &Resolved) -> Vec<Part> {
    let words = words(options).unwrap_or_default();
    let Some(end) = words.iter().position(|w| w.value == COMMAND) else {
        // Without it, everything is an argument.
        return Vec::new();
    };
    let words = &words[..end];
    let known = variables::all(settings, Runner::Steam);
    let tools = &settings.tools;
    let is_ours = |i: usize| words.get(i + 1).is_some_and(|w| w.value == "steam-run");
    let is_known = |i: usize| {
        let name = words[i].value.as_str();
        ["env", "gamemoderun", "mangohud", "gamescope"].contains(&name) || is_ours(i)
    };

    let mut out = Vec::new();
    // Variables only come first, or after `env`.
    let mut at_start = true;
    let mut i = 0;
    while i < words.len() {
        let first = i;
        i += 1;
        let found = match words[first].value.as_str() {
            _ if at_start && variable(&words[first]).is_some() => {
                let (name, value) = variable(&words[first]).unwrap_or_default();
                match name {
                    "MANGOHUD" if value == "1" => Some((Kind::MangoHud, tools.uses_mangohud())),
                    // Only makes sense at exactly this place.
                    "LD_PRELOAD" => None,
                    _ => {
                        let covered =
                            settings.env.contains_key(name) || known.iter().any(|v| v.name == name);
                        Some((Kind::Variable(name.into()), covered))
                    }
                }
            }
            "env" => {
                at_start = true;
                continue;
            }
            _ if is_ours(first) => {
                i += 1;
                None
            }
            "gamemoderun" => Some((Kind::GameMode, tools.uses_gamemode())),
            "mangohud" => {
                while words.get(i).is_some_and(|w| w.value.starts_with("--")) {
                    i += 1;
                }
                Some((Kind::MangoHud, tools.uses_mangohud()))
            }
            "gamescope" => {
                // Its own arguments end here; otherwise it's unclear where.
                match words[i..].iter().position(|w| w.value == "--") {
                    Some(length) => i += length + 1,
                    None => return Vec::new(),
                }
                Some((Kind::Gamescope, tools.uses_gamescope()))
            }
            _ => {
                while i < words.len() && !is_known(i) {
                    i += 1;
                }
                let own = words[first..i].iter().map(|w| &w.value);
                Some((Kind::Wrapper, own.eq(settings.wrappers.iter())))
            }
        };
        at_start &= variable(&words[first]).is_some();
        let dynamic = words[first..i].iter().any(|w| w.dynamic);
        if let Some((kind, covered)) = found.filter(|_| !dynamic) {
            let range = words[first].range.start..words[i - 1].range.end;
            out.push(Part {
                kind,
                text: options[range.clone()].into(),
                covered,
                range,
            });
        }
    }
    out
}

/// The launch options without what Asterism does already.
pub fn without_covered(options: &str, parts: &[Part]) -> String {
    let mut out = options.to_string();
    for part in parts.iter().rev().filter(|p| p.covered) {
        let rest = out[part.range.end..].trim_start().to_string();
        out.truncate(part.range.start);
        out += &rest;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Game, Global, resolve};
    use crate::sandbox::SandboxLayer;

    fn settings(text: &str) -> Resolved {
        let game = Game::parse("g", &format!("name='G'\nrunner='steam'\nappid=1\n{text}"));
        resolve(&Global::default(), &game.unwrap(), &SandboxLayer::default())
    }

    fn found(options: &str) -> Vec<(Kind, String)> {
        let parts = parts(options, &settings("")).into_iter();
        parts.map(|p| (p.kind, p.text)).collect()
    }

    #[test]
    fn finds_what_asterism_has_a_setting_for() {
        let variable = |name: &str, text: &str| (Kind::Variable(name.into()), text.to_string());
        let options = "A=1 B='x y' gamemoderun gamescope -W 1920 -f -- env C=2 mangohud --dlsym \
                       taskset -c 0-3 %command% -novid D=3";
        let expected = [
            variable("A", "A=1"),
            variable("B", "B='x y'"),
            (Kind::GameMode, "gamemoderun".into()),
            (Kind::Gamescope, "gamescope -W 1920 -f --".into()),
            variable("C", "C=2"),
            (Kind::MangoHud, "mangohud --dlsym".into()),
            (Kind::Wrapper, "taskset -c 0-3".into()),
        ];
        assert_eq!(found(options), expected);
        let ours = "MANGOHUD=1 '/my apps/asterism' steam-run gamemoderun %command%";
        let kinds: Vec<_> = found(ours).into_iter().map(|(kind, _)| kind).collect();
        assert_eq!(kinds, [Kind::MangoHud, Kind::GameMode]);
    }

    #[test]
    fn leaves_alone_what_it_does_not_understand() {
        for options in [
            "",
            "-novid -w 1920",
            "gamemoderun",
            "asterism steam-run %command% -novid",
            "sleep 1; gamemoderun %command%",
            "A=`date` %command%",
            "A='1 %command%",
            "gamescope -f %command%",
            "LD_PRELOAD= %command%",
            "A=$HOME/x B=\"$C\" %command%",
        ] {
            assert_eq!(found(options), [], "{options}");
        }
    }

    #[test]
    fn takes_out_only_what_is_set_in_asterism() {
        let options = "A=1 TZ=UTC B=2 gamemoderun  mangohud strace -f %command% -x 'a  b'";
        let rest = |text: &str| without_covered(options, &parts(options, &settings(text)));
        assert_eq!(rest(""), options);
        assert_eq!(
            rest("gamemode=true\ntimezone='Asia/Tokyo'\nenv={A='5'}"),
            "B=2 mangohud strace -f %command% -x 'a  b'"
        );
        let all = "gamemode=true\ntimezone='UTC'\nenv={A='1',B='2'}\nwrappers=['strace','-f']\n\
                   mangohud={enabled=true}";
        assert_eq!(rest(all), "%command% -x 'a  b'");
    }
}
