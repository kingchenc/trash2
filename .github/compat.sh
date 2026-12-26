#!/usr/bin/env bash
# Whether a program written for `trash` 5.4.2 builds with trash2 when one line in its
# Cargo.toml is changed. compat/ is that program.
#
#   compat.sh [cargo's options, such as --target or --no-default-features --features portal]
set -euo pipefail
cd "$(dirname "$0")/.."

echo "with trash2:"
cargo check --manifest-path compat/Cargo.toml "$@"

# The same program with the old crate: it shows that compat/ asks for what was there.
echo "with trash 5.4.2:"
old=$(mktemp -d)
trap 'rm -rf "$old"' EXIT
cp -r compat/Cargo.toml compat/src "$old"
sed -i.bak 's/^trash = { package = "trash2", path = "..", /trash = { version = "=5.4.2", /' "$old/Cargo.toml"
grep -q '^trash = { version = "=5.4.2", ' "$old/Cargo.toml"
cargo check --manifest-path "$old/Cargo.toml" "$@"
