#!/usr/bin/env bash
# Tests crates.sh with a crates.io of its own: a `curl` that gives the answers written here,
# one after the other, and a `cargo` that only notes what it was to publish.
set -euo pipefail
cd "$(dirname "$0")/.."

work=$(cd "$(mktemp -d)" && pwd)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin" "$work/crates"
real=$(command -v cargo)
version=$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[0].version' | tr -d '\r')

cat >"$work/bin/curl" <<'FAKE'
#!/usr/bin/env bash
name=${!#}
name=${name##*/}
number=$(($(cat "$WORK/asked.$name" 2>/dev/null || echo 0) + 1))
echo "$number" >"$WORK/asked.$name"
if [ ! -e "$WORK/answer.$name.$number" ]; then echo "no way there" >&2; printf '\n000'; exit 6; fi
cat "$WORK/answer.$name.$number"
FAKE
cat >"$work/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
if [ "$1" = publish ]; then echo "$3" >>"$WORK/published"; else exec "$REAL_CARGO" "$@"; fi
FAKE
printf '#!/bin/sh\n' >"$work/bin/sleep"
chmod +x "$work/bin/"*

line() { printf '{"name":"%s","vers":"%s","deps":[],"cksum":"%s","features":{},"yanked":false}\n' "$1" "$2" "$3"; }
sum_of() {
  local sum
  sum=$(sha256sum <"$work/crates/$1-$version.crate")
  echo "${sum%% *}"
}
for name in trash2 trash2-cli; do echo "the packed crate of $name" >"$work/crates/$name-$version.crate"; done
sum=$(sum_of trash2)

failed=0
# try <what it is> <what it publishes, or nothing> <ends well: yes|no> <crates.sh's words> \
#   [answer for the library]... [-- [answer for the program]...]
# Without the last, the program is there already.
try() {
  local what=$1 publishes=$2 well=$3 words=$4 name=trash2 number=0 did="" ended=yes
  shift 4
  rm -f "$work"/answer.* "$work"/asked.* "$work/published"
  printf '%s' "$program"$'\n200' >"$work/answer.trash2-cli.1"
  for answer in "$@"; do
    if [ "$answer" = -- ]; then
      name=trash2-cli number=0
      rm "$work/answer.trash2-cli.1"
      continue
    fi
    number=$((number + 1))
    printf '%s' "$answer" >"$work/answer.$name.$number"
  done
  # shellcheck disable=SC2086
  WORK=$work REAL_CARGO=$real CRATES=$work/crates PATH="$work/bin:$PATH" \
    bash .github/crates.sh $words >"$work/said" 2>&1 || ended=no
  if [ -e "$work/published" ]; then did=$(tr '\n' ' ' <"$work/published"); did=${did% }; fi
  if [ "$did/$ended" = "$publishes/$well" ]; then
    echo "ok: $what"
  else
    echo "FAILED: $what: published: '$did', ended well: $ended"
    cat "$work/said"
    failed=1
  fi
}

ours=$(line trash2 "$version" "$sum")
older=$(line trash2 0.0.1 0000)
program=$(line trash2-cli "$version" "$(sum_of trash2-cli)")
now="publish v$version"
nothing=$'not found\n404'
try "both there already" "" yes "$now" "$older"$'\n'"$ours"$'\n200'
try "there already, another file" "" no "$now" "$(line trash2 "$version" 1234)"$'\n200'
try "neither package is there" "trash2 trash2-cli" yes "$now" "$nothing" "$ours"$'\n200' -- "$nothing" "$program"$'\n200'
try "it broke off after the library" trash2-cli yes "$now" "$ours"$'\n200' -- "$nothing" "$program"$'\n200'
try "the program is there already, another file" "" no "$now" "$ours"$'\n200' -- "$(line trash2-cli "$version" 1234)"$'\n200'
try "the index is broken for the program" "" no "$now" "$ours"$'\n200' -- $'oops\n500'
try "only an older version is there" trash2 yes "$now" "$older"$'\n200' "$older"$'\n'"$ours"$'\n200'
try "only a version that begins alike is there" trash2 yes "$now" "$(line trash2 "$version-rc.1" "$sum")"$'\n200' "$ours"$'\n200'
try "the index needs a while to show it" trash2 yes "$now" $'\n404' $'\n404' "$older"$'\n200' "$ours"$'\n200'
try "it never shows: the program waits" trash2 no "$now" $'\n404' $'\n404' $'\n404' $'\n404' $'\n404' $'\n404' -- "$nothing"
try "the index is broken: an error" "" no "$now" $'oops\n500'
try "the index is broken: a page" "" no "$now" $'<html>all is well</html>\n200'
try "the index is broken: nothing" "" no "$now" $'\n200'
try "the index is broken: another package" "" no "$now" "$(line other "$version" "$sum")"$'\n200'
try "the index is broken: half a line" "" no "$now" "${ours:0:40}"$'\n200'
try "no way to the index" "" no "$now"
try "the tag of another version" "" no "publish v0.0.1" "$nothing"
try "a tag without its v" "" no "publish $version" "$nothing"
try "no tag" "" no "publish" "$nothing"
try "the right tag" "" yes "tag v$version"
try "a wrong tag" "" no "tag v$version.1"

notes=$(bash .github/crates.sh notes)
if [ -z "$notes" ] || awk '/^```/ { code = !code } !code' <<<"$notes" | grep -E '^##? '; then
  echo "FAILED: the notes are not the part of $version alone:"
  echo "$notes"
  failed=1
else
  echo "ok: the notes"
fi
exit "$failed"
