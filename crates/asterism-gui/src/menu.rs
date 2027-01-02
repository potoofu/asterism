//! The menu for a right click on a game.

use crate::window::{Once, Window};
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};
use anyhow::Result;
use asterism_core::config::Runner;
use asterism_core::library::{Library, same_tag};
use asterism_core::sandbox::{Mode, Permission, SandboxLayer};
use std::rc::{Rc, Weak};

/// Open the menu on a right click, a long press or the menu key. `find` tells
/// which game is at a position, or has the keyboard focus.
pub fn attach(
    owner: &Weak<Window>,
    widget: &impl IsA<gtk::Widget>,
    find: impl Fn(Option<(f64, f64)>) -> Option<String> + Clone + 'static,
) {
    let open = {
        let (owner, widget) = (owner.clone(), widget.as_ref().downgrade());
        move |position: Option<(f64, f64)>| {
            if let (Some(owner), Some(widget)) = (owner.upgrade(), widget.upgrade())
                && let Some(id) = find(position)
            {
                let (x, y) = position
                    .or_else(|| focused_spot(&widget))
                    .unwrap_or((40.0, 40.0));
                if let Err(e) = show(&owner, &widget, &id, x, y) {
                    owner.show_error("Can't Read the Game", &format!("{e:#}"));
                }
            }
        }
    };
    let click = gtk::GestureClick::builder()
        .button(gdk::BUTTON_SECONDARY)
        .build();
    click.connect_pressed({
        let open = open.clone();
        move |click, _, x, y| {
            click.set_state(gtk::EventSequenceState::Claimed);
            open(Some((x, y)));
        }
    });
    widget.add_controller(click);

    let press = gtk::GestureLongPress::builder().touch_only(true).build();
    press.connect_pressed({
        let open = open.clone();
        move |press, x, y| {
            press.set_state(gtk::EventSequenceState::Claimed);
            open(Some((x, y)));
        }
    });
    widget.add_controller(press);

    let keys = gtk::ShortcutController::new();
    let action = gtk::CallbackAction::new(move |_, _| {
        open(None);
        glib::Propagation::Stop
    });
    let trigger = gtk::ShortcutTrigger::parse_string("Menu|<Shift>F10");
    keys.add_shortcut(gtk::Shortcut::new(trigger, Some(action)));
    widget.add_controller(keys);
}

/// Where the menu opens with the keyboard. In the table, `widget` is the whole
/// table, and this is in the row that has the focus.
fn focused_spot(widget: &gtk::Widget) -> Option<(f64, f64)> {
    let focus = widget.root()?.focus()?;
    let spot = focus.compute_point(widget, &gtk::graphene::Point::new(40.0, 40.0))?;
    Some((spot.x().into(), spot.y().into()))
}

