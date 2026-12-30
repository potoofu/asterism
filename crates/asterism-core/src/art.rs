//! Covers, banners and icons: finding, downloading and storing them.
//!
//! Nothing here goes online by itself, only `search`, `download` and what
//! builds on them. Asterism does that, so games need no network access for it.

use crate::config::Game;
use crate::host::{Host, write_private};
use crate::library::slug;
use crate::source::Store;
use crate::{exe_icon, shortcut};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

const MAX_IMAGE: u64 = 30 * 1024 * 1024;
const STEAM_IMAGES: &str = "https://shared.steamstatic.com/store_item_assets/";
const STEAM_ICONS: &str = "https://shared.steamstatic.com/community_assets/images/apps/";
const GRID_API: &str = "https://www.steamgriddb.com/api/v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Upright, 2:3.
    Cover,
    /// Wide, about 3:1.
    Banner,
    /// Square, for shortcuts.
    Icon,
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
    /// Those for it minus those against it, if people can vote on the site.
    pub votes: Option<i64>,
}

/// Where a picture is from, with the game's ID there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    Steam(u32),
    SteamGridDb(u64),
    Gog(u64),
}

impl Site {
    pub fn name(self) -> &'static str {
        match self {
            Site::Steam(_) => "Steam",
            Site::SteamGridDb(_) => "SteamGridDB",
            Site::Gog(_) => "GOG",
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

/// The chosen image, or else what Steam has already downloaded. For icons,
/// the one inside of the game's program.
pub fn find(host: &Host, game: &Game, kind: Kind) -> Option<PathBuf> {
    let own = own_path(host, &game.id, kind);
    if own.is_file() {
        return Some(own);
    }
    if kind == Kind::Icon {
        return program_icon(host, game);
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

/// Read again each time, because an update of the game may change it.
fn program_icon(host: &Host, game: &Game) -> Option<PathBuf> {
    let image = exe_icon::read(&host.expand(game.exe.as_ref()?))?;
    let path = folder(host, &game.id).join("program-icon.png");
    if std::fs::read(&path).is_ok_and(|old| old == image) {
        return Some(path);
    }
    std::fs::create_dir_all(path.parent()?).ok()?;
    std::fs::write(&path, image).ok()?;
    Some(path)
}

pub(crate) fn folder(host: &Host, id: &str) -> PathBuf {
    host.data_dir.join("art").join(id)
}

/// No file extension: programs recognize images by their first bytes. Icons
/// are for the desktop, though, and some menus only look at the name.
fn own_path(host: &Host, id: &str, kind: Kind) -> PathBuf {
    let folder = folder(host, id);
    match kind {
        Kind::Cover => folder.join("cover"),
        Kind::Banner => folder.join("banner"),
        Kind::Icon => {
            let mut files = ICONS.iter().map(|name| folder.join(name));
            let there = files.find(|f| f.is_file());
            there.unwrap_or_else(|| folder.join(ICONS[0]))
        }
    }
}

const ICONS: [&str; 3] = ["icon.png", "icon.jpg", "icon.webp"];

fn icon_name(image: &[u8]) -> &'static str {
    match image.first() {
        Some(0xff) => ICONS[1],
        Some(b'R') => ICONS[2],
        _ => ICONS[0],
    }
}

fn save(host: &Host, id: &str, kind: Kind, image: &[u8]) -> Result<()> {
    ensure!(is_image(image), "this is not a PNG, JPEG or WebP image");
    let old = own_path(host, id, kind);
    let path = match kind {
        Kind::Icon => old.with_file_name(icon_name(image)),
        _ => old.clone(),
    };
    std::fs::create_dir_all(folder(host, id))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, image)?;
    std::fs::rename(&tmp, &path)?;
    if old != path {
        let _ = std::fs::remove_file(old);
    }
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
        Kind::Icon => &[],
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
    // People made and rated these, so they are usually the best.
    if let Some(key) = key(host) {
        add("SteamGridDB", search_grid(&key, name, kind));
    }
    // Steam's icons are tiny.
    if kind == Kind::Icon {
        add("GOG", search_gog(name));
    }
    add("Steam", search_steam(name, kind));
    found
}

/// Download a picture and use it. A cover brings along the same game's banner
/// if there is none yet, so one click is usually enough.
pub fn choose(host: &Host, game: &Game, kind: Kind, picture: &Picture) -> Result<()> {
    save(host, &game.id, kind, &download(&picture.url)?)?;
    if kind == Kind::Cover && find(host, game, Kind::Banner).is_none() {
        add_banner(host, game, picture);
    }
    Ok(())
}

/// Use the first banner of the game that this cover is for. Only a bonus, so
/// it doesn't matter if there is none.
fn add_banner(host: &Host, game: &Game, cover: &Picture) {
    let banners = match (cover.site, key(host)) {
        (Site::Steam(appid), _) => steam_pictures(&[appid], Kind::Banner),
        (Site::SteamGridDb(id), Some(key)) => grid_pictures(&key, id, &cover.title, Kind::Banner),
        _ => return,
    };
    if let Some(banner) = banners.unwrap_or_default().first()
        && let Ok(image) = download(&banner.url)
    {
        let _ = save(host, &game.id, Kind::Banner, &image);
    }
}

/// Pick artwork without asking, but only for exactly the same name. False if
/// there was nothing to do or no such game.
pub fn choose_automatically(host: &Host, game: &Game) -> Result<bool> {
    // One without the other is fine, too.
    let cover = choose_cover(host, game);
    let icon = choose_icon(host, game);
    Ok(cover? | icon?)
}

fn choose_icon(host: &Host, game: &Game) -> Result<bool> {
    if is_chosen(host, &game.id, Kind::Icon) {
        return Ok(false);
    }
    let mut picture = best_of_grid(host, game, Kind::Icon);
    let origin = game.origin().filter(|o| o.store == Store::Gog);
    if let (None, Some(origin)) = (&picture, origin) {
        // Not worth giving up for: there are more places to look.
        picture = gog_icons(&[origin.id]).unwrap_or_default().pop();
    }
    // Steam's icons are tiny, and the program's own one is usually larger.
    if picture.is_none() && program_icon(host, game).is_none() {
        let found = match game.appid {
            Some(appid) => steam_pictures(&[appid], Kind::Icon)?,
            None => search_steam(&game.name, Kind::Icon)?,
        };
        picture = match game.appid {
            Some(_) => found.first().cloned(),
            None => same_name(&found, &game.name).cloned(),
        };
    }
    match picture {
        Some(picture) => choose(host, game, Kind::Icon, &picture).map(|()| true),
        None => Ok(false),
    }
}

fn choose_cover(host: &Host, game: &Game) -> Result<bool> {
    if is_chosen(host, &game.id, Kind::Cover) {
        return Ok(false);
    }
    // Rather than what Steam has already downloaded. If it fails, that is
    // still there.
    if let Some(picture) = best_of_grid(host, game, Kind::Cover)
        && let Ok(image) = download(&picture.url)
        && save(host, &game.id, Kind::Cover, &image).is_ok()
    {
        if !is_chosen(host, &game.id, Kind::Banner) {
            add_banner(host, game, &picture);
        }
        return Ok(true);
    }
    if find(host, game, Kind::Cover).is_some() {
        return Ok(false);
    }
    let found = search(host, &game.name, Kind::Cover);
    match same_name(&found.pictures, &game.name) {
        Some(picture) => choose(host, game, Kind::Cover, picture).map(|()| true),
        None => Ok(false),
    }
}

/// What SteamGridDB's users like best for this game, if there is a key.
fn best_of_grid(host: &Host, game: &Game, kind: Kind) -> Option<Picture> {
    let key = key(host)?;
    // By its number, there is no doubt which game it is.
    let by_number = |appid| {
        let url = format!("{GRID_API}/games/steam/{appid}");
        let found: GridAnswer<GridGame> = fetch_json(grid_request(&key, &url)).ok()?;
        let pictures = grid_pictures(&key, found.data.id, &found.data.name, kind);
        pictures.ok()?.into_iter().next()
    };
    game.appid.and_then(by_number).or_else(|| {
        let found = search_grid(&key, &game.name, kind).ok()?;
        same_name(&found, &game.name).cloned()
    })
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
    community_icon: Option<String>,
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
        if kind == Kind::Icon {
            pictures.extend(assets.community_icon.map(|name| {
                let url = format!("{STEAM_ICONS}{}/{name}.jpg", item.appid);
                Picture {
                    title: item.name,
                    site: Site::Steam(item.appid),
                    preview: url.clone(),
                    url,
                    votes: None,
                }
            }));
            continue;
        }
        let (small, large) = match kind {
            Kind::Cover => (&assets.library_capsule, &assets.library_capsule_2x),
            Kind::Banner | Kind::Icon => (&assets.library_hero, &None),
        };
        if let Some(small) = small {
            pictures.push(Picture {
                title: item.name,
                site: Site::Steam(item.appid),
                preview: url(small),
                url: url(large.as_ref().unwrap_or(small)),
                votes: None,
            });
        }
    }
    pictures
}

#[derive(Deserialize)]
struct GogSearch {
    products: Vec<GogFound>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GogFound {
    id: String,
    product_type: String,
}

#[derive(Deserialize)]
struct GogProduct {
    id: u64,
    title: String,
    images: GogImages,
}

#[derive(Deserialize)]
struct GogImages {
    icon: Option<String>,
}

fn search_gog(name: &str) -> Result<Vec<Picture>> {
    let request = AGENT
        .get("https://catalog.gog.com/v1/catalog")
        .query("limit", "20")
        .query("query", format!("like:{name}"));
    let found: GogSearch = fetch_json(request)?;
    // The others are DLC and soundtracks.
    let games = found.products.into_iter();
    let games = games.filter(|p| p.product_type == "game").map(|p| p.id);
    gog_icons(&games.collect::<Vec<_>>())
}

fn gog_icons(ids: &[String]) -> Result<Vec<Picture>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let request = AGENT
        .get("https://api.gog.com/products")
        .query("ids", ids.join(","));
    Ok(read_gog(fetch_json(request)?))
}

fn read_gog(products: Vec<GogProduct>) -> Vec<Picture> {
    let pictures = products.into_iter().filter_map(|product| {
        // They come without "https:".
        let icon = product.images.icon?;
        let url = format!("https:{}", icon.strip_prefix("https:").unwrap_or(&icon));
        Some(Picture {
            title: product.title,
            site: Site::Gog(product.id),
            preview: url.clone(),
            url,
            votes: None,
        })
    });
    pictures.collect()
}

/// Every SteamGridDB answer has this form.
#[derive(Deserialize)]
struct GridAnswer<T> {
    data: T,
}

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
    /// From people's votes.
    #[serde(default)]
    score: i64,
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
    let what = match kind {
        Kind::Cover => "grids",
        Kind::Banner => "heroes",
        Kind::Icon => "icons",
    };
    let mut request = grid_request(key, &format!("{GRID_API}/{what}/game/{id}"))
        .query("types", "static")
        .query("nsfw", "false")
        .query("humor", "false");
    let sizes = match kind {
        Kind::Cover => Some("600x900"),
        Kind::Banner => Some("1920x620,3840x1240"),
        Kind::Icon => None,
    };
    if let Some(sizes) = sizes {
        request = request
            .query("dimensions", sizes)
            .query("mimes", "image/png,image/jpeg");
    }
    let mut images: Grid<GridImage> = fetch_json(request)?;
    if kind == Kind::Icon {
        // Many are in Windows' own format, which menus can't show.
        images.data.retain(|image| image.url.ends_with(".png"));
    }
    Ok(read_grid(images, id, title))
}

