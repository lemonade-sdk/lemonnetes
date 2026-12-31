#!/usr/bin/env bash
# Runs a slim Lemonade image as the chart's download Job and Lemonade's pod run it, unprivileged, with a read-only root,
# installs llama.cpp's CPU build the way that Job does, and serves a tiny model through Lemonade. With --qemu-cpu, it
# also runs the llama-server that install brought, under QEMU's user-mode emulator as that CPU, with the same model, so
# an arm64 build that needs what an Apple silicon Mac's CPU lacks, such as SVE or I8MM, which GitHub's arm64 runners
# have, fails here as it would in Rancher Desktop's virtual machine. neoverse-n1 offers no more than an M1 does.
#
#   bash .github/scripts/lemonade-cpu-smoke.sh IMAGE [--model NAME] [--qemu-cpu neoverse-n1]
#
# --qemu-cpu needs qemu-aarch64-static on the host (Ubuntu's qemu-user-static), and an arm64 host and image.
set -euo pipefail

image=${1:?usage: lemonade-cpu-smoke.sh IMAGE [--model NAME] [--qemu-cpu CPU]}
shift
model=Qwen3-0.6B-GGUF
qemu_cpu=""
while [ $# -gt 0 ]; do
  case $1 in
    --model) model=${2:?--model takes a name}; shift 2 ;;
    --qemu-cpu) qemu_cpu=${2:?--qemu-cpu takes a QEMU CPU model}; shift 2 ;;
    *) echo "unknown flag: $1" >&2; exit 2 ;;
  esac
done

name=l8s-cpu-smoke
qemu=()
if [ -n "$qemu_cpu" ]; then
  [ -x /usr/bin/qemu-aarch64-static ] || { echo "--qemu-cpu needs /usr/bin/qemu-aarch64-static: apt-get install qemu-user-static" >&2; exit 2; }
  qemu=(-v /usr/bin/qemu-aarch64-static:/usr/local/bin/qemu-aarch64:ro)
fi
cleanup() {
  status=$?
  if [ "$status" != 0 ]; then
    echo "Lemonade's log:"
    docker logs --tail 200 "$name" 2>&1 | cut -c 1-500 || true
  fi
  docker rm -f "$name" > /dev/null 2>&1 || true
}
trap cleanup EXIT

# Lemonade's defaults as the chart writes them with backend: cpu, which pick llama.cpp's CPU build.
defaults=$(mktemp -d)
echo '{"ctx_size": 4096, "llamacpp": {"backend": "cpu"}, "telemetry": {"enabled": false}}' > "$defaults/defaults.json"
chmod 755 "$defaults"
chmod 644 "$defaults/defaults.json"
# As the download Job runs it: uid 10001, no capabilities, a read-only root, its home the models' volume, here a
# tmpfs that may run the builds, and the defaults read-only at /etc/lemonade.
docker run -d --name "$name" --user 10001:10001 --read-only --cap-drop ALL --security-opt no-new-privileges \
  --tmpfs /tmp:mode=1777 --tmpfs /run/lemonade:uid=10001,gid=10001,mode=700 \
  --tmpfs /var/lib/lemonade:uid=10001,gid=10001,mode=755,exec,size=6g -e HOME=/var/lib/lemonade "${qemu[@]}" \
  -v "$defaults:/etc/lemonade:ro" -e LEMONADE_DEFAULTS_PATH=/etc/lemonade/defaults.json \
  -p 127.0.0.1:13305:13305 "$image" ./lemond --host 0.0.0.0 --no-broadcast
docker exec "$name" uname -m
curl -q -sf --retry 60 --retry-delay 1 --retry-all-errors -o /dev/null http://127.0.0.1:13305/live
# The download Job's install, with its output as l8s install would show it.
docker exec "$name" lemonade backends install llamacpp:cpu 2>&1 | tr '\r' '\n' | { grep -v '^[[:space:]]*$' || true; } | tail -n 20
docker exec "$name" lemonade pull "$model" 2>&1 | tr '\r' '\n' | { grep -v '^[[:space:]]*$' || true; } | tail -n 5

# Lemonade loads the model on llama.cpp's CPU build, and answers.
answer=$(curl -q -sf --max-time 600 http://127.0.0.1:13305/api/v1/chat/completions -H 'Content-Type: application/json' \
  -d "{\"model\": \"$model\", \"messages\": [{\"role\": \"user\", \"content\": \"Say hello.\"}], \"max_tokens\": 32}")
jq -e '.usage.completion_tokens > 0' <<< "$answer" > /dev/null ||
  { echo "Lemonade answered with no tokens: $answer"; exit 1; }
echo "Lemonade answered on llama.cpp's CPU build: $(jq -c '.choices[0].message' <<< "$answer" | cut -c 1-200)"

[ -n "$qemu_cpu" ] || exit 0
# The same build and model, on a CPU with no more than the Mac's, without Lemonade, which would start the build itself.
# Its last line is llama-server's answer.
# shellcheck disable=SC2016 # Expanded in the container.
completion=$(docker exec "$name" sh -euc '
  server=$(find /var/lib/lemonade -type f -name llama-server | head -n 1)
  gguf=$(find /var/lib/lemonade -type f -name "*.gguf" | head -n 1)
  [ -n "$server" ] && [ -n "$gguf" ] || { echo "no llama-server or model under /var/lib/lemonade" >&2; exit 1; }
  echo "$server, as $1: $(qemu-aarch64 -cpu "$1" "$server" --version 2>&1 | tail -n 1)" >&2
  qemu-aarch64 -cpu "$1" "$server" -m "$gguf" --host 127.0.0.1 --port 18080 -c 512 -t 2 > /tmp/qemu-server.log 2>&1 &
  if ! curl -q -sf --retry 300 --retry-delay 2 --retry-all-errors -o /dev/null http://127.0.0.1:18080/health; then
    echo "llama-server, as $1, never became healthy:" >&2
    tail -n 40 /tmp/qemu-server.log >&2
    exit 1
  fi
  curl -q -sf --max-time 900 http://127.0.0.1:18080/completion -d "{\"prompt\": \"Hello\", \"n_predict\": 4}"
  kill $!' sh "$qemu_cpu")
jq -e '.tokens_predicted > 0' <<< "$completion" > /dev/null ||
  { echo "llama-server, as $qemu_cpu, predicted no tokens: $completion"; exit 1; }
echo "llama.cpp's CPU build answered on a CPU no more capable than an Apple silicon Mac's ($qemu_cpu)"
