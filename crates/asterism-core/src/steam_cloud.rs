//! Where Steam Cloud looks for a game's saves, from Steam's own copy of its
//! app data. That format is Steam's private business and may change at any
//! time, so whatever can't be read counts as unknown instead of as an error.

use crate::host::Host;
use std::path::{Component, Path, PathBuf};

/// "*DV" and the version of the format.
const MAGIC: u32 = 0x0756_442a;
const HEADER: usize = 44;
const ENTRY: usize = 80;
const CHECKSUM: usize = 20;

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Section(Vec<(String, Value)>),
    Text(String),
    Other,
}

impl Value {
    fn get(&self, key: &str) -> Option<&Value> {
        let Value::Section(entries) = self else {
            return None;
        };
        let found = entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(key));
        found.map(|(_, value)| value)
    }

    fn text(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The values of a section, whose keys are only numbers.
    fn list(&self, key: &str) -> impl Iterator<Item = &Value> {
        let entries = match self.get(key) {
            Some(Value::Section(entries)) => entries.as_slice(),
            _ => &[],
        };
        entries.iter().map(|(_, value)| value)
    }
}

/// The folders on Linux that Steam Cloud covers. Those in the game's own folder
/// are left out. Empty if there are none, or if Steam's data can't be read.
pub fn folders(host: &Host, appid: u32) -> Vec<PathBuf> {
    let roots = [host.xdg_data.join("Steam"), host.home.join(".steam/root")];
    let files = roots
        .iter()
        .filter_map(|root| std::fs::read_dir(root.join("appcache/appinfo")).ok());
    let app = files
        .flatten()
        .flatten()
        .filter_map(|file| std::fs::read(file.path()).ok())
        .find_map(|data| read_app(&data, appid));
    let Some(app) = app else {
        return Vec::new();
    };
    let app = app.get("appinfo").unwrap_or(&app);
    app.get("ufs").map_or(Vec::new(), |ufs| resolve(host, ufs))
}

fn resolve(host: &Host, ufs: &Value) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for rule in ufs.list("savefiles") {
        let mut platforms = rule.list("platforms").peekable();
        let for_linux = |p: &Value| match p {
            Value::Text(name) => ["linux", "all"].contains(&name.to_lowercase().as_str()),
            _ => false,
        };
        if platforms.peek().is_some() && !platforms.any(for_linux) {
            continue;
        }
        let Some(mut root) = rule.text("root") else {
            continue;
        };
        let mut path = rule.text("path").unwrap_or_default().replace('\\', "/");
        // Most rules are for Windows, with a note on what differs elsewhere.
        let replacement = ufs.list("rootoverrides").find(|o| {
            o.text("os")
                .is_some_and(|os| os.eq_ignore_ascii_case("linux"))
                && o.text("root") == Some(root)
        });
        if let Some(replacement) = replacement {
            root = replacement.text("useinstead").unwrap_or(root);
            for change in replacement.list("pathtransforms") {
                let new = change.text("replace").unwrap_or_default();
                path = match change.text("find") {
                    None | Some("") => format!("{new}/{path}"),
                    Some(old) => path.replace(old, new),
                };
            }
            if let Some(add) = replacement.text("addpath") {
                path = format!("{add}/{path}");
            }
        }
        let root = match root.to_lowercase().as_str() {
            "linuxhome" => host.home.clone(),
            "linuxxdgdatahome" => host.xdg_data.clone(),
            "linuxxdgconfighome" => match host.config_dir.parent() {
                Some(config) => config.into(),
                None => continue,
            },
            _ => continue,
        };
        if let Some(folder) = join(&root, &path)
            && !found.contains(&folder)
        {
            found.push(folder);
        }
    }
    found
}

