//! Making a game believe that the system is set to another language and
//! country. Wine derives the Windows region and code page from this, which
//! some games check, or need to show their text correctly.

use crate::host::Host;
use anyhow::{Result, bail};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct Locale {
    /// As used in settings, for example `ja_JP.UTF-8`.
    pub name: String,
    /// For example "Japanese (Japan)".
    pub label: String,
}

/// The locales that are installed on this system. Others have no effect.
pub fn installed(host: &Host) -> Vec<Locale> {
    let Some(program) = host.find_program("locale") else {
        return Vec::new();
    };
    let output = Command::new(program).arg("-av").env("LC_ALL", "C").output();
    match output {
        Ok(output) => parse(&String::from_utf8_lossy(&output.stdout)),
        Err(_) => Vec::new(),
    }
}

/// `text` has a block for each locale, starting with `locale: ja_JP.utf8 ...`,
/// followed by lines like `language | Japanese`.
fn parse(text: &str) -> Vec<Locale> {
    let mut out = Vec::new();
    for block in text.split("locale: ").skip(1) {
        let name = block.split_whitespace().next().unwrap_or_default();
        let field = |key: &str| {
            block.lines().find_map(|line| {
                let (k, value) = line.split_once(" | ")?;
                (k.trim() == key).then(|| value.trim().to_string())
            })
        };
        // "C" has no language. Old encodings only cause trouble.
        if let Some(language) = field("language")
            && name.contains(".utf8")
        {
            let label = match field("territory") {
                Some(country) => format!("{language} ({country})"),
                None => language,
            };
            let name = name.replace(".utf8", ".UTF-8");
            out.push(Locale { name, label });
        }
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out
}

/// `ja_JP.utf8` and `ja_JP.UTF-8` are the same.
pub fn same(a: &str, b: &str) -> bool {
    let simple = |s: &str| s.replace('-', "").to_lowercase();
    simple(a) == simple(b)
}

/// How to get more of them. Arch, Debian, Gentoo and their relatives build
/// locales from a list; Fedora, openSUSE and others have packages.
pub fn how_to_add() -> &'static str {
    match has_list() {
        true => "Enable more in /etc/locale.gen, then run “sudo locale-gen”",
        false => "Your system's language packs add more",
    }
}

fn has_list() -> bool {
    Path::new("/etc/locale.gen").is_file()
}

/// A missing locale would silently become plain English.
pub fn check(host: &Host, name: &str) -> Result<()> {
    let installed = installed(host);
    if installed.is_empty() || installed.iter().any(|l| same(&l.name, name)) {
        return Ok(());
    }
    bail!(
        "the language {name} is not installed on this system. {}",
        match has_list() {
            true => "Enable it in /etc/locale.gen, then run: sudo locale-gen",
            false => "Install the language pack for it from your distribution",
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_parsed() {
        let text = "locale: ja_JP.utf8      archive: /usr/lib/locale/locale-archive\n---\n    \
                    title | Japanese language locale for Japan\n language | Japanese\n\
                    territory | Japan\n\nlocale: ja_JP.eucjp  archive: /x\n language | Japanese\n\n\
                    locale: C.utf8  directory: /usr/lib/locale/C.utf8\n    title | C locale\n";
        let expected = Locale {
            name: "ja_JP.UTF-8".into(),
            label: "Japanese (Japan)".into(),
        };
        assert_eq!(parse(text), [expected]);
        assert!(same("ja_JP.utf8", "ja_JP.UTF-8") && !same("ja_JP.utf8", "en_US.utf8"));
    }
}
