//! Where games come from. Each store is one `Source`, and all it does is find
//! games and describe them in a game file. From then on they are games like any
//! other: starting them never depends on the store being switched on.

use crate::host::Host;
use crate::steam::Steam;
use anyhow::Result;
use serde::Deserialize;
use toml_edit::DocumentMut;

/// All stores that are built in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Store {
    Steam,
}

impl Store {
    pub const ALL: [Store; 1] = [Store::Steam];

    /// As written in the configuration files.
    pub fn key(self) -> &'static str {
        match self {
            Store::Steam => "steam",
        }
    }

    pub fn from_key(key: &str) -> Option<Store> {
        Store::ALL.into_iter().find(|store| store.key() == key)
    }

    pub fn source(self) -> &'static dyn Source {
        match self {
            Store::Steam => &Steam,
        }
    }
}

/// `[source]` in a game file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub store: Store,
    /// What the store itself calls the game.
    pub id: String,
}

/// A game that a store has to offer.
#[derive(Debug, Clone, PartialEq, Eq)]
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

    /// All games that can be imported, even those already in the library.
    fn games(&self, host: &Host) -> Result<Vec<Found>>;

    /// Add how to run the game to its new file, which already has the name and
    /// the origin.
    fn describe(&self, game: &Found, file: &mut DocumentMut) -> Result<()>;
}
