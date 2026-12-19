#!/usr/bin/env bash
# Reports shard SHARD of SHARDS from cargo-mutants' output directory OUT: each outcome's count in the job summary, and
# each mutant missed or timed out there and as an annotation.
set -euo pipefail

results=${1:?usage: mutants-report.sh OUT SHARD SHARDS}
shard=${2:?usage: mutants-report.sh OUT SHARD SHARDS}
shards=${3:?usage: mutants-report.sh OUT SHARD SHARDS}
declare -A heading=([missed]="Missed, so no test fails when this code changes:"
  [timeout]="Timed out, so a test may hang, not fail, when this code changes:")
declare -A title=([missed]="Mutant missed" [timeout]="Mutant timed out")
{
  echo "### Mutants, shard $shard of $shards"
  for outcome in caught missed timeout unviable; do
    echo "- $outcome: $(cat "$results/$outcome.txt" 2>/dev/null | grep -c . || true)"
  done
  for outcome in missed timeout; do
    listed=$(cat "$results/$outcome.txt" 2>/dev/null || true)
    [ -n "$listed" ] || continue
    echo
    echo "${heading[$outcome]}"
    echo '```'
    echo "$listed"
    echo '```'
  done
} >> "${GITHUB_STEP_SUMMARY:-/dev/stdout}"
# Each, as file:line:column: what changed.
for outcome in missed timeout; do
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    file=${line%%:*}
    rest=${line#*:}
    echo "::warning file=crates/$file,line=${rest%%:*},title=${title[$outcome]}::${line//%/%25}"
  done < <(cat "$results/$outcome.txt" 2>/dev/null || true)
done
