# Serve models

Choose the models Lemonnetes serves, pin their files, and size their engines to fit your memory. You need a running install, as the [Quickstart](quickstart.md) sets up.

## Declare models

Lemonade runs with `offline` on, and its pod reaches nothing, so it serves only the models you declare. The chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml) pins the models Lemonade suggests, on the recipes CI serves. List them, see one's files and memory, and add it, in bash or PowerShell:

```bash
l8s models catalog --lemonade-label vision
l8s models show Llama-3.2-3B-Instruct-GGUF
l8s models add Llama-3.2-3B-Instruct-GGUF
```

`add` upgrades the install as `l8s install --values` does, keeping its other models and settings. `l8s models list` then shows its Models and engines, as `kubectl get models,modeldeployments` does. The new model's engine:

- **With the chart's default engines:** one per chat model, for keys with no tags.
- **With `engines` declared, or with `--label`:** one per new model, for keys with `--label`'s tags, or with none. `--label` first writes the default engines into your values, so later models get an engine only from `add` or `engines`.
- **On [several hosts](several-hosts.md):** each engine runs on every host its tags trust.

### Declare a model in a values file

A values file can name catalog models:

```yaml
models: [Qwen3-4B-Instruct-2507-GGUF, Llama-3.2-3B-Instruct-GGUF]
```

Or declare a model in full, with the SHA-256 of every file it loads. A full entry under a catalog name replaces the catalog's:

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

Upgrade with the file:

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