fn read_grid(mut images: Grid<GridImage>, id: u64, title: &str) -> Vec<Picture> {
    images.data.sort_by_key(|image| Reverse(image.score));
    let images = images.data.into_iter().take(12);
    images
        .map(|image| Picture {
            title: title.to_string(),
            site: Site::SteamGridDb(id),
            preview: image.thumb,
            url: image.url,
            votes: Some(image.score),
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
            save_folders: Vec::new(),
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
    fn a_chosen_icon_wins_over_the_programs() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, mut game) = (host(&tmp), game(None));
        assert_eq!(find(&host, &game, Kind::Icon), None);
        let exe = tmp.path().join("g.exe");
        fs::write(&exe, exe_icon::sample(&exe_icon::sample_image())).unwrap();
        game.exe = Some(exe);
        let programs = find(&host, &game, Kind::Icon).unwrap();
        assert!(programs.ends_with("program-icon.png"));
        assert!(!is_chosen(&host, "g", Kind::Icon));

        let file = tmp.path().join("mine");
        for (image, name) in [(JPEG, "icon.jpg"), (b"\x89PNG\r\n\x1a\n", "icon.png")] {
            fs::write(&file, image).unwrap();
            use_file(&host, "g", Kind::Icon, &file).unwrap();
            assert!(find(&host, &game, Kind::Icon).unwrap().ends_with(name));
        }
        assert!(!folder(&host, "g").join("icon.jpg").exists());
        reset(&host, "g", Kind::Icon).unwrap();
        assert_eq!(find(&host, &game, Kind::Icon), Some(programs));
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
             "library_capsule":"ab/c.jpg","library_capsule_2x":"cd/c2.jpg",
             "community_icon":"ef"}},
            {"id":5,"success":2}]}}"#;
        let read = |kind| read_store_items(serde_json::from_str(steam).unwrap(), kind);
        let covers = read(Kind::Cover);
        assert_eq!(covers.len(), 1);
        assert_eq!(covers[0].site, Site::Steam(4));
        let expected = format!("{STEAM_IMAGES}steam/apps/4/cd/c2.jpg?t=1");
        assert_eq!(covers[0].url, expected);
        assert!(read(Kind::Banner).is_empty());
        assert_eq!(read(Kind::Icon)[0].url, format!("{STEAM_ICONS}4/ef.jpg"));

        let gog = r#"[{"id":5,"title":"G","images":{"icon":"//images-1.gog-statics.com/a.png"}},
            {"id":6,"title":"H","images":{}}]"#;
        let icons = read_gog(serde_json::from_str(gog).unwrap());
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0].url, "https://images-1.gog-statics.com/a.png");

        let grid = r#"{"success":true,"data":[{"id":1,"score":0,"url":"https://a/b.png",
            "thumb":"https://a/t.jpg","author":{"name":"x"}},
            {"url":"2","thumb":"2"},{"score":7,"url":"3","thumb":"3"}]}"#;
        let pictures = read_grid(serde_json::from_str(grid).unwrap(), 9, "G");
        // The best-rated first, and otherwise in the site's order.
        let previews: Vec<&str> = pictures.iter().map(|p| p.preview.as_str()).collect();
        assert_eq!(previews, ["3", "https://a/t.jpg", "2"]);
        assert_eq!(pictures[0].votes, Some(7));
    }

    /// Needs internet: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn steam_answers() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(&tmp);
        for kind in [Kind::Cover, Kind::Banner, Kind::Icon] {
            let found = search(&host, "Portal", kind);
            assert_eq!(found.problems, [""; 0]);
            assert!(same_name(&found.pictures, "Portal").is_some());
        }
        let mut game = game(None);
        game.name = "Portal".into();
        assert!(choose_automatically(&host, &game).unwrap());
        assert!(is_chosen(&host, "g", Kind::Cover) && is_chosen(&host, "g", Kind::Banner));
        assert!(own_path(&host, "g", Kind::Icon).ends_with("icon.jpg"));

        // Known by its number, so the name doesn't matter.
        game.id = "h".into();
        game.source = Some(crate::source::Origin {
            store: Store::Gog,
            id: "1453375253".into(),
        });
        assert!(choose_icon(&host, &game).unwrap());
        assert!(own_path(&host, "h", Kind::Icon).ends_with("icon.png"));
        let found = search(&host, "Stardew Valley", Kind::Icon);
        assert_eq!(found.pictures[0].site, Site::Gog(1453375253));
        let steam = |p: &Picture| matches!(p.site, Site::Steam(_));
        assert!(found.pictures.iter().any(steam));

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
            votes: None,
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
