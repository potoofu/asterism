//! Sorting the library, and which part of it is shown.

use crate::config::Global;
use crate::library::{Overview, same_tag};
use crate::source::Store;
use crate::tags;
use serde::Deserialize;
use std::cmp::Reverse;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sort {
    #[default]
    Name,
    LastPlayed,
    PlayTime,
    Added,
}

impl Sort {
    pub const ALL: [Sort; 4] = [Sort::Name, Sort::LastPlayed, Sort::PlayTime, Sort::Added];

    /// As written in config.toml.
    pub fn key(self) -> &'static str {
        match self {
            Sort::Name => "name",
            Sort::LastPlayed => "last-played",
            Sort::PlayTime => "play-time",
            Sort::Added => "added",
        }
    }

    pub fn apply(self, games: &mut [Overview]) {
        // Equal ones, such as those never played or added together, stay sorted
        // by name.
        games.sort_by_cached_key(|g| (g.name.to_lowercase(), g.id.clone()));
        match self {
            Sort::Name => {}
            Sort::LastPlayed => games.sort_by_key(|g| Reverse(g.play.last_played)),
            Sort::PlayTime => games.sort_by_key(|g| Reverse(g.play.seconds)),
            // Those without a date are older than all others, so they come last.
            Sort::Added => games.sort_by_key(|g| Reverse(g.play.added)),
        }
    }
}

/// What is drawn behind everything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Background {
    #[default]
    NightSky,
    Plain,
}

impl Background {
    pub const ALL: [Background; 2] = [Background::NightSky, Background::Plain];

    /// As written in config.toml.
    pub fn key(self) -> &'static str {
        match self {
            Background::NightSky => "night-sky",
            Background::Plain => "plain",
        }
    }
}

/// What the stars in the corner of the night sky show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Constellation {
    BigDipper,
    Cassiopeia,
    Cygnus,
    Leo,
    Lyra,
    Orion,
    /// Goes with the scorpion in the icon.
    #[default]
    Scorpius,
    SouthernCross,
    SummerTriangle,
}

impl Constellation {
    pub const ALL: [Constellation; 9] = [
        Constellation::BigDipper,
        Constellation::Cassiopeia,
        Constellation::Cygnus,
        Constellation::Leo,
        Constellation::Lyra,
        Constellation::Orion,
        Constellation::Scorpius,
        Constellation::SouthernCross,
        Constellation::SummerTriangle,
    ];

    /// As written in config.toml.
    pub fn key(self) -> &'static str {
        match self {
            Constellation::BigDipper => "big-dipper",
            Constellation::Cassiopeia => "cassiopeia",
            Constellation::Cygnus => "cygnus",
            Constellation::Leo => "leo",
            Constellation::Lyra => "lyra",
            Constellation::Orion => "orion",
            Constellation::Scorpius => "scorpius",
            Constellation::SouthernCross => "southern-cross",
            Constellation::SummerTriangle => "summer-triangle",
        }
    }
}

/// Optional columns of the table; the name is always there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Column {
    Runner,
    Sandbox,
    PlayTime,
    LastPlayed,
    Added,
    Tags,
    Location,
}

impl Column {
    pub const ALL: [Column; 7] = [
        Column::Runner,
        Column::Sandbox,
        Column::PlayTime,
        Column::LastPlayed,
        Column::Added,
        Column::Tags,
        Column::Location,
    ];

    /// Shown until the user chooses.
    pub const DEFAULT: [Column; 4] = [
        Column::Runner,
        Column::Sandbox,
        Column::PlayTime,
        Column::LastPlayed,
    ];

    /// As written in config.toml.
    pub fn key(self) -> &'static str {
        match self {
            Column::Runner => "runner",
            Column::Sandbox => "sandbox",
            Column::PlayTime => "play-time",
            Column::LastPlayed => "last-played",
            Column::Added => "added",
            Column::Tags => "tags",
            Column::Location => "location",
        }
    }
}

