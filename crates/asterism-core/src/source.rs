//! Where games come from. Each store is one `Source`, and all it does is find
//! games and describe them in a game file. From then on they are games like any
//! other: starting them never depends on the store being switched on.

use crate::config::Installed;
use crate::gog_account::Gog;
use crate::host::Host;
use crate::steam::Steam;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use toml_edit::DocumentMut;

/// All stores that are built in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Store {
    Steam,
    Gog,
}

impl Store {
    pub const ALL: [Store; 2] = [Store::Steam, Store::Gog];

    /// As written in the configuration files.
    pub fn key(self) -> &'static str {
        match self {
            Store::Steam => "steam",
            Store::Gog => "gog",
        }
    }

    pub fn from_key(key: &str) -> Option<Store> {
        Store::ALL.into_iter().find(|store| store.key() == key)
    }

    pub fn source(self) -> &'static dyn Source {
        match self {
            Store::Steam => &Steam,
            Store::Gog => &Gog,
        }
    }
}

/// `[source]` in a game file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub store: Store,
    /// What the store itself calls the game.
    pub id: String,
}

/// A game that a store has to offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub name: String,
    pub origin: Origin,
}

/// What every store has to be able to do; like an interface in C#.
pub trait Source {
    fn name(&self) -> &'static str;

    /// What switching this on offers, in a few words.
    fn about(&self) -> &'static str;

    /// Something to know before importing games.
    fn note(&self) -> Option<&'static str> {
        None
    }

    /// Why there is nothing to import from, if so.
    fn problem(&self, host: &Host) -> Option<String>;

    /// All games that it has, even those already in the library. Can go online.
    fn games(&self, host: &Host) -> Result<Vec<Found>>;

    /// For games that are installed already: add how to run one to its new
    /// file, which has the name and the origin.
    fn describe(&self, game: &Found, _file: &mut DocumentMut) -> Result<()> {
        bail!("{} has to be installed first", game.name)
    }

    /// For stores whose games have to be downloaded, which needs a login.
    fn account(&self) -> Option<&'static dyn Account> {
        None
    }
}

/// A version of a game that can be downloaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installer {
    /// For Windows rather than Linux.
    pub windows: bool,
    pub language: String,
    pub version: Option<String>,
    /// Roughly, in bytes.
    pub size: u64,
    /// Addresses to give to `Account::download`.
    pub files: Vec<String>,
}

impl Installer {
    /// What to remember once this is installed; `id` is that of the product.
    pub fn as_installed(&self, id: &str) -> Installed {
        let version = self.version.clone().unwrap_or_default();
        Installed {
            language: Some(self.language.clone()),
            versions: [(id.to_string(), version)].into(),
        }
    }
}

/// A game or an add-on, as the store has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Product {
    pub id: String,
    pub name: String,
    /// The most fitting one first. Empty if there is nothing to install.
    pub installers: Vec<Installer>,
    /// Small updates, each with the only version that it can update.
    pub patches: Vec<(String, Installer)>,
}

/// Something that is only downloaded, such as music or a manual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra {
    /// Also works as the name of a folder.
    pub name: String,
    pub kind: String,
    /// Roughly, in bytes; 0 if unknown.
    pub size: u64,
    pub files: Vec<String>,
}

/// Everything that a store has for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub page: Option<String>,
    /// Like "2016-02-26".
    pub released: Option<String>,
    pub game: Product,
    /// Only those that the user owns.
    pub addons: Vec<Product>,
    /// How many others there are to buy.
    pub not_owned: usize,
    /// Of the game and the user's add-ons.
    pub extras: Vec<Extra>,
}

/// Connects a running download with whoever waits for it.
#[derive(Debug, Default)]
pub struct Transfer {
    /// Bytes so far.
    pub done: AtomicU64,
    /// Set this to end the download.
    pub stop: AtomicBool,
    /// While this is set, the download waits.
    pub pause: AtomicBool,
    /// With `stop`: leave the files that are there, to continue another time.
    pub keep: AtomicBool,
}

/// Logging in happens in the user's browser, so that Asterism never sees the
/// password. Everything here can go online, except for `is_logged_in`.
pub trait Account: Sync {
    fn login_page(&self) -> &'static str;

    /// How the address of the page after logging in starts.
    fn last_page(&self) -> &'static str;

    fn is_logged_in(&self, host: &Host) -> bool;

    /// `address` is that of the page the browser ends up on.
    fn log_in(&self, host: &Host, address: &str) -> Result<()>;

    fn log_out(&self, host: &Host) -> Result<()>;

    /// The game with this ID. An error if it is an add-on, which can't be
    /// installed alone.
    fn find(&self, id: &str) -> Result<Found>;

    /// The most fitting one first; never empty.
    fn installers(&self, host: &Host, game: &Found) -> Result<Vec<Installer>>;

    /// Everything there is for a game that is already installed. `language`
    /// is that of the installed one, if known.
    fn details(&self, host: &Host, id: &str, language: Option<&str>) -> Result<Details>;

    /// The version that a build of a Windows game has, if the store knows it.
    fn version_of_build(&self, id: &str, build: &str) -> Result<Option<String>>;

    /// Returns the file to install from, which is the first one. Continues a download that was
    /// interrupted earlier in the same folder. `size` is that of all files, or 0 if unknown.
    fn download(
        &self,
        host: &Host,
        files: &[String],
        size: u64,
        folder: &Path,
        transfer: &Transfer,
    ) -> Result<PathBuf>;
}
