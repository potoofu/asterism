//! The GTK front end. It only shows things and forwards clicks: every decision
//! about games and sandboxes is made in `asterism-core`.

mod about;
mod add;
mod art;
mod backups;
mod card;
mod components;
mod doctor;
mod downloads;
mod game_page;
mod game_store;
mod gather;
mod install;
mod log;
mod look;
mod lutris;
mod menu;
mod pixelate;
mod preferences;
mod program;
mod proton;
mod running;
mod saves;
mod scale;
mod scorpion;
mod selection;
mod settings;
mod sidebar;
mod sky;
mod steam_line;
mod store;
mod table;
mod tag_icon;
mod tag_page;
mod tiles;
mod tools;
mod trash;
mod tray;
#[cfg(test)]
mod wait;
mod window;
mod without_steam;

use adw::prelude::*;
use adw::{gio, glib};
use asterism_core::APP_ID;
use asterism_core::host::Host;
use std::cell::{Cell, OnceCell, RefCell};
use std::ops::ControlFlow;
use std::rc::Rc;
use window::{Once, Window};

fn main() -> glib::ExitCode {
    if let Err(e) = gio::resources_register_include!("asterism.gresource") {
        eprintln!("warning: some icons may be missing: {e}");
    }
    look::load_font();
    let host = match Host::detect() {
        Ok(host) => host,
        Err(e) => {
            eprintln!("error: {e:#}");
            return glib::ExitCode::FAILURE;
        }
    };
    let app = adw::Application::builder().application_id(APP_ID).build();

    // Created on first activation. Starting Asterism again only activates the
    // running instance, which then shows the same window.
    let window: Rc<OnceCell<Rc<Window>>> = Rc::default();

    // Application actions, so that buttons and rows only need to name them.
    // They also work from outside:
    //   gapplication action io.github.potoofu.Asterism launch "'some-id'"
    let (window_for_shortcut, host_for_shortcut) = (window.clone(), host.clone());
    let action = |name: &str, run: fn(&Rc<Window>, String)| {
        let window = window.clone();
        gio::ActionEntry::builder(name)
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(move |app: &adw::Application, _, id| {
                app.activate();
                if let (Some(window), Some(id)) = (window.get(), id.and_then(|v| v.get())) {
                    run(window, id);
                }
            })
            .build()
    };
    app.add_action_entries([
        action("launch", |window, id| window.launch(id, Once::default())),
        action("stop", |window, id| window.stop(&id)),
        action("components", components::show),
        action("import", add::import),
        action("artwork", art::choose_for),
        action("preferences", preferences::show),
        action("log", log::show),
        action("doctor", doctor::show),
        action("details", |window, id| window.show_details(id)),
    ]);

    let plain = |name: &str, run: fn(&Rc<Window>)| {
        let window = window.clone();
        gio::ActionEntry::builder(name)
            .activate(move |app: &adw::Application, _, _| {
                app.activate();
                if let Some(window) = window.get() {
                    run(window);
                }
            })
            .build()
    };
    app.add_action_entries([
        plain("add-game", add::pick_game),
        plain("install-game", install::pick_setup),
    ]);
    app.set_accels_for_action("app.add-game", &["<Control>n"]);
    let first = format!("app.preferences::{}", preferences::FIRST);
    app.set_accels_for_action(&first, &["<Control>comma"]);

    // For shortcuts: `asterism-gui --launch some-id`.
    app.add_main_option(
        "launch",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "Start a game without showing the window",
        Some("ID"),
    );
    // For startup programs: `asterism-gui --minimized`.
    app.add_main_option(
        "minimized",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Start in the tray, without showing the window",
        None,
    );
    let shortcut = gio::ActionEntry::builder("launch-from-shortcut")
        .parameter_type(Some(glib::VariantTy::STRING))
        .activate(move |app: &adw::Application, _, id| {
            let window =
                window_for_shortcut.get_or_init(|| Window::new(app, host_for_shortcut.clone()));
            if let Some(id) = id.and_then(|v| v.get()) {
                window.launch_from_shortcut(id);
            }
        })
        .build();
    app.add_action_entries([shortcut]);
    // The game to start instead of showing the window at first.
    let wanted: Rc<RefCell<Option<String>>> = Rc::default();
    let minimized: Rc<Cell<bool>> = Rc::default();
    app.connect_handle_local_options({
        let (wanted, minimized) = (wanted.clone(), minimized.clone());
        move |app, options| {
            let id = options.lookup::<String>("launch").ok().flatten();
            minimized.set(options.contains("minimized"));
            if id.is_none() && !minimized.get() {
                return ControlFlow::Continue(());
            }
            if let Err(e) = app.register(gio::Cancellable::NONE) {
                eprintln!("error: {e}");
                return ControlFlow::Break(glib::ExitCode::FAILURE);
            }
            if app.is_remote() {
                // Asterism is running already, and does it.
                if let Some(id) = id {
                    app.activate_action("launch-from-shortcut", Some(&id.to_variant()));
                }
                return ControlFlow::Break(glib::ExitCode::SUCCESS);
            }
            wanted.replace(id);
            ControlFlow::Continue(())
        }
    });

    app.connect_activate(move |app| {
        let window = window.get_or_init(|| Window::new(app, host.clone()));
        let (id, minimized) = (wanted.take(), minimized.take());
        if minimized {
            window.start_minimized();
        }
        match id {
            Some(id) => window.launch_from_shortcut(id),
            None if !minimized => window.present(),
            None => {}
        }
    });
    app.run()
}
