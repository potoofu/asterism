//! The user's games on GOG: logging in, listing and downloading them.
//!
//! GOG has no official interface for this. Like other open source launchers,
//! this uses the one of GOG's own client, and the ID that belongs to it.

use crate::gather::disk_usage;
use crate::host::{Host, write_private};
use crate::source::{
    Account, Details, Extra, Found, Installer, Origin, Product, Source, Store, Transfer,
};
use anyhow::{Context, Result, bail, ensure};
use md5::{Digest, Md5};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Not a secret: it is the same in every copy of GOG's client, and only says
// which program is asking.
const CLIENT_ID: &str = "46899977096215655";
const CLIENT_SECRET: &str = "9d85c43b1482497dbbce61f6e4aa173a433796eeae2ca8c5f6129f2dc4de46d9";
/// Where GOG goes after logging in, with a code added to the address.
const DONE_PAGE: &str = "https://embed.gog.com/on_login_success?origin=client";
const LOGIN_PAGE: &str = "https://auth.gog.com/auth?client_id=46899977096215655&redirect_uri=https%3A%2F%2Fembed.gog.com%2Fon_login_success%3Forigin%3Dclient&response_type=code&layout=client2";
const TOKEN: &str = "https://auth.gog.com/token";

pub struct Gog;

impl Source for Gog {
    fn name(&self) -> &'static str {
        "GOG"
    }

    fn about(&self) -> &'static str {
        "Download and install the games you own"
    }

    fn problem(&self, host: &Host) -> Option<String> {
        (!self.is_logged_in(host)).then(|| "Log in to install the games you own".into())
    }

    fn games(&self, host: &Host) -> Result<Vec<Found>> {
        let token = token(host)?;
        let mut games = Vec::new();
        let mut page = 1;
        loop {
            let request = AGENT
                .get("https://embed.gog.com/account/getFilteredProducts")
                .query("mediaType", "1")
                .query("page", page.to_string());
            let answer: Page = fetch(request, Some(&token))?;
            let last = answer.total_pages;
            games.extend(read_page(answer));
            if page >= last {
                break;
            }
            page += 1;
        }
        games.sort_by_key(|game| game.name.to_lowercase());
        Ok(games)
    }

    fn account(&self) -> Option<&'static dyn Account> {
        Some(&Gog)
    }
}

impl Account for Gog {
    fn login_page(&self) -> &'static str {
        LOGIN_PAGE
    }

    fn last_page(&self) -> &'static str {
        DONE_PAGE
    }

    fn is_logged_in(&self, host: &Host) -> bool {
        session_path(host).is_file()
    }

    fn log_in(&self, host: &Host, address: &str) -> Result<()> {
        let code = find_code(address).context(
            "there is no login code in this address. Copy it after logging in, from the empty \
             page that GOG shows then",
        )?;
        let request = AGENT
            .get(TOKEN)
            .query("client_id", CLIENT_ID)
            .query("client_secret", CLIENT_SECRET)
            .query("grant_type", "authorization_code")
            .query("code", code)
            .query("redirect_uri", DONE_PAGE);
        let answer = fetch(request, None)
            .context("GOG didn't accept the login. A code only works once, and not for long")?;
        save(host, answer)?;
        Ok(())
    }

    fn log_out(&self, host: &Host) -> Result<()> {
        std::fs::remove_file(session_path(host)).context("cannot remove the login")
    }

    fn find(&self, id: &str) -> Result<Found> {
        read_game(product(id)?)
    }

    fn installers(&self, host: &Host, game: &Found) -> Result<Vec<Installer>> {
        let language = host.env.get("LANG").map(String::as_str);
        let offers = product(&game.origin.id)?.downloads.installers;
        let installers = read_offers(offers, language.unwrap_or_default());
        ensure!(
            !installers.is_empty(),
            "GOG has no installer for Linux or Windows for this game"
        );
        Ok(installers)
    }

    fn details(&self, host: &Host, id: &str, language: Option<&str>) -> Result<Details> {
        let request = AGENT.get("https://embed.gog.com/user/data/games");
        let owned: AllOwned = fetch(request, Some(&token(host)?))?;
        let locale = host.env.get("LANG").map(String::as_str);
        let mut details = read_details(product(id)?, &owned.owned, locale.unwrap_or_default());
        // Don't change the language of an installed game by updating it.
        let products = details.addons.iter_mut().chain([&mut details.game]);
        for product in products {
            let other = |i: &Installer| language.is_some_and(|l| l != i.language);
            product.installers.sort_by_key(|i| (i.windows, other(i)));
            product.patches.sort_by_key(|(_, i)| (i.windows, other(i)));
        }
        Ok(details)
    }

    fn version_of_build(&self, id: &str, build: &str) -> Result<Option<String>> {
        ensure!(id.chars().all(|c| c.is_ascii_digit()), "not a GOG ID");
        let url = format!("https://content-system.gog.com/products/{id}/os/windows/builds");
        let builds: Builds = fetch(AGENT.get(url).query("generation", "2"), None)?;
        Ok(find_version(builds, build))
    }

    fn download(
        &self,
        host: &Host,
        files: &[String],
        size: u64,
        folder: &Path,
        transfer: &Transfer,
    ) -> Result<PathBuf> {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;
        check_space(folder, size)?;
        let mut done = Vec::new();
        for link in files {
            // The real address is only valid for a while, so ask for each one
            // when it is its turn, and again after a pause. The token can also
            // run out in between.
            done.push(with_pauses(transfer, || {
                let real: Link = fetch(AGENT.get(link), Some(&token(host)?))?;
                let file = folder.join(file_name(&real.downlink)?);
                let is_new = !file.exists();
                let md5 = real.checksum.filter(|_| is_new);
                let md5 = md5.and_then(|url| checksum(&url));
                if is_new && md5.is_none() {
                    eprintln!("no checksum from GOG, so {} isn't checked", file.display());
                }
                download_file(&DOWNLOADS, &real.downlink, &file, md5.as_deref(), transfer)?;
                Ok(file)
            })?);
        }
        // The others only hold data for that one.
        let is_program = |f: &&PathBuf| f.extension().is_some_and(|e| e == "exe" || e == "sh");
        let program = done.iter().find(is_program).or(done.first());
        program.cloned().context("nothing to download")
    }
}

