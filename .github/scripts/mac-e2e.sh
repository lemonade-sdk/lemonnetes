#!/usr/bin/env bash
# End to end on this Mac: Lemonnetes in Rancher Desktop through l8s, then a person, a key, and answers through the
# gateway, with its report in mac-report/e2e.md at the clone's root. Runs on macOS's own bash 3.2.
#
#   bash .github/scripts/mac-e2e.sh                                # with crates/target/debug/l8s, else the l8s on PATH
#   bash .github/scripts/mac-e2e.sh --model Qwen3-0.6B-GGUF --keep # a small model, left installed afterwards
#   bash .github/scripts/mac-e2e.sh --yes                          # brew install --cask rancher, if it isn't here
#
#   --l8s PATH    the CLI to test [default: crates/target/debug/l8s, else l8s on PATH]
#   --model NAME  a catalog model for l8s install to serve [default: l8s install's]
#   --chart REF   the chart [default: this clone's, with the images released-images.sh names, where it names
#                 Chart.yaml's version; else l8s's release's, or for a development build, the released one at that version]
#   --keep        leave Lemonnetes installed, rather than l8s uninstall at the end
#   --yes         let it install Rancher Desktop with Homebrew when it isn't in /Applications
#
# It changes this Mac: it starts Rancher Desktop's Kubernetes, installs Lemonnetes, adds the User alice with a key
# saved for her, and, without --keep, uninstalls Lemonnetes, which keeps Users and keys for a reinstall. It prints no
# key: the report shows <key> for it and ~ for the home folder.

# shellcheck disable=SC2317,SC2329 # run and trap call this script's functions by name.
set -uo pipefail

here=$(cd "$(dirname "$0")/../.." && pwd)
out="$here/mac-report"
logs="$out/e2e-logs"
summary="$out/e2e.md"
args="$*"
l8s=""
model=""
chart=""
keep=0
yes=0
while [ $# -gt 0 ]; do
  case "$1" in
    --l8s) l8s=${2:?--l8s takes a path}; shift 2 ;;
    --model) model=${2:?--model takes a name}; shift 2 ;;
    --chart) chart=${2:?--chart takes a reference}; shift 2 ;;
    --keep) keep=1; shift ;;
    --yes) yes=1; shift ;;
    -h|--help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "unknown flag: $1" >&2; exit 2 ;;
  esac
done

rm -rf "$logs" "$summary"
mkdir -p "$logs"
rd_app="/Applications/Rancher Desktop.app"
rd_bin="$rd_app/Contents/Resources/resources/darwin/bin"
PATH="$HOME/.rd/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
namespace=${L8S_NAMESPACE:-lemonade}
user=alice
failed=0
forward_pid=""
header=""

cleanup() {
  [ -z "$forward_pid" ] || kill "$forward_pid" 2>/dev/null
  [ -z "$header" ] || rm -f "$header"
}
trap cleanup EXIT

redact() {
  if [ -n "${OPENAI_API_KEY:-}" ]; then
    sed -e "s#$HOME#~#g" -e "s#$OPENAI_API_KEY#<key>#g"
  else
    sed -e "s#$HOME#~#g"
  fi
}

# run NAME CMD...: runs CMD, without a terminal to ask on, logs its output to e2e-logs/NAME.log, and records its result
# in the summary.
run() {
  local name=$1; shift
  local log="$logs/$name.log"
  local start end status
  start=$(date +%s)
  { echo "\$ $*"; "$@" </dev/null 2>&1; } | redact >"$log"
  status=${PIPESTATUS[0]}
  end=$(date +%s)
  if [ "$status" = 0 ]; then
    printf -- "- PASS \`%s\` (%ss)\n" "$name" "$((end - start))" >>"$summary"
  else
    failed=1
    printf -- "- **FAIL** \`%s\`, exit %s (%ss): see e2e-logs/%s.log\n" "$name" "$status" "$((end - start))" "$name" >>"$summary"
    tail -n 15 "$log" | sed 's/^/      /' >>"$summary"
  fi
  if [ "$status" = 0 ]; then printf '%-34s ok\n' "$name"; else printf '%-34s FAILED (%s)\n' "$name" "$status"; fi
  return "$status"
}

have() { command -v "$1" >/dev/null 2>&1; }
skip() { printf -- "- SKIP \`%s\`: %s\n" "$1" "$2" >>"$summary"; printf '%-34s skipped: %s\n' "$1" "$2"; }
note() { printf -- '- NOTE %s\n' "$1" >>"$summary"; printf 'note: %s\n' "$1"; }

