//! Preferences → Tags: creating, renaming, arranging, hiding and deleting tags.

use crate::menu::menu_text;
use crate::settings::{add_row, save_when_done};
use crate::tag_icon::{TagIcons, ask_icon};
use crate::window::Window;
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};
use anyhow::Result;
use asterism_core::config::Global;
use asterism_core::library::{Library, same_tag};
use asterism_core::tags::{self, Group};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

/// Held by the callbacks of its widgets. So it only has weak references to
/// them, as otherwise they would keep each other alive.
struct TagPage {
    owner: Weak<Window>,
    page: glib::WeakRef<adw::PreferencesPage>,
    groups: RefCell<Vec<glib::WeakRef<adw::PreferencesGroup>>>,
    /// From top to bottom.
    rows: RefCell<Vec<Row>>,
    /// The rows are not in the right order any more, see `refresh_soon`.
    outdated: Cell<bool>,
    /// Whether the rows were made with the icons of the desktop.
    system_icons: Cell<bool>,
}

/// A tag as it is called right now. Its row stays when it is renamed.
type Name = Rc<RefCell<String>>;

struct Row {
    name: Name,
    row: glib::WeakRef<adw::EntryRow>,
    menu: glib::WeakRef<gtk::MenuButton>,
    /// Everything that can have the focus: first the row, which is its text
    /// field, and the button for the menu last.
    controls: Vec<glib::WeakRef<gtk::Widget>>,
}

/// What gets the focus when the rows are made again.
enum Focus {
    Nothing,
    /// The button for the menu of this tag or category, to move it further.
    Menu(String),
    Control {
        tag: String,
        /// Which of its `controls`.
        place: usize,
        /// Where the cursor is in the text field.
        cursor: i32,
        menu_is_open: bool,
    },
}

pub fn fill(owner: &Rc<Window>, page: &adw::PreferencesPage) {
    let this = Rc::new(TagPage {
        owner: Rc::downgrade(owner),
        page: page.downgrade(),
        groups: RefCell::default(),
        rows: RefCell::default(),
        outdated: Cell::new(false),
        system_icons: Cell::new(false),
    });
    page.add(&this.new_tag());
    this.refresh(owner, &Focus::Nothing);
    // That setting is in another tab of the same page.
    page.connect_map(move |_| {
        if let Some(owner) = this.owner.upgrade() {
            let settings = Library::new(owner.host()).global().unwrap_or_default();
            if settings.system_icons != this.system_icons.get() {
                this.refresh(&owner, &Focus::Nothing);
            }
        }
    });
}

