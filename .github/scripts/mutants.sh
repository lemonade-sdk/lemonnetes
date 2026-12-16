#!/usr/bin/env bash
# Runs shard SHARD of SHARDS of cargo-mutants on the crates, in place, since include_str! reads files outside crates/:
# with BASE, only the mutants in the Rust that the diff from BASE changes, or DIFF in place of that diff; without, the
# whole tree. Report only: missed mutants and timeouts pass, listed in the job summary and as annotations, and any
# other failure fails.
set -euo pipefail

shard=${1:?usage: mutants.sh SHARD SHARDS [BASE [DIFF]]}
shards=${2:?usage: mutants.sh SHARD SHARDS [BASE [DIFF]]}
base=${3:-}
root=$(git rev-parse --show-toplevel)
out=${RUNNER_TEMP:-$(mktemp -d)}/mutants-$shard
mkdir -p "$out"
args=(--in-place --shard "$shard/$shards" --sharding round-robin --timeout 15 -o "$out")
if [ -n "$base" ]; then
  diff=${4:-$out/pr.diff}
  [ -n "${4:-}" ] || git -C "$root" diff --relative=crates "$base...HEAD" -- crates/ > "$diff"
  # cargo-mutants takes a diff's paths as relative to crates/, and one from the repository's root selects no mutant and
  # passes having tested nothing, so the diff must name each Rust file git patches, as git names it under crates/. A pure
  # rename, a mode change, or a deletion has no patch to name.
  changed=$(git -C "$root" diff "$base...HEAD" -- 'crates/*.rs' | sed -n 's|^+++ b/crates/||p' | sort)
  named=$(sed -n 's|^+++ b/||p' "$diff" | { grep '\.rs$' || true; } | sort)
  if [ "$changed" != "$named" ]; then
    echo "::error title=Mutants::the diff names Rust files other than those changed under crates/, relative to it: $(paste -sd ' ' <<< "${named:-none}"), not $(paste -sd ' ' <<< "${changed:-none}")"
    exit 1
  fi
  args+=(--in-diff "$diff")
fi

cd "$root/crates"
status=0
cargo mutants "${args[@]}" -- --locked || status=$?
# 2: some mutants missed; 3: some timed out, which counts as caught.
case $status in
  0 | 2 | 3) ;;
  *)
    echo "::error title=Mutants::cargo-mutants exited $status; $out/mutants.out/debug.log says why"
    exit "$status"
    ;;
esac

results=$out/mutants.out
missed=$(cat "$results/missed.txt" 2>/dev/null || true)
{
  echo "### Mutants, shard $shard of $shards"
  for outcome in caught missed timeout unviable; do
    echo "- $outcome: $(cat "$results/$outcome.txt" 2>/dev/null | grep -c . || true)"
  done
  if [ -n "$missed" ]; then
    echo
    echo "Missed, so no test fails when this code changes:"
    echo '```'
    echo "$missed"
    echo '```'
  fi
} >> "${GITHUB_STEP_SUMMARY:-/dev/stdout}"
# Each missed mutant, as file:line:column: what changed.
while IFS= read -r line; do
  [ -n "$line" ] || continue
  file=${line%%:*}
  rest=${line#*:}
  echo "::warning file=crates/$file,line=${rest%%:*},title=Mutant missed::${line//%/%25}"
done <<< "$missed"
