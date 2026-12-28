//! The GTK front end. It only shows things and forwards clicks: every decision
//! about games and sandboxes is made in `asterism-core`.

mod about;
mod add;
mod art;
mod components;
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
mod running;
mod scorpion;
mod settings;
mod sidebar;
mod sky;
mod store;
mod table;
mod tools;
mod window;

use adw::prelude::*;
use adw::{gio, glib};
use asterism_core::host::Host;
use std::cell::OnceCell;
use std::rc::Rc;
use window::{Once, Window};

const APP_ID: &str = "dev.asterism.Asterism";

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
    //   gapplication action dev.asterism.Asterism launch "'some-id'"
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
    app.set_accels_for_action("app.preferences::General", &["<Control>comma"]);

    app.connect_activate(move |app| {
        window
            .get_or_init(|| Window::new(app, host.clone()))
            .present();
    });
    app.run()
}
