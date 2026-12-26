#!/usr/bin/env bash
# Builds the program trash2 as people get it, tests that very file, and packs it into dist/
# with the licences of all that is in it:
#
#   program.sh <target>...
#
# With LOCKED=--locked only by what is in Cargo.lock.
set -euo pipefail
cd "$(dirname "$0")/.."

export CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_STRIP=symbols
# It runs on a Windows without the Visual C++ runtime too.
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-feature=+crt-static"

metadata=$(cargo metadata --format-version 1)
version=$(jq -r '.packages[] | select(.name == "trash2-cli") | .version' <<<"$metadata" | tr -d '\r')
target_folder=$(jq -r .target_directory <<<"$metadata" | tr -d '\r')
mkdir -p dist

# The licence files of every package that is built into the program for a target.
licences() {
  local package folder files
  cargo tree -p trash2-cli --target "$1" -e normal,no-proc-macro --prefix none --format '{p}' |
    tr -d '\r' | cut -d ' ' -f 1,2 | sort -u | while read -r package release; do
    case $package in trash2 | trash2-cli) continue ;; esac
    folder=$(jq -r --arg name "$package" --arg version "${release#v}" \
      '.packages[] | select(.name == $name and .version == $version) | .manifest_path' <<<"$metadata" | tr -d '\r')
    folder=$(dirname "${folder//\\//}")
    files=$(find "$folder" -maxdepth 1 -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'unlicense*' \) | sort)
    if [ -z "$files" ]; then
      # Some packages leave the file out. What they say of their licence is what there is.
      jq -r --arg name "$package" --arg version "${release#v}" '.packages[]
        | select(.name == $name and .version == $version)
        | "==== \(.name) \(.version): \(.license), by \(.authors | join(", ")), \(.repository)\n"' <<<"$metadata"
      continue
    fi
    while read -r file; do
      printf '==== %s %s: %s\n\n' "$package" "${release#v}" "$(basename "$file")"
      cat "$file"
      echo
    done <<<"$files"
  done
}

for target in "$@"; do
  echo "== $target"
  rustup target add "$target"
  cargo test ${LOCKED:-} --release -p trash2-cli --target "$target"
  cargo build ${LOCKED:-} --release -p trash2-cli --target "$target"

  name=trash2-$version-$target
  rm -rf "dist/$name"
  mkdir "dist/$name"
  cp cli/README.md LICENSE.txt "dist/$name/"
  licences "$target" >"dist/$name/LICENSES-OF-DEPENDENCIES.txt"
  test -s "dist/$name/LICENSES-OF-DEPENDENCIES.txt"
  if [[ $target == *windows* ]]; then
    cp "$target_folder/$target/release/trash2.exe" "dist/$name/"
    archive=$name.zip
    # That of Windows can write a zip; the one of Git Bash cannot.
    (cd dist && "$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -a -c -f "$archive" "$name")
  else
    cp "$target_folder/$target/release/trash2" "dist/$name/"
    archive=$name.tar.gz
    tar -czf "dist/$archive" -C dist "$name"
  fi
  rm -r "dist/$name"
  ls -l "dist/$archive"
done
