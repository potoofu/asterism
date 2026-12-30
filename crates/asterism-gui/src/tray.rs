//! The icon in the tray, also called the system tray or notification area.
//!
//! GTK 4 has nothing for this, so it talks to the desktop over D-Bus, the bus
//! that programs of a session use to call each other. Two small interfaces are
//! enough: StatusNotifierItem for the icon, and dbusmenu for its menu. Not
//! every desktop has a tray; GNOME needs an extension for it.

use crate::preferences::FIRST;
use crate::window::Window;
use adw::prelude::*;
use adw::{gio, glib};
use asterism_core::app_icon::{self, AppIcon};
use glib::Variant;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const BUS: &str = "org.freedesktop.DBus";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";

/// What the desktop can ask for.
const INTERFACES: &str = r#"
<node>
  <interface name="org.kde.StatusNotifierItem">
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="i" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <property name="Menu" type="o" access="read"/>
    <method name="Activate"><arg type="i"/><arg type="i"/></method>
    <method name="SecondaryActivate"><arg type="i"/><arg type="i"/></method>
    <method name="ContextMenu"><arg type="i"/><arg type="i"/></method>
    <method name="Scroll"><arg type="i"/><arg type="s"/></method>
    <method name="ProvideXdgActivationToken"><arg type="s"/></method>
    <signal name="NewIcon"/>
  </interface>
  <interface name="com.canonical.dbusmenu">
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="IconThemePath" type="as" access="read"/>
    <method name="GetLayout">
      <arg type="i"/><arg type="i"/><arg type="as"/>
      <arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/>
    </method>
    <method name="GetGroupProperties">
      <arg type="ai"/><arg type="as"/><arg type="a(ia{sv})" direction="out"/>
    </method>
    <method name="GetProperty">
      <arg type="i"/><arg type="s"/><arg type="v" direction="out"/>
    </method>
    <method name="Event">
      <arg type="i"/><arg type="s"/><arg type="v"/><arg type="u"/>
    </method>
    <method name="EventGroup">
      <arg type="a(isvu)"/><arg type="ai" direction="out"/>
    </method>
    <method name="AboutToShow">
      <arg type="i"/><arg type="b" direction="out"/>
    </method>
    <method name="AboutToShowGroup">
      <arg type="ai"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/>
    </method>
    <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
  </interface>
</node>"#;

/// Entries of the menu have a number, which a click reports.
const OPEN: i32 = 1;
const ADD: i32 = 2;
const PREFERENCES: i32 = 3;
const QUIT: i32 = 4;
const HEADING: i32 = 5;
const LINES: [i32; 2] = [6, 7];
/// Games are numbered from here on.
const GAMES: i32 = 100;

/// An entry of the menu; a line if it has no label.
struct Item {
    number: i32,
    label: String,
}

pub struct Tray {
    /// Missing if the session has no D-Bus. There is no tray then.
    connection: Option<gio::DBusConnection>,
    state: Rc<State>,
    /// Listens for as long as it exists.
    _watch: Option<gio::SignalSubscription>,
}

/// Shared with the callbacks.
#[derive(Default)]
struct State {
    /// There should be an icon. It exists for as long as Asterism has a
    /// certain name on the bus.
    wanted: Cell<bool>,
    /// The tray took the icon.
    shown: Cell<bool>,
    icon: Cell<AppIcon>,
    menu: RefCell<Menu>,
}

/// The part of the menu that changes.
#[derive(Default)]
struct Menu {
    /// Grows with each change.
    revision: u32,
    /// The IDs of all games that were ever in the menu. The position is the
    /// number, so that a late click never means another game.
    games: Vec<String>,
    /// The number and name of each running game.
    running: Vec<(i32, String)>,
}

impl Menu {
    /// `running` has the ID and name of each game. False if nothing changed.
    fn set_running(&mut self, running: Vec<(String, String)>) -> bool {
        let mut numbered = Vec::new();
        for (id, name) in running {
            let known = self.games.iter().position(|g| *g == id);
            let position = known.unwrap_or_else(|| {
                self.games.push(id);
                self.games.len() - 1
            });
            numbered.push((GAMES + position as i32, name));
        }
        if numbered == self.running {
            return false;
        }
        self.running = numbered;
        self.revision += 1;
        true
    }