/// Up to the first placeholder, such as `{64BitSteamID}`. `None` if the path
/// leads out of its root.
fn join(root: &Path, path: &str) -> Option<PathBuf> {
    let mut folder = root.to_path_buf();
    for part in Path::new(path.trim_start_matches('/')).components() {
        match part {
            Component::Normal(name) if name.to_string_lossy().contains(['{', '*']) => break,
            Component::Normal(name) => folder.push(name),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(folder)
}

fn number(data: &[u8], at: usize) -> Option<usize> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
}

/// Text up to the next zero, and where it goes on after that.
fn text(data: &[u8], at: usize) -> Option<(String, usize)> {
    let rest = data.get(at..)?;
    let length = rest.iter().position(|b| *b == 0)?;
    let text = String::from_utf8_lossy(&rest[..length]).into_owned();
    Some((text, at + length + 1))
}

/// A file has a header, a list of apps, the names of all keys, and the data.
fn read_app(data: &[u8], appid: u32) -> Option<Value> {
    if number(data, 0)? != MAGIC as usize {
        return None;
    }
    let (count, entries) = (number(data, 16)?, number(data, 20)?);
    let names_at = HEADER.checked_add(entries)?;
    let start = names_at.checked_add(number(data, 28)?)?;
    let entry = (0..count)
        .map_while(|i| HEADER.checked_add(i.checked_mul(ENTRY)?))
        .take_while(|at| *at < names_at)
        .find(|at| number(data, *at) == Some(appid as usize))?;
    let names: Vec<String> = data
        .get(names_at..start)?
        .split(|b| *b == 0)
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    let at = start.checked_add(number(data, entry + 4)?)?;
    let (app, _) = section(data, at.checked_add(CHECKSUM)?, &names, 0)?;
    Some(app)
}

fn section(data: &[u8], mut at: usize, names: &[String], depth: u8) -> Option<(Value, usize)> {
    // Real ones have a few levels.
    if depth > 32 {
        return None;
    }
    let mut entries = Vec::new();
    loop {
        let kind = *data.get(at)?;
        at += 1;
        if kind == 8 {
            return Some((Value::Section(entries), at));
        }
        let name = names.get(number(data, at)?)?.clone();
        at += 4;
        let value = match kind {
            0 => {
                let (value, next) = section(data, at, names, depth + 1)?;
                at = next;
                value
            }
            1 => {
                let (value, next) = text(data, at)?;
                at = next;
                Value::Text(value)
            }
            // Numbers and colors.
            2 | 3 | 6 => {
                at += 4;
                Value::Other
            }
            7 | 10 => {
                at += 8;
                Value::Other
            }
            _ => return None,
        };
        entries.push((name, value));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes the format that `read_app` reads.
    #[derive(Default)]
    struct Writer {
        names: Vec<String>,
        data: Vec<u8>,
    }

    impl Writer {
        fn key(&mut self, kind: u8, name: &str) {
            let index = self.names.iter().position(|n| n == name);
            let index = index.unwrap_or_else(|| {
                self.names.push(name.into());
                self.names.len() - 1
            });
            self.data.push(kind);
            self.data.extend((index as u32).to_le_bytes());
        }

        fn write(&mut self, entries: &serde_json::Map<String, serde_json::Value>) {
            for (name, value) in entries {
                match value {
                    serde_json::Value::Object(entries) => {
                        self.key(0, name);
                        self.write(entries);
                    }
                    serde_json::Value::String(text) => {
                        self.key(1, name);
                        self.data.extend(text.as_bytes());
                        self.data.push(0);
                    }
                    other => {
                        self.key(2, name);
                        let number = other.as_u64().unwrap() as u32;
                        self.data.extend(number.to_le_bytes());
                    }
                }
            }
            self.data.push(8);
        }
    }

    /// A file with one other app before the one that is wanted.
    pub fn file(appid: u32, ufs: serde_json::Value) -> Vec<u8> {
        let app = serde_json::json!({"appinfo": {"appid": appid, "ufs": ufs}});
        let mut writer = Writer::default();
        writer.data.extend([0; CHECKSUM]);
        writer.write(app.as_object().unwrap());
        let names: Vec<u8> = writer
            .names
            .iter()
            .flat_map(|name| name.bytes().chain([0]))
            .collect();
        let mut out = Vec::new();
        for value in [
            MAGIC,
            1,
            4,
            256,
            2,
            2 * ENTRY as u32,
            writer.names.len() as u32,
        ] {
            out.extend(value.to_le_bytes());
        }
        out.extend((names.len() as u32).to_le_bytes());
        out.extend((writer.data.len() as u32).to_le_bytes());
        out.resize(HEADER, 0);
        for id in [appid + 1, appid] {
            out.extend(id.to_le_bytes());
            out.extend(0u32.to_le_bytes());
            out.resize(out.len() + ENTRY - 8, 0);
        }
        out.extend(names);
        out.extend(writer.data);
        out
    }

    fn found(rules: serde_json::Value) -> Vec<String> {
        let env = [("HOME", "/h"), ("XDG_RUNTIME_DIR", "/run/x")];
        let env = env.map(|(k, v)| (k.to_string(), v.to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let app = read_app(&file(7, rules), 7).unwrap();
        let folders = resolve(&host, app.get("appinfo").unwrap().get("ufs").unwrap());
        folders.iter().map(|f| f.display().to_string()).collect()
    }

    #[test]
    fn finds_the_folders_for_linux() {
        // Like that of Baba Is You.
        let rules = serde_json::json!({
            "quota": 5000000,
            "savefiles": {"0": {"root": "WinAppDataRoaming", "path": "Baba", "pattern": "*"}},
            "rootoverrides": {
                "0": {"root": "WinAppDataRoaming", "os": "MacOS", "useinstead": "MacAppSupport"},
                "1": {"root": "WinAppDataRoaming", "os": "Linux", "useinstead": "LinuxXdgDataHome",
                      "pathtransforms": {"0": {"find": "Baba", "replace": "Baba_Is_You"}}}
            }
        });
        assert_eq!(found(rules), ["/h/.local/share/Baba_Is_You"]);
        let rules = serde_json::json!({"savefiles": {
            "0": {"root": "LinuxHome", "path": ".game/{64BitSteamID}/x", "pattern": "*"},
            "1": {"root": "LinuxHome", "path": "a", "platforms": {"1": "Windows"}},
            "2": {"root": "LinuxXdgConfigHome", "path": "b", "platforms": {"1": "Linux"}},
            "3": {"root": "LinuxHome", "path": "../../etc"},
            "4": {"root": "gameinstall", "path": "saves"},
            "5": {"root": "WinMyDocuments", "path": "c"}
        }});
        assert_eq!(found(rules), ["/h/.game", "/h/.config/b"]);
    }

    #[test]
    fn damaged_files_are_no_problem() {
        let good = file(
            7,
            serde_json::json!({"savefiles": {"0": {"root": "LinuxHome"}}}),
        );
        assert!(read_app(&good, 7).is_some());
        assert!(read_app(&good, 9).is_none());
        for length in 0..good.len() {
            read_app(&good[..length], 7);
        }
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] = 0xff;
            read_app(&bad, 7);
        }
    }
}
