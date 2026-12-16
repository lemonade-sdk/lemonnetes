#!/usr/bin/env bash
# Sourced by CI's steps: the command that fails a step, and the last lines the step printed, show on the run's
# page, which anyone can read without signing in, unlike the log. Given a part's name, it also notes there how
# long the step took, since the API times a composite action only as a whole.

annotated_output=$(mktemp)
exec > >(tee "$annotated_output") 2>&1

# Absolute, since CI sources this by its relative path, and a step may change folders before it fails.
annotated_scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# Masks what tests/conftest.py's annotate masks, lines naming a credential as redact-credentials.sh does, and,
# since a line cut at 300 characters can end inside a key, any part of a key: whatever follows l8s- or l8s_, any
# run of 8 hex digits, and what follows a bearer or an api_key.
annotate_mask() {
  bash "$annotated_scripts/redact-credentials.sh" |
    sed -E "s/l8s[-_][^[:space:]'\"]*/<redacted>/g
      s/([Bb][Ee][Aa][Rr][Ee][Rr])[[:space:]]+[^[:space:]]+/\\1 <redacted>/g
      s/([Aa][Pp][Ii][-_]?[Kk][Ee][Yy][\"']?[[:space:]]*[:=][[:space:]]*[\"']?)[^\"'[:space:],}]+/\\1<redacted>/g
      s/[0-9a-fA-F]{8,}/<redacted>/g"
}

annotate_failure() {
  local status=$? command=$BASH_COMMAND
  # tee may still be writing the step's last lines.
  sleep 0.2
  command="$command exited with $status; the step's output ended:"$'\n'$(tail -n 20 "$annotated_output" | cut -c 1-300)
  command=$(annotate_mask <<< "$command")
  command=${command//%/%25}
  command=${command//$'\r'/%0D}
  command=${command//$'\n'/%0A}
  # On a line of its own, since the failed command's output may end without a newline.
  printf '\n::error title=Step failed::%s\n' "${command:0:6000}"
}

set -E
trap annotate_failure ERR
if [ -n "${1:-}" ]; then
  annotated_part=$1
  trap 'echo "::notice title=timing::$annotated_part took $SECONDS s"' EXIT
fi