impl TagPage {
    /// Make all rows again.
    fn refresh(self: &Rc<Self>, owner: &Rc<Window>, focus: &Focus) {
        let Some(page) = self.page.upgrade() else {
            return;
        };
        let mut scrolled = None;
        for group in self.groups.take().iter().filter_map(|g| g.upgrade()) {
            if scrolled.is_none() {
                let window = group.ancestor(gtk::ScrolledWindow::static_type());
                let window = window.and_downcast::<gtk::ScrolledWindow>();
                scrolled = window.map(|w| (w.vadjustment(), w.vadjustment().value()));
            }
            page.remove(&group);
        }
        let add = |group: adw::PreferencesGroup| {
            page.add(&group);
            self.groups.borrow_mut().push(group.downgrade());
        };
        self.outdated.set(false);
        self.rows.borrow_mut().clear();
        let mut focus_on: Option<gtk::Widget> = None;
        let mut open = None;
        let mut cursor = None;
        let library = Library::new(owner.host());
        let settings = library.global().unwrap_or_default();
        self.system_icons.set(settings.system_icons);
        let counts = library.tags().unwrap_or_default();
        let groups = tags::groups(&settings, counts.keys().cloned());
        let categories: Vec<String> = groups.iter().filter_map(|g| g.category.clone()).collect();
        if !groups.is_empty() {
            // On its own, as it is about the tags in all categories.
            let about = adw::PreferencesGroup::builder()
                .title("Your Tags")
                .description(
                    "Drag tags to arrange them, or use their menus, which also have the \
                     categories. Games with a hidden tag are left out of the library until you \
                     select that tag. This only tidies up; it doesn't protect anything.",
                )
                .build();
            add(about);
        }
        for group in &groups {
            let list = adw::PreferencesGroup::new();
            let mut focused = None;
            match &group.category {
                None if categories.is_empty() => {}
                None => list.set_title("No Category"),
                Some(name) => {
                    list.set_title(&glib::markup_escape_text(name));
                    let menu = self.category_menu(name, group.single, &categories);
                    list.set_header_suffix(Some(&menu));
                    if matches!(focus, Focus::Menu(wanted) if wanted == name) {
                        focused = Some(menu.upcast());
                    }
                }
            }
            let name = |tag: &String| Rc::new(RefCell::new(tag.clone()));
            let names: Vec<Name> = group.tags.iter().map(name).collect();
            for (place, tag) in group.tags.iter().enumerate() {
                let count = counts[tag];
                let (widget, row) = self.row(&settings, group, &names, place, count, &categories);
                list.add(&widget);
                match focus {
                    Focus::Menu(wanted) if wanted == tag => {
                        focused = row.controls.last().and_then(|menu| menu.upgrade());
                    }
                    Focus::Control {
                        tag: wanted,
                        place,
                        cursor: before,
                        menu_is_open,
                    } if wanted == tag => {
                        focused = row.controls.get(*place).and_then(|c| c.upgrade());
                        open = row.menu.upgrade().filter(|_| *menu_is_open);
                        cursor = Some((widget, *before));
                    }
                    _ => {}
                }
                self.rows.borrow_mut().push(row);
            }
            add(list);
            focus_on = focus_on.or(focused);
        }
        after_layout(&page, move || {
            if let Some((adjustment, value)) = &scrolled {
                adjustment.set_value(*value);
            }
            if let Some(widget) = &focus_on {
                widget.grab_focus();
            }
            if let Some((field, place)) = &cursor {
                field.set_position(*place);
            }
            if let Some(menu) = &open {
                menu.popup();
            }
        });
    }

