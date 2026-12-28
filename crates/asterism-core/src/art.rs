//! Covers and banners: finding, downloading and storing them.
//!
//! Nothing here goes online by itself, only `search`, `download` and what
//! builds on them. Asterism does that, so games need no network access for it.

use crate::config::Game;
use crate::host::{Host, write_private};
use crate::library::slug;
use crate::shortcut;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

const MAX_IMAGE: u64 = 30 * 1024 * 1024;
const STEAM_IMAGES: &str = "https://shared.steamstatic.com/store_item_assets/";
const GRID_API: &str = "https://www.steamgriddb.com/api/v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Upright, 2:3.
    Cover,
    /// Wide, about 3:1.
    Banner,
}

/// An image that can be chosen for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// The game it belongs to, as the site calls it.
    pub title: String,
    pub site: Site,
    /// A smaller version for previews.
    pub preview: String,
    pub url: String,
}

/// Where a picture is from, with the game's ID there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    Steam(u32),
    SteamGridDb(u64),
}

impl Site {
    pub fn name(self) -> &'static str {
        match self {
            Site::Steam(_) => "Steam",
            Site::SteamGridDb(_) => "SteamGridDB",
        }
    }
}

#[derive(Debug, Default)]
pub struct Found {
    pub pictures: Vec<Picture>,
    /// Sites that could not be searched, and why.
    pub problems: Vec<String>,
}

// ---- Files ----

/// The chosen image, or else what Steam has already downloaded.
pub fn find(host: &Host, game: &Game, kind: Kind) -> Option<PathBuf> {
    let own = own_path(host, &game.id, kind);
    if own.is_file() {
        return Some(own);
    }
    steam_cache(host, game.appid?, kind)
}

pub fn is_chosen(host: &Host, id: &str, kind: Kind) -> bool {
    own_path(host, id, kind).is_file()
}

/// Use a copy of an image file.
pub fn use_file(host: &Host, id: &str, kind: Kind, file: &Path) -> Result<()> {
    let size = std::fs::metadata(file)?.len();
    ensure!(size <= MAX_IMAGE, "the image is larger than 30 MB");
    save(host, id, kind, &std::fs::read(file)?)
}

/// Go back to Steam's image, or none.
pub fn reset(host: &Host, id: &str, kind: Kind) -> Result<()> {
    std::fs::remove_file(own_path(host, id, kind)).context("cannot remove the image")?;
    shortcut::refresh(host, id);
    Ok(())
}

fn icon_path(host: &Host, id: &str) -> PathBuf {
    folder(host, id).join("icon.png")
}

/// A square image for shortcuts. Only games from other launchers have one.
pub(crate) fn icon(host: &Host, id: &str) -> Option<PathBuf> {
    Some(icon_path(host, id)).filter(|p| p.is_file())
}

pub(crate) fn use_icon(host: &Host, id: &str, file: &Path) -> Result<()> {
    std::fs::create_dir_all(folder(host, id))?;
    std::fs::copy(file, icon_path(host, id))?;
    Ok(())
}

pub(crate) fn folder(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("art").join(id)
}

/// No file extension: programs recognize images by their first bytes.
fn own_path(host: &Host, id: &str, kind: Kind) -> PathBuf {
    folder(host, id).join(match kind {
        Kind::Cover => "cover",
        Kind::Banner => "banner",
    })
}

fn save(host: &Host, id: &str, kind: Kind, image: &[u8]) -> Result<()> {
    ensure!(is_image(image), "this is not a PNG, JPEG or WebP image");
    let path = own_path(host, id, kind);
    std::fs::create_dir_all(folder(host, id))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, image)?;
    std::fs::rename(&tmp, &path)?;
    shortcut::refresh(host, id);
    Ok(())
}

fn is_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xff\xd8\xff")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()))
}

/// Steam keeps images in `<appid>/`, or one folder deeper for newer games.
fn steam_cache(host: &Host, appid: u32, kind: Kind) -> Option<PathBuf> {
    let names: &[&str] = match kind {
        Kind::Cover => &["library_600x900.jpg", "library_capsule.jpg"],
        Kind::Banner => &["library_hero.jpg"],
    };
    for root in [host.xdg_data.join("Steam"), host.home.join(".steam/root")] {
        let dir = root.join("appcache/librarycache").join(appid.to_string());
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        dirs.insert(0, dir);
        for name in names {
            if let Some(path) = dirs.iter().map(|d| d.join(name)).find(|p| p.is_file()) {
                return Some(path);
            }
        }
    }
    None
}

// ---- SteamGridDB key ----

