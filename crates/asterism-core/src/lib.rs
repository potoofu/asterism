//! Core of Asterism: the library, layered settings, sandboxing and launching.
//! Front ends (the CLI today, a GUI later) should contain no launch logic.

pub mod addons;
pub mod app_icon;
pub mod art;
pub mod autostart;
pub mod backup;
pub mod config;
pub mod delete;
pub mod doctor;
mod download;
pub mod exe;
mod exe_icon;
pub mod gather;
pub mod gog;
pub mod gog_account;
mod history;
pub mod host;
pub mod install;
pub mod launch;
pub mod launch_options;
pub mod library;
pub mod locale;
mod lock;
pub mod log;
pub mod lutris;
mod moves;
mod paths;
pub mod play;
pub mod prefix;
pub mod programs;
pub mod proton;
pub mod proton_builds;
pub mod sandbox;
pub mod saves;
mod setup_progress;
pub mod shortcut;
pub mod source;
pub mod steam;
mod steam_cloud;
pub mod steam_error;
pub mod steam_process;
pub mod steam_relay;
mod steam_sandbox;
pub mod tags;
pub mod timezone;
pub mod tools;
pub mod tricks;
pub mod umu_database;
pub mod unfinished;
pub mod update;
pub mod variables;
pub mod view;
pub mod without_steam;

/// The name of the app for the desktop: its icon, its files, and on D-Bus.
pub const APP_ID: &str = "io.github.potoofu.Asterism";
