#!/usr/bin/env bash
# Runs the tests and says how many ran. A test that finds it cannot run here says
# "skipped: ..." and passes; on GitHub's machines all of them can, so there it is a fault.
#
#   test.sh [cargo's options]
set -euo pipefail
cd "$(dirname "$0")/.."

said=$(mktemp)
trap 'rm -f "$said"' EXIT
cargo test --color never "$@" -- --show-output 2>&1 | tee "$said"

awk '/^test result:/ { passed += $4; ignored += $8 } END { print "tests: " passed " passed, " ignored " ignored" }' "$said"
if [ -n "${GITHUB_ACTIONS:-}" ] && grep '^skipp' "$said"; then
  echo "these did not run" >&2
  exit 1
fi
