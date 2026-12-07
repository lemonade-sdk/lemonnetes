#!/usr/bin/env bash
# Sourced by CI's steps: the command that fails a step shows on the run's page, which anyone
# can read without signing in, unlike the log.

annotate_failure() {
  local status=$? command=$BASH_COMMAND
  command=$(sed -E 's/l8s[-_][0-9a-f]{16,}/<redacted>/g; s/([Bb]earer)[[:space:]]+[^[:space:]"]+/\1 <redacted>/g' <<< "$command")
  command=${command//%/%25}
  command=${command//$'\r'/%0D}
  command=${command//$'\n'/%0A}
  # On a line of its own, since the failed command's output may end without a newline.
  printf '\n::error title=Step failed::%s exited with %s\n' "${command:0:3000}" "$status"
}

set -E
trap annotate_failure ERR
