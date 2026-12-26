#!/usr/bin/env bash
# Tests no-machine.sh with what GitHub answered for runs of this repository, kept in
# no-machine/, and with what is made of that here. Nothing is asked or started: a `gh` of
# its own gives the answers and notes what was to be started again.
set -euo pipefail
cd "$(dirname "$0")"

work=$(cd "$(mktemp -d)" && pwd)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
cat >"$work/bin/gh" <<'FAKE'
#!/usr/bin/env bash
case "$*" in
  "api --method POST repos/o/r/actions/runs/$RUN/rerun-failed-jobs") touch "$WORK/started" ;;
  "api --paginate repos/o/r/actions/runs/$RUN/attempts/"*"/jobs?per_page=100") jq .jobs "$WORK/answer" ;;
  "api repos/o/r/actions/workflows/"*"/runs?branch="*"&per_page=1")
    jq '{workflow_runs: [{id: (.newest // .run.id)}]}' "$WORK/answer" ;;
  "api repos/o/r/actions/runs/$RUN") jq .run "$WORK/answer" ;;
  *) echo "not known here: $*" >&2; exit 1 ;;
esac
FAKE
chmod +x "$work/bin/gh"

failed=0
# try <what it is> <started again: yes|no> <run> [how its answer is changed]
try() {
  local what=$1 expected=$2 run=$3 started=no
  rm -f "$work/started"
  jq "${4:-.}" "no-machine/$run.json" >"$work/answer"
  if ! WORK=$work RUN=$run GITHUB_REPOSITORY=o/r PATH="$work/bin:$PATH" bash no-machine.sh "$run" >"$work/said" 2>&1; then
    started="broken off"
  elif [ -e "$work/started" ]; then
    started=yes
  fi
  if [ "$started" = "$expected" ]; then
    echo "ok: $what"
  else
    echo "FAILED: $what: started again: $started"
    cat "$work/said"
    failed=1
  fi
}

try "no machine for two jobs" yes 52005060998
try "no machine for one job, on main" yes 52007882627
try "two jobs failed" no 52008133206
try "a job of the release failed" no 52003578571
try "a newer run ended it before any job began" no 52006850187

mac='(.jobs.jobs[] | select(.name == "test • macos-latest"))'
try "no machine for one job, another failed" no 52005060998 \
  "$mac |= (.conclusion = \"failure\" | .runner_name = \"GitHub Actions 1\")"
try "no machine for one job, another was ended on its machine" no 52005060998 \
  "$mac.runner_name = \"GitHub Actions 1\""
try "no machine for one job, another ran too long" no 52005060998 "$mac.conclusion = \"timed_out\""
try "no machine for 'all checks' either" yes 52005060998 \
  '(.jobs.jobs[] | select(.name == "all checks")) |= (.conclusion = "cancelled" | .runner_name = null)'
try "only 'all checks' failed" no 52005060998 \
  '(.jobs.jobs[] | select(.conclusion == "cancelled")).conclusion = "success"'
try "the fourth attempt" yes 52005060998 '.run.run_attempt = 4'
try "the fifth attempt" no 52005060998 '.run.run_attempt = 5'
try "it runs again already" no 52005060998 '.run.status = "in_progress" | .run.conclusion = null'
try "there is a newer run" no 52005060998 '.newest = 1'

exit $failed