fn show(owner: &Rc<Window>, widget: &gtk::Widget, id: &str, x: f64, y: f64) -> Result<()> {
    let library = Library::new(owner.host());
    let game = library.get(id)?;
    // Actions that only this menu needs; the others belong to the application.
    let actions = gio::SimpleActionGroup::new();
    let menu = gio::Menu::new();
    let for_game = |label: &str, action: &str| {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some(action), Some(&id.to_variant()));
        item
    };

    let run = gio::Menu::new();
    if owner.can_stop(id) {
        run.append_item(&for_game("Stop", "app.stop"));
    } else if !owner.is_busy(id) {
        run.append_item(&for_game("Play", "app.launch"));
        if game.runner != Runner::Steam {
            let once = gio::Menu::new();
            let sandbox = |mode, allow| Once {
                sandbox: SandboxLayer {
                    mode,
                    allow,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut choices = vec![
                ("With Network", sandbox(None, vec![Permission::Network])),
                ("With Relaxed Sandbox", sandbox(Some(Mode::Relaxed), vec![])),
                ("Without Sandbox", sandbox(Some(Mode::Off), vec![])),
            ];
            if game.runner != Runner::Native {
                let details = Once {
                    detailed_log: true,
                    ..Default::default()
                };
                choices.push(("With Detailed Log", details));
            }
            for (i, (label, changes)) in choices.into_iter().enumerate() {
                let name = format!("once{i}");
                once.append(Some(label), Some(&format!("game.{name}")));
                let action = gio::SimpleAction::new(&name, None);
                let (owner, id) = (Rc::downgrade(owner), id.to_string());
                action.connect_activate(move |_, _| {
                    if let Some(owner) = owner.upgrade() {
                        owner.launch(id.clone(), changes.clone());
                    }
                });
                actions.add_action(&action);
            }
            run.append_submenu(Some("Run Once"), &once);
        }
    }
    menu.append_section(None, &run);

    let tags = gio::Menu::new();
    let mut count = 0;
    for group in library.tag_groups()? {
        let section = gio::Menu::new();
        for tag in group.tags {
            count += 1;
            let name = format!("tag{count}");
            section.append(Some(&menu_text(&tag)), Some(&format!("game.{name}")));
            let id = id.to_string();
            let on = game.tags.iter().any(|t| same_tag(t, &tag));
            actions.add_action(&check(owner, &name, on, move |library, on| match on {
                true => library.add_tag(&id, &tag),
                false => library.remove_tag(&id, &tag),
            }));
        }
        tags.append_section(group.category.as_deref(), &section);
    }
    let manage = gio::Menu::new();
    manage.append(Some("Manage Tags"), Some("app.preferences::Tags"));
    tags.append_section(None, &manage);
    let more = gio::Menu::new();
    more.append_submenu(Some("Tags"), &tags);
    more.append_item(&for_game("Artwork", "app.artwork"));
    if game.runner != Runner::Steam {
        more.append_item(&for_game("Log", "app.log"));
    }
    more.append_item(&for_game("Settings", "app.details"));
    let select = match owner.is_selected(id) {
        true => "Deselect",
        false => "Select",
    };
    more.append_item(&for_game(select, "win.select"));
    menu.append_section(None, &more);

    // The menu belongs to the window's content, because the tile or row is
    // replaced whenever the library changes.
    let parent = owner.content();
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    let point = widget.compute_point(parent, &point).unwrap_or(point);
    // Submenus open next to their entry instead of replacing the menu.
    let popover = gtk::PopoverMenu::from_model_full(&menu, gtk::PopoverMenuFlags::NESTED);
    popover.insert_action_group("game", Some(&actions));
    popover.set_parent(parent);
    popover.set_has_arrow(false);
    popover.set_halign(gtk::Align::Start);
    let spot = gdk::Rectangle::new(point.x() as i32, point.y() as i32, 1, 1);
    popover.set_pointing_to(Some(&spot));
    let root = widget.root();
    let focus = root.as_ref().and_then(|root| root.focus());
    let on_game = focus
        .as_ref()
        .is_some_and(|focus| focus == widget || focus.is_ancestor(widget));
    let place = owner.place(id).filter(|_| on_game);
    let focus = focus.map(|focus| focus.downgrade());
    let (owner, id) = (Rc::downgrade(owner), id.to_string());
    // The chosen action runs after the menu has closed, so remove it later.
    popover.connect_closed(move |popover| {
        // Otherwise the first button of the window would get the focus.
        if let (Some(owner), Some(place)) = (owner.upgrade(), place) {
            owner.focus_game(&id, place);
        } else if let Some(focus) = focus.as_ref().and_then(|focus| focus.upgrade())
            && let Some(root) = focus.root()
            && focus.is_mapped()
        {
            root.set_focus(Some(&focus));
        }
        let popover = popover.clone();
        glib::idle_add_local_once(move || popover.unparent());
    });
    // GTK adds the lines between sections a moment later. Opened before that, the
    // menu would grow and be placed a second time.
    glib::idle_add_local_once(move || popover.popup());
    Ok(())
}

/// A menu would take an underscore for a keyboard shortcut.
pub fn menu_text(text: &str) -> String {
    text.replace('_', "__")
}

/// A menu entry with a check mark that saves its new state.
fn check(
    owner: &Rc<Window>,
    name: &str,
    on: bool,
    save: impl Fn(&Library, bool) -> Result<()> + 'static,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful(name, None, &on.to_variant());
    let owner = Rc::downgrade(owner);
    action.connect_activate(move |action, _| {
        let Some(owner) = owner.upgrade() else {
            return;
        };
        let on = !action.state().and_then(|s| s.get()).unwrap_or(false);
        match save(&Library::new(owner.host()), on) {
            Ok(()) => action.set_state(&on.to_variant()),
            Err(e) => owner.show_error("Couldn't Save", &format!("{e:#}")),
        }
        owner.changed();
    });
    action
}