    fn items(&self) -> Vec<Item> {
        let item = |number, label: &str| Item {
            number,
            label: label.into(),
        };
        let mut items = vec![item(OPEN, "Open Asterism"), item(LINES[0], "")];
        if !self.running.is_empty() {
            items.push(item(HEADING, "Running Now"));
            items.extend(self.running.iter().map(|(n, name)| item(*n, name)));
            items.push(item(LINES[1], ""));
        }
        items.push(item(ADD, "Add Game"));
        items.push(item(PREFERENCES, "Preferences"));
        items.push(item(QUIT, "Quit"));
        items
    }

    fn game(&self, number: i32) -> Option<String> {
        let position = usize::try_from(number - GAMES).ok()?;
        self.games.get(position).cloned()
    }
}

impl Tray {
    pub fn new(connection: Option<gio::DBusConnection>, owner: &Weak<Window>) -> Self {
        let state: Rc<State> = Rc::default();
        let watch = connection.as_ref().map(|connection| {
            if let Err(e) = export(connection, owner, &state) {
                eprintln!("warning: no tray icon: {e}");
            }
            watch(connection, &state)
        });
        Self {
            connection,
            state,
            _watch: watch,
        }
    }

    /// Whether the icon really is in a tray, so that the window can be hidden.
    pub fn is_shown(&self) -> bool {
        self.state.shown.get()
    }

    /// Show these games in the menu, given by ID and name.
    pub fn set_running(&self, running: Vec<(String, String)>) {
        if !self.state.menu.borrow_mut().set_running(running) {
            return;
        }
        let revision = self.state.menu.borrow().revision;
        if let Some(connection) = &self.connection {
            // Without the bus there is no menu either, so ignore errors.
            let _ = connection.emit_signal(
                None,
                MENU_PATH,
                "com.canonical.dbusmenu",
                "LayoutUpdated",
                // 0 is the whole menu.
                Some(&(revision, 0i32).to_variant()),
            );
        }
    }

    pub fn set_icon(&self, icon: AppIcon) {
        self.state.icon.set(icon);
        if let Some(connection) = &self.connection {
            let item = "org.kde.StatusNotifierItem";
            let _ = connection.emit_signal(None, ITEM_PATH, item, "NewIcon", None);
        }
    }

    pub fn set_wanted(&self, wanted: bool) {
        let Some(connection) = &self.connection else {
            return;
        };
        if self.state.wanted.replace(wanted) == wanted {
            return;
        }
        if !wanted {
            self.state.shown.set(false);
            let name = (bus_name(),).to_variant();
            return call_bus(connection, "ReleaseName", &name, |_| {});
        }
        // 4: don't wait in a queue for the name.
        let name = (bus_name(), 4u32).to_variant();
        let state = self.state.clone();
        call_bus(connection, "RequestName", &name, move |connection| {
            register(connection, &state);
        });
    }
}

/// The tray can come later, such as when Asterism starts together with the
/// desktop, and it can be restarted. Not with `gio::bus_watch_name`, which
/// crashes when the bus itself ends, as it does when logging out.
fn watch(connection: &gio::DBusConnection, state: &Rc<State>) -> gio::SignalSubscription {
    let state = state.clone();
    connection.subscribe_to_signal(
        Some(BUS),
        Some(BUS),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        Some(WATCHER),
        gio::DBusSignalFlags::NONE,
        move |signal| {
            state.shown.set(false);
            // The name, its old owner and its new one.
            let change = signal.parameters.get::<(String, String, String)>();
            if change.is_some_and(|(_, _, new)| !new.is_empty()) {
                register(signal.connection, &state);
            }
        },
    )
}

/// Call the bus itself, and do something if that worked.
fn call_bus(
    connection: &gio::DBusConnection,
    method: &str,
    parameters: &Variant,
    then: impl FnOnce(&gio::DBusConnection) + 'static,
) {
    let same = connection.clone();
    connection.call(
        Some(BUS),
        "/org/freedesktop/DBus",
        BUS,
        method,
        Some(parameters),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        move |result| match result {
            Ok(_) => then(&same),
            Err(e) => eprintln!("warning: no tray icon: {e}"),
        },
    );
}

/// The form that the specification asks for.
fn bus_name() -> String {
    format!("org.kde.StatusNotifierItem-{}-1", std::process::id())
}

