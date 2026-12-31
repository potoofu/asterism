//! Downloading large files: with pauses, continuing where the last try ended,
//! and checking what arrived.

use crate::source::Transfer;
use anyhow::{Context, Result, bail, ensure};
use md5::{Digest, Md5};
use sha2::Sha256;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(crate) static DOWNLOADS: LazyLock<ureq::Agent> = LazyLock::new(|| {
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

/// Run `job`, and again after each time that it was paused.
pub(crate) fn with_pauses<T>(transfer: &Transfer, job: impl Fn() -> Result<T>) -> Result<T> {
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
pub(crate) fn check_space(folder: &Path, missing: u64) -> Result<()> {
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

/// The checksum of a file, which takes a while for a large one.
fn hash<D: Digest>(file: &Path, stop: &AtomicBool) -> Result<String> {
    let mut file = File::open(file)?;
    let mut hash = D::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        ensure!(!stop.load(Ordering::Relaxed), "stopped");
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// In lowercase hexadecimal.
pub(crate) enum Checksum {
    Md5(String),
    Sha256(String),
}

impl Checksum {
    fn fits(&self, file: &Path, stop: &AtomicBool) -> Result<bool> {
        Ok(match self {
            Checksum::Md5(sum) => hash::<Md5>(file, stop)? == *sum,
            Checksum::Sha256(sum) => hash::<Sha256>(file, stop)? == *sum,
        })
    }
}

/// Download into `<file>.part` first, continuing one that is already there.
/// It is only kept if it has this checksum.
pub(crate) fn download_file(
    agent: &ureq::Agent,
    url: &str,
    file: &Path,
    checksum: Option<&Checksum>,
    transfer: &Transfer,
) -> Result<()> {
    if let Ok(done) = file.metadata() {
        if let Some(sum) = checksum
            && !sum.fits(file, &transfer.stop)?
        {
            // Do not count this file toward progress. Fetch a fresh copy.
            std::fs::remove_file(file)?;
        } else {
            transfer.done.fetch_add(done.len(), Ordering::Relaxed);
            return Ok(());
        }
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
    if let Some(checksum) = checksum
        && !checksum.fits(&part, &transfer.stop)?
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
        let md5 = Checksum::Md5("5d41402abc4b2a76b9719d911017c592".into());
        let tmp = tempfile::tempdir().unwrap();
        let agent: ureq::Agent = with_timeouts(ureq::Agent::config_builder()).build().into();
        let url = serve(b"hello".to_vec(), 5);
        let file = tmp.path().join("a.exe");
        let part = tmp.path().join("a.exe.part");
        // What is there already doesn't fit to the rest.
        std::fs::write(&part, "ju").unwrap();
        let transfer = Transfer::default();
        let get = || download_file(&agent, &url, &file, Some(&md5), &transfer);
        let error = get().unwrap_err().to_string();
        assert!(error.starts_with("a.exe was damaged"), "{error}");
        assert!(!file.exists() && !part.exists());
        assert_eq!(transfer.done.load(Ordering::Relaxed), 0);
        get().unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        // A completed file can have changed since the previous attempt.
        std::fs::write(&file, "wrong").unwrap();
        transfer.done.store(0, Ordering::Relaxed);
        get().unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        assert_eq!(transfer.done.load(Ordering::Relaxed), 5);
        // A verified cache hit needs no connection.
        download_file(&agent, "invalid", &file, Some(&md5), &Transfer::default()).unwrap();
    }

    #[test]
    fn needs_enough_space() {
        let tmp = tempfile::tempdir().unwrap();
        check_space(tmp.path(), 0).unwrap();
        check_space(tmp.path(), 1).unwrap();
        let error = check_space(tmp.path(), u64::MAX).unwrap_err().to_string();
        assert!(error.contains("not enough space"), "{error}");
    }
}