/// Kept out of config.toml, because people publish their config files.
fn key_path(host: &Host) -> PathBuf {
    host.data_dir.join("steamgriddb-key")
}

pub fn key(host: &Host) -> Option<String> {
    let key = std::fs::read_to_string(key_path(host)).ok()?;
    Some(key.trim().to_string()).filter(|k| !k.is_empty())
}

/// An empty key removes it.
pub fn set_key(host: &Host, key: &str) -> Result<()> {
    let (path, key) = (key_path(host), key.trim());
    ensure!(
        key.chars().all(|c| c.is_ascii_alphanumeric()),
        "this doesn't look like a SteamGridDB key"
    );
    if !key.is_empty() {
        return write_private(&path, key);
    }
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

// ---- Online ----

/// Search every site by name. One failing site does not hide the others.
pub fn search(host: &Host, name: &str, kind: Kind) -> Found {
    let mut found = Found::default();
    let name = name.trim();
    if name.is_empty() {
        return found;
    }
    let mut add = |site: &str, result: Result<Vec<Picture>>| match result {
        Ok(pictures) => found.pictures.extend(pictures),
        Err(e) => found.problems.push(format!("{site}: {e:#}")),
    };
    add("Steam", search_steam(name, kind));
    if let Some(key) = key(host) {
        add("SteamGridDB", search_grid(&key, name, kind));
    }
    found
}

/// Download a picture and use it. A cover brings along the same game's banner
/// if there is none yet, so one click is usually enough.
pub fn choose(host: &Host, game: &Game, kind: Kind, picture: &Picture) -> Result<()> {
    save(host, &game.id, kind, &download(&picture.url)?)?;
    if kind == Kind::Cover && find(host, game, Kind::Banner).is_none() {
        // Only a bonus: the cover the user asked for is already there.
        let banners = match (picture.site, key(host)) {
            (Site::Steam(appid), _) => steam_pictures(&[appid], Kind::Banner),
            (Site::SteamGridDb(id), Some(key)) => {
                grid_pictures(&key, id, &picture.title, Kind::Banner)
            }
            _ => return Ok(()),
        };
        if let Some(banner) = banners.unwrap_or_default().first()
            && let Ok(image) = download(&banner.url)
        {
            save(host, &game.id, Kind::Banner, &image)?;
        }
    }
    Ok(())
}

/// Pick artwork without asking, but only for exactly the same name. False if
/// there was nothing to do or no such game.
pub fn choose_automatically(host: &Host, game: &Game) -> Result<bool> {
    if find(host, game, Kind::Cover).is_some() {
        return Ok(false);
    }
    let found = search(host, &game.name, Kind::Cover);
    match same_name(&found.pictures, &game.name) {
        Some(picture) => choose(host, game, Kind::Cover, picture).map(|()| true),
        None => Ok(false),
    }
}

fn same_name<'a>(pictures: &'a [Picture], name: &str) -> Option<&'a Picture> {
    // Names without any Latin letters or digits would all have the same slug.
    let plain = |s: &str| (s.to_lowercase(), slug(s));
    let (lower, short) = plain(name);
    let latin = name.chars().all(|c| c.is_ascii() || !c.is_alphanumeric());
    pictures.iter().find(|p| {
        let (l, s) = plain(&p.title);
        l == lower || (latin && s == short)
    })
}

pub fn download(url: &str) -> Result<Vec<u8>> {
    fetch(AGENT.get(url))
}

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
});

fn fetch(request: ureq::RequestBuilder<ureq::typestate::WithoutBody>) -> Result<Vec<u8>> {
    let mut response = match request.call() {
        Err(ureq::Error::StatusCode(401 | 403)) => bail!("access denied; is the key correct?"),
        Err(ureq::Error::StatusCode(429)) => bail!("too many requests, try again later"),
        other => other?,
    };
    Ok(response
        .body_mut()
        .with_config()
        .limit(MAX_IMAGE)
        .read_to_vec()?)
}

fn fetch_json<T: DeserializeOwned>(
    request: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
) -> Result<T> {
    serde_json::from_slice(&fetch(request)?).context("unexpected answer")
}

#[derive(Deserialize)]
struct StoreSearch {
    items: Vec<StoreApp>,
}

#[derive(Deserialize)]
struct StoreApp {
    id: u32,
}

#[derive(Deserialize)]
struct StoreItems {
    response: StoreResponse,
}

#[derive(Deserialize)]
struct StoreResponse {
    #[serde(default)]
    store_items: Vec<StoreItem>,
}

