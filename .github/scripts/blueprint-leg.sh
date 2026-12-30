#!/usr/bin/env bash
# shellcheck disable=SC2016 # PowerShell's and the playbooks' own $ lines, written as they read.
# Run a blueprint playbook's steps as written, in bash or in PowerShell, from the blocks blueprint-blocks.sh writes,
# in the kind cluster CLUSTER, from the repository's root: its install and run sections, with "run" its run sections alone,
# or with "remove", its removal. Each step that builds an image loads each archive it writes
# with the README's kind line. CONNECT, if set, is added to the README's first l8s connect. In PowerShell, a step's
# bash block runs in pwsh where the step has no PowerShell block, as the playbooks' "the same lines run in either
# shell" says; a port-forward runs in the background from bash, and a run section's bash block with no PowerShell
# twin, which the playbook gives bash alone, runs in bash. PWSH names the command that runs a PowerShell script.
set -euo pipefail

name=${1:?usage: blueprint-leg.sh BLUEPRINT bash|powershell [run|remove]}
shell=${2:?usage: blueprint-leg.sh BLUEPRINT bash|powershell [run|remove]}
only=${3:-steps}
cluster=${CLUSTER:-l8s}
connect=${CONNECT:-}
pwsh=${PWSH:-pwsh}
dir=$(mktemp -d)
# The playbook's port-forwards run in the background, holding the caller's output open, as when a tee reads it, so each
# script records its background jobs as it exits, and they stop when this script does.
: > "$dir/background"
trap 'xargs -r kill < "$dir/background" 2>/dev/null || true' EXIT
bash "$(dirname "$0")/blueprint-blocks.sh" "$name" "$dir/blocks"
namespace=$(yq .namespace "deploy/blueprints/$name/kustomization.yaml")

# Each block as "part line language script", in the order the parts run, then by line within a part.
order() {
  sed -E 's|^([^:]+): [^:]+:([0-9]+)$|\1 \2|' "$dir/blocks/index" | while read -r script line; do
    part=$(basename "$(dirname "$script")")
    printf '%s %s %s %s\n' "${part%-*}" "$line" "${part##*-}" "$script"
  done | awk '{rank = $1 == "install" ? 1 : $1 == "setup" ? 2 : $1 == "load" ? 9 : $1 == "remove" ? 8 : 3; print rank, $0}' |
    sort -k1,1n -k2,2 -k3,3n | cut -d' ' -f2-
}
if [ "$only" = remove ]; then
  mapfile -t blocks < <(order | awk '$1 == "remove"')
elif [ "$only" = run ]; then
  mapfile -t blocks < <(order | awk '$1 != "remove" && $1 != "install" && $1 != "setup" && $1 != "load"')
else
  mapfile -t blocks < <(order | awk '$1 != "remove"')
fi

# The kind line for each archive a build block writes.
loads() {
  local tar
  # A PowerShell block's checks repeat its lines, so each archive once.
  grep -o 'dest=[^,]*' "$1" | cut -d= -f2 | awk '!seen[$0]++' | while read -r tar; do
    sed "s/l8s-bp-<name>.tar/$tar/; s/<cluster>/$cluster/" "$dir/blocks/load-bash/1.sh"
  done
}

# The README's first l8s connect, with the job's flag.
first_connect() {
  # shellcheck disable=SC2016 # The README's $ns, as its line reads.
  local line='l8s connect "$ns" --user bob'
  grep -qxF -- "$line" "$1" || { echo "::error::The README's Set up a namespace no longer runs '$line' as this job expects"; exit 1; }
  sed -i "0,/^$line\$/s//& $connect/" "$1"
}
[ -z "$connect" ] || first_connect "$dir/blocks/setup-bash/1.sh"

