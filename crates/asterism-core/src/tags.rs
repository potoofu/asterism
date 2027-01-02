//! How the user has arranged tags: their icons, categories and order. That is in
//! `config.toml`; games only have the names of their tags.

use crate::config::{Global, TagCategory};
use crate::host::Host;
use crate::library::{Library, check_tag, put, put_list, same_tag, section};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::PathBuf;
use toml_edit::{ArrayOfTables, Item, Table, TableLike, value};

/// The icons that Asterism has itself.
pub const ICONS: [&str; 25] = [
    "star", "heart", "check", "flag", "trophy", "crown", "gem", "sword", "shield", "skull",
    "ghost", "target", "bolt", "dice", "puzzle", "car", "rocket", "book", "music", "people",
    "clock", "pause", "moon", "leaf", "cup",
];

/// Where an icon comes from, which its name tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSource<'n> {
    /// One of `ICONS`, such as "star".
    Asterism,
    /// A file in the user's folder for icons, such as "robot.png".
    File,
    /// An icon of the desktop's theme, whichever that is, such as "folder".
    Desktop,
    /// An icon of this installed theme, such as "Adwaita:folder".
    Theme(&'n str),
}

impl<'n> IconSource<'n> {
    pub fn of(icon: &'n str) -> Self {
        if ICONS.contains(&icon) {
            return Self::Asterism;
        }
        if is_picture(icon) {
            return Self::File;
        }
        match icon.split_once(':') {
            Some((theme, _)) => Self::Theme(theme),
            None => Self::Desktop,
        }
    }
}

fn is_picture(name: &str) -> bool {
    let name = name.to_lowercase();
    name.ends_with(".svg") || name.ends_with(".png")
}

/// Where the user can put icons for tags.
pub fn icon_folder(host: &Host) -> PathBuf {
    host.config_dir.join("icons")
}

/// The names of the files in there that can be icons.
pub fn own_icons(host: &Host) -> Result<Vec<String>> {
    let folder = icon_folder(host);
    let files = match std::fs::read_dir(&folder) {
        Ok(files) => files,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("can't read {}", folder.display())),
    };
    let mut names = Vec::new();
    for file in files {
        // Other names can't be written to config.toml.
        if let Ok(name) = file?.file_name().into_string()
            && is_picture(&name)
        {
            names.push(name);
        }
    }
    names.sort_by_key(|name| name.to_lowercase());
    Ok(names)
}

/// Icons of a theme can't be checked here, as only GTK knows them.
fn check_icon(host: &Host, icon: &str) -> Result<()> {
    if icon.trim().is_empty() || icon.contains(|c: char| c == '/' || c.is_control()) {
        bail!("'{icon}' can't be an icon");
    }
    let folder = icon_folder(host);
    if IconSource::of(icon) == IconSource::File && !folder.join(icon).is_file() {
        bail!("there is no '{icon}' in {}", folder.display());
    }
    Ok(())
}

/// "RPG" and "rpg" are one tag, but an editor can write both. This makes them
/// the same everywhere: the spelling that is found first wins.
#[derive(Default)]
pub(crate) struct Spelling {
    /// By the name in lowercase.
    first: HashMap<String, String>,
}

impl Spelling {
    /// Spell these tags like before, and leave out repeated ones.
    pub(crate) fn unify(&mut self, tags: Vec<String>) -> Vec<String> {
        let mut unified = Vec::new();
        for tag in tags {
            let tag = self.first.entry(tag.to_lowercase()).or_insert(tag);
            if !unified.contains(tag) {
                unified.push(tag.clone());
            }
        }
        unified
    }
}

/// Tags that are shown together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The heading; `None` for tags without a category, which come first.
    pub category: Option<String>,
    /// Only one of them can be selected at a time, see `leave_one`.
    pub single: bool,
    pub tags: Vec<String>,
}

/// Arrange these tags like the user did. Leaves out categories that have none
/// of them.
pub fn groups(settings: &Global, tags: impl IntoIterator<Item = String>) -> Vec<Group> {
    let mut rest: Vec<String> = tags.into_iter().collect();
    rest.sort_by_key(|tag| tag.to_lowercase());
    let mut groups = vec![Group {
        category: None,
        single: false,
        tags: Vec::new(),
    }];
    for category in &settings.tag_categories {
        groups.push(Group {
            category: Some(category.name.clone()),
            single: category.single,
            tags: take(&mut rest, &category.tags),
        });
    }
    groups[0].tags = take(&mut rest, &settings.tag_order);
    groups[0].tags.extend(rest);
    groups.retain(|group| !group.tags.is_empty());
    groups
}

