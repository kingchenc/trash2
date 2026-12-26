#!/usr/bin/env bash
# The package for crates.io.
#
#   crates.sh check          look it over and build it from the package alone
#   crates.sh tag <tag>      whether the tag is that of this version
#   crates.sh notes          what the changelog says of this version
#   crates.sh publish <tag>  publish it, if crates.io does not have it yet, and compare it
#                            with what `check` built (or with the file $CRATE)
#
# A published version can never be changed or taken back. So `check` comes first, and
# `publish` passes over what is there already: it can be run again.
set -euo pipefail
cd "$(dirname "$0")/.."

name=trash2
version=$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[0].version' | tr -d '\r')

# The checksum crates.io has for this version, or nothing where it does not have it. Any
# answer but yes or no ends the script: it is not taken for a no.
published() {
  local answer
  answer=$(curl -sS --retry 3 -w '\n%{http_code}' "https://index.crates.io/tr/as/$name") || true
  case ${answer##*$'\n'} in
    # Every line has to be a version of this package, or it is not the index that answered.
    200)
      jq -rs --arg name "$name" --arg version "$version" '
        if length > 0 and all(.[]; .name == $name and (.vers | type) == "string" and (.cksum | type) == "string")
        then map(select(.vers == $version) | .cksum) | join(" ")
        else error("this is no index") end' <<<"${answer%$'\n'*}" | tr -d '\r'
      ;;
    404) ;;
    *)
      echo "crates.io's index: $answer" >&2
      return 1
      ;;
  esac
}

is_this_version() {
  if [ "$1" != "v$version" ]; then
    echo "the tag is '$1', the package is $version" >&2
    exit 1
  fi
}

case ${1:-} in
  check)
    cargo package --list
    cargo package
    ;;
  tag)
    is_this_version "${2:-}"
    ;;
  notes)
    # From the heading of the version, `## 5.5.0` or `## 5.5.0 (2026-12-31)`, to the next of its rank.
    notes=$(awk -v version="$version" '
      /^```/ { code = !code }
      !code && /^##? / { mine = ($1 == "##" && $2 == version); if (mine) next }
      mine' CHANGELOG.md | sed '/./,$!d')
    if [ -z "$notes" ]; then
      echo "CHANGELOG.md says nothing of $version" >&2
      exit 1
    fi
    echo "$notes"
    ;;
  publish)
    is_this_version "${2:-}"
    there=$(published)
    if [ -n "$there" ]; then
      echo "$name $version is there already"
    else
      # Built from its package by `check` before; not again beside the key.
      cargo publish --no-verify
      # The index can be some seconds behind.
      for pause in 0 5 10 20 40; do
        sleep "$pause"
        there=$(published)
        if [ -n "$there" ]; then break; fi
      done
    fi
    # What was built and what people get have to be the same file.
    file=${CRATE:-target/package/$name-$version.crate}
    have=$(sha256sum <"$file")
    if [ "${have%% *}" != "$there" ]; then
      echo "crates.io has the checksum '$there', $file has '${have%% *}'" >&2
      exit 1
    fi
    ;;
  *)
    echo "usage: crates.sh check | tag <tag> | notes | publish <tag>" >&2
    exit 2
    ;;
esac
