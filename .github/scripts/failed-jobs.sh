#!/usr/bin/env bash
# Prints, as a JSON array, each job of a run's attempt that failed, timed out, or was cancelled: its name, link,
# conclusion, and up to three causes, each a failure annotation's title and last line, which holds the cause where
# annotate-failures.sh's first line holds its command. The runner's own "Process completed with exit code" counts only
# when the job has nothing else. Needs GH_REPO, and a token that reads the run's jobs and their check runs.
set -euo pipefail

usage='usage: failed-jobs.sh RUN ATTEMPT'
run=${1:?$usage}
attempt=${2:?$usage}
scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
jobs=$(mktemp)
annotations=$(mktemp)
trap 'rm -f "$jobs" "$annotations"' EXIT

# Read whole before it's used, so a retry after a partial read doesn't list a job twice.
bash "$scripts/retry.sh" gh api "repos/$GH_REPO/actions/runs/$run/attempts/$attempt/jobs?per_page=100" --paginate \
  --jq '.jobs[] | select(.conclusion == "failure" or .conclusion == "timed_out" or .conclusion == "cancelled")' > "$jobs"
while read -r check; do
  bash "$scripts/retry.sh" gh api "repos/${check#*/repos/}/annotations?per_page=100" ||
    echo '[{"annotation_level": "failure", "title": "", "message": "(its annotations could not be read)"}]'
done < <(jq -r '.check_run_url' "$jobs") | jq -s '.' > "$annotations"
jq -s --slurpfile annotations "$annotations" '[to_entries[] | .key as $i | .value | .conclusion as $conclusion
  | {name, url: .html_url, conclusion, causes: ([$annotations[0][$i][] | select(.annotation_level == "failure")
    | (.message | split("\n") | map(select(test("\\S"))) | last // "") as $line
    | if (.title // "") != "" then "\(.title): \($line)" else $line end | .[0:200]] | unique
    | map(select(test("^Process completed with exit code") | not)) as $named
    | if $named != [] then $named[:3] elif . != [] then . else [$conclusion] end)}]' "$jobs"
