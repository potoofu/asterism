//! A window for logging in to a store. This is a program of its own, because
//! it needs a whole browser engine: without that, only this doesn't work, and
//! Asterism asks the user to log in with their own browser instead.
//!
//! ```text
//! asterism-login <title> <login page> <start of the last page's address>
//! ```
//!
//! Prints the address of the last page, which holds a code for Asterism.
//! Prints nothing if the window was closed.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::Cell;
use std::rc::Rc;
use webkit::prelude::*;
use webkit::{NavigationPolicyDecision, NetworkSession, PolicyDecisionType, WebView};

/// The user would rather log in another way.
const OTHER_WAY: u8 = 2;

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [title, start, last] = args.as_slice() else {
        eprintln!("usage: asterism-login <title> <login page> <start of the last address>");
        return glib::ExitCode::FAILURE;
    };
    let (title, start, last) = (title.clone(), start.clone(), last.clone());
    // The same ID as Asterism, so that the desktop shows its icon.
    let app = gtk::Application::builder()
        .application_id("io.github.potoofu.Asterism")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let result = Rc::new(Cell::new(glib::ExitCode::SUCCESS));
    app.connect_activate({
        let result = result.clone();
        move |app| show(app, &title, &start, &last, &result)
    });
    // The arguments are ours, not GTK's.
    let ended = app.run_with_args(&[] as &[&str]);
    if ended == glib::ExitCode::SUCCESS {
        return result.get();
    }
    ended
}

fn show(
    app: &gtk::Application,
    title: &str,
    start: &str,
    last: &str,
    result: &Rc<Cell<glib::ExitCode>>,
) {
    // Keeps nothing: no cookies, and nobody stays logged in.
    let session = NetworkSession::new_ephemeral();
    let view = WebView::builder()
        .network_session(&session)
        .hexpand(true)
        .vexpand(true)
        .build();

    // Whoever types in a password should see where.
    let name = gtk::Label::builder()
        .label(title)
        .css_classes(["title"])
        .build();
    let site = gtk::Label::builder().css_classes(["subtitle"]).build();
    let heading = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Center)
        .build();
    heading.append(&name);
    heading.append(&site);
    let other = gtk::Button::builder()
        .label("Use My Browser")
        .tooltip_text("For example, if your browser knows the password")
        .build();
    let header = gtk::HeaderBar::builder().title_widget(&heading).build();
    header.pack_start(&other);
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(title)
        .default_width(480)
        .default_height(720)
        .titlebar(&header)
        .child(&view)
        .build();

    view.connect_uri_notify(move |view| {
        let address = view.uri().unwrap_or_default();
        site.set_label(&host(&address));
    });
    other.connect_clicked({
        let (app, result) = (app.clone(), result.clone());
        move |_| {
            result.set(glib::ExitCode::from(OTHER_WAY));
            app.quit();
        }
    });
    let finished = Rc::new(Cell::new(false));
    let check = {
        let (app, last) = (app.clone(), last.to_string());
        move |address: &str| {
            let done = address.starts_with(&last);
            // Can be noticed more than once.
            if done && !finished.replace(true) {
                println!("{address}");
                app.quit();
            }
            done
        }
    };
    // Usually sees the last page before it is even loaded.
    view.connect_decide_policy({
        let check = check.clone();
        move |view, decision, kind| {
            let Some(decision) = decision.downcast_ref::<NavigationPolicyDecision>() else {
                return false;
            };
            let request = decision.navigation_action().and_then(|a| a.request());
            let address = request.and_then(|r| r.uri()).unwrap_or_default();
            if check(&address) {
                decision.ignore();
                return true;
            }
            if kind == PolicyDecisionType::NewWindowAction {
                // There is only this window.
                decision.ignore();
                view.load_uri(&address);
                return true;
            }
            false
        }
    });
    view.connect_load_changed(move |view, _| {
        check(&view.uri().unwrap_or_default());
    });
    view.load_uri(start);
    window.present();
}

/// "https://login.gog.com/auth?x" -> "login.gog.com"
fn host(address: &str) -> String {
    let uri = glib::Uri::parse(address, glib::UriFlags::NONE);
    let host = uri.ok().and_then(|uri| uri.host());
    host.map(String::from).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_real_site() {
        assert_eq!(host("https://login.gog.com/auth?x=1"), "login.gog.com");
        assert_eq!(host("https://gog.com@evil.example/"), "evil.example");
        assert_eq!(host("about:blank"), "");
    }
}
