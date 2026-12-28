#!/bin/sh
# Collects the license texts of all Rust libraries that are built into the
# programs. They have to come with the finished programs.
#   packaging/licenses.sh <folder>
set -eu
out=$1
mkdir -p "$out"
cargo metadata --locked --format-version 1 --filter-platform x86_64-unknown-linux-gnu |
  jq -r '.packages[] | select(.source) | [.name, .version, .license // "see files", .manifest_path] | @tsv' |
  sort |
  while IFS="$(printf '\t')" read -r name version license manifest; do
    echo "$name $version: $license" >> "$out/LIBRARIES.txt"
    find "$(dirname "$manifest")" -maxdepth 1 -type f \
      \( -iname 'license*' -o -iname 'licence*' -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' \) |
      while read -r file; do
        mkdir -p "$out/$name-$version"
        cp "$file" "$out/$name-$version/"
      done
  done
