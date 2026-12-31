# Serve models

Choose the models Lemonnetes serves, pin their files, and size their engines to fit your memory. You need a running install, as the [Quickstart](quickstart.md) sets up.

## Declare models

Lemonade runs with `offline` on, and its pod reaches nothing, so it serves only the models you declare. The chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml) pins the models Lemonade suggests, on the recipes CI serves. List them, see one's files and memory, and add it, in bash or PowerShell:

```bash
l8s models catalog --lemonade-label vision
l8s models show Llama-3.2-3B-Instruct-GGUF
l8s models add Llama-3.2-3B-Instruct-GGUF
```

`add` upgrades the install as `l8s install --values` does, keeping its other models and settings. `l8s models list` then names every model it declares, then shows its Models and engines, as `kubectl get models,modeldeployments` does; a model no engine serves, such as an embedding model, has no Model. The new model's engine:

- **With the chart's default engines:** one per chat model, for keys with no tags.
- **With `engines` declared, or with `--label`:** one per new model, for keys with `--label`'s tags, or with none. `--label` first writes the default engines into your values, so later models get an engine only from `add` or `engines`.
- **On [several hosts](several-hosts.md):** each engine runs on every host its tags trust.

### Declare a model in a values file

A values file can name catalog models:

```yaml
models: [Qwen3-4B-Instruct-2507-GGUF, Llama-3.2-3B-Instruct-GGUF]
```

Or declare a model in full, with the SHA-256 of every file it loads, then upgrade with the file. A full entry under a catalog name replaces the catalog's:

```yaml
# models.yaml
models:
  - name: Qwen3-0.6B-GGUF
    recipe: llamacpp
    weightsMiB: 365
    kvCacheKiBPerToken: 112
    computeKiBPerToken: 57
    kvCacheMiBPerSlot: 1
    checkpoints:
      main:
        checkpoint: unsloth/Qwen3-0.6B-GGUF:Q4_0
        revision: "50968a4468ef4233ed78cd7c3de230dd1d61a56b"
        files:
          Qwen3-0.6B-Q4_0.gguf: "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"
```

```bash
l8s install --values models.yaml
```

### Pin a model's files

Quote each pin, so YAML reads it as text.

- **Pin every file a role loads,** by its path in the repository, each shard of a split GGUF included. A `kokoro` model pins its `index.json`, and the `model` and `voices` files it names.
- **A file's pin** is the SHA-256 Hugging Face lists as its `lfs.oid`:

    ```bash
    curl -s "https://huggingface.co/api/models/unsloth/Qwen3-0.6B-GGUF/tree/main?recursive=true"
    ```

  For a file with no `lfs` entry, pin a downloaded copy's `sha256sum`.
- **The revision** is the Hugging Face commit the files must come from, required for `vllm` models. It's the repository's `sha`:

  ```bash
  curl -s "https://huggingface.co/api/models/unsloth/Qwen3-0.6B-GGUF" | jq -r .sha
  ```

Lemonade downloads a repository as its `main` branch stands, and can't fetch an older revision. So when `main` moves past your pinned revision or files, the next download fails, and the upgrade with it, while Lemonade keeps serving. Read the new pins as above, check what changed, and install with them.

### Fields and recipes

