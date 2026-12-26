#!/usr/bin/env bash
# The packages for crates.io: the library trash2 and the program trash2-cli, of one version.
#
#   crates.sh check          look them over and build each from its package alone
#   crates.sh tag <tag>      whether the tag is that of this version
#   crates.sh notes          what the changelog says of this version
#   crates.sh publish <tag>  publish what crates.io does not have yet, and compare each with
#                            what `check` built (or with the files in the folder $CRATES)
#
# A published version can never be changed or taken back. So `check` comes first, and
# `publish` passes over what is there already: it can be run again.
set -euo pipefail
cd "$(dirname "$0")/.."

# In this order: the program needs the library to be there.
names=(trash2 trash2-cli)
versions=$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[].version' | tr -d '\r' | sort -u)
version=${versions%%$'\n'*}
if [ "$version" != "$versions" ]; then
  echo "the packages are not of one version:" $versions >&2
  exit 1
fi

# The checksum crates.io has for this version of a package, or nothing where it does not have
# it. Any answer but yes or no ends the script: it is not taken for a no.
published() {
  local answer name=$1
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
    echo "the tag is '$1', the packages are $version" >&2
    exit 1
  fi
}

case ${1:-} in
  check)
    for name in "${names[@]}"; do cargo package --list -p "$name"; done
    # Together: the program is built with the library as it is packed here.
    cargo package "${names[@]/#/-p}"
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
    for name in "${names[@]}"; do
      there=$(published "$name")
      if [ -n "$there" ]; then
        echo "$name $version is there already"
      else
        # Built from its package by `check` before; not again beside the key.
        cargo publish -p "$name" --no-verify
        # The index can be some seconds behind.
        for pause in 0 5 10 20 40; do
          sleep "$pause"
          there=$(published "$name")
          if [ -n "$there" ]; then break; fi
        done
      fi
      # What was built and what people get have to be the same file.
      file=${CRATES:-target/package}/$name-$version.crate
      have=$(sha256sum <"$file")
      if [ "${have%% *}" != "$there" ]; then
        echo "crates.io has the checksum '$there', $file has '${have%% *}'" >&2
        exit 1
      fi
    done
    ;;
  *)
    echo "usage: crates.sh check | tag <tag> | notes | publish <tag>" >&2
    exit 2
    ;;
esac