/// Move the wanted tags out of `tags`, in the wanted order.
fn take(tags: &mut Vec<String>, wanted: &[String]) -> Vec<String> {
    let mut taken = Vec::new();
    for tag in wanted {
        if let Some(place) = position(tags, tag) {
            taken.push(tags.remove(place));
        }
    }
    taken
}

fn position(tags: &[String], tag: &str) -> Option<usize> {
    tags.iter().position(|t| same_tag(t, tag))
}

/// Of the tags that are selected in the sidebar, leave only one in each category
/// that is set to that: the one that was just clicked, or else the first.
pub fn leave_one(settings: &Global, selected: &mut BTreeSet<String>, clicked: Option<&str>) {
    for group in groups(settings, selected.clone()) {
        if group.single {
            let place = clicked.and_then(|tag| position(&group.tags, tag));
            let keep = &group.tags[place.unwrap_or(0)];
            selected.retain(|tag| tag == keep || !group.tags.contains(tag));
        }
    }
}

pub fn icon<'s>(settings: &'s Global, tag: &str) -> Option<&'s str> {
    let (_, icon) = settings.tag_icons.iter().find(|(t, _)| same_tag(t, tag))?;
    Some(icon)
}

impl Library<'_> {
    /// Every tag, arranged by the user.
    pub fn tag_groups(&self) -> Result<Vec<Group>> {
        Ok(groups(&self.global()?, self.tags()?.into_keys()))
    }

    /// The same without the categories.
    pub fn sorted_tags(&self) -> Result<Vec<String>> {
        Ok(self
            .tag_groups()?
            .into_iter()
            .flat_map(|g| g.tags)
            .collect())
    }

    /// Make sure that the tag exists and stays, as it is arranged now. Returns
    /// how it is spelled.
    fn keep_tag(&self, tag: &str) -> Result<String> {
        if position(&self.sorted_tags()?, tag).is_none() {
            bail!("there is no tag '{tag}'");
        }
        self.create_tag(tag)
    }

    pub fn set_tag_icon(&self, tag: &str, icon: Option<&str>) -> Result<()> {
        if let Some(icon) = icon {
            check_icon(self.host, icon)?;
        }
        let _lock = self.lock()?;
        let tag = self.keep_tag(tag)?;
        self.edit_global(|doc| put_icon(doc.as_table_mut(), &tag, icon))
    }

    /// Put a tag into a category, which is created if needed, or into none. It
    /// goes before another tag in there, or to the end. A category that has no
    /// tags left is gone.
    pub fn move_tag(&self, tag: &str, category: Option<&str>, before: Option<&str>) -> Result<()> {
        let category = category.map(check_tag).transpose()?;
        let _lock = self.lock()?;
        let tag = self.keep_tag(tag)?;
        if before.is_some_and(|before| same_tag(before, &tag)) {
            return Ok(());
        }
        let (mut order, mut categories) = match category {
            None => self.arranged()?,
            // This doesn't arrange the tags without one, so they stay sorted by name.
            Some(_) => {
                let settings = self.global()?;
                (settings.tag_order, settings.tag_categories)
            }
        };
        order.retain(|t| !same_tag(t, &tag));
        for category in &mut categories {
            category.tags.retain(|t| !same_tag(t, &tag));
        }
        let list = match category {
            None => &mut order,
            Some(name) => {
                let place = categories.iter().position(|c| same_tag(&c.name, name));
                let place = place.unwrap_or_else(|| {
                    categories.push(TagCategory {
                        name: name.to_string(),
                        tags: Vec::new(),
                        single: false,
                    });
                    categories.len() - 1
                });
                &mut categories[place].tags
            }
        };
        let place = before.and_then(|before| position(list, before));
        list.insert(place.unwrap_or(list.len()), tag);
        self.arrange(order, categories)
    }

    /// Unlike moving it to a place among the tags without a category, this doesn't
    /// arrange them.
    pub fn leave_category(&self, tag: &str) -> Result<()> {
        let _lock = self.lock()?;
        let tag = self.keep_tag(tag)?;
        let mut categories = self.global()?.tag_categories;
        for category in &mut categories {
            category.tags.retain(|t| !same_tag(t, &tag));
        }
        self.save_categories(&categories)
    }

    /// Swap a tag with the one above or below it in the same category.
    pub fn shift_tag(&self, tag: &str, up: bool) -> Result<()> {
        let _lock = self.lock()?;
        for group in self.tag_groups()? {
            let Some(place) = position(&group.tags, tag) else {
                continue;
            };
            let before = match up {
                true if place == 0 => return Ok(()),
                true => group.tags.get(place - 1),
                false => group.tags.get(place + 2),
            };
            return self.move_tag(tag, group.category.as_deref(), before.map(String::as_str));
        }
        bail!("there is no tag '{tag}'");
    }

    /// Swap a category with the one above or below it.
    pub fn shift_category(&self, name: &str, up: bool) -> Result<()> {
        let _lock = self.lock()?;
        // Those without tags aren't shown, so they don't count.
        let shown: Vec<String> = self
            .tag_groups()?
            .into_iter()
            .filter_map(|g| g.category)
            .collect();
        let place = position(&shown, name).with_context(|| no_category(name))?;
        let other = match up {
            true => place.checked_sub(1),
            false => Some(place + 1),
        };
        let Some(other) = other.and_then(|i| shown.get(i)) else {
            return Ok(());
        };
        let mut categories = self.global()?.tag_categories;
        let find = |name: &str| categories.iter().position(|c| same_tag(&c.name, name));
        if let (Some(a), Some(b)) = (find(name), find(other)) {
            categories.swap(a, b);
        }
        self.save_categories(&categories)
    }

    pub fn rename_category(&self, old: &str, new: &str) -> Result<()> {
        let new = check_tag(new)?;
        let _lock = self.lock()?;
        let mut categories = self.global()?.tag_categories;
        let mut others = categories.iter().filter(|c| !same_tag(&c.name, old));
        if let Some(other) = others.find(|c| same_tag(&c.name, new)) {
            bail!("there already is a category '{}'", other.name);
        }
        let category = categories.iter_mut().find(|c| same_tag(&c.name, old));
        category.with_context(|| no_category(old))?.name = new.to_string();
        self.save_categories(&categories)
    }

    /// Whether only one of its tags can be selected in the sidebar at a time.
    pub fn set_category_single(&self, name: &str, single: bool) -> Result<()> {
        let _lock = self.lock()?;
        let mut categories = self.global()?.tag_categories;
        let category = categories.iter_mut().find(|c| same_tag(&c.name, name));
        category.with_context(|| no_category(name))?.single = single;
        self.save_categories(&categories)
    }

    /// Its tags stay, without a category.
    pub fn remove_category(&self, name: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut categories = self.global()?.tag_categories;
        let place = categories.iter().position(|c| same_tag(&c.name, name));
        categories.remove(place.with_context(|| no_category(name))?);
        self.save_categories(&categories)
    }

    /// The order of the tags without a category, and the categories. Unlike
    /// `tag_groups`, this has everything that is in the settings: a tag can be
    /// missing only because its game can't be read right now.
    fn arranged(&self) -> Result<(Vec<String>, Vec<TagCategory>)> {
        let settings = self.global()?;
        let first = self.tag_groups()?.into_iter().next();
        let mut order = first
            .filter(|g| g.category.is_none())
            .map_or(Vec::new(), |g| g.tags);
        for tag in settings.tag_order {
            let in_category = settings
                .tag_categories
                .iter()
                .any(|c| position(&c.tags, &tag).is_some());
            if position(&order, &tag).is_none() && !in_category {
                order.push(tag);
            }
        }
        Ok((order, settings.tag_categories))
    }

    /// Without the order of the other tags: saving that would keep them from being
    /// sorted by name.
    fn save_categories(&self, categories: &[TagCategory]) -> Result<()> {
        self.edit_global(|doc| {
            put_categories(doc.as_table_mut(), categories);
            Ok(())
        })
    }

    fn arrange(&self, order: Vec<String>, categories: Vec<TagCategory>) -> Result<()> {
        self.edit_global(|doc| {
            put_list(doc.as_table_mut(), "tag_order", order);
            put_categories(doc.as_table_mut(), &categories);
            Ok(())
        })
    }
}

