#!/usr/bin/env bash
# Puts a finished program into the job's PATH, one that would take minutes to build:
#
#   tool.sh cargo-deny | cargo-semver-checks | cross
#
# It is fetched from its own release and must have the checksum below. For a newer version
# its lines are changed: the version, and what the release says of its files.
set -euo pipefail

case "$1 $RUNNER_OS $RUNNER_ARCH" in
  "cargo-deny Linux X64")
    from=EmbarkStudios/cargo-deny/releases/download/0.22.3
    file=cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz
    sum=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c ;;
  "cargo-semver-checks Linux X64")
    from=obi1kenobi/cargo-semver-checks/releases/download/v0.52.0
    file=cargo-semver-checks-x86_64-unknown-linux-musl.tar.gz
    sum=4fc67b86b97db25d0bb8b0b0b90210cdf59289c19af5b2ab75e1f6b6c2afc771 ;;
  "cross Linux X64")
    from=cross-rs/cross/releases/download/v0.2.5
    file=cross-x86_64-unknown-linux-musl.tar.gz
    sum=a486cefa6cb486971b97be321ea9dfc2e90c1979550295314a368f53fab6d588 ;;
  *)
    echo "no finished $1 is known here for $RUNNER_OS $RUNNER_ARCH" >&2
    exit 1 ;;
esac

to=$RUNNER_TEMP/tools/$1
mkdir -p "$to"
cd "$to"
curl -sSfL --retry 5 --retry-all-errors -o "$file" "https://github.com/$from/$file"
echo "$sum  $file" | sha256sum --check
tar -xzf "$file"
rm "$file"
program=$(find "$to" -type f -name "$1" -print -quit)
"$program" --version
dirname "$program" >>"$GITHUB_PATH"
