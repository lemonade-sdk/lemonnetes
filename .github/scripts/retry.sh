#!/usr/bin/env bash
# Runs a fetch whose tool doesn't retry on its own, such as git fetch or helm pull, up to 5 times, 10, 20, 30, and 40 s
# apart, and exits with its last status. Only for commands that are safe to run again and whose failure means the network.
set -uo pipefail

for try in 1 2 3 4 5; do
  "$@" && exit 0
  status=$?
  [ "$try" -lt 5 ] || exit "$status"
  echo "retry.sh: $1 exited $status; trying again in $((try * 10)) s" >&2
  sleep $((try * 10))
done