fn no_category(name: &str) -> String {
    format!("there is no category '{name}'")
}

/// Write the categories that have tags. Those that are there already keep their
/// comments.
pub(crate) fn put_categories(doc: &mut Table, categories: &[TagCategory]) {
    let old = doc.get("tag_categories").and_then(Item::as_array_of_tables);
    let mut new = ArrayOfTables::new();
    let used = categories.iter().filter(|c| !c.tags.is_empty());
    for (i, category) in used.enumerate() {
        let is_it = |table: &&Table| {
            let name = table.get("name").and_then(Item::as_str);
            name.is_some_and(|name| same_tag(name, &category.name))
        };
        // One that was renamed is at the same place as before.
        let before = old.and_then(|old| old.iter().find(is_it).or(old.get(i)));
        // Not a clone, which would be written where the old one was.
        let mut table = Table::new();
        if let Some(before) = before {
            *table.decor_mut() = before.decor().clone();
            for (name, _) in before.iter() {
                if let Some((key, item)) = before.get_key_value(name) {
                    table.insert_formatted(key, item.clone());
                }
            }
        }
        put(&mut table, "name", &category.name);
        put_list(&mut table, "tags", category.tags.clone());
        // `before` can be another category, so this is never left as it is.
        match category.single {
            true => put(&mut table, "single", true),
            false => drop(table.remove("single")),
        }
        new.push(table);
    }
    match new.is_empty() {
        true => drop(doc.remove("tag_categories")),
        false => drop(doc.insert("tag_categories", Item::ArrayOfTables(new))),
    }
}

