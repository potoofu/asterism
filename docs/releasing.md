# Making a release

1. Set the new version in `Cargo.toml` and `packaging/aur/PKGBUILD`, run `cargo check`
   to update `Cargo.lock`, and commit.
2. Tag the commit and push both: `git tag v1.2.3 && git push origin main v1.2.3`. GitHub
   tests and builds it, then publishes the release.
3. Run `updpkgsums` in `packaging/aur`, and commit the new checksum.

## For the version after 0.1.0

`packaging/aur/PKGBUILD` still builds 0.1.0, which has no login window for stores. Together
with the new version, it needs:

- `webkitgtk-6.0` in `makedepends`, and in `optdepends` as
  `'webkitgtk-6.0: a login window for stores'`
- `--features asterism-login/window` after `--workspace` in `build()` and `check()`
- `io.github.potoofu.Asterism` instead of `dev.asterism.Asterism` in `package()`, as the
  app's ID has changed
- `target/release/asterism-login` next to the other two programs in `package()`

Remove this section afterwards.
