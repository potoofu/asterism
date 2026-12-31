//! Following links, also those that lead to something that doesn't exist (any
//! more), such as a program that an update has renamed.

use std::path::{Component, Path, PathBuf};

/// The path without links.
pub(crate) fn real(path: &Path) -> PathBuf {
    steps(path).pop().unwrap_or_default()
}

/// Every place on the way there. The last one is the real path.
pub(crate) fn steps(path: &Path) -> Vec<PathBuf> {
    const MOST_LINKS: u32 = 40;
    let (mut found, mut rest) = (PathBuf::new(), path.to_path_buf());
    let mut steps = Vec::new();
    let mut links = 0;
    loop {
        let mut parts = rest.components();
        let Some(part) = parts.next() else {
            return steps;
        };
        let after = parts.as_path().to_path_buf();
        match part {
            Component::CurDir => {}
            Component::ParentDir => drop(found.pop()),
            _ => found.push(part),
        }
        steps.push(found.clone());
        rest = match std::fs::read_link(&found) {
            // Links can lead in a circle.
            Ok(target) if links < MOST_LINKS => {
                links += 1;
                found.pop();
                // The folder that a relative link starts from.
                steps.push(found.clone());
                target.join(after)
            }
            _ => after,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn follows_links_to_the_end() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |path: &str| tmp.path().canonicalize().unwrap().join(path);
        fs::create_dir_all(at("a/b")).unwrap();
        symlink("a/b", at("folder")).unwrap();
        symlink("../../gone/x", at("a/b/up")).unwrap();
        symlink(at("folder/up"), at("twice")).unwrap();
        symlink("circle", at("circle")).unwrap();
        assert_eq!(real(&at("folder")), at("a/b"));
        assert_eq!(real(&at("folder/../c")), at("a/c"));
        assert_eq!(real(&at("folder/new/file")), at("a/b/new/file"));
        assert_eq!(real(&at("twice/y")), at("gone/x/y"));
        assert!(steps(&at("twice")).contains(&at("a/b/up")));
        assert_eq!(real(&at("circle")), at("circle"));
    }
}
