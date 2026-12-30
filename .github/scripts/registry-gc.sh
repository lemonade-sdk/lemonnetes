#!/usr/bin/env bash
# Runs the chart's rendered push container and registry-record Job, with real ORAS, against a real zot configured as the
# chart configures it, through upgrades, a failed start, rollbacks, and a rollback to a chart without the record, and
# checks which repositories each step leaves. Needs Docker, Helm, and openssl; run from the repository's root.
set -euo pipefail

pin() { grep -om1 -- "$1[^ ]*" .github/pins/Dockerfile; }
yq=$(pin docker.io/mikefarah/yq:)
oras_image=$(sed -n 's/^    image: \(ghcr.io\/oras-project\/oras:.*\)/\1/p' deploy/chart/lemonnetes/values.yaml)
zot_image="ghcr.io/project-zot/zot-minimal:$(sed -n '/^zot:/,/^[a-z]/s/^    tag: //p' deploy/chart/lemonnetes/values.yaml)"
registry=l8s-registry.lemonade.svc:5000
qwen=l8s/models/unsloth/qwen3-0.6b-gguf
gemma=l8s/models/ggml-org/gemma-3-4b-it-gguf
work=$(mktemp -d)
network=l8s-registry-gc-$$
# zot's files are its own user's, so a container of the same image family removes them.
trap 'docker rm -f "$network" > /dev/null 2>&1 || true; docker network rm "$network" > /dev/null 2>&1 || true
  docker run --rm --user 0 -v "$work:/work" --entrypoint rm "$oras_image" -rf /work/data; rm -rf "$work"' EXIT

# Both models, Qwen alone, and none, as several hosts declare them.
mkdir -p "$work/both" "$work/qwen" "$work/none" "$work/pack" "$work/secret" "$work/rocm" "$work/data"
cat > "$work/qwen/values.yaml" << 'EOF'
models: [{name: Qwen3-0.6B, recipe: llamacpp, weightsMiB: 365, kvCacheKiBPerToken: 112, computeKiBPerToken: 57, kvCacheMiBPerSlot: 0, checkpoints: {main: {checkpoint: "unsloth/Qwen3-0.6B-GGUF:Q4_0", files: {Qwen3-0.6B-Q4_0.gguf: 33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb}}}}]
engines: [{name: qwen, model: Qwen3-0.6B, tags: [], ctxSize: 4096}]
EOF
printf 'models: []\nengines: []\n' > "$work/none/values.yaml"
touch "$work/both/values.yaml"
for kind in both qwen none; do
  helm template lemonade deploy/chart/lemonnetes --namespace lemonade -f deploy/chart/lemonnetes/tests/hosts-values.yaml \
    -f "$work/$kind/values.yaml" --set renderWithoutCluster=true > "$work/$kind/chart.yaml"
  docker run --rm -i "$yq" 'select(.kind == "Job" and .metadata.name == "lemonade-download") | .spec.template.spec.containers[] | select(.name == "push") | .command[2]' \
    < "$work/$kind/chart.yaml" > "$work/$kind/push.sh"
done
docker run --rm -i "$yq" 'select(.kind == "Job" and .metadata.name == "lemonade-registry-record") | .spec.template.spec.containers[0].command[2]' \
  < "$work/both/chart.yaml" > "$work/record.sh"
docker run --rm -i "$yq" 'select(.kind == "ConfigMap" and .data["config.json"]) | .data["config.json"]' < "$work/both/chart.yaml" > "$work/config.json"
for name in htpasswd:l8s-registry-htpasswd password:l8s-registry-push password:l8s-registry-rocm-push; do
  docker run --rm -i "$yq" "select(.kind == \"Secret\" and .metadata.name == \"${name#*:}\") | .data.${name%%:*}" < "$work/both/chart.yaml" |
    base64 -d > "$work/${name#*:}"
done
cp "$work/l8s-registry-push" "$work/secret/password"

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj /CN=l8s-registry \
  -addext "subjectAltName=DNS:${registry%:*}" -keyout "$work/tls.key" -out "$work/tls.crt" 2> /dev/null
mkdir -p "$work/tls" "$work/ca" && cp "$work/tls.key" "$work/tls.crt" "$work/tls/" && cp "$work/tls.crt" "$work/ca/ca.crt"
chmod -R a+rX "$work" && chmod a+rwx "$work/data" "$work/pack"
docker network create "$network" > /dev/null
docker run -d --name "$network" --network "$network" --network-alias "${registry%:*}" --user 10001:10001 \
  -v "$work/config.json:/etc/zot/config.json:ro" -v "$work/tls:/tls:ro" -v "$work/l8s-registry-htpasswd:/htpasswd/htpasswd:ro" \
  -v "$work/data:/var/lib/registry" "$zot_image" serve /etc/zot/config.json > /dev/null

oras() {
  docker run --rm -i --network "$network" --user "$(id -u)" -e HOME=/tmp -v "$work:/work" -w /work --entrypoint oras "$oras_image" "$@"
}
for _ in $(seq 30); do oras repo ls --ca-file /work/ca/ca.crt "$registry" > /dev/null 2>&1 && break; sleep 1; done

