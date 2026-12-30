//! Changes to a file that several programs may make at the same time, such as
//! the app and the command line. Whoever reads, changes and writes it holds a
//! lock until all three are done, so that no change gets lost.

use anyhow::{Context, Result};
use std::cell::RefCell;
use std::fs::File;
use std::io::ErrorKind;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

thread_local! {
    /// The locks that this thread holds.
    static HELD: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// Gives the lock back once it goes out of scope.
#[must_use]
pub(crate) struct Lock {
    /// `None` if something further up in the same thread already holds it.
    held: Option<(File, PathBuf)>,
    /// It has to end in the thread that took it.
    _not_send: PhantomData<*const ()>,
}

/// Wait until nobody else holds the lock, in this program or another one. A
/// thread that has it can take it again. Only for changes that are quick.
pub(crate) fn wait(path: &Path) -> Result<Lock> {
    let held = match HELD.with_borrow(|held| held.iter().any(|h| h == path)) {
        true => None,
        false => {
            let file = open(path).with_context(|| format!("cannot lock {}", path.display()))?;
            HELD.with_borrow_mut(|held| held.push(path.to_path_buf()));
            Some((file, path.to_path_buf()))
        }
    };
    Ok(Lock {
        held,
        _not_send: PhantomData,
    })
}

fn open(path: &Path) -> std::io::Result<File> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let file = File::create(path)?;
    loop {
        match file.lock() {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            result => return result.map(|()| file),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Some((file, path)) = self.held.take() {
            HELD.with_borrow_mut(|held| held.retain(|h| *h != path));
            // Closing it isn't enough: a program that is just being started
            // has a copy of the open file for a moment.
            let _ = file.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_the_same_thread_gets_it_twice() {
        let tmp = tempfile::tempdir().unwrap();
        let path = &tmp.path().join("new/lock");
        let is_free = || File::open(path).unwrap().try_lock().is_ok();
        let first = wait(path).unwrap();
        drop(wait(path).unwrap());
        assert!(!is_free(), "the first one still counts");
        std::thread::scope(|scope| {
            let other = scope.spawn(|| drop(wait(path).unwrap()));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!other.is_finished());
            drop(first);
        });
        assert!(is_free());
    }
}