#[derive(Deserialize)]
struct StoreItem {
    #[serde(default)]
    appid: u32,
    #[serde(default)]
    name: String,
    assets: Option<StoreAssets>,
}

/// File names; newer games have a different folder for each image.
#[derive(Deserialize)]
struct StoreAssets {
    asset_url_format: String,
    library_capsule: Option<String>,
    library_capsule_2x: Option<String>,
    library_hero: Option<String>,
}

fn search_steam(name: &str, kind: Kind) -> Result<Vec<Picture>> {
    let request = AGENT
        .get("https://store.steampowered.com/api/storesearch/")
        .query("term", name)
        .query("l", "english")
        .query("cc", "US");
    let found: StoreSearch = fetch_json(request)?;
    let ids: Vec<u32> = found.items.iter().map(|app| app.id).collect();
    steam_pictures(&ids, kind)
}

fn steam_pictures(appids: &[u32], kind: Kind) -> Result<Vec<Picture>> {
    if appids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = appids
        .iter()
        .map(|id| serde_json::json!({ "appid": id }))
        .collect();
    let query = serde_json::json!({
        "ids": ids,
        "context": { "language": "english", "country_code": "US" },
        "data_request": { "include_assets": true },
    });
    let request = AGENT
        .get("https://api.steampowered.com/IStoreBrowseService/GetItems/v1")
        .query("input_json", query.to_string());
    let items: StoreItems = fetch_json(request)?;
    Ok(read_store_items(items, kind))
}

fn read_store_items(items: StoreItems, kind: Kind) -> Vec<Picture> {
    let mut pictures = Vec::new();
    for item in items.response.store_items {
        let Some(assets) = item.assets else { continue };
        let url = |file: &String| {
            let path = assets.asset_url_format.replace("${FILENAME}", file);
            format!("{STEAM_IMAGES}{path}")
        };
        let (small, large) = match kind {
            Kind::Cover => (&assets.library_capsule, &assets.library_capsule_2x),
            Kind::Banner => (&assets.library_hero, &None),
        };
        if let Some(small) = small {
            pictures.push(Picture {
                title: item.name,
                site: Site::Steam(item.appid),
                preview: url(small),
                url: url(large.as_ref().unwrap_or(small)),
            });
        }
    }
    pictures
}

/// Every SteamGridDB answer has this form.
#[derive(Deserialize)]
struct Grid<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct GridGame {
    id: u64,
    name: String,
}

#[derive(Deserialize)]
struct GridImage {
    url: String,
    thumb: String,
}

fn search_grid(key: &str, name: &str, kind: Kind) -> Result<Vec<Picture>> {
    let url = format!("{GRID_API}/search/autocomplete/{}", encode(name));
    let games: Grid<GridGame> = fetch_json(grid_request(key, &url))?;
    let mut pictures = Vec::new();
    for game in games.data.iter().take(3) {
        pictures.extend(grid_pictures(key, game.id, &game.name, kind)?);
    }
    Ok(pictures)
}

fn grid_pictures(key: &str, id: u64, title: &str, kind: Kind) -> Result<Vec<Picture>> {
    let (what, sizes) = match kind {
        Kind::Cover => ("grids", "600x900"),
        Kind::Banner => ("heroes", "1920x620,3840x1240"),
    };
    let request = grid_request(key, &format!("{GRID_API}/{what}/game/{id}"))
        .query("dimensions", sizes)
        .query("types", "static")
        .query("mimes", "image/png,image/jpeg")
        .query("nsfw", "false");
    let images: Grid<GridImage> = fetch_json(request)?;
    Ok(read_grid(images, id, title))
}

fn read_grid(images: Grid<GridImage>, id: u64, title: &str) -> Vec<Picture> {
    let images = images.data.into_iter().take(12);
    images
        .map(|image| Picture {
            title: title.to_string(),
            site: Site::SteamGridDb(id),
            preview: image.thumb,
            url: image.url,
        })
        .collect()
}

fn grid_request(key: &str, url: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    AGENT
        .get(url)
        .header("Authorization", format!("Bearer {key}"))
}