// ---- Login ----

/// What is stored while logged in.
#[derive(Serialize, Deserialize)]
struct Session {
    access_token: String,
    refresh_token: String,
    /// In seconds since 1970.
    expires: u64,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    refresh_token: String,
    /// In seconds from now.
    expires_in: u64,
}

/// Not in the folder with the settings, because people publish those.
fn session_path(host: &Host) -> PathBuf {
    host.data_dir.join("gog-login.json")
}

fn save(host: &Host, answer: TokenAnswer) -> Result<String> {
    let session = Session {
        access_token: answer.access_token,
        refresh_token: answer.refresh_token,
        expires: now() + answer.expires_in,
    };
    write_private(&session_path(host), &serde_json::to_string(&session)?)?;
    Ok(session.access_token)
}

/// A token that is still valid, renewed if necessary.
fn token(host: &Host) -> Result<String> {
    // Renewing replaces both tokens, so only one thread may do that.
    static RENEWING: Mutex<()> = Mutex::new(());
    let _lock = RENEWING.lock().unwrap_or_else(|e| e.into_inner());
    let text = std::fs::read_to_string(session_path(host)).context("you aren't logged in")?;
    let session: Session = serde_json::from_str(&text).context("log out and in again")?;
    if session.expires > now() + 120 {
        return Ok(session.access_token);
    }
    let request = AGENT
        .get(TOKEN)
        .query("client_id", CLIENT_ID)
        .query("client_secret", CLIENT_SECRET)
        .query("grant_type", "refresh_token")
        .query("refresh_token", &session.refresh_token);
    let answer = fetch(request, None).context("can't renew the login; try to log out and in")?;
    save(host, answer)
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

/// The code from the address of the page after logging in, or just the code.
fn find_code(address: &str) -> Option<&str> {
    let address = address.trim();
    let code = match address.split_once('?') {
        Some((_, query)) => query
            .split(['&', '#'])
            .find_map(|part| part.strip_prefix("code="))?,
        None => address,
    };
    let valid = |c: char| c.is_ascii_alphanumeric() || "-_.~".contains(c);
    (code.len() >= 20 && code.chars().all(valid)).then_some(code)
}

// ---- Answers ----

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
});

type Request = ureq::RequestBuilder<ureq::typestate::WithoutBody>;

