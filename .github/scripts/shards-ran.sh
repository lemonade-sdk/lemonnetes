#!/usr/bin/env bash
# Fails unless each update test ran in exactly one shard of each job that runs them in shards. DIR holds a folder
# update-ids--JOB--SUITE--ATTEMPT per shard, with all.txt, every update test's node ID, and shard.txt, its shard's;
# a shard run again counts by its latest attempt. Each FAMILY named, a JOB, must have run some.
set -euo pipefail

dir=${1:?usage: shards-ran.sh DIR [FAMILY...]}
shift
declare -A latest
while read -r folder; do
  name=${folder##*/update-ids--}
  latest[${name%--*}]=$folder
done < <(find "$dir" -mindepth 1 -maxdepth 1 -type d -name 'update-ids--*' | sort -V)

status=0
declare -A seen
for key in "${!latest[@]}"; do
  seen[${key%--*}]=1
done
for family in "$@"; do
  [ -n "${seen[$family]:-}" ] || { echo "::error::$family ran no update test's shard, or uploaded none"; status=1; }
done
for family in "${!seen[@]}"; do
  folders=()
  for key in "${!latest[@]}"; do
    [ "${key%--*}" != "$family" ] || folders+=("${latest[$key]}")
  done
  all=$(cat "${folders[@]/%//all.txt}" | sort -u)
  ran=$(cat "${folders[@]/%//shard.txt}" | sort)
  missing=$(comm -23 <(echo "$all") <(uniq <<< "$ran"))
  twice=$(uniq -d <<< "$ran")
  # Node IDs hold spaces, as a parametrized test's do, so each is read as a line.
  while read -r id; do echo "::error::$family ran $id in no shard"; status=1; done < <(grep . <<< "$missing" || true)
  while read -r id; do echo "::error::$family ran $id in more than one shard"; status=1; done < <(grep . <<< "$twice" || true)
  [ -n "$missing$twice" ] || echo "$family: each of $(grep -c . <<< "$all") update tests ran in one of ${#folders[@]} shards"
done
exit "$status"
