//! Deleting files for good, for drives without a working trash.
//!
//! Deleting a folder can fail halfway, but renaming it can't. So a folder is
//! renamed first, and only deleted once everything else has worked.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Delete a file or a folder. Of a link, only the link itself.
pub fn delete(path: &Path) -> Result<()> {
    afterwards(|set_aside| set_aside(path))
}

/// Run `action` with a function to use instead of moving something to the
/// trash. What it got is deleted at the end, but only if `action` worked.
pub fn afterwards(
    action: impl FnOnce(&mut dyn FnMut(&Path) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let mut old = Vec::new();
    action(&mut |path| {
        old.push(set_aside(path)?);
        Ok(())
    })?;
    for path in old {
        // About the entry itself, not about what a link leads to.
        let result = match path.symlink_metadata()?.is_dir() {
            true => fs::remove_dir_all(&path),
            false => fs::remove_file(&path),
        };
        result.with_context(|| format!("some files are still in {}", path.display()))?;
    }
    Ok(())
}

/// Give it a hidden name in the same folder, which is returned.
fn set_aside(path: &Path) -> Result<PathBuf> {
    let name = path.file_name().context("not a file or folder")?;
    let mut number = 1;
    loop {
        let new = path.with_file_name(format!(".{}-deleted-{number}", name.to_string_lossy()));
        if new.symlink_metadata().is_err() {
            fs::rename(path, &new).with_context(|| format!("cannot delete {}", path.display()))?;
            return Ok(new);
        }
        number += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn deletes_folders_files_and_only_the_link() {
        let tmp = tempfile::tempdir().unwrap();
        let [folder, file, link, other] =
            ["folder", "file", "link", "other"].map(|n| tmp.path().join(n));
        fs::create_dir_all(folder.join("a/b")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("keep"), "").unwrap();
        fs::write(&file, "").unwrap();
        symlink(&other, &link).unwrap();
        symlink(&other, folder.join("a/link")).unwrap();
        for path in [&folder, &file, &link] {
            delete(path).unwrap();
        }
        assert!(other.join("keep").is_file());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failure_deletes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        fs::write(&file, "text").unwrap();
        let result = afterwards(|set_aside| {
            set_aside(&file)?;
            anyhow::bail!("failed later")
        });
        assert!(result.is_err());
        let aside = tmp.path().join(".file-deleted-1");
        assert_eq!(fs::read_to_string(aside).unwrap(), "text");
    }
}