/// What to show. The default shows all games, but no programs.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Show programs instead of games.
    pub programs: bool,
    /// Only show what has all of these tags.
    pub tags: BTreeSet<String>,
    /// Only show what is from this store; `Some(None)` is for games from no
    /// store, and `None` shows everything.
    pub store: Option<Option<Store>>,
    /// Tags that hide a game, unless they are in `tags`.
    pub hidden: Vec<String>,
    /// Those of them that can't be selected together. Selecting one is enough to
    /// show a game that has several, as it could never be shown otherwise.
    pub hidden_rivals: Vec<Vec<String>>,
    pub text: String,
}

impl Filter {
    /// Leave out games as the user has set it.
    pub fn hide(&mut self, settings: &Global) {
        self.hidden = settings.hidden_tags.clone();
        let groups = tags::groups(settings, self.hidden.clone()).into_iter();
        self.hidden_rivals = groups.filter(|g| g.single).map(|g| g.tags).collect();
    }

    pub fn matches(&self, game: &Overview) -> bool {
        let has = |tags: &[String], tag: &String| tags.iter().any(|t| same_tag(t, tag));
        let wanted = |tag: &String| self.tags.iter().any(|t| same_tag(t, tag));
        let rival_wanted = |tag: &String| {
            let mut rivals = self.hidden_rivals.iter().filter(|r| has(r, tag));
            rivals.any(|rivals| rivals.iter().any(wanted))
        };
        let hidden = |tag: &String| has(&self.hidden, tag) && !wanted(tag) && !rival_wanted(tag);
        game.program == self.programs
            && self.store.is_none_or(|store| store == game.store)
            && self.tags.iter().all(|tag| has(&game.tags, tag))
            && !game.tags.iter().any(hidden)
            && game.name.to_lowercase().contains(&self.text.to_lowercase())
    }
}

