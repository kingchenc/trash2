#!/usr/bin/env bash
# Installs the program with Homebrew as people do, and puts a file into the bin with it:
#
#   homebrew.sh dist/trash2-<version>-<target>.tar.gz   what program.sh has just built here
#   homebrew.sh                                         Formula/trash2.rb, from its release
set -euo pipefail
cd "$(dirname "$0")/.."

export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ENV_HINTS=1
work=$(mktemp -d)
tap=kingchenc/trash2-try
trap 'brew uninstall --force trash2 >/dev/null 2>&1; brew untap $tap >/dev/null 2>&1; rm -rf "$work"' EXIT

if [ $# = 1 ]; then
  file=${1##*/}
  version=${file#trash2-}
  version=${version%%-*}
  (cd "$(dirname "$1")" && shasum -a 256 "$file") >"$work/SHA256SUMS"
  TRY_OUT=1 bash .github/formula.sh write "$version" "$work/SHA256SUMS" "file://$PWD/$(dirname "$1")" >"$work/trash2.rb"
else
  cp Formula/trash2.rb "$work/"
fi

# Homebrew installs from a tap alone.
brew tap-new --no-git "$tap" >/dev/null
cp "$work/trash2.rb" "$(brew --repository "$tap")/Formula/"
brew style "$tap/trash2"
# Its whole name also says that this formula is trusted: without that Homebrew takes none.
brew install "$tap/trash2"
brew audit --formula "$tap/trash2"
brew test "$tap/trash2"

program=$(brew --prefix)/bin/trash2
name=brewed-$$
echo content >"$name"
"$program" "$name"
test ! -e "$name"
if [ "$(uname)" = Darwin ]; then
  test "$(cat ~/.Trash/"$name")" = content
  rm ~/.Trash/"$name"
else
  "$program" --purge --yes "$name"
fi
echo "Homebrew: installed, tested, and a file went into the bin"
