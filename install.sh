#!/usr/bin/env bash
# Installs Asterism, or updates it:
#
#   curl -fsSL https://raw.githubusercontent.com/potoofu/asterism/main/install.sh | bash
#
# On Arch Linux it builds the package, and pacman asks before it installs
# anything. Elsewhere it puts the latest release into ~/.local, without root.
# Then it only says which packages are missing.
set -euo pipefail

readonly REPO=https://github.com/potoofu/asterism
readonly PKGBUILD=https://raw.githubusercontent.com/potoofu/asterism/main/packaging/aur/PKGBUILD
# The first one with all that the sandbox needs.
readonly BUBBLEWRAP=0.11

fail() {
  echo "$1" >&2
  exit 1
}

on_arch() {
  curl -fsSLO "$PKGBUILD"
  local new installed
  new=$(sed -n 's/^pkgver=//p' PKGBUILD)-$(sed -n 's/^pkgrel=//p' PKGBUILD)
  installed=$(pacman -Q asterism 2>/dev/null | cut -d ' ' -f 2) || true
  if [ "$installed" = "$new" ]; then
    echo "Asterism $new is already installed."
    return
  fi

  echo "Installing Asterism $new. Building it takes a few minutes."
  # The script itself may be coming through the standard input, so questions
  # have to be answered in the terminal.
  makepkg --syncdeps --install --clean </dev/tty
}

elsewhere() {
  [ "$(uname -m)" = x86_64 ] || fail "There are only builds for x86-64. See $REPO#from-source"
  curl -fsSLO "$REPO/releases/latest/download/sha256sums.txt"
  local archive
  archive=$(cut -d ' ' -f 3 sha256sums.txt)
  echo "Downloading $archive"
  curl -fsSLO "$REPO/releases/latest/download/$archive"
  sha256sum --check --quiet sha256sums.txt
  tar -xf "$archive"
  cd "${archive%.tar.gz}"

  check_needs
  local programs=(asterism asterism-gui)
  if [ -z "$(problems asterism-login)" ]; then
    programs+=(asterism-login)
  else
    echo "Without WebKitGTK 6.0 there is no login window for stores. You can log in with your browser."
  fi
  install -Dm755 -t ~/.local/bin "${programs[@]}"
  install -Dm644 -t ~/.local/share/applications ./*.desktop
  install -Dm644 -t ~/.local/share/icons/hicolor/scalable/apps ./*.svg

  echo "Installed $(./asterism --version) in ~/.local."
  command -v umu-run >/dev/null || echo "Windows games with Proton also need umu-launcher."
  case ":$PATH:" in
    *":$HOME/.local/bin:"*) ;;
    *) echo "~/.local/bin is not in your PATH yet. Add it, or log in again if your system does that." ;;
  esac
}

# What a program can't find on this system. Libraries that are too old lack
# some of its symbols.
problems() {
  ldd -r "$1" 2>&1 | grep -E 'not found|undefined symbol' || true
}

check_needs() {
  local missing version
  missing=$(problems asterism-gui)
  version=$(bwrap --version 2>/dev/null | cut -d ' ' -f 2) || true
  if [ "$(printf '%s\n' "$BUBBLEWRAP" "${version:-0}" | sort -V | head -n 1)" != "$BUBBLEWRAP" ]; then
    missing+="${missing:+$'\n'}bubblewrap $BUBBLEWRAP or newer (found: ${version:-none})"
  fi
  [ -n "$missing" ] || return 0

  echo "Nothing was installed, because something is missing or too old:"
  # A library that is too old can lack many symbols.
  head -n 8 <<<"$missing"
  echo
  echo "Asterism needs bubblewrap $BUBBLEWRAP, GTK 4.10 and libadwaita 1.5, or newer. WebKitGTK 6.0 is optional."
  local packages=""
  if command -v apt-get >/dev/null; then
    packages="apt install bubblewrap libadwaita-1-0 libwebkitgtk-6.0-4"
  elif command -v dnf >/dev/null; then
    packages="dnf install bubblewrap libadwaita webkitgtk6.0"
  elif command -v zypper >/dev/null; then
    packages="zypper install bubblewrap libadwaita-1-0 libwebkitgtk-6_0-4"
  fi
  [ -z "$packages" ] || echo "Try this, then run the script again: sudo $packages"
  fail "If they are installed but too old, your system needs a newer release first."
}

# Called at the very end, so that nothing runs if the download of this script
# is cut off.
main() {
  [ "$EUID" -ne 0 ] || fail "Run this as a normal user. It asks for your password if it needs it."

  # Not in /tmp, which is often in memory and may be too small.
  local cache="${XDG_CACHE_HOME:-$HOME/.cache}"
  mkdir -p "$cache"
  # Not local: it is still needed when the script ends.
  folder=$(mktemp -d "$cache/asterism-install.XXXXXX")
  trap 'rm -rf -- "$folder"' EXIT
  cd "$folder"

  if command -v pacman >/dev/null && command -v makepkg >/dev/null; then
    on_arch
  else
    elsewhere
  fi
}

main "$@"