fn fetch<T: DeserializeOwned>(mut request: Request, token: Option<&str>) -> Result<T> {
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = match request.call() {
        // The address itself can hold tokens, so it is not part of any error.
        Err(ureq::Error::StatusCode(code)) => bail!("GOG answered with error {code}"),
        other => other?,
    };
    let text = response.body_mut().read_to_string()?;
    serde_json::from_str(&text).context("GOG sent an unexpected answer")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    total_pages: u32,
    products: Vec<Owned>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owned {
    id: u64,
    title: String,
    works_on: Option<Systems>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Systems {
    windows: bool,
    linux: bool,
}

fn read_page(page: Page) -> impl Iterator<Item = Found> {
    let products = page.products.into_iter();
    products
        .filter(|game| game.works_on.as_ref().is_none_or(|s| s.windows || s.linux))
        .map(|game| Found {
            name: game.title,
            origin: Origin {
                store: Store::Gog,
                id: game.id.to_string(),
            },
        })
}

#[derive(Deserialize)]
struct ProductAnswer {
    id: u64,
    title: String,
    /// "game", "pack" or "dlc"
    game_type: Option<String>,
    release_date: Option<String>,
    #[serde(default)]
    links: Links,
    #[serde(default)]
    downloads: Downloads,
    #[serde(default)]
    expanded_dlcs: Vec<ProductAnswer>,
}

#[derive(Default, Deserialize)]
struct Links {
    product_card: Option<String>,
}

/// Unlike the list of games, this has the add-ons, too.
#[derive(Deserialize)]
struct AllOwned {
    owned: Vec<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Downloads {
    installers: Vec<Offer>,
    patches: Vec<Offer>,
    bonus_content: Vec<Bonus>,
}

#[derive(Deserialize)]
struct Bonus {
    id: u64,
    name: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    total_size: u64,
    files: Vec<Part>,
}

#[derive(Deserialize)]
struct Offer {
    #[serde(default)]
    name: String,
    os: String,
    language: String,
    language_full: String,
    version: Option<String>,
    #[serde(default)]
    total_size: u64,
    files: Vec<Part>,
}

#[derive(Deserialize)]
struct Part {
    downlink: String,
}

#[derive(Deserialize)]
struct Link {
    downlink: String,
    /// The address of a file with the checksum. Not every download has one.
    checksum: Option<String>,
}

/// Only has the last few builds.
#[derive(Deserialize)]
struct Builds {
    items: Vec<Build>,
}

#[derive(Deserialize)]
struct Build {
    build_id: String,
    version_name: Option<String>,
}

fn find_version(builds: Builds, id: &str) -> Option<String> {
    let build = builds.items.into_iter().find(|b| b.build_id == id)?;
    build.version_name.filter(|v| !v.is_empty())
}

fn product(id: &str) -> Result<ProductAnswer> {
    ensure!(id.chars().all(|c| c.is_ascii_digit()), "not a GOG ID");
    let url = format!("https://api.gog.com/products/{id}");
    fetch(
        AGENT.get(url).query("expand", "downloads,expanded_dlcs"),
        None,
    )
}

fn read_game(answer: ProductAnswer) -> Result<Found> {
    ensure!(
        answer.game_type.as_deref() != Some("dlc"),
        "{} is an add-on. Install it from the page of its game",
        answer.title
    );
    Ok(Found {
        name: answer.title,
        origin: Origin {
            store: Store::Gog,
            id: answer.id.to_string(),
        },
    })
}

/// The best one for this computer comes first.
fn read_offers(offers: Vec<Offer>, locale: &str) -> Vec<Installer> {
    let offers = sort_offers(offers, locale);
    offers.into_iter().map(read_offer).collect()
}

fn sort_offers(mut offers: Vec<Offer>, locale: &str) -> Vec<Offer> {
    offers.retain(|o| ["linux", "windows"].contains(&o.os.as_str()) && !o.files.is_empty());
    offers.retain(|o| are_from_gog(&o.files));
    offers.sort_by_key(|o| {
        let own = locale.split(['_', '.']).next() == Some(o.language.as_str());
        (o.os != "linux", !own, o.language != "en")
    });
    offers
}

/// The files are only asked with the login if they really are from GOG.
fn are_from_gog(files: &[Part]) -> bool {
    let mut files = files.iter();
    files.all(|f| f.downlink.starts_with("https://api.gog.com/"))
}

fn read_offer(offer: Offer) -> Installer {
    Installer {
        windows: offer.os == "windows",
        language: offer.language_full,
        version: offer.version.filter(|v| !v.is_empty()),
        size: offer.total_size,
        files: offer.files.into_iter().map(|f| f.downlink).collect(),
    }
}

fn read_details(answer: ProductAnswer, owned: &[u64], locale: &str) -> Details {
    let mut extras = read_extras(answer.downloads.bonus_content, None);
    let mut addons = Vec::new();
    let mut not_owned = 0;
    for addon in answer.expanded_dlcs {
        if !owned.contains(&addon.id) {
            not_owned += 1;
            continue;
        }
        extras.extend(read_extras(
            addon.downloads.bonus_content,
            Some(&addon.title),
        ));
        let downloads = (addon.downloads.installers, addon.downloads.patches);
        let addon = read_product(addon.id, addon.title, downloads, locale);
        // Soundtracks and the like are nothing but extras.
        if !addon.installers.is_empty() {
            addons.push(addon);
        }
    }
    // Each gets a folder named like this.
    for i in 1..extras.len() {
        let mut number = 2;
        let name = extras[i].name.clone();
        while extras[..i].iter().any(|e| e.name == extras[i].name) {
            extras[i].name = format!("{name} ({number})");
            number += 1;
        }
    }
    let date = answer.release_date.as_deref();
    let downloads = (answer.downloads.installers, answer.downloads.patches);
    Details {
        page: answer
            .links
            .product_card
            .filter(|page| page.starts_with("https://www.gog.com/")),
        released: date.and_then(|d| d.split('T').next()).map(String::from),
        game: read_product(answer.id, answer.title, downloads, locale),
        addons,
        not_owned,
        extras,
    }
}

fn read_product(
    id: u64,
    name: String,
    (installers, patches): (Vec<Offer>, Vec<Offer>),
    locale: &str,
) -> Product {
    let mut joined: Vec<(String, Installer)> = Vec::new();
    for offer in sort_offers(patches, locale) {
        let Some(from) = patched_version(&offer.name) else {
            continue;
        };
        let patch = read_offer(offer);
        // The parts of a large one are listed as if they were several.
        let same = |(f, p): &&mut (String, Installer)| {
            *f == from
                && (p.windows, &p.language, &p.version)
                    == (patch.windows, &patch.language, &patch.version)
        };
        match joined.iter_mut().find(same) {
            Some((_, first)) => {
                first.size += patch.size;
                first.files.extend(patch.files);
            }
            None => joined.push((from, patch)),
        }
    }
    Product {
        id: id.to_string(),
        name,
        installers: read_offers(installers, locale),
        patches: joined,
    }
}

/// "Patch (1.0 (A) to 1.1)" -> "1.0 (A)"
fn patched_version(name: &str) -> Option<String> {
    let versions = name.strip_prefix("Patch (")?.strip_suffix(')')?;
    Some(versions.split_once(" to ")?.0.to_string())
}

/// "Foo Part2" -> "Foo"
fn without_part(name: &str) -> Option<&str> {
    let rest = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let short = rest.trim_end().to_lowercase();
    if rest == name || !short.ends_with(" part") {
        return None;
    }
    let whole = name[..short.len() - " part".len()].trim_end();
    (!whole.is_empty()).then_some(whole)
}

fn read_extras(content: Vec<Bonus>, addon: Option<&str>) -> Vec<Extra> {
    let mut whole: Vec<Bonus> = Vec::new();
    // Large ones come in parts, which are useless without the others.
    for mut extra in content {
        if let Some(name) = without_part(&extra.name) {
            extra.name = name.to_string();
            if let Some(last) = whole.last_mut().filter(|e| e.name == extra.name) {
                last.total_size += extra.total_size;
                last.files.extend(extra.files);
                continue;
            }
        }
        whole.push(extra);
    }
    let content = whole.into_iter();
    content
        .filter(|extra| !extra.files.is_empty() && are_from_gog(&extra.files))
        .map(|extra| {
            let mut letters = extra.name.trim().chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            let mut name: String = first.chain(letters).collect();
            if let Some(addon) = addon {
                name = format!("{addon} - {name}");
            }
            name = name.replace(['/', '\\'], "-");
            name.retain(|c| !c.is_control());
            // Names come from the internet, and become folders.
            if name.is_empty() || name.starts_with('.') || name.len() > 200 {
                name = format!("Extra {}", extra.id);
            }
            Extra {
                name,
                kind: extra.kind,
                size: extra.total_size,
                files: extra.files.into_iter().map(|f| f.downlink).collect(),
            }
        })
        .collect()
}

// ---- Downloads ----

static DOWNLOADS: LazyLock<ureq::Agent> = LazyLock::new(|| {
    let config = ureq::Agent::config_builder().https_only(true);
    with_timeouts(config).build().into()
});

/// There is no limit for a whole download, only for waiting.
fn with_timeouts(
    config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    config
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(20)))
}

/// The last part of the address, which comes from the internet: it must not
/// be able to lead to another folder.
fn file_name(url: &str) -> Result<String> {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    let name = decode(name).context("the file has an invalid name")?;
    let bad = name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', '\0']);
    ensure!(!bad, "the file has an invalid name");
    Ok(name)
}

/// Undo percent-encoding.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'%' => {
                let digit = |b: Option<u8>| (b? as char).to_digit(16);
                (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8
            }
            byte => byte,
        });
    }
    String::from_utf8(out).ok()
}

