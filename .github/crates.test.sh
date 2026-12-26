#!/usr/bin/env bash
# Tests crates.sh with a crates.io of its own: a `curl` that gives the answers written here,
# one after the other, and a `cargo` that only notes that it was to publish.
set -euo pipefail
cd "$(dirname "$0")/.."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
real=$(command -v cargo)
version=$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[0].version' | tr -d '\r')

cat >"$work/bin/curl" <<'FAKE'
#!/usr/bin/env bash
number=$(($(cat "$WORK/asked") + 1))
echo "$number" >"$WORK/asked"
if [ ! -e "$WORK/answer.$number" ]; then echo "no way there" >&2; printf '\n000'; exit 6; fi
cat "$WORK/answer.$number"
FAKE
cat >"$work/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
if [ "$1" = publish ]; then echo "$*" >>"$WORK/published"; else exec "$REAL_CARGO" "$@"; fi
FAKE
printf '#!/bin/sh\n' >"$work/bin/sleep"
chmod +x "$work/bin/"*

echo "the packed crate" >"$work/packed.crate"
sum=$(sha256sum <"$work/packed.crate")
sum=${sum%% *}
line() { printf '{"name":"%s","vers":"%s","deps":[],"cksum":"%s","features":{},"yanked":false}\n' "${3:-trash2}" "$1" "$2"; }

failed=0
# try <what it is> <publishes: yes|no> <ends well: yes|no> <crates.sh's words> [answer]...
try() {
  local what=$1 publishes=$2 well=$3 words=$4 number=0 did=no ended=yes
  shift 4
  rm -f "$work"/answer.* "$work/published"
  echo 0 >"$work/asked"
  for answer in "$@"; do
    number=$((number + 1))
    printf '%s' "$answer" >"$work/answer.$number"
  done
  # shellcheck disable=SC2086
  WORK=$work REAL_CARGO=$real CRATE=$work/packed.crate PATH="$work/bin:$PATH" \
    bash .github/crates.sh $words >"$work/said" 2>&1 || ended=no
  if [ -e "$work/published" ]; then did=yes; fi
  if [ "$did/$ended" = "$publishes/$well" ]; then
    echo "ok: $what"
  else
    echo "FAILED: $what: published: $did, ended well: $ended"
    cat "$work/said"
    failed=1
  fi
}

ours=$(line "$version" "$sum")
older=$(line 0.0.1 0000)
now="publish v$version"
try "there already" no yes "$now" "$older"$'\n'"$ours"$'\n200'
try "there already, another file" no no "$now" "$(line "$version" 1234)"$'\n200'
try "the package is not there" yes yes "$now" $'not found\n404' "$ours"$'\n200'
try "only an older version is there" yes yes "$now" "$older"$'\n200' "$older"$'\n'"$ours"$'\n200'
try "only a version that begins alike is there" yes yes "$now" "$(line "$version-rc.1" "$sum")"$'\n200' "$ours"$'\n200'
try "the index needs a while to show it" yes yes "$now" $'\n404' $'\n404' "$older"$'\n200' "$ours"$'\n200'
try "it never shows" yes no "$now" $'\n404' $'\n404' $'\n404' $'\n404' $'\n404' $'\n404'
try "the index is broken: an error" no no "$now" $'oops\n500'
try "the index is broken: a page" no no "$now" $'<html>all is well</html>\n200'
try "the index is broken: nothing" no no "$now" $'\n200'
try "the index is broken: another package" no no "$now" "$(line "$version" "$sum" other)"$'\n200'
try "the index is broken: half a line" no no "$now" "${ours:0:40}"$'\n200'
try "no way to the index" no no "$now"
try "the tag of another version" no no "publish v0.0.1" $'\n404'
try "a tag without its v" no no "publish $version" $'\n404'
try "no tag" no no "publish" $'\n404'
try "the right tag" no yes "tag v$version"
try "a wrong tag" no no "tag v$version.1"

notes=$(bash .github/crates.sh notes)
if [ -z "$notes" ] || awk '/^```/ { code = !code } !code' <<<"$notes" | grep -E '^##? '; then
  echo "FAILED: the notes are not the part of $version alone:"
  echo "$notes"
  failed=1
else
  echo "ok: the notes"
fi
exit "$failed"