    /// Tags are sorted by name at first, so a renamed one can belong elsewhere.
    /// The rows are made again for that, but only once the user doesn't click or
    /// type: both would be lost with the old rows.
    fn refresh_soon(self: &Rc<Self>, owner: &Rc<Window>) {
        let order = Library::new(owner.host()).sorted_tags().unwrap_or_default();
        let same = {
            let rows = self.rows.borrow();
            rows.iter().map(|row| row.name.borrow().clone()).eq(order)
        };
        if self.outdated.replace(!same) || same {
            return;
        }
        let this = self.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let owner = this.owner.upgrade().filter(|_| this.outdated.get());
            let (Some(owner), Some(_)) = (owner, this.page.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            if button_is_down(&owner) || this.is_typing() {
                return glib::ControlFlow::Continue;
            }
            let focus = this.focus();
            this.refresh(&owner, &focus);
            glib::ControlFlow::Break
        });
    }

    /// Whether the user is in a field with something that isn't saved yet. In any
    /// other field, that is a name that was refused, which nobody may ever correct.
    fn is_typing(&self) -> bool {
        self.rows.borrow().iter().any(|row| {
            row.row.upgrade().is_some_and(|field| {
                let inside = field.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN);
                inside && field.text().trim() != *row.name.borrow()
            })
        })
    }

    fn focus(&self) -> Focus {
        for row in self.rows.borrow().iter() {
            // The row itself also has it if something in it does, so the last one counts.
            let has = |control: &glib::WeakRef<gtk::Widget>| {
                let flags = control.upgrade().map(|control| control.state_flags());
                flags.is_some_and(|flags| flags.contains(gtk::StateFlags::FOCUS_WITHIN))
            };
            if let Some(place) = row.controls.iter().rposition(has) {
                return Focus::Control {
                    tag: row.name.borrow().clone(),
                    place,
                    cursor: row.row.upgrade().map_or(0, |field| field.position()),
                    menu_is_open: row.menu.upgrade().is_some_and(|menu| menu.is_active()),
                };
            }
        }
        Focus::Nothing
    }

    /// Save something, and show how it is now. Whether that worked.
    fn change(
        self: &Rc<Self>,
        focus: Option<String>,
        change: impl FnOnce(&Library) -> Result<()>,
    ) -> bool {
        let Some(owner) = self.owner.upgrade() else {
            return false;
        };
        let result = change(&Library::new(owner.host()));
        if let Err(e) = &result {
            owner.show_error("Couldn't Change the Tags", &format!("{e:#}"));
        }
        owner.reload_all();
        // Only once the widget that caused this has finished its own signal,
        // because it is replaced.
        let this = self.clone();
        let focus = focus.map_or(Focus::Nothing, Focus::Menu);
        glib::idle_add_local_once(move || this.refresh(&owner, &focus));
        result.is_ok()
    }

    fn new_tag(self: &Rc<Self>) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("New Tag").build();
        let (new, add) = add_row("Name, for example co-op");
        let (this, field) = (self.clone(), new.downgrade());
        add.connect_clicked(move |_| {
            if let Some(field) = field.upgrade() {
                let text = field.text();
                let worked = this.change(None, |library| library.create_tags(&text));
                if worked {
                    field.set_text("");
                }
            }
        });
        group.add(&new);
        group
    }

    fn row(
        self: &Rc<Self>,
        settings: &Global,
        group: &Group,
        names: &[Name],
        place: usize,
        count: usize,
        categories: &[String],
    ) -> (adw::EntryRow, Row) {
        let tag = &group.tags[place];
        let row = adw::EntryRow::builder()
            .title(match count {
                0 => "Not used".to_string(),
                1 => "1 entry".to_string(),
                n => format!("{n} entries"),
            })
            .text(tag)
            .build();
        let name = names[place].clone();
        let (this, renamed) = (self.clone(), name.clone());
        save_when_done(&row, move |row| {
            let Some(owner) = this.owner.upgrade() else {
                return false;
            };
            let new = row.text().trim().to_string();
            let result = Library::new(owner.host()).rename_tag(&renamed.borrow(), &new);
            match &result {
                Ok(()) => drop(renamed.replace(new)),
                Err(e) => owner.show_error("Couldn't Change the Tag", &format!("{e:#}")),
            }
            owner.reload_all();
            this.refresh_soon(&owner);
            result.is_ok()
        });

        // From right to left.
        let icon = self.icon_button(settings, tags::icon(settings, tag), &name);
        row.add_prefix(&icon);
        row.add_prefix(&handle(&row, &name));
        self.accept_drops(&row, group.category.clone(), names, place);

        let hidden = settings.hidden_tags.iter().any(|t| same_tag(t, tag));
        let hide = gtk::Switch::builder()
            .active(hidden)
            .valign(gtk::Align::Center)
            .build();
        let (weak, hidden) = (self.owner.clone(), name.clone());
        hide.connect_active_notify(move |hide| {
            if let Some(owner) = weak.upgrade() {
                let library = Library::new(owner.host());
                if let Err(e) = library.hide_tag(&hidden.borrow(), hide.is_active()) {
                    owner.show_error("Couldn't Save", &format!("{e:#}"));
                }
                owner.reload_all();
            }
        });
        let label = gtk::Label::builder()
            .label("Hide")
            .css_classes(["dim-label"])
            .build();
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Delete this tag")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let (this, deleted) = (self.clone(), name.clone());
        let neighbor = names.get(place + 1).or(names[..place].last()).cloned();
        delete.connect_clicked(move |_| {
            let tag = deleted.borrow().clone();
            let neighbor = neighbor.as_ref().map(|name| name.borrow().clone());
            match count {
                0 => drop(this.change(neighbor, |library| library.delete_tag(&tag))),
                _ => this.confirm_delete(tag, count, neighbor),
            }
        });
        let menu = self.tag_menu(&name, group, place, categories);
        row.add_suffix(&label);
        row.add_suffix(&hide);
        row.add_suffix(&delete);
        row.add_suffix(&menu);
        let controls: [&gtk::Widget; 5] = [
            row.upcast_ref(),
            icon.upcast_ref(),
            hide.upcast_ref(),
            delete.upcast_ref(),
            menu.upcast_ref(),
        ];
        let weak = Row {
            name,
            controls: controls.map(|control| control.downgrade()).into(),
            menu: menu.downgrade(),
            row: row.downgrade(),
        };
        (row, weak)
    }

    fn icon_button(
        self: &Rc<Self>,
        settings: &Global,
        icon: Option<&str>,
        tag: &Name,
    ) -> gtk::Button {
        let button = gtk::Button::builder()
            .tooltip_text("Choose an icon")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        match (icon, self.owner.upgrade()) {
            (Some(name), Some(owner)) => {
                let icons = TagIcons::new(&owner, settings);
                // Only here, where it can be changed. Elsewhere, it is a bookmark.
                if let Some(problem) = icons.problem(name) {
                    button.set_icon_name("dialog-warning-symbolic");
                    button.add_css_class("warning");
                    button.set_tooltip_text(Some(&problem));
                } else {
                    button.set_child(Some(&icons.image(icon)));
                }
            }
            _ => {
                button.set_icon_name("list-add-symbolic");
                button.add_css_class("dim-label");
            }
        }
        let (this, tag, chosen) = (self.clone(), tag.clone(), icon.map(String::from));
        button.connect_clicked(move |_| {
            let Some(owner) = this.owner.upgrade() else {
                return;
            };
            let (this, tag) = (this.clone(), tag.clone());
            ask_icon(&owner, chosen.as_deref(), move |icon| {
                let tag = tag.borrow().clone();
                this.change(Some(tag.clone()), |library| {
                    library.set_tag_icon(&tag, icon)
                });
            });
        });
        button
    }

    /// For arranging without a mouse, and for categories.
    fn tag_menu(
        self: &Rc<Self>,
        tag: &Name,
        group: &Group,
        place: usize,
        categories: &[String],
    ) -> gtk::MenuButton {
        let actions = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        let order = gio::Menu::new();
        let last = group.tags.len() - 1;
        for (label, up, possible) in [
            ("Move Up", true, place > 0),
            ("Move Down", false, place < last),
        ] {
            let action = gio::SimpleAction::new(if up { "up" } else { "down" }, None);
            action.set_enabled(possible);
            let (this, tag) = (self.clone(), tag.clone());
            action.connect_activate(move |_, _| {
                let tag = tag.borrow().clone();
                this.change(Some(tag.clone()), |library| library.shift_tag(&tag, up));
            });
            order.append(Some(label), Some(&format!("row.{}", action.name())));
            actions.add_action(&action);
        }
        menu.append_section(None, &order);

        let others = gio::Menu::new();
        let others_than_this = categories
            .iter()
            .filter(|c| group.category.as_ref() != Some(c));
        for (i, category) in others_than_this.enumerate() {
            let action = gio::SimpleAction::new(&format!("to{i}"), None);
            let (this, tag, category) = (self.clone(), tag.clone(), category.clone());
            others.append(Some(&menu_text(&category)), Some(&format!("row.to{i}")));
            action.connect_activate(move |_, _| {
                let tag = tag.borrow().clone();
                this.change(Some(tag.clone()), |library| {
                    library.move_tag(&tag, Some(&category), None)
                });
            });
            actions.add_action(&action);
        }
        let new = gio::SimpleAction::new("new", None);
        let (this, new_tag) = (self.clone(), tag.clone());
        new.connect_activate(move |_, _| {
            let tag = new_tag.borrow().clone();
            let (saving, text) = (this.clone(), format!("“{tag}” is the first tag in it."));
            this.ask_name("New Category", &text, "", "Create", move |name| {
                saving.change(Some(tag.clone()), |library| {
                    library.move_tag(&tag, Some(name), None)
                });
            });
        });
        actions.add_action(&new);
        others.append(Some("New Category"), Some("row.new"));
        if group.category.is_some() {
            let none = gio::SimpleAction::new("none", None);
            let (this, tag) = (self.clone(), tag.clone());
            none.connect_activate(move |_, _| {
                let tag = tag.borrow().clone();
                this.change(Some(tag.clone()), |library| {
                    library.move_tag(&tag, None, None)
                });
            });
            actions.add_action(&none);
            others.append(Some("No Category"), Some("row.none"));
        }
        menu.append_section(Some("Category"), &others);
        menu_button("Arrange this tag", &menu, &actions)
    }

    fn category_menu(self: &Rc<Self>, name: &str, single: bool, all: &[String]) -> gtk::MenuButton {
        let actions = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        let add = |label: &str, action: gio::SimpleAction| {
            menu.append(Some(label), Some(&format!("row.{}", action.name())));
            actions.add_action(&action);
        };
        for (label, up, end) in [
            ("Move Up", true, all.first()),
            ("Move Down", false, all.last()),
        ] {
            let action = gio::SimpleAction::new(if up { "up" } else { "down" }, None);
            action.set_enabled(end.is_some_and(|end| end != name));
            let (this, name) = (self.clone(), name.to_string());
            action.connect_activate(move |_, _| {
                this.change(Some(name.clone()), |library| {
                    library.shift_category(&name, up)
                });
            });
            add(label, action);
        }
        // With a check mark. The menu is made again after a change, also if that failed.
        let only_one = gio::SimpleAction::new_stateful("single", None, &single.to_variant());
        let (this, category) = (self.clone(), name.to_string());
        only_one.connect_activate(move |_, _| {
            this.change(Some(category.clone()), |library| {
                library.set_category_single(&category, !single)
            });
        });
        add("Select Only One at a Time", only_one);
        let rename = gio::SimpleAction::new("rename", None);
        let (this, old) = (self.clone(), name.to_string());
        rename.connect_activate(move |_, _| {
            let (saving, old_name) = (this.clone(), old.clone());
            this.ask_name("Rename Category", "", &old, "Rename", move |new| {
                saving.change(Some(new.to_string()), |library| {
                    library.rename_category(&old_name, new)
                });
            });
        });
        add("Rename", rename);
        let remove = gio::SimpleAction::new("remove", None);
        let (this, name) = (self.clone(), name.to_string());
        remove.connect_activate(move |_, _| {
            this.change(None, |library| library.remove_category(&name));
        });
        add("Remove, but Keep the Tags", remove);
        menu_button("Change this category", &menu, &actions)
    }

    fn ask_name(
        &self,
        heading: &str,
        text: &str,
        old: &str,
        button: &str,
        save: impl Fn(&str) + 'static,
    ) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let dialog = adw::AlertDialog::new(Some(heading), Some(text));
        let name = gtk::Entry::builder()
            .text(old)
            .placeholder_text("Name, for example Genre")
            .activates_default(true)
            .build();
        dialog.set_extra_child(Some(&name));
        dialog.add_responses(&[("cancel", "Cancel"), ("save", button)]);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("save"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("save", !old.is_empty());
        let weak = dialog.downgrade();
        name.connect_changed(move |name| {
            if let Some(dialog) = weak.upgrade() {
                dialog.set_response_enabled("save", !name.text().trim().is_empty());
            }
        });
        let field = name.clone();
        dialog.connect_response(Some("save"), move |_, _| save(field.text().trim()));
        dialog.present(Some(owner.gtk_window()));
        name.grab_focus();
    }

    /// Let another tag be dropped on this row: on its upper half to go before
    /// it, and on its lower half to go after it.
    fn accept_drops(
        self: &Rc<Self>,
        row: &adw::EntryRow,
        category: Option<String>,
        names: &[Name],
        place: usize,
    ) {
        // Not a text, which could be dropped into the field for the name.
        let drop = gtk::DropTarget::new(glib::BoxedAnyObject::static_type(), gdk::DragAction::MOVE);
        let this = self.clone();
        let (here, next) = (names[place].clone(), names.get(place + 1).cloned());
        drop.connect_drop(move |drop, value, _, y| {
            let Ok(dragged) = value.get::<glib::BoxedAnyObject>() else {
                return false;
            };
            let Ok(tag) = dragged.try_borrow::<String>().map(|tag| tag.clone()) else {
                return false;
            };
            let before = match drop.widget().is_some_and(|row| upper_half(&row, y)) {
                true => Some(&here),
                false => next.as_ref(),
            };
            let before = before.map(|name| name.borrow().clone());
            this.change(Some(tag.clone()), |library| {
                library.move_tag(&tag, category.as_deref(), before.as_deref())
            });
            true
        });
        // A line where it would go.
        drop.connect_motion(|drop, _, y| {
            if let Some(row) = drop.widget() {
                let above = upper_half(&row, y);
                row.remove_css_class(if above { DROP_BELOW } else { DROP_ABOVE });
                row.add_css_class(if above { DROP_ABOVE } else { DROP_BELOW });
            }
            gdk::DragAction::MOVE
        });
        drop.connect_leave(|drop| {
            if let Some(row) = drop.widget() {
                row.remove_css_class(DROP_ABOVE);
                row.remove_css_class(DROP_BELOW);
            }
        });
        row.add_controller(drop);
    }

    /// `neighbor` gets the focus afterwards.
    fn confirm_delete(self: &Rc<Self>, tag: String, count: usize, neighbor: Option<String>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let dialog = adw::AlertDialog::new(
            Some(&format!("Delete the Tag “{tag}”?")),
            Some(&format!(
                "It is taken off everything that has it ({count}). Nothing else is deleted."
            )),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        let this = self.clone();
        dialog.connect_response(Some("delete"), move |_, _| {
            this.change(neighbor.clone(), |library| library.delete_tag(&tag));
        });
        dialog.present(Some(owner.gtk_window()));
    }
}