/// Run `job`, and again after each time that it was paused.
fn with_pauses<T>(transfer: &Transfer, job: impl Fn() -> Result<T>) -> Result<T> {
    let before = transfer.done.load(Ordering::Relaxed);
    loop {
        while transfer.pause.load(Ordering::Relaxed) {
            ensure!(!transfer.stop.load(Ordering::Relaxed), "stopped");
            std::thread::sleep(Duration::from_millis(200));
        }
        match job() {
            // The next try counts what is there again.
            Err(e) if e.is::<Paused>() => transfer.done.store(before, Ordering::Relaxed),
            other => return other,
        }
    }
}

#[derive(Debug)]
struct Paused;

impl std::fmt::Display for Paused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "paused")
    }
}

impl std::error::Error for Paused {}

/// Fail now if there is no room for the rest of a download, instead of after
/// hours. Installing it needs more space, but nobody knows how much.
fn check_space(folder: &Path, size: u64) -> Result<()> {
    let missing = size.saturating_sub(disk_usage(folder));
    let drive = rustix::fs::statvfs(folder)?;
    let free = drive.f_bavail.saturating_mul(drive.f_frsize);
    let gigabytes = |bytes: u64| bytes as f64 / 1e9;
    ensure!(
        missing <= free,
        "there is not enough space in {}. The download needs {:.1} GB more, but only {:.1} GB \
         are free",
        folder.display(),
        gigabytes(missing),
        gigabytes(free)
    );
    Ok(())
}