- **`weightsMiB`, `kvCacheKiBPerToken`, `kvCacheMiBPerSlot`, `computeKiBPerToken`, and `computeMiB`:** Lemonade's memory request on the CPU. The first three also size the GPU check ([Size engines](#size-engines)).
- **`ctxSize`:** an engine's default context on a device.
- **`thinking`, `sampling`, and `thinkingSampling`:** how its engines start ([Thinking and sampling](#thinking-and-sampling)).
- **`moe: true`:** a mixture-of-experts model, for [its batch size](#what-the-chart-sets).
- **`recipe`, `checkpoints`, `labels`, `recipeOptions`, and `source`:** Lemonade's [custom models](https://github.com/lemonade-sdk/lemonade/blob/main/docs/guide/configuration/custom-models.md) fields. A vision model adds an `mmproj` role beside `main`.

`recipe` is one of the [seven the chart accepts](../design.md#the-recipes-the-chart-accepts):

| Task | Recipe |
| --- | --- |
| Chat | `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm` |
| Embeddings and reranking | `llamacpp`, labeled `embeddings` or `reranking` |
| Speech to text | `whispercpp`, such as `Whisper-Large-v3-Turbo` |
| Text to speech | `kokoro`, such as `kokoro-v1` |
| Images | `sd-cpp` |

- **With `backend: cpu`,** the chart runs `whispercpp` and `sd-cpp` on the CPU too, where Lemonade would pick their Vulkan build.
- **`vllm`** runs Lemonade's own `image` ([why](../design.md#lemonades-image)). Its `files` name every file in its snapshot. A vLLM engine needs a GPU.
- **`flm`** models have no `files`, since FastFlowLM keeps its own downloads: approving one approves a name. It needs the NPU ([Use the NPU](#use-the-npu)).
- **Engine slot and cache settings** apply only to `llamacpp` and `llamacpp-hrx`.

### What an install or upgrade does

A download Job runs at every install, upgrade, and rollback. Only it, the ROCm build Jobs on several hosts, and the [docs fetcher](shared-tools.md) reach the internet.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/download-flow.dark.svg">
  <img alt="An install or upgrade runs five steps. 1: Lemonade stops, draining its answers, only for new auto, rocm, cuda, or flm builds. 2: the download Job, fetching from the internet, downloads the models the volume lacks, installs new builds beside the running ones, and checks the pins. 3: Helm applies the release. 4: Lemonade restarts once, after a drain, if builds changed. 5: with the gateway, Lemonade's register container checks each model's pins, then registers it. On a first install with Helm 3, or with several hosts, the Job runs after Helm applies." src="../assets/download-flow.light.svg" width="720">
</picture>

1. **Lemonade may stop,** draining its open answers, if new engine builds need its devices to install ([Engine builds, by backend](#engine-builds-by-backend)).
2. **The download Job** downloads the models the volume lacks, installs new engine builds beside the running ones, and checks that each pinned model has exactly its pinned files. It deletes a model you no longer declare at the next upgrade, once its engines have stopped, from the volume and, with several hosts, from zot. With no models declared, zot still deletes them, and the volume keeps them until you declare one again.
3. **Helm applies the release.** With Helm 4, `--wait` waits until each engine serves. Helm 3's doesn't, so check `l8s status` after it. On several hosts, or with Helm 3, install without `--wait` ([Troubleshooting](troubleshooting.md)).
4. **Lemonade picks up the change,** restarting only as [What restarts Lemonade](#what-restarts-lemonade) says.
5. **With the gateway, Lemonade's pod checks the pins** before it registers each model, and again within 10 s whenever a file changes. Without the gateway, it checks every pin before Lemonade starts.

### Good to know

- **Time:** `l8s install` waits up to 30 minutes for the download, and shows its progress as it waits. Helm's `--timeout` defaults to 5, so give a large model longer. `l8s logs download -f` shows the Job's log.
- **A failed download** fails the upgrade, and a file that differs from its pin shows a `FAILED` line in `l8s logs download` ([Troubleshooting](troubleshooting.md)). A file changed after its download keeps engines from serving ([fix](troubleshooting.md#a-models-engines-stay-unregistered-or-every-engine-on-a-host-stops-serving)).
- **Models never update on their own.** When an upgrade changes a model's checkpoint or recipe, the download Job fetches and checks the new files, and its engines get new names. A changed `source` fails the import, so give that model a new name.
- **Change values, never the Model and ModelDeployment objects:** the chart writes them, and the gateway routes by them.

## What restarts Lemonade

With the gateway, adding, removing, or changing a model or an engine leaves Lemonade running. Its pod registers new engines, and unloads removed ones once their answers end. The gateway holds requests for a new engine until it registers, up to `gateway.holdSeconds`. These changes restart Lemonade, after it gives open answers up to `drainSeconds`:

- **`image`, `backend`, `settings`, `devices`, `deviceGroups`, `resources`, `priority`, or `drainSeconds`:** each Lemonade whose pod the value reaches.
- **New engine builds,** such as `settings.llamacpp.vulkan_bin`: Lemonade, once, after a drain; on several hosts, each host whose build changes.
- **On several hosts, a model new to a host, or a host added or removed:** that host's Lemonade. A first `rocm` kind in `hostKinds` restarts every other host's too.

`engineParallel` and `engineMemoryMiB` restart nothing, but a new `engineParallel` replaces every llama.cpp engine.

### Engine builds, by backend

On one host, Lemonade keeps serving while the download Job installs new `cpu` and `vulkan` builds. For `auto`, `rocm`, `cuda`, and an `flm` model's builds, it stops while the Job installs them with its devices, and under [GitOps tools](other-distributions.md#gitops-tools) at every sync. `l8s install` leaves `backend` at `auto`; set `vulkan` or `cpu` to avoid the stop.

### Gated models

A gated repository, such as Google's MedGemma, downloads only with a Hugging Face token from an account that accepted its terms. Name a Secret for the token in your values file:

```yaml
huggingFace:
  existingSecret: hf-token
```

Then fill the Secret from the token file `hf auth login` writes, in either shell:

```bash
kubectl -n lemonade create secret generic hf-token --from-file=token=$HOME/.cache/huggingface/token
```

Only the download Job gets the token. Without one, Hugging Face's API shows a gated repository's `lfs.oid` as asterisks, so pipe `printf 'Authorization: Bearer %s\n' "$(cat ~/.cache/huggingface/token)"` into the pin lookup's `curl`, with `-H @-` added, which keeps the token out of its arguments.

## What Lemonade features work, and how to set them

Apps use a person's key through the gateway, or [without it](lemonade-on-kubernetes.md#run-it-without-the-gateway), the `api-key` on Lemonade's Service. With the gateway, only operators should use the Service, since it skips the gateway's keys and labels:

```bash
kubectl -n lemonade port-forward svc/lemonade-lemonade 13305
```

- **Through the gateway and on the Service:** `/v1/chat/completions` and Anthropic's `/v1/messages`; `/v1/responses`, without stored responses through the gateway; and `/v1/models` and `/v1/models/{id}`, where the gateway lists the models an engine serves for the key's tags. The gateway also serves Lemonade's `/api/v1` prefix, as an alias of each `/v1` route here but `/v1/messages`; `/v1/embeddings` and `/v1/rerank` with a `llamacpp` model labeled `embeddings` or `reranking`; and `/v1/audio/transcriptions`, `/v1/audio/speech`, and `/v1/images/generations` with a `whispercpp`, `kokoro`, or `sd-cpp` model, uploads only.
- **On the Service only:** `/v1/completions`; Ollama's `/api/chat` and others, from an app that sends the key; Lemonade's `/mcp`, where the gateway's `/mcp` serves [shared tools](shared-tools.md) instead; and `lemonade load` and unload, since the gateway loads each engine. Backend arguments need the `admin-api-key`.
- **Neither:** `lemonade pull`, update, and delete, so [declare models](#declare-models); Lemonade's router and `collection.router` models, since the gateway picks the engine by the key's label; and cloud offload and telemetry, which the pod removes, since data would leave the host.
- **Not tried:** Lemonade's web app, so use [Open WebUI](connect-apps.md#open-webui); and realtime transcription, image edits, and video, which the gateway doesn't serve.

To configure Lemonade, set values: `backend`, the llama.cpp build (`auto`, `vulkan`, `rocm`, `cuda`, or `cpu`); `settings`, by their `config.json` names, such as `llamacpp.vulkan_args`; and a model's own `recipeOptions`, such as `llamacpp_args`.

### What the chart sets

- **Fixed:** the chart refuses `settings.offline`, `settings.telemetry`, and `settings.port`; use `service.port`. Each new pod starts from the chart's settings, and every model's `auto_update` is off.
- **Flags it adds:** `llamacpp` and `llamacpp-hrx` models run with `--cache-ram 0` ([why](../design.md#llamacpps-host-memory-cache-off)), and their engines with `-fa on`, unless the model sets flash attention ([findings](../findings.md#two-engine-flags-changed-speed-the-others-measured-didnt-help)). An `embeddings` or `reranking` engine gets `-b` and `-ub` of its `ctxSize`, since llama-server can't split one input across batches. A `moe: true` model gets `-b 2048 -ub 2048`. A model that sets either keeps its own.
- **Flags it refuses:** the host-memory prompt cache, cache reuse, a shared KV cache, and saved slots, in any model's arguments and in `settings.llamacpp`'s or `settings.hrx`'s, and slots in a model an engine serves. Those settings, which Lemonade adds to every model's arguments, also can't set a batch, slots, or flash attention: set them in the model's own. A flag spelled two ways, such as `--ubatch_size` and `--ubatch-size`, is refused too.
- **No eviction yet:** the chart refuses `auto_evict` and the other eviction settings, since eviction would unload engines the gateway counts as loaded.

## Thinking and sampling

The catalog marks whether each model thinks, and `l8s models show` says which:

- **`thinking: Optional`:** the chat template takes `enable_thinking`, as in Qwen3. Its engines start with thinking off ([why](../design.md#thinking-off-and-each-cards-sampling)).
- **`thinking: Always`:** the card says it always thinks, as for gpt-oss, or gives no reliable way off.

A request turns thinking on with `{"chat_template_kwargs": {"enable_thinking": true}}`, or with a reasoning effort: `reasoning_effort` on `/v1/chat/completions`, or `reasoning.effort` on `/v1/responses`, is off for `none`, `off`, or `minimal`, and on for any other. `thinking` on `/v1/messages` leaves it off. The gateway then fills in the card's sampling for that mode, `thinkingSampling` or `sampling`, in each field the request leaves out.

- **On `/v1/messages`,** Lemonade drops the thinking fields, so for clients such as Claude Code, set `thinking: true` on the engine. The chart takes it only on a `thinking: Optional` model.
- **Thinking counts in `max_tokens`:** at 1,024 tokens, 16 of 30 Qwen3.6-35B-A3B answers ran out while thinking ([findings](../findings.md#on-an-r9700-qwen36-35b-a3b-answered-as-accurately-with-thinking-off-as-on-in-three-tasks-with-5-to-29-times-fewer-output-tokens)).
- **A catalog model's sampling** comes from its card, which [catalog-inputs.json](../../.github/scripts/catalog-inputs.json) links.

## Use the NPU

Lemonade serves `flm` models from an AMD XDNA 2 NPU, such as a Strix Halo's, through FastFlowLM. `l8s install --npu` installs [squat's device plugin](https://github.com/squat/generic-device-plugin), which offers the NPU as `devic.es/npu`, gives it to Lemonade in place of the GPU, and runs the other models on the CPU. It runs on Linux with systemd, where l8s installs K3s; elsewhere, and on Windows, `l8s install` refuses `--npu`. It hasn't run on lab hardware yet.

1. **Driver and firmware:** install them as Lemonade's [Linux NPU guide](https://lemonade-server.ai/flm_npu_linux.html) says, until `cat /sys/bus/pci/drivers/amdxdna/*/fw_version` shows 1.1.0.0 or later. Skip the guide's FastFlowLM and memlock steps: the install's download Job fetches FastFlowLM into the models' volume, as it does every engine's build, at the version the Lemonade release pins, and `--npu` lets K3s's pods lock 1 GiB of memory, where K3s's default, 8 MiB, is too little for FastFlowLM. Lemonade 2026.52.0 pins FastFlowLM 1.0.16, whose threads keep several CPU cores busy while the NPU answers ([FastFlowLM#1732](https://github.com/ROCm/FastFlowLM/issues/1732)); 1.0.18 uses fewer and arrives with a Lemonade update.
2. **A model:** declare an `flm` model in a values file, as [Declare models](#declare-models) shows, with its sizes. FastFlowLM maps the model into the pod's memory, so its engines count in [Lemonade's host memory](#lemonades-host-memory), not the GPU's. Don't set a memory limit below that: the model would fail at its first request.
3. **Install:** `l8s install --npu --values npu.yaml`. Over an install that's there, run `l8s install --npu`, then `l8s install --values npu.yaml`.

**To switch back,** first, with the NPU still Lemonade's, remove the `flm` models and their engines, which run only on the NPU, with `l8s install --values` and a file whose `models` and `engines` leave them out; the chart refuses them on a Lemonade with no NPU, so a later install would too. Then `l8s install --cpu` runs every model on the CPU and sets K3s's limit back. For the GPU, run `l8s install --values gpu.yaml`, with a file that sets `backend: auto` and `devices: {amd.com/gpu: 1, devic.es/npu: 0}`, since an install on the GPU keeps the release's devices.

**On a cluster l8s didn't install,** install the plugin's chart 0.2.1 with [its values](../../crates/cli/src/host/npu-device-plugin.yaml) in `kube-system`, raise the locked memory the container runtime gives pods, and set the chart's `devices` and `backend` as `--npu` does, and `deviceGroups` to the host's render group, `getent group render | cut -d: -f3`, which `--npu` finds itself.

## Size engines

Each engine is a full copy of its model, with KV cache for `engineParallel` requests at once, each of `ctxSize` tokens. `engineParallel` is 4 by default, and 2 where `l8s install` runs engines on the CPU, unless a `--values` file sets it. A lower one fits more engines, with more requests waiting at the gateway. `l8s models show` gives a model's `ctxSize`, its KV cache per token, and an engine's memory on the CPU and a GPU. `ctxSize` sets a `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm` engine's context. Without one, an engine gets its model's `ctxSize` from the catalog on a device, or else 16,384, and 4,096 on the CPU. Agents need at least 16,384 ([findings](../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).

Changing an engine's tags, context, or model makes new engines under new names ([what happens to open answers](../design.md#revocation)). Lemonade unloads each old engine once its answers end, so no engine holds data of two labels.

### On a GPU

The gateway loads every engine at once, so the chart checks that each host's engines fit its `gpuMemoryMiB`. Each engine counts:

- its model's `weightsMiB`;
- `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`, and `kvCacheMiBPerSlot` times `engineParallel`;
- `engineOverheadMiB`, 1,536 by default and not yet measured, for its compute buffer and working memory.

A `kokoro` engine, or one whose model sets its backend to `cpu`, counts in Lemonade's host memory instead. Past `gpuMemoryMiB`, Helm stops the install or upgrade before it changes the release:

```text
the engines on host host-1 take 119096 MiB of GPU memory, more than its gpuMemoryMiB, 64042: qwen3-6-35b-a3b-gguf-98c881 29095 MiB, gpt-oss-120b-mxfp-gguf-07be7a 64619 MiB, qwen3-coder-30b-a3b-instruct-gguf-9378da 25382 MiB, each its weights, KV cache, and engineOverheadMiB. Serve fewer engines there, give them a smaller ctxSize, or lower engineParallel, each engine's slots: docs/playbooks/models.md, Size engines
```

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/gpu-budget.dark.svg">
  <img alt="gpt-oss-120b-mxfp-GGUF at the defaults, a ctxSize of 16,384 and an engineParallel of 4, takes 60,451 MiB of weights, 2,304 MiB of KV cache per token, 328 MiB of KV cache per slot, and an engineOverheadMiB of 1,536: 64,619 MiB, 577 more than a Strix Halo's gpuMemoryMiB of 64,042. At an engineParallel of 3, its KV cache takes 1,728 and 246 MiB, for 63,961 MiB, 81 under. The axis starts at 58,000 MiB." src="../assets/gpu-budget.light.svg" width="720">
</picture>

`l8s install` sets `gpuMemoryMiB` from the memory amdgpu's compute driver, KFD, reports ([why](../design.md#engines-sized-under-the-gpus-memory)): an APU's GTT, such as a Strix Halo's 64,042 MiB, or a discrete GPU's VRAM, such as an R9700's 32,624 MiB. With several GPUs, it takes the smallest. After you change the GTT cap (`ttm.pages_limit`) or the BIOS carve-out, run `l8s install` again. On [several hosts](several-hosts.md), set each kind's in its `hostKinds` entry, the least `l8s join` prints among its hosts. On a host joined another way, this prints each KFD node's SIMDs and memory in bytes. A node with SIMDs is a GPU, and its `size_in_bytes` divided by 1,048,576 is its MiB:

```bash
grep -H -e simd_count -e size_in_bytes /sys/class/kfd/kfd/topology/nodes/*/properties /sys/class/kfd/kfd/topology/nodes/*/mem_banks/*/properties
```

Without `gpuMemoryMiB`, as on the CPU, on Windows, after `l8s install --no-k3s`, or with Helm alone, the chart checks nothing. An engine past the GPU's memory still loads, into the host's, and runs slower ([findings](../findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)).

### Lemonade's host memory

With the gateway, Lemonade's pod requests 512 MiB of host memory, plus its engines'. Control resizes the request in place as engines come and go, without a restart. An engine that doesn't fit waits to register. Past the Node's allocatable memory, the chart stops the install or upgrade where Helm can read the Node; otherwise, `l8s status` shows the engines Lemonade hasn't loaded unready, with the reason `ResizeRefused` and Kubernetes' words.

- **On a device,** each engine adds `engineMemoryMiB`, 1,024 by default and not measured, for its process. An `flm` engine counts as on the CPU, since FastFlowLM maps its model into host memory.
- **On the CPU,** each model adds its `weightsMiB` once, for its files' page cache, and each engine adds ([findings](../findings.md#on-the-cpu-each-engine-holds-its-own-copy-of-its-weights-its-kv-cache-and-a-compute-buffer-its-batch-sizes-beside-one-page-cached-copy-of-the-files)):
  - its model's `weightsMiB` again, for the engine's own copy;
  - its KV cache, counted as on a GPU;
  - a compute buffer: for llama.cpp, its batch times `computeKiBPerToken` and 2 bytes per token of `ctxSize`, plus 27 MiB, and a vision model's `computeMiB`; for other recipes, `computeMiB`.

Each slot's KV cache is held from the engine's start, so memory doesn't vary with the load. With 1 slot, Open WebUI's title and tags requests wait behind the chat.

### A model the catalog hasn't measured, on the CPU

`l8s models catalog` says "not measured" for a model without these fields. It still works on a GPU. On the CPU, the chart doesn't guess, so the install stops before it changes anything:

```text
model Qwen3-Coder-Next-GGUF needs kvCacheMiBPerSlot: on the CPU, Lemonade's memory request holds engine qwen3-coder-next-gguf-cee0ec's fixed KV cache per slot. Name a model that l8s models catalog sizes under ON THE CPU, serve this one on a GPU, set resources.requests.memory yourself, or measure it with .github/scripts/measure-compute.py, as the models playbook's section on a model the catalog hasn't measured says
```

To measure a llama.cpp model, declare it in your values file with its pins, as [Declare models](#declare-models) shows. Then, on Linux on x86-64 with Python 3 and Docker, run this from the repository's root:

```bash
python3 .github/scripts/measure-compute.py --cache ~/l8s-measure --logs ~/l8s-measure/logs --values models.yaml --model my-model
```

It runs llama.cpp on the model at two contexts and prints the lines to add to the model's entry; add them, and install with the file again. The machine needs memory for the model's files, plus its KV cache for 4 slots of 8,192 tokens. With too little for llama.cpp's own copy of the weights, add `--no-repack`. It refuses a model with a draft model, or the `mtp` or `dflash` label.

To measure a whisper.cpp, Kokoro, or stable-diffusion.cpp model, serve it on the CPU with `resources.requests.memory` set, restart Lemonade's pod, and read the container's `/sys/fs/cgroup/memory.current`. Send the model the largest request the gateway takes, read `/sys/fs/cgroup/memory.peak`, and set `computeMiB` to the rise, minus `weightsMiB`, rounded up.