| Field | What it sets |
| --- | --- |
| `weightsMiB`, `kvCacheKiBPerToken`, `kvCacheMiBPerSlot`, `computeKiBPerToken`, and `computeMiB` | Lemonade's memory request on the CPU. The first three also size the GPU check ([Size engines](#size-engines)) |
| `ctxSize` | An engine's default context on a device |
| `thinking`, `sampling`, and `thinkingSampling` | How its engines start ([Thinking and sampling](#thinking-and-sampling)) |
| `moe: true` | A mixture-of-experts model, for [its batch size](#what-the-chart-sets) |
| `recipe`, `checkpoints`, `labels`, `recipeOptions`, and `source` | Lemonade's [custom models](https://github.com/lemonade-sdk/lemonade/blob/main/docs/guide/configuration/custom-models.md) fields. A vision model adds an `mmproj` role beside `main` |

`recipe` is one of the [seven the chart accepts](../design.md#the-recipes-the-chart-accepts):

| Task | Recipe |
| --- | --- |
| Chat | `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm` |
| Embeddings and reranking | `llamacpp`, labeled `embeddings` or `reranking` |
| Speech to text | `whispercpp`, such as `Whisper-Large-v3-Turbo` |
| Text to speech | `kokoro`, such as `kokoro-v1` |
| Images | `sd-cpp` |

- **On several hosts,** `llamacpp`, `whispercpp`, `kokoro`, and `sd-cpp` work.
- **With `backend: cpu`,** the chart runs `whispercpp` and `sd-cpp` on the CPU too, where Lemonade would pick their Vulkan build.
- **`vllm`** runs Lemonade's own `image`, since vLLM compiles at runtime and the slim image has no compiler. Its `files` name every file in its snapshot. A vLLM engine needs a GPU.
- **`flm`** models have no `files`, since FastFlowLM keeps its own downloads: approving one approves a name. It needs the NPU in [`devices`](lemonade-on-kubernetes.md#change-a-setting), and CI doesn't test it.
- **Engine slot and cache settings** apply only to `llamacpp` and `llamacpp-hrx`.

### What an install or upgrade does

A download Job runs at every install, upgrade, and rollback. Only it, the ROCm build Jobs on several hosts, and the [docs fetcher](shared-tools.md) reach the internet.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/download-flow.dark.svg">
  <img alt="An install or upgrade runs five steps. 1: Lemonade stops, draining its answers, only for new auto, rocm, cuda, or flm builds. 2: the download Job, fetching from the internet, downloads the models the volume lacks, installs new builds beside the running ones, and checks the pins. 3: Helm applies the release. 4: Lemonade restarts once, after a drain, if builds changed. 5: with the gateway, Lemonade's register container checks each model's pins, then registers it. On a first install with Helm 3, or with several hosts, the Job runs after Helm applies." src="../assets/download-flow.light.svg" width="720">
</picture>

1. **Lemonade may stop,** draining its open answers, if new engine builds need its devices to install ([Engine builds, by backend](#engine-builds-by-backend)).
2. **The download Job** downloads the models the volume lacks, installs new engine builds beside the running ones, and checks that each pinned model has exactly its pinned files. It deletes a model you no longer declare at the next upgrade, once its engines have stopped.
3. **Helm applies the release.** With Helm 4, `--wait` waits until each engine serves. Helm 3's doesn't, so check `l8s status` after it. On several hosts, or with Helm 3, install without `--wait` ([Troubleshooting](troubleshooting.md)).
4. **Lemonade picks up the change.** New engine builds restart it once, after a drain; otherwise it keeps running.
5. **With the gateway, Lemonade's pod checks the pins** before it registers each model, and again within 10 s whenever a file changes. Without the gateway, it checks every pin before Lemonade starts.

### Good to know

- **Time:** `l8s install` waits up to 30 minutes for the download, and shows its progress as it waits. Helm's `--timeout` defaults to 5, so give a large model longer. `l8s logs download -f` shows the Job's log.
- **A failed download** fails the upgrade, and a file that differs from its pin shows a `FAILED` line in `l8s logs download`. Lemonade keeps serving its previous models, unless it stopped for engine builds. `l8s install` prints why and rolls back ([Troubleshooting](troubleshooting.md)).
- **A file changed after its download,** before its engines register, keeps that model's engines unregistered, with the reason `NotRegistered` in `kubectl -n lemonade get modeldeployments -o wide`, while the pod's other engines serve on. Changed while its engines serve, it takes every engine on that Lemonade out of rotation until the files match again, since Lemonade can't unregister an engine. Either way, check the pin, or rerun `l8s install` with your install's flags, such as `--cpu`, to download it again.
- **Models never update on their own.** When an upgrade changes a model's checkpoint or recipe, the download Job fetches and checks the new files, and its engines get new names. A changed `source` fails the import, so give that model a new name.
- **Removing a model** keeps its files until the upgrade after, so its engines can finish their answers.
- **Change values, never the Model and ModelDeployment objects:** the chart writes them, and the gateway routes by them.
- **The catalog** comes from Lemonade's model list, with pins and sizes from Hugging Face, written by [catalog.py](../../.github/scripts/catalog.py).

## What restarts Lemonade

With the gateway, adding, removing, or changing a model or an engine leaves Lemonade running. Its pod registers new engines, and unloads removed ones once their answers end. The gateway holds requests for a new engine until it registers, up to `gateway.holdSeconds`.

These changes restart Lemonade, after it gives open answers up to `drainSeconds`:

| Change | Restarts |
| --- | --- |
| `image`, `backend`, `settings`, `devices`, `deviceGroups`, `resources`, `priority`, or `drainSeconds` | Each Lemonade whose pod the value reaches |
| New engine builds, such as `settings.llamacpp.vulkan_bin` | Lemonade, once, after a drain; on several hosts, each host whose build changes |
| On several hosts, a model new to a host | That host's Lemonade |
| On several hosts, a host added or removed | That host's Lemonade. A first `rocm` kind in `hostKinds` restarts every other host's too |

`engineParallel` and `engineMemoryMiB` restart nothing, but a new `engineParallel` replaces every llama.cpp engine.

### Engine builds, by backend

On one host, a change of engine builds costs:

| Builds | When they change | Under Argo CD, or any tool that renders without reading the cluster |
| --- | --- | --- |
| `cpu` and `vulkan` | Lemonade keeps serving while the download Job installs them, then restarts once onto them | The same |
| `auto`, `rocm`, `cuda`, and an `flm` model's | Lemonade stops while the Job installs them with its devices | Lemonade stops at every sync |

`l8s install` leaves `backend` at `auto`. To sync without a stop, set `backend: vulkan` or `cpu`.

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

Only the download Job gets the token. Without one, Hugging Face's API shows a gated repository's `lfs.oid` as asterisks, so add `-H "Authorization: Bearer $(cat ~/.cache/huggingface/token)"` to the pin lookup.

## What Lemonade features work, and how to set them

Apps use a person's key through the gateway, or [without it](lemonade-on-kubernetes.md#run-it-without-the-gateway), the `api-key` on Lemonade's Service. With the gateway, only operators should use the Service, since it skips the gateway's keys and labels:

```bash
kubectl -n lemonade port-forward svc/lemonade-lemonade 13305
```

| Route or command | Through the gateway | On Lemonade's Service |
| --- | --- | --- |
| `/v1/chat/completions` and Anthropic's `/v1/messages` | Yes | Yes |
| `/v1/responses` | Yes, without stored responses | Yes |
| `/v1/models` and `/v1/models/{id}` | The models an engine serves for the key's tags | Yes |
| Lemonade's `/api/v1` prefix | As an alias of each `/v1` route here, except `/v1/messages` | Yes |
| `/v1/completions` | No | Yes |
| `/v1/embeddings` and `/v1/rerank` | With a `llamacpp` model labeled `embeddings` or `reranking` | Yes |
| `/v1/audio/transcriptions`, `/v1/audio/speech`, and `/v1/images/generations` | With a `whispercpp`, `kokoro`, or `sd-cpp` model, uploads only | Yes |
| Ollama's `/api/chat` and others | No | From an app that sends the key |
| Lemonade's `/mcp` | No; the gateway's `/mcp` serves [shared tools](shared-tools.md) | Yes |
| `lemonade load` and unload | No: the gateway loads each engine | Yes; backend arguments need the `admin-api-key`, which `l8s models load` uses |
| `lemonade pull`, update, and delete | No | No: [declare models](#declare-models) instead |
| Lemonade's router, `collection.router` models | No: the gateway picks the engine by the key's label | No |
| Cloud offload and telemetry | No | No: the pod removes them, since data would leave the host |
| Lemonade's web app | No: use [Open WebUI](connect-apps.md#open-webui) | Not tried |
| Realtime transcription, image edits, and video | No | Not tried |

To configure Lemonade, set these in values:

- **`backend`:** the llama.cpp build: `auto`, `vulkan`, `rocm`, `cuda`, or `cpu`.
- **`settings`:** Lemonade's settings, by their `config.json` names, such as `ctx_size` or `llamacpp.vulkan_args`.
- **`recipeOptions`:** a model's own options, such as `ctx_size` or `llamacpp_args`.

### What the chart sets

- **Fixed:** `offline` on and `telemetry` off, in every pod. The chart refuses `settings.offline`, `settings.telemetry`, and `settings.port`; use `service.port`. Each new pod starts from the chart's settings, and every model's `auto_update` is off.
- **Context:** an engine's `ctx_size` is its `ctxSize` times `engineParallel`.
- **Flags it adds:** `llamacpp` and `llamacpp-hrx` models run with `--cache-ram 0` ([why](../design.md#llamacpps-host-memory-cache-off)), and their engines with `-fa on`, unless the model sets flash attention ([findings](../findings.md#two-engine-flags-changed-speed-the-others-measured-didnt-help)). An `embeddings` or `reranking` engine gets `-b` and `-ub` of its `ctxSize`, since llama-server can't split one input across batches. A `moe: true` model gets `-b 2048 -ub 2048`, which sped up mixture-of-experts models' prefill in the same findings. A model that sets either keeps its own.
- **Flags it refuses:** the host-memory prompt cache, a shared KV cache, and saved slots, in any model's arguments and in `settings.llamacpp`'s or `settings.hrx`'s, and slots in a model an engine serves. Those settings, which Lemonade adds to every model's arguments, also can't set a batch, slots, or flash attention: set them in the model's own. A flag spelled two ways, such as `--ubatch_size` and `--ubatch-size`, is refused too.
- **No eviction yet:** the chart refuses `auto_evict` and the other eviction settings, since eviction would unload engines the gateway counts as loaded.
- **`l8s models load`** refuses the same flags, and adds `--cache-ram 0`. For a model an engine serves, it refuses arguments outright: set them in values.

## Thinking and sampling

The catalog marks whether each model thinks, and `l8s models show` says which:

- **`thinking: optional`:** the chat template takes `enable_thinking`, as in Qwen3. Its engines start with thinking off ([why](../design.md#thinking-off-and-each-cards-sampling)).
- **`thinking: always`:** the card says it always thinks, as for gpt-oss, or gives no reliable way off.

A request turns thinking on with `{"chat_template_kwargs": {"enable_thinking": true}}`, or with a reasoning effort:

| Route | Field | Thinking |
| --- | --- | --- |
| `/v1/chat/completions` | `reasoning_effort` | Off for `none`, `off`, or `minimal`, on for any other |
| `/v1/responses` | `reasoning.effort` | The same |
| `/v1/messages` | `thinking` | Stays off |

The gateway then fills in the card's sampling for that mode, `thinkingSampling` or `sampling`, in each field the request leaves out.

- **On `/v1/messages`,** Lemonade drops the thinking fields, so for clients such as Claude Code, set `thinking: true` on the engine. The chart takes it only on a `thinking: optional` model.
- **For a model you declare,** set `thinking: optional` to start its engines without thinking.
- **Thinking counts in `max_tokens`:** at 1,024 tokens, 16 of 30 Qwen3.6-35B-A3B answers ran out while thinking ([findings](../findings.md#on-an-r9700-qwen36-35b-a3b-answered-as-accurately-with-thinking-off-as-on-in-three-tasks-with-5-to-29-times-fewer-output-tokens)).
- **A catalog model's sampling** comes from its card, which [catalog-inputs.json](../../.github/scripts/catalog-inputs.json) links. A request's own fields override it.

## Size engines

Each engine is a full copy of its model, with KV cache for `engineParallel` requests at once, each of `ctxSize` tokens: 4 by default, and 2 where `l8s install` runs engines on the CPU, unless a `--values` file sets it, then or in an install before. A lower `engineParallel` fits more engines, with more requests waiting at the gateway. `l8s models show` gives a model's `ctxSize`, its KV cache per token, and an engine's memory on the CPU and a GPU.

`ctxSize` sets a `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm` engine's context. Without one, an engine gets its model's `ctxSize` from the catalog on a device, or else 16,384, and 4,096 on the CPU. Agents need at least 16,384, since Claude Code's first request alone is 9,600 to 9,800 tokens ([findings](../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).

Changing an engine's tags makes new engines under new names, and the old ones' answers not yet streamed are withheld. Removing an engine, or changing its context or model, lets its open answers finish. Lemonade unloads each old engine once its answers end, so no engine holds data of two labels.

### On a GPU

The gateway loads every engine at once, so the chart checks that each host's engines fit its `gpuMemoryMiB`. Each engine counts:

- its model's `weightsMiB`;
- `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`, and `kvCacheMiBPerSlot` times `engineParallel`;
- `engineOverheadMiB`, 1,536 by default and not yet measured, for its compute buffer and working memory.

A `kokoro` engine, or one whose model sets its backend to `cpu`, counts in Lemonade's host memory instead. Past `gpuMemoryMiB`, Helm stops the install or upgrade before it changes the release:

```text
the engines on host host-1 take 119096 MiB of GPU memory, more than its gpuMemoryMiB, 64042: qwen3-6-35b-a3b-gguf-98c881 29095 MiB, gpt-oss-120b-mxfp-gguf-07be7a 64619 MiB, qwen3-coder-30b-a3b-instruct-gguf-9378da 25382 MiB, each its weights, KV cache, and engineOverheadMiB. Serve fewer engines there, give them a smaller ctxSize, or lower engineParallel, each engine's slots: docs/playbooks/models.md, Size engines
```

gpt-oss-120b-mxfp-GGUF alone, for example, takes 64,619 MiB at the defaults, more than a Strix Halo's 64,042. At an `engineParallel` of 3, it takes 63,961.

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

With the gateway, Lemonade's pod requests 512 MiB of host memory, plus its engines'. Control resizes the request in place as engines come and go, without a restart. An engine that doesn't fit waits to register. Past the Node's allocatable memory, the chart stops the install or upgrade where Helm can read the Node; otherwise, `l8s status` shows the engines Lemonade hasn't loaded unready, with the reason `MemoryPastNode`.

- **On a device,** each engine adds `engineMemoryMiB`, 1,024 by default and not measured, for its process.
- **On the CPU,** each model adds its `weightsMiB` once, for its files' page cache, and each engine adds ([findings](../findings.md#on-the-cpu-each-engine-holds-its-own-copy-of-its-weights-its-kv-cache-and-a-compute-buffer-its-batch-sizes-beside-one-page-cached-copy-of-the-files)):
  - its model's `weightsMiB` again, for the engine's own copy;
  - its KV cache, counted as on a GPU;
  - a compute buffer: for llama.cpp, its batch times `computeKiBPerToken` and 2 bytes per token of `ctxSize`, plus 27 MiB, and a vision model's `computeMiB`; for other recipes, `computeMiB`.

For Qwen3-4B-Instruct-2507 at the CPU's default `ctxSize` and `l8s install`'s 2 slots, an engine takes 2,382 MiB of weights, 1,152 MiB of KV cache, and an 87 MiB compute buffer. The catalog's larger models run on the CPU too, at about twice their files' size. With one engine at `l8s install`'s defaults, Lemonade's pod requests 24,347 MiB for gpt-oss-20b-mxfp4-GGUF, and 122,301 MiB for gpt-oss-120b-mxfp-GGUF.

On the CPU, 2 slots serve one person as fast as 4, in 1,154 MiB less for the default model. For Qwen3-4B-Instruct-2507 at a `ctxSize` of 4,096, with 16 threads on 8 cores of a Ryzen AI Max+ 395, each request a prompt of about 450 tokens and 256 tokens out, the medians [range] of 4 runs, taken while other work on the host left the cores used under 17% busy:

- **1 slot:** one chat 12.3 s [12.1-12.6], two at once 24.6 s [24.3-25.8], and four 50.2 s [48.6-53.7]; a chat beside a title and tags request 15.8 s, and the title 7.9 s [0.9-16.9]; llama-server's KV and buffers (RssAnon) 2,378 MiB.
- **2 slots:** 12.2 s [12.1-13.9], 15.8 s [15.3-16.5], and 29.8 s [28.3-44.3]; 15.0 s, and 1.4 s [1.3-1.4]; 2,954 MiB.
- **4 slots:** 12.2 s [12.2-12.6], 15.5 s [15.3-16.2], and 19.3 s [17.6-24.0]; 13.8 s, and 1.6 s [1.5-1.6]; 4,107 MiB.

Each time is the last request's end. With 1 slot, Open WebUI's title and tags requests wait behind the chat. Each slot's KV cache is held from the engine's start, so memory doesn't vary with the load.

### A model the catalog hasn't measured, on the CPU

`l8s models catalog` says "not measured" for a model without these fields. It still works on a GPU. On the CPU, the chart doesn't guess, so the install stops before it changes anything:

```text
model Qwen3-Coder-Next-GGUF needs kvCacheMiBPerSlot: on the CPU, Lemonade's memory request holds engine qwen3-coder-next-gguf-cee0ec's fixed KV cache per slot. Name a model that l8s models catalog sizes under ON THE CPU, serve this one on a GPU, set resources.requests.memory yourself, or measure it with .github/scripts/measure-compute.py, as the models playbook's section on a model the catalog hasn't measured says
```

You can serve the model on a GPU, set Lemonade's memory yourself in `resources.requests.memory`, or measure the model.

To measure a llama.cpp model, declare it in your values file with its pins, as [Declare models](#declare-models) shows. Then, on Linux on x86-64 with Python 3 and Docker, run this from the repository's root:

```bash
python3 .github/scripts/measure-compute.py --cache ~/l8s-measure --logs ~/l8s-measure/logs --values models.yaml --model my-model
```

It runs llama.cpp on the model at two contexts and prints the lines to add to the model's entry. Add them, and install with the file again. The machine needs memory for the model's files, plus its KV cache for 4 slots of 8,192 tokens. With too little for llama.cpp's own copy of the weights, add `--no-repack`. It refuses a model with a draft model, or the `mtp` or `dflash` label.

To measure a whisper.cpp, Kokoro, or stable-diffusion.cpp model:

1. Serve it on the CPU with `resources.requests.memory` set, and restart Lemonade's pod.
2. Read the container's `/sys/fs/cgroup/memory.current`.
3. Send the model the largest request the gateway takes, and read `/sys/fs/cgroup/memory.peak`.
4. Set `computeMiB` to the rise, minus `weightsMiB`, rounded up.