# finish: the cluster's state after a failure, the teardown, and the summary's end; exits 1 if a stage failed.
finish() {
  if [ "$failed" = 1 ] && have kubectl; then
    echo "== Cluster state, after the failure"
    diagnose
  fi
  if [ "$keep" = 1 ]; then
    skip uninstall "--keep leaves Lemonnetes installed; l8s uninstall removes it"
  elif [ "${installed:-0}" = 1 ]; then
    echo "== Teardown"
    run uninstall "$l8s" uninstall
  fi
  printf '\nLogs are in mac-report/e2e-logs/.\n' >>"$summary"
  echo
  echo "Done. Report: $summary"
  exit "$failed"
}

kube() { kubectl --context rancher-desktop --request-timeout=30s "$@"; }

events() { kube get events -A --sort-by=.lastTimestamp | tail -n 60; }

# Describes each pod that isn't Ready and hasn't finished.
describe_unready() {
  local ns pod
  kube get pods -A --no-headers |
    awk '{ split($3, ready, "/"); if (ready[1] != ready[2] && $4 != "Completed") print $1, $2 }' |
    while read -r ns pod; do
      kube -n "$ns" describe pod "$pod" </dev/null
    done
}

diagnose() {
  # Each shows in the summary, but leaves the result to the stages before it.
  local status=$failed
  run state-pods     kube get pods -A -o wide
  run state-events   events
  run state-unready  describe_unready
  run state-lemonade kube -n "$namespace" logs -l app.kubernetes.io/component=lemonade --all-containers --prefix --tail=200
  run state-gateway  kube -n "$namespace" logs -l app.kubernetes.io/component=gateway --all-containers --prefix --tail=200
  failed=$status
}

{
  echo "# Lemonnetes on this Mac, end to end"
  echo
  echo "Generated $(date -u +%Y-%m-%dT%H:%M:%SZ) by mac-e2e.sh $args"
  echo
  echo "## Stages"
  echo
} >"$summary"

echo "== This Mac"
this_mac() { sw_vers; uname -m; echo "RAM GiB: $(($(sysctl -n hw.memsize) / 1073741824))"; }
run macos this_mac

if [ -z "$l8s" ]; then
  if [ -x "$here/crates/target/debug/l8s" ]; then
    l8s="$here/crates/target/debug/l8s"
  elif have l8s; then
    l8s=$(command -v l8s)
  else
    failed=1
    skip l8s "no crates/target/debug/l8s and no l8s on PATH: cargo build -p cli in crates/, or --l8s PATH"
    finish
  fi
fi
run l8s-version "$l8s" --version || finish

echo "== Rancher Desktop"
if [ ! -d "$rd_app" ]; then
  if [ "$yes" = 1 ] && have brew; then
    run rancher-desktop-cask brew install --cask rancher || finish
  else
    failed=1
    skip rancher-desktop "$rd_app isn't here: brew install --cask rancher, or run this with --yes"
    finish
  fi
fi
# ~/.rd/bin, where a new terminal finds rdctl, appears only once Rancher Desktop first starts.
if [ ! -x "$HOME/.rd/bin/rdctl" ] && [ -x "$rd_bin/rdctl" ]; then
  PATH="$PATH:$rd_bin"
  note "no ~/.rd/bin/rdctl yet, as before Rancher Desktop's first start, so rdctl and kubectl come from its app"
fi
run rdctl-version rdctl version || finish

# By default, this clone's chart with its release's images, as install-mac.sh installs it, where released-images.sh
# names Chart.yaml's version; else a development build, which installs no chart by default, gets the released one at
# this clone's version.
chart_args=()
image_args=()
version=$(sed -n 's/^version: //p' "$here/deploy/chart/lemonnetes/Chart.yaml")
# shellcheck source=released-images.sh
. "$here/.github/scripts/released-images.sh"
if [ -n "$chart" ]; then
  chart_args=(--chart "$chart")
elif [ "$released_version" = "$version" ]; then
  chart_args=(--chart "$here/deploy/chart/lemonnetes")
  image_args=(--gateway-image "$released_gateway" --lemonade-image "$released_lemonade")
  note "l8s installs this clone's chart, $version, with its release's images"