# The container as the chart renders it at REVISION: helm template renders revision 1, which the script names twice.
push() {
  local kind=$1 revision=$2 script out
  script=$(sed -e "s/revision.txt 2>\/dev\/null || true)\" = 0 \]/revision.txt 2>\/dev\/null || true)\" = $((revision - 1)) ]/" \
    -e "s/recorded as successful isn't 0,/recorded as successful isn't $((revision - 1)),/" \
    -e "s/^echo 1 > \/tmp\/revision.txt$/echo $revision > \/tmp\/revision.txt/" "$work/$kind/push.sh")
  out=$(docker run --rm --network "$network" --user "$(id -u)" -e HOME=/tmp --tmpfs /tmp -v "$work/pack:/pack" \
    -v "$work/ca:/etc/l8s-registry:ro" -v "$work/secret:/etc/l8s-registry-push:ro" --entrypoint sh "$oras_image" -c "$script")
  printf '%s\n' "$out" | grep '^l8s:' | sed 's/^/  /' || true
}
committed() {
  docker run --rm --network "$network" --user "$(id -u)" -e HOME=/tmp --tmpfs /tmp -v "$work/ca:/etc/l8s-registry:ro" \
    -v "$work/secret:/etc/l8s-registry-push:ro" --entrypoint sh "$oras_image" -c "$(cat "$work/record.sh")"
}
pack() {
  local ref=$1 out=$work/pack/$RANDOM
  mkdir -p "$out" && printf '%s\n' "$ref" > "$out/ref" && echo "$ref" > "$out/file"
  tar -C "$out" -cf "$out/0.tar" file && rm "$out/file"
  printf '{"architecture":"amd64","os":"linux","rootfs":{"type":"layers","diff_ids":["sha256:%s"]}}' \
    "$(sha256sum "$out/0.tar" | cut -d' ' -f1)" > "$out/config.json"
}
expect() {
  local repository=$1 want=$2 tags
  tags=$(oras repo tags --ca-file /work/ca/ca.crt "$registry/$repository" 2> /dev/null || true)
  if { [ "$want" = kept ] && [ -n "$tags" ]; } || { [ "$want" = deleted ] && [ -z "$tags" ]; }; then
    echo "  $repository: $want"
  else
    echo "::error::after $step, $repository should be $want, and holds [$tags]"
    exit 1
  fi
}
ref() { grep -om1 "$1:[0-9a-f]*" "$work/both/push.sh"; }

step="1, both models" && echo "== $step"
pack "$(ref $qwen)" && pack "$(ref $gemma)" && push both 1 && committed
expect $qwen kept && expect $gemma kept
step="2, Qwen alone, whose start fails" && echo "== $step"
push qwen 2 && expect $gemma kept
step="3, the retry, which succeeds: revision 2 didn't, so nothing is deleted" && echo "== $step"
push qwen 3 && committed && expect $gemma kept
step="4, Qwen alone" && echo "== $step"
push qwen 4 && committed && expect $gemma deleted && expect $qwen kept
step="5, a rollback to revision 1, which pushes Gemma again" && echo "== $step"
pack "$(ref $gemma)" && push both 1 && committed && expect $gemma kept
step="6, Qwen alone, after a rollback" && echo "== $step"
push qwen 6 && committed && expect $gemma kept
step="7, Qwen alone" && echo "== $step"
push qwen 7 && committed && expect $gemma deleted
step="8 and 9, both models, then Qwen alone" && echo "== $step"
pack "$(ref $gemma)" && push both 8 && committed && push qwen 9 && committed && expect $gemma kept
step="10 and 11, a rollback to a chart without the record, which runs none of these, then Qwen alone" && echo "== $step"
push qwen 11 && committed && expect $gemma kept
step="12, Qwen alone" && echo "== $step"
push qwen 12 && committed && expect $gemma deleted
step="13 and 14, no models" && echo "== $step"
push none 13 && committed && expect $qwen kept && push none 14 && committed && expect $qwen deleted
step="the push users' rights" && echo "== $step"
echo seed > "$work/pack/seed.txt"
oras push --ca-file /work/ca/ca.crt --username l8s-rocm-push --password-stdin "$registry/l8s/builds/llamacpp/rocm-gfx1151:t" pack/seed.txt \
  < "$work/l8s-registry-rocm-push" > /dev/null
oras push --ca-file /work/ca/ca.crt --username l8s-push --password-stdin "$registry/l8s/l8s-gateway:t" pack/seed.txt < "$work/secret/password" > /dev/null
if oras manifest delete --force --ca-file /work/ca/ca.crt --username l8s-rocm-push --password-stdin \
  "$registry/l8s/builds/llamacpp/rocm-gfx1151:t" < "$work/l8s-registry-rocm-push" 2> /dev/null; then
  echo "::error::l8s-rocm-push deleted a ROCm build"
  exit 1
fi
if oras manifest delete --force --ca-file /work/ca/ca.crt --username l8s-push --password-stdin "$registry/l8s/l8s-gateway:t" \
  < "$work/secret/password" 2> /dev/null; then
  echo "::error::l8s-push deleted outside l8s/models and l8s/builds"
  exit 1
fi
expect l8s/builds/llamacpp/rocm-gfx1151 kept && expect l8s/l8s-gateway kept
echo "registry-gc: every step left the repositories it should"
