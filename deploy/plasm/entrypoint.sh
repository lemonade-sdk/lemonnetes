#!/bin/sh
# Starts Plasm's OpenAI front, and through it the engine, on the GPU this pod was given, with the model's files in
# the layout Plasm reads. The chart sets L8S_MODEL_DIR, L8S_MODEL, and L8S_PORT.
set -eu

refuse() {
  echo "l8s: $1" >&2
  # Kubernetes shows it as the container's termination message.
  echo "l8s: $1" 2>/dev/null > /dev/termination-log || true
  exit 1
}

# The device plugin gives the pod its GPU's render node alone.
set -- /dev/dri/renderD*
[ -e "$1" ] || refuse "this pod has no GPU's render node: give its replica devices, such as amd.com/gpu: 1"
[ $# = 1 ] || refuse "this pod has $# render nodes, $*: give it one GPU"
minor=${1#/dev/dri/renderD}
# Plasm's gfx1151 runtime opens the first GPU in the host's KFD topology, with no way to name another, so that GPU
# must be this pod's.
first=
node=0
while [ -e "/sys/class/kfd/kfd/topology/nodes/$node" ]; do
  if [ "$(cat "/sys/class/kfd/kfd/topology/nodes/$node/gpu_id")" != 0 ]; then
    first=/sys/class/kfd/kfd/topology/nodes/$node/properties
    break
  fi
  node=$((node + 1))
done
[ -n "$first" ] || refuse "the host's KFD topology lists no GPU"
[ "$(sed -n 's/^drm_render_minor //p' "$first")" = "$minor" ] ||
  refuse "Plasm's gfx1151 runtime opens the first GPU in the host's topology, which isn't the one this pod was given, renderD$minor: run it on a host whose only GPU is the Strix Halo's"
[ "$(sed -n 's/^gfx_target_version //p' "$first")" = 110501 ] ||
  refuse "this pod's GPU isn't a Strix Halo's (gfx1151), the one GPU Plasm's serve engine is built for"

# Plasm reads <PLASM_MODEL_DIR>/qwen4-35b-a3b/<file>; the files are in the Hugging Face cache's snapshot.
export PLASM_MODEL_DIR=/tmp/plasm-models
mkdir -p "$PLASM_MODEL_DIR/qwen4-35b-a3b"
shard=
for file in $(find "$L8S_MODEL_DIR/" -name '*.gguf' | sort); do
  ln -sf "$file" "$PLASM_MODEL_DIR/qwen4-35b-a3b/${file##*/}"
  [ -n "$shard" ] || shard=$file
done
[ -n "$shard" ] || refuse "no GGUF file in $L8S_MODEL_DIR"

exec python3 -I /opt/plasm/arch/gfx1151/tools/serve/plasm_openai.py --engine /opt/plasm/qwen4_kfd \
  --gguf "$shard" --udata /opt/plasm/unicode-data.cpp --host 0.0.0.0 --port "$L8S_PORT" --model-id "$L8S_MODEL"
