//! The on-disk library: one TOML file per game.

use crate::config::{Game, Global};
use crate::host::Host;
use crate::sandbox::{Mode, Permission};
use crate::steam;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use toml_edit::{Array, DocumentMut, Item, Table, value};

pub struct Library<'a> {
    host: &'a Host,
}

/// A persistent change to a game's `[sandbox]` table.
#[derive(Debug, Default)]
pub struct SandboxEdit {
    pub mode: Option<Mode>,
    pub allow: Vec<Permission>,
    pub deny: Vec<Permission>,
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
}

impl<'a> Library<'a> {
    pub fn new(host: &'a Host) -> Self {
        Self { host }
    }

    pub fn global(&self) -> Result<Global> {
        match std::fs::read_to_string(self.host.config_dir.join("config.toml")) {
            Ok(text) => Global::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Global::default()),
            Err(e) => Err(e).context("cannot read config.toml"),
        }
    }

    pub fn path(&self, id: &str) -> Result<PathBuf> {
        // IDs become file and directory names, so keep them boring.
        let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if id.is_empty() || !id.chars().all(ok) {
            bail!("invalid id '{id}': use lowercase letters, digits and '-'");
        }
        Ok(self
            .host
            .config_dir
            .join("games")
            .join(format!("{id}.toml")))
    }

    pub fn get(&self, id: &str) -> Result<Game> {
        let path = self.path(id)?;
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("no game '{id}' ({})", path.display()))?;
        Game::parse(id, &text).with_context(|| format!("in {}", path.display()))
    }

    /// Every game by ID. A broken file does not hide the others.
    pub fn all(&self) -> Result<BTreeMap<String, Result<Game>>> {
        let entries = match std::fs::read_dir(self.host.config_dir.join("games")) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e).context("cannot read the games directory"),
        };
        let mut out = BTreeMap::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "toml")
                && let Some(id) = path.file_stem().and_then(|s| s.to_str())
            {
                out.insert(id.to_string(), self.get(id));
            }
        }
        Ok(out)
    }

    /// Write a new game file. Never overwrites an existing one.
    pub fn create(&self, id: &str, doc: &DocumentMut) -> Result<PathBuf> {
        let path = self.path(id)?;
        let text = doc.to_string();
        Game::parse(id, &text).context("refusing to save an invalid game")?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut file = std::fs::File::create_new(&path)
            .with_context(|| format!("cannot create {} (choose another --id?)", path.display()))?;
        file.write_all(text.as_bytes())?;
        Ok(path)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let path = self.path(id)?;
        std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))
    }

    /// Change `[sandbox]` in place, keeping comments and formatting.
    pub fn edit_sandbox(&self, id: &str, edit: &SandboxEdit) -> Result<()> {
        let path = self.path(id)?;
        let text = std::fs::read_to_string(&path).with_context(|| format!("no game '{id}'"))?;
        let mut doc: DocumentMut = text.parse()?;
        let table = doc
            .entry("sandbox")
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_like_mut()
            .context("`sandbox` is not a table")?;
        let mut update = |key: &str, add: Vec<String>, drop: Vec<String>| {
            let mut list: Vec<String> = table
                .get(key)
                .and_then(Item::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .filter(|v| !drop.contains(v) && !add.contains(v))
                .collect();
            list.extend(add);
            if list.is_empty() {
                table.remove(key);
            } else {
                table.insert(key, value(list.into_iter().collect::<Array>()));
            }
        };
        let names = |p: &[Permission]| p.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        let paths = |p: &[PathBuf]| p.iter().map(|p| p.display().to_string()).collect();
        update("allow", names(&edit.allow), names(&edit.deny));
        update("deny", names(&edit.deny), names(&edit.allow));
        update("read", paths(&edit.read), vec![]);
        update("write", paths(&edit.write), vec![]);
        if let Some(mode) = edit.mode {
            table.insert("mode", value(mode.to_string()));
        }
        let text = doc.to_string();
        Game::parse(id, &text).context("refusing to save an invalid game")?;
        // Write beside it and rename, so a crash cannot truncate the file.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Steam games not in the library yet, with the ID each would get.
    pub fn new_steam_games(&self) -> Result<Vec<(String, steam::App)>> {
        let games = self.all()?;
        let known: Vec<u32> = games.values().flatten().filter_map(|g| g.appid).collect();
        let mut taken: Vec<String> = games.into_keys().collect();
        let mut out = Vec::new();
        for app in steam::installed(self.host) {
            if known.contains(&app.appid) {
                continue;
            }
            let mut id = slug(&app.name);
            if id.is_empty() || taken.contains(&id) {
                id = format!("steam-{}", app.appid);
            }
            if taken.contains(&id) {
                continue;
            }
            taken.push(id.clone());
            out.push((id, app));
        }
        Ok(out)
    }

    pub fn import_steam(&self, id: &str, app: &steam::App) -> Result<PathBuf> {
        let mut doc = DocumentMut::new();
        doc["name"] = value(&app.name);
        doc["runner"] = value("steam");
        doc["appid"] = value(i64::from(app.appid));
        let mut sandbox = Table::new();
        sandbox
            .decor_mut()
            .set_prefix("\n# Steam starts its games itself, so Asterism cannot sandbox them.\n");
        sandbox["mode"] = value("off");
        doc["sandbox"] = Item::Table(sandbox);
        self.create(id, &doc)
    }
}

pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if c != '\'' && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::slug;

    #[test]
    fn slugs() {
        assert_eq!(slug("Granblue Fantasy: Relink"), "granblue-fantasy-relink");
        assert_eq!(slug("Baldur's Gate 3!"), "baldurs-gate-3");
        assert_eq!(slug("咲夜"), "");
    }
}
