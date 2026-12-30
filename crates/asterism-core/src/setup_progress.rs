//! How far a setup program is that shows no window.
//!
//! It doesn't tell, but it reads its own files from the start to the end. Linux
//! shows for each open file where a program is reading, in `/proc`.

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(1);

/// Keep `percent` up to date while `run` runs this setup program. It is 0 as long
/// as nothing is known.
pub(crate) fn watch<T>(setup: &Path, percent: &AtomicU64, run: impl FnOnce() -> T) -> T {
    percent.store(0, Ordering::Relaxed);
    let result = std::thread::scope(|scope| {
        // Never used to send anything: it only ends together with `run`.
        let (_running, ended) = channel::<()>();
        scope.spawn(move || {
            let mut files = Files::of(setup);
            let mut steady = Steady::default();
            while ended.recv_timeout(INTERVAL) == Err(RecvTimeoutError::Timeout) {
                if let Some(now) = files.percent() {
                    percent.store(steady.add(now), Ordering::Relaxed);
                }
            }
        });
        run()
    });
    percent.store(0, Ordering::Relaxed);
    result
}

/// A setup looks at the end of its files first, and sometimes goes back a bit.
#[derive(Default)]
struct Steady {
    last: [u64; 4],
    shown: u64,
}

impl Steady {
    /// Only believes what stays true for a moment. Some work is left after
    /// everything was read, so this never gets to 100.
    fn add(&mut self, percent: u64) -> u64 {
        self.last.rotate_left(1);
        self.last[3] = percent;
        let sure = self.last.into_iter().min().unwrap_or(0);
        self.shown = self.shown.max(sure).min(99);
        self.shown
    }
}

struct Files {
    /// With how many bytes there are before each one.
    all: Vec<(Metadata, u64)>,
    size: u64,
    /// In `/proc`: the program that was reading them the last time.
    reader: Option<PathBuf>,
}

impl Files {
    fn of(setup: &Path) -> Self {
        let mut size = 0;
        let mut all = Vec::new();
        for file in data_files(setup) {
            if let Ok(data) = file.metadata() {
                let before = size;
                size += data.len();
                all.push((data, before));
            }
        }
        Self {
            all,
            size,
            reader: None,
        }
    }

    fn percent(&mut self) -> Option<u64> {
        let known = self.reader.take();
        let read = known.and_then(|process| Some((self.read_by(&process)?, process)));
        let (read, process) = read.or_else(|| {
            let mut all = std::fs::read_dir("/proc").ok()?.flatten();
            all.find_map(|entry| Some((self.read_by(&entry.path())?, entry.path())))
        })?;
        self.reader = Some(process);
        Some(read * 100 / self.size.max(1))
    }

    /// How many bytes a program has read, or `None` if it has none of the files
    /// open. That also goes for programs of other users.
    fn read_by(&self, process: &Path) -> Option<u64> {
        let open = std::fs::read_dir(process.join("fd")).ok()?.flatten();
        let positions = open.filter_map(|entry| {
            let is = entry.path().metadata().ok()?;
            let same = |f: &Metadata| (f.dev(), f.ino()) == (is.dev(), is.ino());
            let (_, before) = self.all.iter().find(|(file, _)| same(file))?;
            let info = process.join("fdinfo").join(entry.file_name());
            let info = std::fs::read_to_string(info).ok()?;
            let position = info.lines().find_map(|line| line.strip_prefix("pos:"))?;
            Some(before + position.trim().parse::<u64>().ok()?)
        });
        positions.max()
    }
}

/// `setup_foo.exe` can have its data in `setup_foo-1.bin` and so on.
fn data_files(setup: &Path) -> Vec<PathBuf> {
    let stem = setup.file_stem().unwrap_or_default().to_string_lossy();
    let number = |path: &Path| -> Option<u32> {
        let name = path.file_name()?.to_str()?;
        let number = name.strip_prefix(&*stem)?.strip_prefix('-')?;
        number.strip_suffix(".bin")?.parse().ok()
    };
    let folder = setup.parent().and_then(|f| std::fs::read_dir(f).ok());
    let files = folder.into_iter().flatten().flatten().map(|e| e.path());
    let mut files: Vec<_> = files.filter_map(|f| Some((number(&f)?, f))).collect();
    files.sort();
    match files.is_empty() {
        true => vec![setup.into()],
        false => files.into_iter().map(|(_, file)| file).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{Seek, SeekFrom};

    #[test]
    fn sees_how_far_a_program_has_read() {
        let tmp = tempfile::tempdir().unwrap();
        let path = |name: &str| tmp.path().join(name);
        let setup = path("setup_foo_(1).exe");
        std::fs::write(&setup, [0; 50]).unwrap();
        assert_eq!(data_files(&setup), std::slice::from_ref(&setup));
        let names = ["1", "2", "10"].map(|n| path(&format!("setup_foo_(1)-{n}.bin")));
        for name in &names {
            std::fs::write(name, [0; 100]).unwrap();
        }
        std::fs::write(path("setup_foo_(1)-notes.bin"), "").unwrap();
        assert_eq!(data_files(&setup), names);

        let mut files = Files::of(&setup);
        assert_eq!(files.percent(), None);
        // This test is a program, too.
        let mut open = File::open(&names[1]).unwrap();
        open.seek(SeekFrom::Start(50)).unwrap();
        assert_eq!(files.percent(), Some(50));
        open.seek(SeekFrom::Start(80)).unwrap();
        assert_eq!(files.percent(), Some(60));
        drop(open);
        assert_eq!(files.percent(), None);
    }

    #[test]
    fn only_goes_up() {
        let mut steady = Steady::default();
        let shown = [
            100, 100, 2, 10, 20, 30, 40, 35, 50, 60, 70, 100, 100, 100, 100,
        ]
        .map(|percent| steady.add(percent));
        assert_eq!(shown[..7], [0, 0, 0, 2, 2, 2, 10]);
        assert!(shown.is_sorted());
        assert_eq!(shown[14], 99);
    }
}