/// Percent-encode text for use as one part of a URL's path.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    const JPEG: &[u8] = b"\xff\xd8\xff\xe0 picture";

    fn host(tmp: &tempfile::TempDir) -> Host {
        let dir = tmp.path().to_str().unwrap().to_string();
        let vars = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.to_string(), dir.clone()));
        Host::from_env(BTreeMap::from(vars)).unwrap()
    }

    fn game(appid: Option<u32>) -> Game {
        Game {
            id: "g".into(),
            name: "G".into(),
            runner: crate::config::Runner::Native,
            exe: None,
            args: vec![],
            dir: None,
            prefix: None,
            folder: None,
            appid,
            umu_id: None,
            source: None,
            installed: Default::default(),
            tags: vec![],
            program: false,
            settings: Default::default(),
        }
    }

    #[test]
    fn a_chosen_image_wins_over_steams() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, game) = (host(&tmp), game(Some(7)));
        assert_eq!(find(&host, &game, Kind::Cover), None);

        let steam = host.xdg_data.join("Steam/appcache/librarycache/7/abc");
        fs::create_dir_all(&steam).unwrap();
        fs::write(steam.join("library_600x900.jpg"), JPEG).unwrap();
        let theirs = Some(steam.join("library_600x900.jpg"));
        assert_eq!(find(&host, &game, Kind::Cover), theirs);

        let file = tmp.path().join("mine.jpg");
        fs::write(&file, JPEG).unwrap();
        use_file(&host, "g", Kind::Cover, &file).unwrap();
        assert!(is_chosen(&host, "g", Kind::Cover));
        assert_ne!(find(&host, &game, Kind::Cover), theirs);
        assert_eq!(find(&host, &game, Kind::Banner), None);
        reset(&host, "g", Kind::Cover).unwrap();
        assert_eq!(find(&host, &game, Kind::Cover), theirs);

        fs::write(&file, "<html>").unwrap();
        assert!(use_file(&host, "g", Kind::Cover, &file).is_err());
    }

    #[test]
    fn the_key_is_private_and_removable() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(&tmp);
        set_key(&host, " abc123\n").unwrap();
        assert_eq!(key(&host).as_deref(), Some("abc123"));
        let mode = fs::metadata(key_path(&host)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(set_key(&host, "a\r\nHost: b").is_err());
        set_key(&host, "").unwrap();
        assert_eq!(key(&host), None);
    }

    #[test]
    fn reads_answers_of_both_sites() {
        let steam = r#"{"response":{"store_items":[
            {"appid":4,"name":"New","assets":{"asset_url_format":"steam/apps/4/${FILENAME}?t=1",
             "library_capsule":"ab/c.jpg","library_capsule_2x":"cd/c2.jpg"}},
            {"id":5,"success":2}]}}"#;
        let read = |kind| read_store_items(serde_json::from_str(steam).unwrap(), kind);
        let covers = read(Kind::Cover);
        assert_eq!(covers.len(), 1);
        assert_eq!(covers[0].site, Site::Steam(4));
        let expected = format!("{STEAM_IMAGES}steam/apps/4/cd/c2.jpg?t=1");
        assert_eq!(covers[0].url, expected);
        assert!(read(Kind::Banner).is_empty());

        let grid = r#"{"success":true,"data":[{"id":1,"score":0,"url":"https://a/b.png",
            "thumb":"https://a/t.jpg","author":{"name":"x"}}]}"#;
        let pictures = read_grid(serde_json::from_str(grid).unwrap(), 9, "G");
        assert_eq!(pictures[0].preview, "https://a/t.jpg");
    }

    /// Needs internet: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn steam_answers() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(&tmp);
        for kind in [Kind::Cover, Kind::Banner] {
            let found = search(&host, "Portal", kind);
            assert_eq!(found.problems, [""; 0]);
            assert!(same_name(&found.pictures, "Portal").is_some());
        }
        let mut game = game(None);
        game.name = "Portal".into();
        assert!(choose_automatically(&host, &game).unwrap());
        assert!(is_chosen(&host, "g", Kind::Cover) && is_chosen(&host, "g", Kind::Banner));

        set_key(&host, "wrong").unwrap();
        let found = search(&host, "Portal", Kind::Cover);
        assert_eq!(found.problems.len(), 1, "{:?}", found.problems);
        assert!(!found.pictures.is_empty());
        println!("{:?}", found.problems);
    }

    #[test]
    fn automatic_choice_needs_the_same_name() {
        let picture = |title: &str| Picture {
            title: title.into(),
            site: Site::Steam(1),
            preview: String::new(),
            url: String::new(),
        };
        let all = ["Portal 2", "Portal™", "ドラゴン"].map(picture);
        let pick = |name| same_name(&all, name).map(|p| p.title.as_str());
        assert_eq!(pick("portal"), Some("Portal™"));
        assert_eq!(pick("Portal Knights"), None);
        assert_eq!(pick("ドラゴン"), Some("ドラゴン"));
        assert_eq!(pick("イース"), None);
        assert_eq!(encode("a b/é?"), "a%20b%2F%C3%A9%3F");
    }
}
