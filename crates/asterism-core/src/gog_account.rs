//! The user's games on GOG: logging in, listing and downloading them.
//!
//! GOG has no official interface for this. Like other open source launchers,
//! this uses the one of GOG's own client, and the ID that belongs to it.

use crate::host::{Host, write_private};
use crate::source::{Account, Found, Installer, Origin, Source, Store, Transfer};
use anyhow::{Context, Result, bail, ensure};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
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

    fn installers(&self, host: &Host, game: &Found) -> Result<Vec<Installer>> {
        let language = host.env.get("LANG").map(String::as_str);
        let installers = read_product(product(&game.origin.id)?, language.unwrap_or_default());
        ensure!(
            !installers.is_empty(),
            "GOG has no installer for Linux or Windows for this game"
        );
        Ok(installers)
    }

    fn download(
        &self,
        host: &Host,
        installer: &Installer,
        folder: &Path,
        transfer: &Transfer,
    ) -> Result<PathBuf> {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;
        let mut files = Vec::new();
        for link in &installer.files {
            // The real address is only valid for a while, so ask for each one
            // when it is its turn. The token can also run out in between.
            let real: Link = fetch(AGENT.get(link), Some(&token(host)?))?;
            let file = folder.join(file_name(&real.downlink)?);
            download_file(&DOWNLOADS, &real.downlink, &file, transfer)?;
            files.push(file);
        }
        // The other parts only hold data for the first one.
        files.into_iter().next().context("nothing to download")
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
struct Product {
    downloads: Downloads,
}

#[derive(Deserialize)]
struct Downloads {
    #[serde(default)]
    installers: Vec<Offer>,
}

#[derive(Deserialize)]
struct Offer {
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
}

fn product(id: &str) -> Result<Product> {
    ensure!(id.chars().all(|c| c.is_ascii_digit()), "not a GOG ID");
    let url = format!("https://api.gog.com/products/{id}");
    fetch(AGENT.get(url).query("expand", "downloads"), None)
}

/// The best one for this computer comes first.
fn read_product(product: Product, locale: &str) -> Vec<Installer> {
    let mut offers = product.downloads.installers;
    offers.retain(|o| ["linux", "windows"].contains(&o.os.as_str()) && !o.files.is_empty());
    // The files are only asked with the login if they really are from GOG.
    offers.retain(|o| {
        let mut files = o.files.iter();
        files.all(|f| f.downlink.starts_with("https://api.gog.com/"))
    });
    offers.sort_by_key(|o| {
        let own = locale.split(['_', '.']).next() == Some(o.language.as_str());
        (o.os != "linux", !own, o.language != "en")
    });
    let installers = offers.into_iter().map(|offer| Installer {
        windows: offer.os == "windows",
        language: offer.language_full,
        version: offer.version.filter(|v| !v.is_empty()),
        size: offer.total_size,
        files: offer.files.into_iter().map(|f| f.downlink).collect(),
    });
    installers.collect()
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

/// Download into `<file>.part` first, continuing one that is already there.
fn download_file(agent: &ureq::Agent, url: &str, file: &Path, transfer: &Transfer) -> Result<()> {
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
    let mut have = out.metadata()?.len();
    transfer.done.fetch_add(have, Ordering::Relaxed);
    let mut failures = 0;
    loop {
        let before = have;
        match receive(agent, url, &mut out, &mut have, transfer) {
            Ok(()) => break,
            Err(e) if transfer.stop.load(Ordering::Relaxed) => return Err(e),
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
            r#"{{ "downloads": {{ "installers": [{},{elsewhere}] }} }}"#,
            offers.join(",")
        );
        let product: Product = serde_json::from_str(&text).unwrap();
        let installers = read_product(product, "de_DE.UTF-8");
        let order: Vec<_> = installers.iter().map(|i| i.language.as_str()).collect();
        assert_eq!(order, ["linux-de", "linux-en", "linux-fr", "windows-de"]);
        assert!(installers[3].windows && !installers[0].windows);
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
        download_file(&agent, &url, &file, &transfer).unwrap();
        assert!(std::fs::read(&file).unwrap() == data);
        assert_eq!(transfer.done.load(Ordering::Relaxed), 900_000);
        assert!(!tmp.path().join("file.bin.part").exists());

        // Stopping keeps nothing that looks complete.
        let other = tmp.path().join("other.bin");
        let transfer = Transfer::default();
        transfer.stop.store(true, Ordering::Relaxed);
        assert!(download_file(&agent, &url, &other, &transfer).is_err());
        assert!(!other.exists());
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
