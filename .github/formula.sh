#!/usr/bin/env bash
# The formula for Homebrew, Formula/trash2.rb. It holds the checksums of the finished programs,
# which are only there once the release is. So it is brought up after each release, by whoever
# may open a request here, with this one command:
#
#   formula.sh update v5.8.0
#
# That looks the files of the release over (each has to be built by the release workflow of this
# repository, for this tag), writes the formula on a branch of its own beside main, and opens
# the request for it. The checks install it on a Mac. Run again, it does nothing twice.
#
#   formula.sh write <version> <SHA256SUMS> <where the files are>    only writes it, to stdout
set -euo pipefail
cd "$(dirname "$0")/.."

repository=kingchenc/trash2

write() {
  local version=$1 sums=$2 from=$3
  # One system: its programs for ARM and Intel.
  system() {
    local target file sum
    for target in "arm $1" "intel $2"; do
      file=trash2-$version-${target#* }.tar.gz
      sum=$(awk -v file="$file" '$2 == file || $2 == "*" file { print $1 }' "$sums")
      # A Mac tries out its own two alone, before there is a release.
      if [ -z "$sum" ] && [ -n "${TRY_OUT:-}" ]; then continue; fi
      if ! [[ $sum =~ ^[0-9a-f]{64}$ ]]; then
        echo "$sums has no checksum for $file" >&2
        return 1
      fi
      printf '    on_%s do\n      url "%s/%s"\n      sha256 "%s"\n    end\n' "${target%% *}" "$from" "$file" "$sum"
    done
  }
  local mac linux
  mac=$(system aarch64-apple-darwin x86_64-apple-darwin)
  linux=$(system aarch64-unknown-linux-musl x86_64-unknown-linux-musl)
  cat <<RUBY
# Written by .github/formula.sh: not to be changed by hand.
class Trash2 < Formula
  desc "Put files into the recycle bin instead of deleting them"
  homepage "https://github.com/$repository"
  license "MIT"
RUBY
  if [ -n "$mac" ]; then printf '\n  on_macos do\n%s\n  end\n' "$mac"; fi
  if [ -n "$linux" ]; then printf '\n  on_linux do\n%s\n  end\n' "$linux"; fi
  cat <<'RUBY'

  def install
    bin.install "trash2"
    doc.install "README.md", "LICENSES-OF-DEPENDENCIES.txt"
  end

  test do
    assert_equal "trash2 #{version}", shell_output("#{bin}/trash2 --version").strip
    assert_match "there is no such file", shell_output("#{bin}/trash2 missing 2>&1", 1)
  end
end
RUBY
}

update() {
  local tag=$1 version=${1#v} branch=homebrew-${1#v} work file
  if ! [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "a tag is wanted, as v5.8.0, not '$tag'" >&2
    exit 2
  fi
  if [ "$(gh release view "$tag" --repo "$repository" --json isDraft --jq .isDraft)" != false ]; then
    echo "the release $tag is not out yet" >&2
    exit 1
  fi
  work=$(mktemp -d)
  # shellcheck disable=SC2064
  trap "git worktree remove --force '$work/main' >/dev/null 2>&1 || true; rm -rf '$work'" EXIT

  mkdir "$work/files"
  gh release download "$tag" --repo "$repository" --dir "$work/files" --pattern SHA256SUMS --pattern '*.tar.gz'
  (cd "$work/files" && sha256sum --check --ignore-missing --strict SHA256SUMS)
  for file in "$work/files"/*.tar.gz; do
    gh attestation verify "$file" --repo "$repository" --source-ref "refs/tags/$tag" \
      --signer-workflow "$repository/.github/workflows/release.yml" >/dev/null
    echo "built by the release of $tag: ${file##*/}"
  done

  git fetch --quiet origin main
  git worktree add --quiet --detach "$work/main" origin/main
  mkdir -p "$work/main/Formula"
  write "$version" "$work/files/SHA256SUMS" "https://github.com/$repository/releases/download/$tag" \
    >"$work/main/Formula/trash2.rb"
  cd "$work/main"
  git add Formula/trash2.rb
  if git diff --cached --quiet; then
    echo "the formula on main is that of $version already"
    return
  fi
  if git ls-remote --exit-code --heads origin "$branch" >/dev/null; then
    echo "the branch $branch is there already: see its request"
    return
  fi
  git commit --quiet -m "Homebrew: trash2 $version"
  git push --quiet origin "HEAD:refs/heads/$branch"
  gh pr create --repo "$repository" --base main --head "$branch" --title "Homebrew: trash2 $version" \
    --body "The formula for the programs of the release $tag, with their checksums. The check on macOS installs it."
}

case ${1:-} in
  write) write "$2" "$3" "$4" ;;
  update) update "${2:-}" ;;
  *)
    echo "usage: formula.sh update <tag> | write <version> <SHA256SUMS> <where the files are>" >&2
    exit 2
    ;;
esac