pub(crate) fn put_icon(doc: &mut Table, tag: &str, icon: Option<&str>) -> Result<()> {
    if icon.is_none() && !doc.contains_key("tag_icons") {
        return Ok(());
    }
    let icons: &mut dyn TableLike = section(doc, "tag_icons")?;
    let old: Vec<String> = icons.iter().map(|(t, _)| t.to_string()).collect();
    for key in old.iter().filter(|t| same_tag(t, tag)) {
        icons.remove(key);
    }
    if let Some(icon) = icon {
        icons.insert(tag, value(icon));
    }
    if icons.is_empty() {
        doc.remove("tag_icons");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Games that have these tags, one each, and a config.toml.
    fn host(tags: &[&str], config: &str) -> (tempfile::TempDir, Host) {
        let tmp = tempfile::tempdir().unwrap();
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        let host = Host::from_env(env.into()).unwrap();
        let games = host.config_dir.join("games");
        std::fs::create_dir_all(&games).unwrap();
        for (i, tag) in tags.iter().enumerate() {
            let text = format!("name='{i}'\nrunner='native'\nexe='/g'\ntags=['{tag}']\n");
            std::fs::write(games.join(format!("g{i}.toml")), text).unwrap();
        }
        std::fs::write(host.config_dir.join("config.toml"), config).unwrap();
        (tmp, host)
    }

    fn config(host: &Host) -> String {
        std::fs::read_to_string(host.config_dir.join("config.toml")).unwrap()
    }

    /// Such as "a b | Genre: c".
    fn shown(library: &Library) -> String {
        let groups = library.tag_groups().unwrap().into_iter();
        let text = groups.map(|g| match g.category {
            Some(name) => format!("{name}: {}", g.tags.join(" ")),
            None => g.tags.join(" "),
        });
        text.collect::<Vec<_>>().join(" | ")
    }

    #[test]
    fn sorted_by_name_until_the_user_arranges_them() {
        let (_tmp, host) = host(&["b", "C", "a"], "# mine\ntags = ['z', 'd']\n");
        let lib = Library::new(&host);
        assert_eq!(shown(&lib), "a b C d z");
        lib.move_tag("z", None, Some("a")).unwrap();
        assert_eq!(shown(&lib), "z a b C d");
        // A new one doesn't get in between.
        lib.create_tag("aa").unwrap();
        assert_eq!(shown(&lib), "z a b C d aa");
        for _ in 0..2 {
            lib.shift_tag("b", false).unwrap();
        }
        assert_eq!(shown(&lib), "z a C d b aa");
        lib.shift_tag("a", true).unwrap();
        lib.shift_tag("a", true).unwrap();
        lib.shift_tag("aa", false).unwrap();
        assert_eq!(shown(&lib), "a z C d b aa");
        lib.move_tag("a", None, None).unwrap();
        lib.move_tag("z", None, Some("Z")).unwrap();
        assert_eq!(shown(&lib), "z C d b aa a");
        assert!(lib.move_tag("gone", None, None).is_err());
        assert!(lib.shift_tag("gone", true).is_err());
        assert!(config(&host).starts_with("# mine\n"));
    }

    #[test]
    fn categories_come_and_go_with_their_tags() {
        let (_tmp, host) = host(&["a", "b", "c", "d"], "");
        let lib = Library::new(&host);
        lib.move_tag("c", Some("Genre"), None).unwrap();
        lib.move_tag("a", Some(" genre "), Some("c")).unwrap();
        lib.move_tag("b", Some("Status"), None).unwrap();
        assert_eq!(shown(&lib), "d | Genre: a c | Status: b");
        assert!(lib.move_tag("d", Some(" "), None).is_err());
        lib.shift_category("Status", true).unwrap();
        lib.shift_category("status", true).unwrap();
        assert_eq!(shown(&lib), "d | Status: b | Genre: a c");
        assert!(lib.rename_category("Genre", "STATUS").is_err());
        lib.rename_category("Genre", "Kind").unwrap();
        lib.rename_category("Kind", "kind").unwrap();
        assert_eq!(shown(&lib), "d | Status: b | kind: a c");
        lib.move_tag("b", Some("kind"), Some("c")).unwrap();
        assert_eq!(shown(&lib), "d | kind: a b c");
        lib.remove_category("kind").unwrap();
        assert_eq!(shown(&lib), "a b c d");
        assert!(!config(&host).contains("tag_categories"));
        assert!(lib.remove_category("kind").is_err());
    }

    #[test]
    fn a_category_can_allow_only_one_selected_tag() {
        let text = "[[tag_categories]]\nname = 'Status'\ntags = ['y', 'x'] # two\n\n\
                    [[tag_categories]]\nname = 'Genre'\ntags = ['g', 'h']\n";
        let (_tmp, host) = host(&["a", "g", "h", "x", "y"], text);
        let lib = Library::new(&host);
        let left = |selected: &[&str], clicked| {
            let mut selected = selected.iter().map(|t| t.to_string()).collect();
            leave_one(&lib.global().unwrap(), &mut selected, clicked);
            selected.into_iter().collect::<Vec<_>>().join(" ")
        };
        let all = ["a", "g", "h", "x", "y"];
        assert_eq!(left(&all, Some("x")), "a g h x y");
        lib.set_category_single("status", true).unwrap();
        assert_eq!(left(&all, Some("x")), "a g h x");
        assert_eq!(left(&all, Some("a")), "a g h y");
        assert_eq!(left(&all, None), "a g h y");
        assert_eq!(left(&["a", "g"], Some("g")), "a g");
        assert!(lib.set_category_single("gone", true).is_err());

        // It stays with its category, whatever happens to that one or others.
        lib.rename_category("Status", "State").unwrap();
        lib.shift_category("State", false).unwrap();
        lib.move_tag("a", Some("New"), None).unwrap();
        let single = || {
            let categories = lib.global().unwrap().tag_categories.into_iter();
            let single = categories.filter(|c| c.single).map(|c| c.name);
            single.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(shown(&lib), "Genre: g h | State: y x | New: a");
        assert_eq!(single(), "State");
        for tag in ["x", "y"] {
            lib.move_tag(tag, Some("Newer"), None).unwrap();
        }
        assert_eq!(single(), "");
        lib.set_category_single("New", true).unwrap();
        lib.set_category_single("New", false).unwrap();
        assert!(!config(&host).contains("single"));
    }

    #[test]
    fn changing_a_category_does_not_arrange_other_tags() {
        let text = "[[tag_categories]]\nname = 'K'\ntags = ['x']\n\
                    [[tag_categories]]\nname = 'L'\ntags = ['y']\n";
        let (_tmp, host) = host(&["a", "c", "x", "y"], text);
        let lib = Library::new(&host);
        lib.set_category_single("K", true).unwrap();
        assert!(!config(&host).contains("tag_order"));
        lib.rename_category("K", "M").unwrap();
        assert!(!config(&host).contains("tag_order"));
        lib.shift_category("M", false).unwrap();
        assert!(!config(&host).contains("tag_order"));
        // So a new one still goes where its name belongs.
        lib.create_tag("b").unwrap();
        assert_eq!(shown(&lib), "a b c | L: y | M: x");
    }

    #[test]
    fn categories_leave_the_order_of_other_tags_alone() {
        let (_tmp, host) = host(&["a", "c", "e", "x"], "");
        let lib = Library::new(&host);
        lib.move_tag("x", Some("K"), None).unwrap();
        lib.move_tag("c", Some("K"), Some("x")).unwrap();
        lib.create_tag("b").unwrap();
        assert_eq!(shown(&lib), "a b e | K: c x");
        lib.leave_category("C").unwrap();
        assert_eq!(shown(&lib), "a b c e | K: x");
        lib.remove_category("K").unwrap();
        assert_eq!(shown(&lib), "a b c e x");
        assert!(!config(&host).contains("tag_order"));

        // An order of the user stays, and what comes back follows by name.
        lib.move_tag("e", None, Some("a")).unwrap();
        for tag in ["a", "c", "x"] {
            lib.move_tag(tag, Some("K"), None).unwrap();
        }
        assert_eq!(shown(&lib), "e b | K: a c x");
        lib.leave_category("x").unwrap();
        lib.leave_category("a").unwrap();
        assert_eq!(shown(&lib), "e b a x | K: c");
        // One without a category keeps its place.
        lib.leave_category("e").unwrap();
        assert_eq!(shown(&lib), "e b a x | K: c");
        assert!(lib.leave_category("gone").is_err());
        // Dragged to the end, it stays there.
        lib.move_tag("c", None, None).unwrap();
        lib.create_tag("aa").unwrap();
        assert_eq!(shown(&lib), "e b a x c aa");
    }

    #[test]
    fn renaming_keeps_place_and_icon() {
        let text = "hidden_tags = ['b']\ntag_order = ['c', 'b', 'a']\n\n# what I play\n\
                    [[tag_categories]]\nname = 'Status'\ntags = ['x', 'y'] # two\n";
        let (_tmp, host) = host(&["a", "b", "c", "x", "y"], text);
        let lib = Library::new(&host);
        let icon = |tag: &str| icon(&lib.global().unwrap(), tag).map(String::from);
        for tag in ["b", "x"] {
            lib.set_tag_icon(tag, Some("sword")).unwrap();
        }
        for wrong in ["", "../x", "missing.png"] {
            assert!(lib.set_tag_icon("b", Some(wrong)).is_err(), "{wrong}");
        }
        lib.rename_tag("b", "B2").unwrap();
        lib.rename_tag("x", "X").unwrap();
        assert_eq!(shown(&lib), "c B2 a | Status: X y");
        assert_eq!(
            [icon("b2"), icon("X"), icon("b")],
            [Some("sword".into()), Some("sword".into()), None]
        );
        assert_eq!(lib.global().unwrap().hidden_tags, ["B2"]);
        lib.rename_category("Status", "State").unwrap();
        let text = config(&host);
        assert!(
            text.contains("# what I play\n[[tag_categories]]") && text.contains("# two"),
            "{text}"
        );

        lib.delete_tag("X").unwrap();
        lib.set_tag_icon("B2", None).unwrap();
        assert_eq!(shown(&lib), "c B2 a | State: y");
        assert!(!config(&host).contains("tag_icons"));
        lib.delete_tag("y").unwrap();
        assert_eq!(shown(&lib), "c B2 a");
        assert!(!config(&host).contains("State"));
    }

    #[test]
    fn a_renamed_tag_takes_nothing_over_from_one_that_is_gone() {
        let text = "hidden_tags = ['old']\ntag_order = ['b', 'a']\n[[tag_categories]]\n\
                    name = 'K'\ntags = ['old', 'x']\n[tag_icons]\nold = 'star'\n";
        let (_tmp, host) = host(&["a", "b", "x"], text);
        let lib = Library::new(&host);
        lib.rename_tag("a", "old").unwrap();
        assert_eq!(shown(&lib), "b old | K: x");
        let global = lib.global().unwrap();
        assert_eq!((icon(&global, "old"), global.hidden_tags.len()), (None, 0));
    }

    #[test]
    fn tags_of_unreadable_games_keep_their_place() {
        let text =
            "tag_order = ['b', 'a', 'c']\n[[tag_categories]]\nname = 'K'\ntags = ['d', 'e']\n";
        let (_tmp, host) = host(&["a", "b", "c", "d", "e"], text);
        let lib = Library::new(&host);
        // The games with b and d.
        let files = [1, 3].map(|i| host.config_dir.join(format!("games/g{i}.toml")));
        let before = files
            .each_ref()
            .map(|f| std::fs::read_to_string(f).unwrap());
        for file in &files {
            std::fs::write(file, "name=").unwrap();
        }
        assert_eq!(shown(&lib), "a c | K: e");
        lib.move_tag("c", None, Some("a")).unwrap();
        lib.move_tag("e", None, None).unwrap();
        for (file, text) in files.iter().zip(before) {
            std::fs::write(file, text).unwrap();
        }
        assert_eq!(shown(&lib), "c a b e | K: d");
    }

    #[test]
    fn icons_of_the_user_are_files_in_a_folder() {
        let (_tmp, host) = host(&["a"], "");
        assert!(own_icons(&host).unwrap().is_empty());
        let folder = icon_folder(&host);
        std::fs::create_dir(&folder).unwrap();
        for name in ["robot.PNG", "Cat-symbolic.svg", "notes.txt"] {
            std::fs::write(folder.join(name), "").unwrap();
        }
        assert_eq!(own_icons(&host).unwrap(), ["Cat-symbolic.svg", "robot.PNG"]);
        let lib = Library::new(&host);
        lib.set_tag_icon("a", Some("robot.PNG")).unwrap();
        assert_eq!(icon(&lib.global().unwrap(), "a"), Some("robot.PNG"));
        // Unreadable is not the same as empty.
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::write(&folder, "").unwrap();
        assert!(own_icons(&host).is_err());
    }

    #[test]
    fn the_name_of_an_icon_tells_its_source() {
        let sources = ["star", "star.svg", "starred-symbolic", "Adwaita:star"];
        assert_eq!(
            sources.map(IconSource::of),
            [
                IconSource::Asterism,
                IconSource::File,
                IconSource::Desktop,
                IconSource::Theme("Adwaita")
            ]
        );
    }

    #[test]
    fn one_tag_in_two_spellings_is_one_tag() {
        // Only possible in an editor, as everything else keeps the first spelling.
        let (_tmp, host) = host(&["rpg", "RPG", "RPG', 'rpg", "Co-op"], "tags = ['co-op']\n");
        let lib = Library::new(&host);
        lib.move_tag("RPG", Some("Genre"), None).unwrap();
        assert_eq!(shown(&lib), "co-op | Genre: rpg");
        let counts = lib.tags().unwrap();
        assert_eq!((counts["rpg"], counts["co-op"]), (3, 1));
        let games = lib.overview().unwrap();
        let tags: Vec<_> = games.iter().map(|g| g.tags.join(" ")).collect();
        assert_eq!(tags, ["rpg", "rpg", "rpg", "co-op"]);
        // A game that has it already doesn't get it again.
        lib.add_tag("g1", "rpg").unwrap();
        assert_eq!(lib.get("g1").unwrap().tags, ["RPG"]);
    }

    #[test]
    fn several_new_tags_are_all_created_or_none() {
        let (_tmp, host) = host(&["rpg"], "");
        let lib = Library::new(&host);
        for wrong in ["", " , ", "new, a\tb"] {
            assert!(lib.create_tags(wrong).is_err(), "{wrong:?}");
            assert_eq!(shown(&lib), "rpg");
        }
        lib.create_tags("RPG, Adventure,, co-op,").unwrap();
        assert_eq!(shown(&lib), "Adventure co-op rpg");
    }

    #[test]
    fn mistakes_in_an_editor_do_no_harm() {
        let text = "tag_order = ['gone', 'A', 'a', 'x']\ntag_icons = { a = 'nothing', b = 'star' }\n\
                    tag_categories = [{ name = 'K', tags = ['x', 'X'] }, { name = 'Empty' }]\n";
        let (_tmp, host) = host(&["a", "b", "x"], text);
        let lib = Library::new(&host);
        assert_eq!(shown(&lib), "a b | K: x");
        let global = lib.global().unwrap();
        assert_eq!(icon(&global, "B"), Some("star"));
        lib.move_tag("b", Some("K"), Some("x")).unwrap();
        lib.set_tag_icon("x", Some("moon")).unwrap();
        assert_eq!(shown(&lib), "a | K: b x");
    }
}