/// Tell the tray about the icon. Without a tray this fails, which is fine:
/// `watch` tries again when there is one.
fn register(connection: &gio::DBusConnection, state: &Rc<State>) {
    if !state.wanted.get() {
        return;
    }
    let state = state.clone();
    connection.call(
        Some(WATCHER),
        "/StatusNotifierWatcher",
        WATCHER,
        "RegisterStatusNotifierItem",
        Some(&(bus_name(),).to_variant()),
        None,
        gio::DBusCallFlags::NO_AUTO_START,
        -1,
        gio::Cancellable::NONE,
        // The icon may not be wanted anymore when the answer comes.
        move |result| state.shown.set(result.is_ok() && state.wanted.get()),
    );
}

/// Answer the desktop's questions about the icon and the menu.
fn export(
    connection: &gio::DBusConnection,
    owner: &Weak<Window>,
    state: &Rc<State>,
) -> Result<(), glib::Error> {
    let node = gio::DBusNodeInfo::for_xml(INTERFACES)?;
    for interface in node.interfaces() {
        let path = match interface.name() {
            "com.canonical.dbusmenu" => MENU_PATH,
            _ => ITEM_PATH,
        };
        let (owner, state) = (owner.clone(), state.clone());
        let shown = state.clone();
        connection
            .register_object(path, interface)
            .method_call(move |_, _, _, _, method, parameters, call| {
                let answer = answer(&state.menu.borrow(), method, &parameters);
                call.return_value(answer.as_ref());
                // Not before the answer: this may end the program.
                if let Some(owner) = owner.upgrade() {
                    act(&owner, &state, method, &parameters);
                }
            })
            .property(move |_, _, _, interface, name| property(interface, name, shown.icon.get()))
            .build()?;
    }
    Ok(())
}

fn property(interface: &str, name: &str, icon: AppIcon) -> Variant {
    match (interface, name) {
        ("com.canonical.dbusmenu", "Status") => "normal".to_variant(),
        (_, "Version") => 3u32.to_variant(),
        (_, "TextDirection") => "ltr".to_variant(),
        (_, "IconThemePath") => Vec::<String>::new().to_variant(),
        (_, "Category") => "ApplicationStatus".to_variant(),
        (_, "Status") => "Active".to_variant(),
        (_, "WindowId") => 0i32.to_variant(),
        (_, "ItemIsMenu") => false.to_variant(),
        (_, "Menu") => glib::variant::ObjectPath::try_from(MENU_PATH)
            .expect("a valid path")
            .to_variant(),
        (_, "Title") => "Asterism".to_variant(),
        (_, "IconName") => app_icon::name(icon).to_variant(),
        // "Id"
        _ => asterism_core::APP_ID.to_variant(),
    }
}

/// What a method returns, always as a tuple. `None` if it returns nothing.
fn answer(menu: &Menu, method: &str, parameters: &Variant) -> Option<Variant> {
    let first = parameters.try_child_value(0);
    let number = first.and_then(|v| v.get::<i32>()).unwrap_or(0);
    let items = menu.items();
    let item = items.iter().find(|item| item.number == number);
    // Written in GLib's text format, where `<...>` is a value of any type.
    let (kind, text) = match method {
        "GetLayout" => {
            let layout = item.map_or_else(|| whole(&items), entry);
            ("(u(ia{sv}av))", format!("({}, {layout})", menu.revision))
        }
        "GetGroupProperties" => {
            let all = items
                .iter()
                .map(|item| format!("({}, {})", item.number, properties(item)));
            let all: Vec<String> = all.collect();
            ("(a(ia{sv}))", format!("([{}],)", all.join(", ")))
        }
        "GetProperty" => {
            let name = parameters.try_child_value(1);
            let name = name.and_then(|v| v.get::<String>()).unwrap_or_default();
            let known =
                item.map(|item| glib::VariantDict::new(Some(&parse("a{sv}", &properties(item)))));
            let value = known.and_then(|known| known.lookup_value(&name, None));
            let value = value.unwrap_or_else(|| "".to_variant());
            return Some(Variant::tuple_from_iter([Variant::from_variant(&value)]));
        }
        "EventGroup" => ("(ai)", "([],)".into()),
        "AboutToShow" => ("(b)", "(false,)".into()),
        "AboutToShowGroup" => ("(aiai)", "([], [])".into()),
        _ => return None,
    };
    Some(parse(kind, &text))
}

fn parse(kind: &str, text: &str) -> Variant {
    let kind = glib::VariantTy::new(kind).expect("a valid type");
    Variant::parse(Some(kind), text).expect("a valid value")
}

