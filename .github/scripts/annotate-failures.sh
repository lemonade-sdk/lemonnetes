#!/usr/bin/env bash
# Sourced by CI's steps with the step's name: when a command fails the step, the step's name, the command, and the
# last 40 lines the step printed show on the run's page, which anyone can read without signing in, unlike the log.
# In a composite action's step, it also notes there how long the step took, since the API times the action only as
# a whole.

annotated_step=${1:?usage: source annotate-failures.sh "the step's name"}
annotated_output=$(mktemp)
exec > >(tee "$annotated_output") 2>&1

# Absolute, since CI sources this by its relative path, and a step may change folders before it fails.
annotated_scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

annotate_failure() {
  local status=$? command=$BASH_COMMAND
  # tee may still be writing the step's last lines: without the wait, 5 of 300 local runs lost the last one.
  sleep 0.2
  tail -n 40 "$annotated_output" |
    bash "$annotated_scripts/annotate.sh" error "$annotated_step failed" "$command exited with $status; the step's output ended:"
}

set -E
trap annotate_failure ERR
if [ -n "${GITHUB_ACTION_PATH:-}" ]; then
  trap 'echo "::notice title=timing::$annotated_step took $SECONDS s"' EXIT
fi