/// New widgets only have their place after the next frame. Before that, the page
/// would scroll to the top for one that gets the focus.
pub fn after_layout(widget: &impl IsA<gtk::Widget>, run: impl Fn() + 'static) {
    let waited = Cell::new(false);
    widget.add_tick_callback(move |_, _| {
        if !waited.replace(true) {
            return glib::ControlFlow::Continue;
        }
        run();
        glib::ControlFlow::Break
    });
}

fn button_is_down(owner: &Window) -> bool {
    let surface = owner.gtk_window().surface();
    let pointer = surface.as_ref().and_then(|surface| {
        let pointer = surface.display().default_seat()?.pointer()?;
        surface.device_position(&pointer)
    });
    pointer.is_some_and(|(_, _, state)| state.contains(gdk::ModifierType::BUTTON1_MASK))
}

const DROP_ABOVE: &str = "asterism-drop-above";
const DROP_BELOW: &str = "asterism-drop-below";

fn upper_half(row: &gtk::Widget, y: f64) -> bool {
    y < f64::from(row.height()) / 2.0
}

/// What to drag a row by. The rest of it is a text field.
fn handle(row: &adw::EntryRow, tag: &Name) -> gtk::Image {
    let handle = gtk::Image::builder()
        .icon_name("list-drag-handle-symbolic")
        .tooltip_text("Drag to move this tag")
        .css_classes(["dim-label"])
        .build();
    handle.set_cursor_from_name(Some("grab"));
    let drag = gtk::DragSource::builder()
        .actions(gdk::DragAction::MOVE)
        .build();
    let tag = tag.clone();
    drag.connect_prepare(move |_, _, _| {
        let tag = glib::BoxedAnyObject::new(tag.borrow().clone());
        Some(gdk::ContentProvider::for_value(&tag.to_value()))
    });
    let row = row.downgrade();
    drag.connect_drag_begin(move |drag, _| {
        let row = row.upgrade();
        drag.set_icon(Some(&gtk::WidgetPaintable::new(row.as_ref())), 0, 0);
    });
    handle.add_controller(drag);
    handle
}

fn menu_button(
    tooltip: &str,
    menu: &gio::Menu,
    actions: &gio::SimpleActionGroup,
) -> gtk::MenuButton {
    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(tooltip)
        .menu_model(menu)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    button.insert_action_group("row", Some(actions));
    button
}