fn properties(item: &Item) -> String {
    if item.label.is_empty() {
        return "{'type': <'separator'>}".into();
    }
    // One underscore would mark the next letter as a key to press. `print`
    // adds quotes and escapes what is in them.
    let label = item.label.replace('_', "__").to_variant().print(false);
    let enabled = item.number != HEADING;
    format!("{{'label': <{label}>, 'enabled': <{enabled}>}}")
}

fn entry(item: &Item) -> String {
    format!("({}, {}, @av [])", item.number, properties(item))
}

fn whole(items: &[Item]) -> String {
    let items: Vec<String> = items.iter().map(|i| format!("<{}>", entry(i))).collect();
    format!(
        "(0, {{'children-display': <'submenu'>}}, [{}])",
        items.join(", ")
    )
}

/// Do what was clicked.
fn act(owner: &Rc<Window>, state: &State, method: &str, parameters: &Variant) {
    match method {
        "Activate" | "SecondaryActivate" => owner.present(),
        // Permission to take the focus, which Wayland doesn't give by itself.
        "ProvideXdgActivationToken" => {
            if let Some((token,)) = parameters.get::<(String,)>() {
                owner.gtk_window().set_startup_id(&token);
            }
        }
        "Event" => click(owner, state, parameters),
        "EventGroup" => {
            for event in parameters.child_value(0).iter() {
                click(owner, state, &event);
            }
        }
        _ => {}
    }
}

/// `event` starts with the number of the entry and what happened to it.
fn click(owner: &Rc<Window>, state: &State, event: &Variant) {
    let Some((number, kind, _, _)) = event.get::<(i32, String, Variant, u32)>() else {
        return;
    };
    let Some(app) = owner.gtk_window().application() else {
        return;
    };
    if kind != "clicked" {
        return;
    }
    // The actions of the app also show the window.
    match number {
        OPEN => owner.present(),
        ADD => app.activate_action("add-game", None),
        PREFERENCES => app.activate_action("preferences", Some(&FIRST.to_variant())),
        QUIT => owner.quit(),
        _ => {
            let game = state.menu.borrow().game(number);
            if let Some(id) = game {
                app.activate_action("details", Some(&id.to_variant()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(menu: &Menu, method: &str, number: i32) -> String {
        let parameters = (number, "label").to_variant();
        let answer = answer(menu, method, &parameters).unwrap();
        answer.print(false).to_string()
    }

    #[test]
    fn answers_have_the_promised_types() {
        let node = gio::DBusNodeInfo::for_xml(INTERFACES).unwrap();
        assert_eq!(node.interfaces().len(), 2);
        let menu = Menu::default();
        let all = ask(&menu, "GetLayout", 0);
        assert!(all.contains("Open Asterism") && all.contains("Quit"));
        assert!(!all.contains("Running"), "{all}");
        let quit = ask(&menu, "GetLayout", QUIT);
        assert!(!quit.contains("Open") && quit.contains("Quit"), "{quit}");
        assert_eq!(ask(&menu, "GetProperty", OPEN), "(<'Open Asterism'>,)");
        for method in [
            "GetGroupProperties",
            "EventGroup",
            "AboutToShow",
            "AboutToShowGroup",
        ] {
            ask(&menu, method, 0);
        }
        assert!(answer(&menu, "Activate", &(0, 0).to_variant()).is_none());
    }

    #[test]
    fn games_keep_their_number() {
        let game = |id: &str, name: &str| (id.to_string(), name.to_string());
        let mut menu = Menu::default();
        // Names can contain anything.
        let odd = "It's \"a_b\" <\\> \u{e4}";
        assert!(menu.set_running(vec![game("a", odd), game("b", "B")]));
        assert!(!menu.set_running(vec![game("a", odd), game("b", "B")]));
        let layout = answer(&menu, "GetProperty", &(GAMES, "label").to_variant());
        let label = layout.unwrap().child_value(0).as_variant().unwrap();
        assert_eq!(label.str().unwrap(), odd.replace('_', "__"));
        assert!(ask(&menu, "GetLayout", 0).contains("Running Now"));

        assert!(menu.set_running(vec![game("b", "B")]));
        assert_eq!(menu.running, [(GAMES + 1, "B".to_string())]);
        assert_eq!(menu.game(GAMES).unwrap(), "a");
        assert_eq!(menu.game(GAMES + 2), None);
        assert_eq!(menu.game(QUIT), None);
    }
}
