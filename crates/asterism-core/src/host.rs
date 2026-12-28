//! Everything read from the surrounding system, gathered in one place so the
//! rest of the core can be tested against a made-up host.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Host {
    pub home: PathBuf,
    pub runtime_dir: PathBuf,
    /// `$XDG_CONFIG_HOME/asterism`
    pub config_dir: PathBuf,
    /// `$XDG_DATA_HOME/asterism`
    pub data_dir: PathBuf,
    /// `$XDG_DATA_HOME`
    pub xdg_data: PathBuf,
    pub env: BTreeMap<String, String>,
}

impl Host {
    pub fn detect() -> Result<Self> {
        // Non-UTF-8 variables are dropped instead of panicking.
        Self::from_env(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect(),
        )
    }

    pub fn from_env(env: BTreeMap<String, String>) -> Result<Self> {
        let dir = |key: &str| env.get(key).map(PathBuf::from).filter(|p| p.is_absolute());
        let home = dir("HOME").context("HOME is not set to an absolute path")?;
        let home = home.canonicalize().unwrap_or(home);
        let runtime_dir = dir("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
        let xdg_data = dir("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
        let xdg_config = dir("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        Ok(Self {
            config_dir: xdg_config.join("asterism"),
            data_dir: xdg_data.join("asterism"),
            home,
            runtime_dir,
            xdg_data,
            env,
        })
    }

    pub fn var(&self, key: &str) -> Option<&str> {
        self.env
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// Expand a leading `~`. Relative paths are rejected later, by the caller.
    pub fn expand(&self, path: &Path) -> PathBuf {
        match path.strip_prefix("~") {
            Ok(rest) => self.home.join(rest),
            Err(_) => path.to_path_buf(),
        }
    }

    pub fn find_program(&self, name: &str) -> Option<PathBuf> {
        let path = self.var("PATH").unwrap_or("/usr/local/bin:/usr/bin:/bin");
        std::env::split_paths(path)
            .filter(|d| d.is_absolute())
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    }
}

/// Write a file that only the user can read.
pub(crate) fn write_private(path: &Path, text: &str) -> Result<()> {
    std::fs::create_dir_all(path.parent().context("no parent folder")?)?;
    let tmp = path.with_extension("tmp");
    // Start over, so that the permissions below always apply.
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    let mut file = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(text.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