/// The stores to choose from, with `None` for games from no store. Empty if
/// all games are from the same one, as there is nothing to choose then.
pub fn stores(games: &[Overview]) -> Vec<Option<Store>> {
    let mut found: Vec<Option<Store>> = Store::ALL.into_iter().map(Some).collect();
    found.push(None);
    found.retain(|store| games.iter().any(|g| g.store == *store));
    if found.len() < 2 {
        found.clear();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::Play;

    fn game(name: &str, tags: &[&str], seconds: u64, last_played: u64) -> Overview {
        Overview {
            id: name.to_lowercase(),
            name: name.into(),
            detail: Err(String::new()),
            cover: None,
            location: None,
            tags: tags.iter().map(|t| t.to_string()).collect(),
            store: None,
            program: name == "Tool",
            steam_app: None,
            play: Play {
                seconds,
                last_played,
                added: 0,
            },
        }
    }

    #[test]
    fn backgrounds_are_read_as_written() {
        use crate::config::Global;
        for background in Background::ALL {
            let text = format!("background = \"{}\"", background.key());
            let global = Global::parse(&text).unwrap();
            assert_eq!(global.background, background);
        }
        for constellation in Constellation::ALL {
            let text = format!("constellation = \"{}\"", constellation.key());
            let global = Global::parse(&text).unwrap();
            assert_eq!(global.constellation, constellation);
        }
        // The pixel style is what you get without choosing anything.
        let global = Global::default();
        assert_eq!(global.background, Background::NightSky);
        assert!(!global.system_font && !global.system_icons);
        assert!(!global.twinkling_stars && !global.basic_hover);
        assert!(!global.hide_scorpion);
        // Except for this: it changes the artwork itself.
        assert!(!global.pixel_covers);
    }

    #[test]
    fn sorting_and_columns_are_read_as_written() {
        use crate::config::Global;
        for sort in Sort::ALL {
            let text = format!("sort = \"{}\"", sort.key());
            assert_eq!(Global::parse(&text).unwrap().sort, sort);
        }
        for column in Column::ALL {
            let text = format!("columns = [\"{}\"]", column.key());
            assert_eq!(Global::parse(&text).unwrap().columns, Some(vec![column]));
        }
    }

    #[test]
    fn sorts_and_filters() {
        let mut games = [
            game("b", &["rpg"], 5, 1),
            game("Tool", &[], 0, 0),
            game("C", &["rpg", "secret"], 9, 0),
            game("A", &[], 0, 0),
        ];
        // The others are from before this was recorded.
        games[2].play.added = 7;
        let names = |games: &[Overview], filter: &Filter| {
            let shown = games.iter().filter(|g| filter.matches(g));
            shown.map(|g| g.name.as_str()).collect::<String>()
        };
        let mut filter = Filter::default();
        for (sort, expected) in Sort::ALL.into_iter().zip(["AbC", "bAC", "CbA", "CAb"]) {
            sort.apply(&mut games);
            assert_eq!(names(&games, &filter), expected);
        }
        Sort::Name.apply(&mut games);
        filter.hidden = vec!["secret".into()];
        assert_eq!(names(&games, &filter), "Ab");
        filter.tags.insert("rpg".into());
        assert_eq!(names(&games, &filter), "b");
        // Asking for the hidden tag shows it.
        filter.hidden = vec!["Secret".into()];
        assert!(!filter.matches(&game("s", &["secret", "rpg"], 0, 0)));
        filter.tags.insert("secret".into());
        assert_eq!(names(&games, &filter), "C");
        let programs = Filter {
            programs: true,
            text: "to".into(),
            ..Default::default()
        };
        assert_eq!(names(&games, &programs), "Tool");
    }

    #[test]
    fn every_hidden_game_can_be_shown() {
        // In Status, only one tag can be selected, so nobody can ask for both.
        let text = "hidden_tags = ['finished', 'Dropped', 'secret']\n\
                    [[tag_categories]]\nname = 'Status'\nsingle = true\n\
                    tags = ['playing', 'finished', 'dropped']\n";
        let mut filter = Filter::default();
        filter.hide(&toml::from_str(text).unwrap());
        let both = game("a", &["dropped", "finished"], 0, 0);
        let mut shown = |tags: &[&str], game: &Overview| {
            filter.tags = tags.iter().map(|t| t.to_string()).collect();
            filter.matches(game)
        };
        assert!(!shown(&[], &both));
        assert!(shown(&["finished"], &both) && shown(&["dropped"], &both));
        // A tag that isn't hidden doesn't ask for hidden games.
        let other = game("b", &["playing", "finished"], 0, 0);
        assert!(!shown(&["playing"], &other) && shown(&["finished"], &other));
        // This one is in no such category.
        let secret = game("c", &["finished", "secret"], 0, 0);
        assert!(!shown(&["finished"], &secret) && !shown(&["secret"], &secret));
        assert!(shown(&["finished", "secret"], &secret));
    }

    #[test]
    fn filters_by_store() {
        let mut games = [
            game("a", &["rpg"], 0, 0),
            game("b", &["rpg"], 0, 0),
            game("c", &[], 0, 0),
        ];
        assert!(stores(&games).is_empty());
        games[0].store = Some(Store::Gog);
        games[1].store = Some(Store::Steam);
        let all = [Some(Store::Steam), Some(Store::Gog), None];
        assert_eq!(stores(&games), all);
        assert_eq!(stores(&games[1..]), [Some(Store::Steam), None]);

        let names = |filter: &Filter| {
            let shown = games.iter().filter(|g| filter.matches(g));
            shown.map(|g| g.name.as_str()).collect::<String>()
        };
        let mut filter = Filter::default();
        assert_eq!(names(&filter), "abc");
        filter.store = Some(None);
        assert_eq!(names(&filter), "c");
        // Has to match both the store and the tags.
        filter.tags.insert("rpg".into());
        assert_eq!(names(&filter), "");
        filter.store = Some(Some(Store::Gog));
        assert_eq!(names(&filter), "a");
    }
}
