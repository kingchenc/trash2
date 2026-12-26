#!/usr/bin/env bash
# GitHub gives a job up when no machine takes it within 15 minutes, and the run is red
# though nothing of that job ran. This starts such jobs again, and only them: a run in
# which anything really failed stays as it is.
#
#   no-machine.sh <run>
set -euo pipefail

most_attempts=5
api=repos/$GITHUB_REPOSITORY/actions

# read_from <jq filter> <what gh is asked>...
read_from() {
  local filter=$1
  shift
  gh api "$@" | jq -r "$filter" | tr -d '\r'
}

run=$(read_from '"\(.status) \(.conclusion) \(.run_attempt) \(.workflow_id) \(.event) \(.head_branch | @uri)"' "$api/runs/$1")
read -r status conclusion attempt workflow event branch <<<"$run"
# A run that a newer one or somebody ended is "cancelled", and its jobs may look the same.
if [ "$status $conclusion" != "completed failure" ]; then
  echo "it is $status, $conclusion: nothing to do"
  exit
fi

# "all checks" of ci.yml is red whenever another job is: it says nothing of its own.
jobs=$(read_from '.jobs[] | select(.conclusion != "success" and .conclusion != "skipped")
  | if .conclusion == "cancelled" and (.runner_name // "") == "" then "no machine: \(.name)"
    elif .name == "all checks" then empty
    else "\(.conclusion): \(.name)" end' --paginate "$api/runs/$1/attempts/$attempt/jobs?per_page=100")
echo "$jobs"
if [ -z "$jobs" ] || grep -qv '^no machine: ' <<<"$jobs"; then
  echo "that is no lack of machines: it stays red"
  exit
fi

if [ "$attempt" -ge "$most_attempts" ]; then
  echo "tried $attempt times: that is enough"
  exit
fi
# Started again, it would end the newer one: see `concurrency` in ci.yml.
newest=$(read_from '.workflow_runs[0].id' "$api/workflows/$workflow/runs?branch=$branch&event=$event&per_page=1")
if [ "$newest" != "$1" ]; then
  echo "there is a newer run: $newest"
  exit
fi
gh api --method POST "$api/runs/$1/rerun-failed-jobs" >/dev/null
echo "started again"
