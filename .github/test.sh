#!/usr/bin/env bash
# Runs the tests and says how many ran. They have to leave the trash and this folder as
# they were: what lies there before and after is compared, without the help of this crate.
#
# A test that finds it cannot run here says "skipped: ..." and passes; on GitHub's machines
# all of them can, so there it is a fault.
#
#   test.sh [cargo's options]
set -euo pipefail
cd "$(dirname "$0")/.."

what_lies_there() {
  echo "in the trash:"
  case $(uname) in
    # Finder keeps the look of its window in .DS_Store: that is no item, and no test's.
    Darwin) find ~/.Trash -mindepth 1 -maxdepth 1 ! -name .DS_Store ;;
    Linux)
      # The home trash and that of every mount.
      { echo "${XDG_DATA_HOME:-$HOME/.local/share}/Trash"
        findmnt --noheadings --raw --output TARGET | sort -u | while read -r mount; do
          printf '%b\n' "$mount/.Trash/$(id -u)" "$mount/.Trash-$(id -u)"
        done
      } | while read -r trash; do
        for part in files info; do
          if [ -d "$trash/$part" ]; then find "$trash/$part" -mindepth 1 -maxdepth 1; fi
        done
      done ;;
    # 10 is the recycle bin.
    *) powershell.exe -NoProfile -NonInteractive -Command \
      '[Console]::OutputEncoding = [Text.Encoding]::UTF8; (New-Object -ComObject Shell.Application).NameSpace(10).Items() | ForEach-Object Path' ;;
  esac | sort
  echo "in this folder:"
  git status --porcelain --ignored | grep -vE '^!! (.*/)?(target/|Cargo.lock)$' || true
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
what_lies_there >"$work/before"

passed=true
cargo test --color never "$@" -- --show-output 2>&1 | tee "$work/said" || passed=false

what_lies_there >"$work/after"
echo "in the trash and this folder: $(($(wc -l <"$work/before") - 2)) things before, $(($(wc -l <"$work/after") - 2)) after"
if ! diff -U 0 "$work/before" "$work/after"; then
  echo "the tests did not leave them as they were" >&2
  passed=false
fi

awk '/^test result:/ { passed += $4; ignored += $8 } END { print "tests: " passed " passed, " ignored " ignored" }' "$work/said"
if [ -n "${GITHUB_ACTIONS:-}" ] && grep '^skipp' "$work/said"; then
  echo "these did not run" >&2
  passed=false
fi
$passed
