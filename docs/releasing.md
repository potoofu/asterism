# Making a release

1. Set the new version in `Cargo.toml` and `packaging/aur/PKGBUILD`, and the checksum there
   to `SKIP`, because it isn't known yet. Run `cargo check` to update `Cargo.lock`, and commit.
2. Tag the commit and push both: `git tag v1.2.3 && git push origin main v1.2.3`. GitHub
   tests and builds it, then publishes the release.
3. Run `updpkgsums` in `packaging/aur`, and commit the new checksum.