else
  probe=$("$l8s" --dry-run install 2>&1)
  case $probe in
    *"development build"*)
      chart_args=(--chart oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version "$version")
      note "l8s is a development build, so it installs the released chart $version"
      ;;
  esac
fi
install_args=(${chart_args[@]+"${chart_args[@]}"} ${image_args[@]+"${image_args[@]}"})
[ -z "$model" ] || install_args+=(--model "$model")

echo "== Install"
# The plan starts Rancher Desktop's Kubernetes with rdctl, and needs no root.
plan() {
  "$l8s" --dry-run install ${install_args[@]+"${install_args[@]}"} >"$logs/plan.txt" 2>&1 || return
  cat "$logs/plan.txt"
  grep -qF ' rdctl start ' "$logs/plan.txt" || { echo "The plan has no rdctl start"; return 1; }
  # grep without -q reads to the end, so sed never meets a closed pipe.
  sed -n '/^Steps that need root/,/^$/p' "$logs/plan.txt" | grep -x '  none' >/dev/null ||
    { echo "The plan needs root"; return 1; }
}
run dry-run-install plan
installed=1
run install "$l8s" install ${install_args[@]+"${install_args[@]}"} || finish
run status "$l8s" status
run models-catalog "$l8s" models catalog ${chart_args[@]+"${chart_args[@]}"}

echo "== A person, a key, and answers"
run user-add "$l8s" user add "$user"
run key-create "$l8s" key create --user "$user" || finish
run chat "$l8s" chat --user "$user" "Say hello in five words"

# eval "$(l8s env)", here rather than through run, since its output holds the key.
if vars=$("$l8s" env --user "$user" 2>"$logs/env.err"); then
  eval "$vars"
  {
    echo "\$ eval \"\$(l8s env --user $user)\""
    echo "OPENAI_BASE_URL=${OPENAI_BASE_URL:-unset}"
    echo "L8S_MCP_URL=${L8S_MCP_URL:-unset}"
    echo "L8S_CA=${L8S_CA:-unset}"
    echo "NODE_EXTRA_CA_CERTS=${NODE_EXTRA_CA_CERTS:-unset}"
    if [ -n "${OPENAI_API_KEY:-}" ]; then echo "OPENAI_API_KEY is set"; else echo "OPENAI_API_KEY is unset"; fi
    cat "$logs/env.err"
  } | redact >"$logs/env.log"
  printf -- "- PASS \`env\`\n" >>"$summary"
  printf '%-34s ok\n' env
else
  failed=1
  redact <"$logs/env.err" >"$logs/env.log"
  printf -- "- **FAIL** \`env\`: see e2e-logs/env.log\n" >>"$summary"
  printf '%-34s FAILED\n' env
  finish
fi
rm -f "$logs/env.err"

# Where the gateway's Service has no address, apps reach it at localhost through l8s forward.
if grep -q 'while l8s forward runs' "$logs/env.log"; then
  "$l8s" forward >"$logs/forward.log" 2>&1 &
  forward_pid=$!
  note "the gateway is at localhost through l8s forward, as l8s env said"
fi

header=$(mktemp)
chmod 600 "$header"
printf 'Authorization: Bearer %s\n' "${OPENAI_API_KEY:-}" >"$header"
api() {
  curl -sS --fail-with-body --retry 10 --retry-delay 3 --retry-all-errors --connect-timeout 10 \
    --cacert "$L8S_CA" -H @"$header" "$@"
}
list_models() {
  api --max-time 60 "$OPENAI_BASE_URL/models" | tee "$logs/models.json" || return
  echo
  grep -q '"id"' "$logs/models.json" || { echo "No model listed"; return 1; }
}
chat_completion() {
  local id
  id=$(grep -o '"id" *: *"[^"]*"' "$logs/models.json" | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/')
  [ -n "$id" ] || { echo "No model to ask"; return 1; }
  echo "model: $id"
  api --max-time 600 -H 'Content-Type: application/json' "$OPENAI_BASE_URL/chat/completions" \
    -d "{\"model\": \"$id\", \"max_tokens\": 64, \"messages\": [{\"role\": \"user\", \"content\": \"Say hello in five words\"}]}" |
    tee "$logs/chat.json" || return
  echo
  grep -q '"content" *: *"[^"]' "$logs/chat.json" || { echo "No answer"; return 1; }
}
run openai-models list_models && run openai-chat-completions chat_completion

finish