/// `None` if GOG doesn't have it, which is no reason to stop a download.
fn checksum(url: &str) -> Option<String> {
    let mut answer = AGENT.get(url).call().ok()?;
    read_checksum(&answer.body_mut().read_to_string().ok()?)
}

/// From `<file name="setup.exe" md5="..." chunks="2">` at the start of the text.
fn read_checksum(text: &str) -> Option<String> {
    let (_, file) = text.split_once("<file ")?;
    let (file, _) = file.split_once('>')?;
    let sum = file.split_once("md5=\"")?.1.split('"').next()?;
    let valid = sum.len() == 32 && sum.chars().all(|c| c.is_ascii_hexdigit());
    valid.then(|| sum.to_lowercase())
}

/// The checksum of a file, which takes a while for a large one.
fn md5_of(file: &Path, stop: &AtomicBool) -> Result<String> {
    let mut file = File::open(file)?;
    let mut md5 = Md5::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        ensure!(!stop.load(Ordering::Relaxed), "stopped");
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        md5.update(&buffer[..count]);
    }
    Ok(md5.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Download into `<file>.part` first, continuing one that is already there.
/// It is only kept if it has this checksum.
fn download_file(
    agent: &ureq::Agent,
    url: &str,
    file: &Path,
    md5: Option<&str>,
    transfer: &Transfer,
) -> Result<()> {
    if let Ok(done) = file.metadata() {
        transfer.done.fetch_add(done.len(), Ordering::Relaxed);
        return Ok(());
    }
    let mut part = file.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let mut out = File::options()
        .append(true)
        .create(true)
        .open(&part)
        .with_context(|| format!("cannot write {}", part.display()))?;
    // Two downloads at once would mix up the file.
    ensure!(out.try_lock().is_ok(), "it is being downloaded already");
    let mut have = out.metadata()?.len();
    transfer.done.fetch_add(have, Ordering::Relaxed);
    let mut failures = 0;
    loop {
        let before = have;
        match receive(agent, url, &mut out, &mut have, transfer) {
            Ok(()) => break,
            Err(e) if transfer.stop.load(Ordering::Relaxed) || e.is::<Paused>() => return Err(e),
            // The connection may be gone because the user is leaving.
            Err(_) if transfer.pause.load(Ordering::Relaxed) => bail!(Paused),
            // Writing doesn't get better by trying again, such as on a full drive.
            Err(e) if e.is::<CannotWrite>() => return Err(e),
            Err(e) => {
                failures = if have > before { 1 } else { failures + 1 };
                if failures >= 4 {
                    return Err(e.context("the download was interrupted"));
                }
                std::thread::sleep(Duration::from_secs(failures));
            }
        }
    }
    out.sync_all()?;
    if let Some(md5) = md5
        && md5_of(&part, &transfer.stop)? != md5
    {
        // Continuing would only lead here again.
        std::fs::remove_file(&part)?;
        transfer.done.fetch_sub(have, Ordering::Relaxed);
        bail!(
            "{} was damaged on the way, so it is deleted. Try again to download it once more",
            file.file_name().unwrap_or_default().display()
        );
    }
    std::fs::rename(&part, file)?;
    Ok(())
}

#[derive(Debug)]
struct CannotWrite(std::io::Error);

impl std::fmt::Display for CannotWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot save the download: {}", self.0)
    }
}

impl std::error::Error for CannotWrite {}

