#!/usr/bin/env bash
# Compares the public interface with that of `trash` 5.4.2: nothing of it may be gone or
# changed. Both get the same name here, or every single thing would count as gone.
#
#   semver.sh [--target <target>] [--only-explicit-features --features <list>]
set -euo pipefail
cd "$(dirname "$0")/.."

old=$(mktemp -d)
trap 'rm -rf "$old"' EXIT
curl -sSfL --retry 5 --retry-all-errors -o "$old/trash.crate" https://static.crates.io/crates/trash/trash-5.4.2.crate
echo "9e1720ba5e47e99caccf9c4ffa27fff6721ef3739be724bca9f1cff22e6a4e79  $old/trash.crate" | sha256sum --check --quiet
tar -xzf "$old/trash.crate" -C "$old" --force-local
sed 's/^name = "trash"/name = "trash2"/' "$old/trash-5.4.2/Cargo.toml.orig" >"$old/trash-5.4.2/Cargo.toml"

cargo semver-checks --baseline-root "$old/trash-5.4.2" --release-type minor "$@"
