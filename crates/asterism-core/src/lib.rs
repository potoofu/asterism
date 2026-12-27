//! Core of Asterism: the library, layered settings, sandboxing and launching.
//! Front ends (the CLI today, a GUI later) should contain no launch logic.

pub mod art;
pub mod config;
pub mod gather;
pub mod host;
pub mod install;
pub mod launch;
pub mod library;
pub mod play;
pub mod proton;
pub mod sandbox;
pub mod steam;
pub mod tools;
pub mod tricks;
pub mod view;