if [ "$shell" = bash ]; then
  script=$dir/leg.sh
  {
    for entry in "${blocks[@]}"; do
      read -r part _ language file <<< "$entry"
      [ "$language" = bash ] && [ "$part" != load ] && [ "$part" != setup ] || continue
      cat "$file"
      if [ "$part" = install ] && grep -q 'docker buildx build' "$file"; then loads "$file"; fi
      # The playbook's first block names the namespace, and the README's setup follows it.
      if [ "$part" = install ] && grep -qx "ns=$namespace" "$file"; then
        for setup in "$dir"/blocks/setup-bash/*.sh; do cat "$setup"; done
      fi
    done
  } > "$script"
  [ "$only" = steps ] || sed -i "1i ns=$namespace" "$script"
  sed -i "1i trap 'jobs -p >> \"$dir/background\"' EXIT" "$script"
  bash -euo pipefail "$script"
  exit
fi

# PowerShell: consecutive pwsh parts run as one script, each started with the namespace, and bash parts in between.
segment=0
start_segment() {
  segment=$((segment + 1))
  current=$dir/$segment.$1
  if [ "$1" = ps1 ]; then printf '$ErrorActionPreference = "Stop"\n$ns = "%s"\n' "$namespace" > "$current"; else printf 'trap '\''jobs -p >> "%s/background"'\'' EXIT\nns=%s\n' "$dir" "$namespace" > "$current"; fi
}
add() { # kind file
  [ -n "${current:-}" ] && [ "${current##*.}" = "$1" ] || start_segment "$1"
  # docs-blocks.py checks each PowerShell line's exit code itself; a bash block run in pwsh stops at a failed program.
  if [ "$1" = ps1 ]; then
    if grep -qF '$LASTEXITCODE' "$2"; then echo '$PSNativeCommandUseErrorActionPreference = $false'; else echo '$PSNativeCommandUseErrorActionPreference = $true'; fi >> "$current"
  fi
  sed '1s/^\xEF\xBB\xBF//' "$2" >> "$current"
  printf '\n' >> "$current"
}
twin() { # the entry after index $1 is a PowerShell block of the same part
  local next=$(($1 + 1))
  [ "$next" -lt "${#blocks[@]}" ] || return 1
  read -r part_a _ _ _ <<< "${blocks[$1]}"
  read -r part_b _ language_b _ <<< "${blocks[$next]}"
  [ "$part_a" = "$part_b" ] && [ "$language_b" = powershell ]
}
for i in "${!blocks[@]}"; do
  read -r part _ language file <<< "${blocks[$i]}"
  [ "$part" != load ] && [ "$part" != setup ] || continue
  if [ "$language" = powershell ]; then
    add ps1 "$file"
  elif grep -qE ' port-forward .*>/dev/null &$' "$file"; then
    add sh "$file"
  elif twin "$i"; then
    # Its PowerShell twin runs in its place, and the namespace's setup follows step 1's.
    if [ "$part" = install ] && grep -qx "ns=$namespace" "$file"; then setup_next=1; fi
    continue
  elif [ "$part" = run ] || [[ $part == run[0-9]* ]]; then
    add sh "$file"
  else
    add ps1 "$file"
  fi
  if [ "$part" = install ] && grep -q 'docker buildx build' "$file"; then
    loads "$file" > "$dir/load.sh"
    add sh "$dir/load.sh"
  fi
  if [ "$part" = install ] && { grep -qx "ns=$namespace" "$file" || [ -n "${setup_next:-}" ]; }; then
    setup_next=
    for setup in "$dir"/blocks/setup-bash/*.sh; do add ps1 "$setup"; done
  fi
done
for part in $(seq "$segment"); do
  if [ -e "$dir/$part.ps1" ]; then
    if [ -n "${PS_SAVE:-}" ] && [ "$part" = "$segment" ]; then printf '%s\n' "$PS_SAVE" >> "$dir/$part.ps1"; fi
    $pwsh -NoProfile -NonInteractive -File "$dir/$part.ps1"
  else
    bash -euo pipefail "$dir/$part.sh"
  fi
done
