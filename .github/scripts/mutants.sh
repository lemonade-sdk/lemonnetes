#!/usr/bin/env bash
# Runs shard SHARD of SHARDS of cargo-mutants on the crates, in place, since include_str! reads files outside crates/:
# with BASE, only the mutants in the Rust that the diff from BASE changes, or DIFF in place of that diff; without, the
# whole tree. Report only: missed mutants and timeouts pass, listed in the job summary and as annotations, and any
# other failure fails. With count, it prints how many mutants the diff from BASE, or DIFF, selects.
set -euo pipefail

usage='usage: mutants.sh SHARD SHARDS [BASE [DIFF]], or mutants.sh count BASE [DIFF]'
root=$(git rev-parse --show-toplevel)

# The diff from $1, or the diff $2, as cargo-mutants reads it, into $diff.
read_diff() {
  local base=$1 changed named
  diff=${2:-$out/pr.diff}
  [ -n "${2:-}" ] || git -C "$root" diff --relative=crates "$base...HEAD" -- crates/ > "$diff"
  # cargo-mutants takes a diff's paths as relative to crates/, and one from the repository's root selects no mutant and
  # passes having tested nothing, so the diff must name each Rust file git patches, as git names it under crates/. A pure
  # rename, a mode change, or a deletion has no patch to name.
  changed=$(git -C "$root" diff "$base...HEAD" -- 'crates/*.rs' | sed -n 's|^+++ b/crates/||p' | sort)
  named=$(sed -n 's|^+++ b/||p' "$diff" | { grep '\.rs$' || true; } | sort)
  if [ "$changed" != "$named" ]; then
    echo "::error title=Mutants::the diff names Rust files other than those changed under crates/, relative to it: $(paste -sd ' ' <<< "${named:-none}"), not $(paste -sd ' ' <<< "${changed:-none}")"
    exit 1
  fi
}

if [ "${1:-}" = count ]; then
  out=$(mktemp -d)
  read_diff "${2:?$usage}" "${3:-}"
  cd "$root/crates"
  mutants=$(cargo mutants --list --in-diff "$diff")
  grep -c . <<< "$mutants" || true
  exit 0
fi

shard=${1:?$usage}
shards=${2:?$usage}
base=${3:-}
out=${RUNNER_TEMP:-$(mktemp -d)}/mutants-$shard
mkdir -p "$out"
# No --timeout: cargo-mutants applies it to the unmutated baseline too, and sets each mutant's from the baseline's time.
args=(--in-place --shard "$shard/$shards" --sharding round-robin -o "$out")
if [ -n "$base" ]; then
  read_diff "$base" "${4:-}"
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

bash "$root/.github/scripts/mutants-report.sh" "$out/mutants.out" "$shard" "$shards"