/// Append what is missing. An error can leave some of it done, see `have`.
fn receive(
    agent: &ureq::Agent,
    url: &str,
    out: &mut File,
    have: &mut u64,
    transfer: &Transfer,
) -> Result<()> {
    let mut request = agent.get(url);
    if *have > 0 {
        request = request.header("Range", format!("bytes={have}-"));
    }
    let mut response = match request.call() {
        Err(ureq::Error::StatusCode(code)) => bail!("the server answered with error {code}"),
        other => other?,
    };
    let header = |name: &str| response.headers().get(name)?.to_str().ok();
    let length: Option<u64> = header("content-length").and_then(|l| l.parse().ok());
    if *have > 0 && response.status() != 206 {
        // It starts over, so we have to, too.
        out.set_len(0).map_err(CannotWrite)?;
        transfer.done.fetch_sub(*have, Ordering::Relaxed);
        *have = 0;
    }
    let end = length.map(|length| *have + length);
    let mut body = response.body_mut().as_reader();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        ensure!(!transfer.stop.load(Ordering::Relaxed), "stopped");
        ensure!(!transfer.pause.load(Ordering::Relaxed), Paused);
        let count = body.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        out.write_all(&buffer[..count]).map_err(CannotWrite)?;
        *have += count as u64;
        transfer.done.fetch_add(count as u64, Ordering::Relaxed);
    }
    ensure!(end.is_none_or(|end| end == *have), "the file is incomplete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;

    fn host(tmp: &tempfile::TempDir) -> Host {
        let env = ["HOME", "XDG_RUNTIME_DIR"].map(|k| (k.into(), tmp.path().display().to_string()));
        Host::from_env(env.into()).unwrap()
    }

    #[test]
    fn finds_the_version_of_a_build() {
        let find = |id: &str| {
            let text = r#"{ "count": 2, "items": [
                { "build_id": "55", "version_name": "1.1", "branch": null },
                { "build_id": "54", "version_name": "" }] }"#;
            find_version(serde_json::from_str(text).unwrap(), id)
        };
        assert_eq!(find("55").as_deref(), Some("1.1"));
        assert_eq!(find("54"), None);
        assert_eq!(find("1"), None);
    }

    #[test]
    fn finds_the_code() {
        let code = "abcDEF-123_456789012345";
        let address = format!("{DONE_PAGE}&code={code}#x");
        assert_eq!(find_code(&address), Some(code));
        assert_eq!(find_code(&format!(" {code}\n")), Some(code));
        for bad in [
            "",
            "code",
            DONE_PAGE,
            LOGIN_PAGE,
            "two words of enough length",
        ] {
            assert_eq!(find_code(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_login_is_private_and_can_be_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(&tmp);
        assert!(!Gog.is_logged_in(&host) && token(&host).is_err());
        for access in ["old", "new"] {
            let answer = TokenAnswer {
                access_token: access.into(),
                refresh_token: "r".into(),
                expires_in: 3600,
            };
            save(&host, answer).unwrap();
        }
        assert_eq!(token(&host).unwrap(), "new");
        let mode = session_path(&host).metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        Gog.log_out(&host).unwrap();
        assert!(!Gog.is_logged_in(&host));
    }

    #[test]
    fn reads_answers() {
        let page = r#"{ "totalPages": 3, "products": [
            { "id": 1, "title": "A", "worksOn": { "Windows": true, "Mac": true, "Linux": false } },
            { "id": 2, "title": "B", "worksOn": { "Windows": false, "Mac": true, "Linux": false } },
            { "id": 3, "title": "C" }] }"#;
        let page: Page = serde_json::from_str(page).unwrap();
        assert_eq!(page.total_pages, 3);
        let names: Vec<_> = read_page(page).map(|g| g.name).collect();
        assert_eq!(names, ["A", "C"]);

        let game = |kind: &str| {
            let text = format!(r#"{{ "id": 1, "title": "A", "game_type": "{kind}" }}"#);
            read_game(serde_json::from_str(&text).unwrap())
        };
        assert_eq!(game("game").unwrap().origin.id, "1");
        assert!(game("dlc").is_err());

        let offer = |os: &str, language: &str| {
            format!(
                r#"{{ "os": "{os}", "language": "{language}", "language_full": "{os}-{language}",
                "version": null, "total_size": 5,
                "files": [{{ "id": "x", "size": 5, "downlink": "https://api.gog.com/x" }}] }}"#
            )
        };
        let offers = [
            offer("windows", "de"),
            offer("mac", "en"),
            offer("linux", "fr"),
            offer("linux", "en"),
            offer("linux", "de"),
        ];
        let elsewhere = offer("linux", "de").replace("api.gog.com", "example.com");
        let text = format!(
            r#"{{ "id": 1, "title": "A", "downloads": {{ "installers": [{},{elsewhere}] }} }}"#,
            offers.join(",")
        );
        let product: ProductAnswer = serde_json::from_str(&text).unwrap();
        let installers = read_offers(product.downloads.installers, "de_DE.UTF-8");
        let order: Vec<_> = installers.iter().map(|i| i.language.as_str()).collect();
        assert_eq!(order, ["linux-de", "linux-en", "linux-fr", "windows-de"]);
        assert!(installers[3].windows && !installers[0].windows);
    }

    #[test]
    fn reads_details() {
        let file = r#"[{ "downlink": "https://api.gog.com/x" }]"#;
        let extra = |id: u32, name: &str| {
            format!(
                r#"{{ "id": {id}, "name": "{name}", "type": "audio", "total_size": 7, "files": {file} }}"#
            )
        };
        let offer = |name: &str, version: &str| {
            format!(
                r#"{{ "name": "{name}", "os": "windows", "language": "en", "language_full": "English",
                "version": "{version}", "total_size": 5, "files": {file} }}"#
            )
        };
        let addon = |id: u32, installers: &str| {
            format!(
                r#"{{ "id": {id}, "title": "Add-on {id}", "downloads": {{ "installers": [{installers}],
                "bonus_content": [{}] }} }}"#,
                extra(id, "a/b")
            )
        };
        let text = format!(
            r#"{{ "id": 1, "title": "Foo", "release_date": "2015-02-12T08:00:00+0100",
            "links": {{ "product_card": "https://www.gog.com/game/foo" }},
            "dlcs": [], "downloads": {{ "installers": [{}], "patches": [{}, {}, {}],
            "bonus_content": [{}, {}, {}, {}, {}] }}, "expanded_dlcs": [{}, {}, {}] }}"#,
            offer("Foo", "1.1"),
            offer("Patch (1.0 (A) to 1.1)", "1.1"),
            offer("Patch (1.0 (A) to 1.1)", "1.1"),
            offer("Something else", "1.1"),
            extra(1, "manual"),
            extra(2, "manual"),
            extra(3, ".."),
            extra(5, "Old Version part 1"),
            extra(6, "Old Version part 2"),
            addon(2, &offer("x", "1.0")),
            addon(3, ""),
            addon(4, &offer("x", "1.0")),
        );
        let details = read_details(serde_json::from_str(&text).unwrap(), &[1, 2, 3], "");
        assert_eq!(details.released.as_deref(), Some("2015-02-12"));
        assert_eq!(details.game.installers[0].version.as_deref(), Some("1.1"));
        let patches: Vec<_> = details.game.patches.iter().map(|(from, _)| from).collect();
        assert_eq!(patches, ["1.0 (A)"]);
        assert_eq!(details.game.patches[0].1.files.len(), 2);
        assert_eq!(details.game.patches[0].1.size, 10);
        let addons: Vec<_> = details.addons.iter().map(|a| a.id.as_str()).collect();
        assert_eq!((addons, details.not_owned), (vec!["2"], 1));
        let extras: Vec<_> = details.extras.iter().map(|e| e.name.as_str()).collect();
        let expected = [
            "Manual",
            "Manual (2)",
            "Extra 3",
            "Old Version",
            "Add-on 2 - A-b",
            "Add-on 3 - A-b",
        ];
        assert_eq!(extras, expected);
        assert_eq!(
            (details.extras[3].files.len(), details.extras[3].size),
            (2, 14)
        );
        assert_eq!(without_part("Counterpart 2"), None);
        assert_eq!(without_part("Part 2"), None);
    }

    #[test]
    fn file_names_stay_in_their_folder() {
        let name = |url: &str| file_name(url).ok();
        assert_eq!(
            name("https://x/token=a~b/setup_a%20b_(1).exe?c=/d").as_deref(),
            Some("setup_a b_(1).exe")
        );
        for bad in [
            "https://x/",
            "https://x/..",
            "https://x/%2e%2e%2Fa",
            "https://x/a%",
        ] {
            assert_eq!(name(bad), None, "{bad}");
        }
    }

    /// A server that sends at most `limit` bytes for each request.
    fn serve(data: Vec<u8>, limit: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.bin", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut start = None;
                for line in BufReader::new(&stream).lines() {
                    let line = line.unwrap().to_lowercase();
                    if let Some(range) = line.strip_prefix("range: bytes=") {
                        start = range.trim_end_matches('-').parse::<usize>().ok();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let status = if start.is_some() {
                    "206 Partial"
                } else {
                    "200 OK"
                };
                let rest = &data[start.unwrap_or(0)..];
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    rest.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&rest[..rest.len().min(limit)]);
            }
        });
        url
    }

    #[test]
    fn continues_interrupted_downloads() {
        let tmp = tempfile::tempdir().unwrap();
        let agent: ureq::Agent = with_timeouts(ureq::Agent::config_builder()).build().into();
        let data: Vec<u8> = (0..900_000u32).map(|i| (i % 251) as u8).collect();
        let url = serve(data.clone(), 400_000);
        let file = tmp.path().join("file.bin");
        // Left over from last time.
        std::fs::write(tmp.path().join("file.bin.part"), &data[..100_000]).unwrap();
        let transfer = Transfer::default();
        download_file(&agent, &url, &file, None, &transfer).unwrap();
        assert!(std::fs::read(&file).unwrap() == data);
        assert_eq!(transfer.done.load(Ordering::Relaxed), 900_000);
        assert!(!tmp.path().join("file.bin.part").exists());

        // A pause in the middle, after which the parts still fit together.
        let paused = tmp.path().join("paused.bin");
        std::fs::write(tmp.path().join("paused.bin.part"), &data[..100_000]).unwrap();
        let transfer = Transfer::default();
        transfer.done.store(5, Ordering::Relaxed);
        transfer.pause.store(true, Ordering::Relaxed);
        let error = download_file(&agent, &url, &paused, None, &transfer).unwrap_err();
        assert!(error.is::<Paused>());
        transfer.done.store(5, Ordering::Relaxed);
        std::thread::scope(|s| {
            let transfer = &transfer;
            let job = || download_file(&agent, &url, &paused, None, transfer);
            let running = s.spawn(move || with_pauses(transfer, job));
            std::thread::sleep(Duration::from_millis(300));
            assert!(!running.is_finished() && !paused.exists());
            transfer.pause.store(false, Ordering::Relaxed);
            running.join().unwrap().unwrap();
        });
        assert!(std::fs::read(&paused).unwrap() == data);
        assert_eq!(transfer.done.load(Ordering::Relaxed), 900_005);
        // Pausing while it runs doesn't count anything twice.
        let transfer = Transfer::default();
        let tries = std::cell::Cell::new(0);
        with_pauses(&transfer, || {
            tries.set(tries.get() + 1);
            transfer.done.fetch_add(10, Ordering::Relaxed);
            ensure!(tries.get() > 1, Paused);
            Ok(())
        })
        .unwrap();
        assert_eq!(transfer.done.load(Ordering::Relaxed), 10);
        // Stopping also ends a pause.
        transfer.pause.store(true, Ordering::Relaxed);
        transfer.stop.store(true, Ordering::Relaxed);
        assert!(with_pauses(&transfer, || Ok(())).is_err());

        // Stopping keeps nothing that looks complete.
        let other = tmp.path().join("other.bin");
        let transfer = Transfer::default();
        transfer.stop.store(true, Ordering::Relaxed);
        assert!(download_file(&agent, &url, &other, None, &transfer).is_err());
        assert!(!other.exists());
    }

    #[test]
    fn damaged_downloads_are_not_kept() {
        let text = |md5| {
            format!(
                "<file name=\"a.exe\" available=\"1\" md5=\"{md5}\" chunks=\"1\">
            <chunk id=\"0\" method=\"md5\">0123</chunk></file>"
            )
        };
        // Of "hello".
        let md5 = "5d41402abc4b2a76b9719d911017c592";
        assert_eq!(read_checksum(&text(md5)).as_deref(), Some(md5));
        assert_eq!(read_checksum(&text("")), None);
        assert_eq!(read_checksum("<html>not found</html>"), None);

        let tmp = tempfile::tempdir().unwrap();
        let agent: ureq::Agent = with_timeouts(ureq::Agent::config_builder()).build().into();
        let url = serve(b"hello".to_vec(), 5);
        let file = tmp.path().join("a.exe");
        let part = tmp.path().join("a.exe.part");
        // What is there already doesn't fit to the rest.
        std::fs::write(&part, "ju").unwrap();
        let transfer = Transfer::default();
        let get = || download_file(&agent, &url, &file, Some(md5), &transfer);
        let error = get().unwrap_err().to_string();
        assert!(error.starts_with("a.exe was damaged"), "{error}");
        assert!(!file.exists() && !part.exists());
        assert_eq!(transfer.done.load(Ordering::Relaxed), 0);
        get().unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
    }

    #[test]
    fn needs_enough_space() {
        let tmp = tempfile::tempdir().unwrap();
        check_space(tmp.path(), 0).unwrap();
        check_space(tmp.path(), 1).unwrap();
        let error = check_space(tmp.path(), u64::MAX).unwrap_err().to_string();
        assert!(error.contains("not enough space"), "{error}");
    }

    /// Needs internet: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn gog_answers() {
        let tmp = tempfile::tempdir().unwrap();
        let host = host(&tmp);
        // The Witcher, only for Windows and macOS, and Stardew Valley.
        for (id, linux) in [("1207658924", false), ("1453375253", true)] {
            let game = Found {
                name: String::new(),
                origin: Origin {
                    store: Store::Gog,
                    id: id.into(),
                },
            };
            let installers = Gog.installers(&host, &game).unwrap();
            assert_eq!(!installers[0].windows, linux);
            println!("{:?}", installers[0]);
        }
        let error = Gog.log_in(&host, "wrongwrongwrongwrongwrong").unwrap_err();
        assert!(format!("{error:#}").contains("error 400"), "{error:#}");
        assert!(!Gog.is_logged_in(&host));
    }
}
