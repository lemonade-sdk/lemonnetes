# Serve models

## Declare models

Lemonade runs with `offline` on, and its pod reaches nothing, so it serves only models you declare. The chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml) pins the models Lemonade suggests on the recipes CI serves. List them, see one's files and memory, and add it, on Linux or in PowerShell:

```bash
l8s models catalog --lemonade-label vision
l8s models show Llama-3.2-3B-Instruct-GGUF
l8s models add Llama-3.2-3B-Instruct-GGUF
```

`add` keeps the install's other models and settings, and upgrades it as `l8s install --values` does. With the chart's default engines, each chat model gets one, for keys with no tags. With `engines` declared, or with `--label`, `add` declares one for each new model, for keys with `--label`'s tags, or none. `--label` first writes the default engines into the install's values, so a model added later gets an engine only from `add` or `engines`. On [several hosts](several-hosts.md), an engine needs its host: `add` puts it on the only host, and with more, refuses, so declare it in values. `l8s models list` shows the install's models and engines.

A values file names catalog models too:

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
        files:
          Qwen3-0.6B-Q4_0.gguf: "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"
```

Upgrade with the file:

```bash
l8s install --values models.yaml
```

Through Helm's hooks, a download Job takes turns with Lemonade. Only it, the ROCm build Jobs on several hosts, and the [docs fetcher](shared-tools.md) reach the internet:

1. Before every upgrade or rollback, even one that changes no model, a Job stops Lemonade, ending what it serves, and waits for its pod to go. A first install creates Lemonade stopped.
2. The download Job takes Lemonade's devices and volume, runs Lemonade to download the models the volume lacks and their engine builds, and checks that each pinned model has exactly the pinned files, each matching its pin.
3. Helm applies the release, and a last Job starts Lemonade, whose pod checks the pins again before serving each model.

- **Time:** `l8s install` waits up to 30 minutes for the download. With Helm, `--timeout` defaults to 5 minutes, so give a large model longer. `l8s logs download -f` shows progress.
- **The catalog:** [catalog.py](../../.github/scripts/catalog.py) writes it from Lemonade's model list at the chart's Lemonade, with each file's pin and size from Hugging Face, and a GGUF's KV cache and expert count from its header, or a comment saying why not. It records what it read, and every pull request checks the catalog against that record, offline. A check nightly, and a workflow on Dependabot's Lemonade bump, write it again from Lemonade and Hugging Face.
- **Model and ModelDeployment objects:** the chart writes them from values, one for each served model and each engine, and the gateway routes by them. Lemonade's registration and download come from the same values, so change values, by hand, with `l8s`, or with a [GitOps tool](other-distributions.md#gitops-tools), never the objects.
- **Fields:** `weightsMiB`, `kvCacheKiBPerToken`, `kvCacheMiBPerSlot`, `computeKiBPerToken`, and `computeMiB` size Lemonade's memory request on the CPU, and the first three, the check against a host's GPU memory on a device; `ctxSize` is an engine's default context on a device ([Size engines](#size-engines)). `thinking`, `sampling`, and `thinkingSampling` set how its engines start ([Thinking and sampling](#thinking-and-sampling)). `moe: true` marks a mixture-of-experts model, for [the batch size it takes](#what-lemonade-features-work-and-how-to-set-them). `recipe`, `checkpoints`, `labels`, `recipeOptions`, and `source` are Lemonade's [custom models](https://github.com/lemonade-sdk/lemonade/blob/main/docs/guide/configuration/custom-models.md) fields. A vision model adds an `mmproj` role beside `main`.
- **Recipes:** `recipe` is one of the [seven the chart accepts](../design.md#the-recipes-the-chart-accepts). With `hosts`, only `llamacpp` works.
  - Chat: `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm`.
  - Embeddings and reranking: `llamacpp`, labeled `embeddings` or `reranking`.
  - Speech to text: `whispercpp`, such as the catalog's `Whisper-Large-v3-Turbo`, or `Whisper-Tiny` for tests.
  - Text to speech: `kokoro`, such as the catalog's `kokoro-v1`.
  - Images: `sd-cpp`.

  With `backend: cpu`, the chart runs `whispercpp` and `sd-cpp` on the CPU too, where Lemonade would pick their Vulkan build.
- **`vllm` and `flm` models have no `files`:** Lemonade lists a vLLM model as one snapshot directory, and FastFlowLM keeps its own downloads. Approving one approves a name: each new download, as onto a new volume, fetches what the repository holds then. `flm` needs the NPU in [`devices`](lemonade-on-kubernetes.md#change-a-setting), and CI doesn't test it. Engine slot and cache settings apply only to `llamacpp` and `llamacpp-hrx`.
- **Engine builds:** the Job runs `lemonade backends install` with Lemonade's devices. It installs the llama.cpp build `backend` names, or with `auto`, one already on the volume, or else Vulkan's. A newer chart's image pins newer builds.
- **Pins:** name each file by its path in the repository. Pin every file a role loads, each shard of a split GGUF included. A `kokoro` model pins its `index.json`, and the `model` and `voices` files it names. Quote each pin, so YAML reads it as text.
  - A file's pin is the SHA-256 Hugging Face lists as its `lfs.oid`:

    ```bash
    curl -s "https://huggingface.co/api/models/unsloth/Qwen3-0.6B-GGUF/tree/main?recursive=true"
    ```

  - For a file with no `lfs` entry, pin a downloaded copy's `sha256sum`.
- **Cost of the checks:** hashing runs at about 1.9 GB/s on a Strix Halo's local NVMe. So a 20 GB model adds about 10 seconds to each Job run and each start of Lemonade. Network storage takes longer.
- **A file that differs from its pin** at download fails the Job and the upgrade at once. Lemonade stays stopped, and `l8s logs download` shows a `FAILED` line. Hugging Face's copy may have changed since you took the pin, and Lemonade can't fetch an older revision. `helm -n lemonade rollback lemonade` restores the previous models.

  A file changed later keeps Lemonade's pod from starting, with a `FAILED` line in `kubectl -n lemonade logs deploy/lemonade -c download`, or with `hosts`, `kubectl -n lemonade logs deploy/lemonade-<node> -c import`. Check the pin, or rerun `l8s install`, with the flags you installed with, such as `--cpu` or `--no-k3s`, to download each differing file again.
- **A model deleted through Lemonade's API** keeps its files, and Lemonade's pod from starting until an upgrade registers it again.
- **Changing a model:** declared models never update on their own: Lemonade refuses `lemonade pull`, `lemonade update-models`, and update checks. When an upgrade changes a model's checkpoint or recipe, in values or in the catalog, the download Job deletes its old registration, then downloads and checks the new files. A changed `source` fails the import, so give that model a new name.
- **Removing a model** from `models` deletes its files at that upgrade, except files another model uses. With no models left, no Job runs, and the files stay until an upgrade declares one.

## What Lemonade features work, and how to set them

Apps use a person's key through the gateway, or [without it](lemonade-on-kubernetes.md#run-it-without-the-gateway), the `api-key` on Lemonade's Service. With the gateway, only operators should use it, since it skips the gateway's keys and labels:

```bash
kubectl -n lemonade port-forward svc/lemonade-lemonade 13305
```

| Route or command | Through the gateway | On Lemonade's Service |
| --- | --- | --- |
| `/v1/chat/completions` | Yes | Yes |
| `/v1/responses` | Yes, without stored responses | Yes |
| Anthropic's `/v1/messages` | Yes | Yes |
| `/v1/models` and `/v1/models/{id}` | The models an engine serves for the key's tags | Yes |
| Lemonade's `/api/v1` prefix | As an alias of each `/v1` route here, with the same checks, except `/v1/messages`, which Lemonade serves only at `/v1` | Yes |
| `/v1/completions` | No | Yes |
| `/v1/embeddings` and `/v1/rerank` | With a `llamacpp` model labeled `embeddings` or `reranking`, on one host or several | Yes |
| Ollama's `/api/chat` and others | No | From an app that sends the key |
| Lemonade's `/mcp` | No: its tools load, pull, and delete models with Lemonade's one key, across labels; the gateway's `/mcp` serves [shared tools](shared-tools.md) | Yes |
| Lemonade's router, `collection.router` models | No: the gateway picks the engine by the key's label | No: `models` refuses the recipe |
| Cloud offload, `/v1/cloud/*` | No | No: the pod removes `cloud_providers`, since data would leave the host |
| Telemetry, and its token-usage log | No | No: the pod removes `telemetry`, whose traces hold content unless hidden; the gateway's [metrics](../design.md#metrics-and-the-dashboard) count tokens per engine |
| Lemonade's web app | No: [Open WebUI](connect-apps.md#open-webui) serves chat in the cluster | Not tried |
| `lemonade load` and unload | No: the gateway asks Lemonade to load each engine once it's ready | Yes; backend arguments need the `admin-api-key`, which `l8s models load` uses |
| `lemonade pull` and update | No | No: [declare models](#declare-models) instead |
| `lemonade delete` | No | No: the pod can't write the volume, so remove the model from `models` and upgrade |
| `/v1/audio/transcriptions`, `/v1/audio/speech`, and `/v1/images/generations` | With a `whispercpp`, `kokoro`, or `sd-cpp` model, on one host for now, uploads only, with bounds on each request's work | Yes |
| Realtime transcription, image edits, and video | No | Not tried |

To configure Lemonade:

- **`backend`:** the llama.cpp build: `auto`, `vulkan`, `rocm`, `cuda`, or `cpu`.
- **`settings`:** Lemonade's settings, by their `config.json` names, such as `ctx_size` or `llamacpp.vulkan_args`.
- **`recipeOptions`:** a model's own options, such as `ctx_size` or `llamacpp_args`.
- **What the chart sets:**
  - It refuses `settings.offline`, always on, and `settings.port`. Use `service.port`.
  - At each start, Lemonade's pod drops a saved `model_catalogs`, `telemetry`, or `cloud_providers`, since they'd reach the network. It turns every model's `auto_update` off.
  - An engine's `ctx_size` is its `ctxSize` times `engineParallel`. With engines, `max_loaded_models` defaults to their count.
  - Every `llamacpp` and `llamacpp-hrx` model runs with `--cache-ram 0` after its own arguments, with or without the gateway ([why](../design.md#llamacpps-host-memory-cache-off)).
  - Every `llamacpp` and `llamacpp-hrx` engine also gets `-fa on`, unless the model sets flash attention itself ([findings](../findings.md#two-engine-flags-changed-speed-the-others-measured-didnt-help)).
  - An `embeddings` or `reranking` model's engine also gets `-b` and `-ub` of its `ctxSize`. llama-server can't split one input across batches, and otherwise refuses one past 512 tokens. A `moe: true` model gets `-b 2048 -ub 2048` instead, which sped up mixture-of-experts models' prefill in the same findings. A model that sets either keeps its own.
  - The chart refuses `--cache-ram`, `--kv-unified` (`-kvu`), `--kv-unified-per-slot`, and `--slot-save-path` in any model's `llamacpp_args` or `hrx_args`, and slots or `--cache-idle-slots`, quoted or not, in a model an engine serves ([why](../design.md#llamacpps-host-memory-cache-off)).
  - It also refuses a batch, slots, flash attention, the prompt-cache flags, or the shared KV cache and saved slots in `settings.llamacpp`'s or `settings.hrx`'s arguments, which Lemonade adds to every model's: set the first four in the model's own.
  - It refuses a flag spelled two ways in one model's arguments or one setting, such as `--ubatch_size` and `--ubatch-size`, which llama.cpp reads as one flag: Lemonade sorts the arguments it passes on, so either may come last.
  - Lemonade's eviction isn't supported yet: the chart refuses `auto_evict`, its threshold and idle timeouts, `evict_weight_factor`, and `pinned`, in `settings` and in a model's `recipeOptions`, since eviction would unload or shrink engines the gateway counts as loaded.
  - `l8s models load` refuses the same in `--llamacpp-args`, `--hrx-args`, or `--rocmfpx-args`, and adds `--cache-ram 0` after them, since they replace the chart's.
  - For a model an engine serves, `l8s models load` refuses `--llamacpp-args`, `--hrx-args`, `--rocmfpx-args`, and `--save-options` outright, since they'd replace the engine's. Set `recipeOptions.llamacpp_args` or `hrx_args`, and `engineParallel`, in values.

## Thinking and sampling

The catalog marks `thinking: optional` on a model whose chat template takes `enable_thinking`, such as Qwen3, Qwen3.5, and Qwen3.6, and `thinking: always` where the card says it always thinks, such as gpt-oss, or gives no reliable way off, such as LFM3 and K2-Horizon. `l8s models show` says which. An optional model's engines start with thinking off ([why](../design.md#thinking-off-and-each-cards-sampling)). A request turns it on with `{"chat_template_kwargs": {"enable_thinking": true}}`, the only key the gateway takes there, or with a reasoning effort:

| Route | Field | Thinking |
| --- | --- | --- |
| `/v1/chat/completions` | `reasoning_effort` | Off for `none`, `off`, or `minimal`, on for any other |
| `/v1/responses` | `reasoning.effort` | The same |
| `/v1/messages` | `thinking` | Stays off |

The gateway takes the mode the engine will use: off for an effort of `none` or `off`, which llama-server holds over `enable_thinking`, and on chat completions for Lemonade's own `enable_thinking` or `thinking` of false; else `enable_thinking`; else the effort. It fills the card's sampling for that mode, `thinkingSampling` or `sampling`, in each field the request leaves out. Without the gateway, llama-server turns thinking off for a `reasoning_effort` of `none` or `off`, and turns it on for none ([source](https://github.com/ggml-org/llama.cpp/blob/b12973/tools/server/server-common.cpp#L1653-L1671)). On `/v1/messages`, Lemonade drops both, so an engine for clients such as Claude Code sets `thinking: true`, which the chart takes only on a `thinking: optional` model. For a model you declare, set `thinking: optional` to start its engines without thinking.

Thinking counts in `max_tokens`: at 1,024 tokens, 16 of 30 Qwen3.6-35B-A3B answers ran out while thinking ([findings](../findings.md#on-an-r9700-qwen36-35b-a3b-answered-as-accurately-with-thinking-off-as-on-in-three-tasks-with-5-to-29-times-fewer-output-tokens)).

A catalog model's `sampling` and `thinkingSampling` are its card's `temperature`, `top_p`, `top_k`, `min_p`, and `presence_penalty`, and [catalog-inputs.json](../../.github/scripts/catalog-inputs.json) links each card. `sampling` becomes llama-server's defaults, which a request's own fields override. The catalog leaves out a card's `repetition_penalty`, since llama.cpp's covers only the last 64 tokens, and takes the text set where a card gives one for images too.

A bot writes the catalog, so the chart takes from a catalog model only those fields, `ctxSize`, the recipe options the catalog uses, and `--diffusion-fa` and `--offload-to-cpu` in its arguments, and refuses any other at render. A model you declare keeps its own arguments, under the rules above.

## Size engines

Each engine is a full copy of its model, with KV cache for `engineParallel` requests at once, 4 by default, each of `ctxSize` tokens. The gateway sends it that many at a time, and each slot's prompt cache holds one conversation. A lower `engineParallel` fits more engines, with more requests waiting at the gateway.

`ctxSize` sets a `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm` engine's context, and is refused on other recipes. An engine without one gets its model's `ctxSize` from the catalog on a device, or else 16,384, and 4,096 on the CPU. Agents need at least 16,384, since Claude Code's first request alone is 9,600 to 9,800 tokens ([findings](../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).

The catalog gives a chat model 65,536 or 32,768 tokens a slot where its 4 slots hold at most the 9,216 MiB of KV cache that 16,384 tokens give Qwen3-4B, its GGUF was trained on that context, and its engine, as the GPU check below counts it, fits the smallest of an R9700's 32,624 MiB and a Strix Halo's 64,042 MiB that it fit at 16,384. These fits are derived, not measured. `l8s models show` gives a model's `ctxSize`, its KV cache per token, and an engine's memory on the CPU and a GPU.

An engine's label is its tags within its model's `approvedFor`, which defaults to every tag the model's engines serve. Changing either makes a new Model and new engines under new names. Old engines keep their label until the upgrade deletes them. New ones take work once the old Model is gone. The upgrade restarts Lemonade, ending the old engines' processes and caches, so no engine holds data of two labels. The old registration stays on the volume until you delete it:

```bash
kubectl -n lemonade exec deploy/lemonade -- lemonade delete user.<old model>
```

### On a GPU

The gateway loads every engine at once, so the chart checks that each host's engines fit its `gpuMemoryMiB`. Each engine counts its model's `weightsMiB`, `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`, `kvCacheMiBPerSlot` times `engineParallel`, and `engineOverheadMiB`, 1,536 by default, for its compute buffer and working memory, which no run at the chart's flags has measured yet. Past `gpuMemoryMiB`, Helm stops the install or upgrade before it changes the release:

```text
the engines on host host-1 take 119096 MiB of GPU memory, more than its gpuMemoryMiB, 64042: qwen3-6-35b-a3b-gguf-98c881 29095 MiB, gpt-oss-120b-mxfp-gguf-07be7a 64619 MiB, qwen3-coder-30b-a3b-instruct-gguf-9378da 25382 MiB, each its weights, KV cache, and engineOverheadMiB. Serve fewer engines there, give them a smaller ctxSize, or lower engineParallel, each engine's slots: docs/playbooks/models.md, Size engines
```

gpt-oss-120b-mxfp-GGUF alone, for example, takes 64,619 MiB at the defaults, more than a Strix Halo's 64,042. At an `engineParallel` of 3, it takes 63,961, and with 4 slots at a `ctxSize` of 12,032, 64,007.

`l8s install` sets `gpuMemoryMiB` once, from the device memory amdgpu's compute driver, KFD, reports in `/sys/class/kfd`: on an APU, such as a Strix Halo, its GTT, 64,042 MiB at the kernel's default cap, and on a discrete GPU, its VRAM, such as an R9700's 32,624 MiB ([why](../design.md#engines-sized-under-the-gpus-memory)). With several GPUs, it takes the smallest, since Lemonade's pod may get any. After you change the GTT cap (`ttm.pages_limit`) or the BIOS carve-out, run `l8s install` again. With [several hosts](several-hosts.md), set each host's in its `hosts` entry, as `l8s join` prints it. On a host joined another way, this prints each KFD node's SIMDs and memory in bytes; a node with SIMDs is a GPU, and its `size_in_bytes` divided by 1,048,576 is its MiB:

```bash
grep -H -e simd_count -e size_in_bytes /sys/class/kfd/kfd/topology/nodes/*/properties /sys/class/kfd/kfd/topology/nodes/*/mem_banks/*/properties
```

Without `gpuMemoryMiB`, the chart checks nothing: on the CPU, on Windows, after `l8s install --no-k3s`, on a kernel built without KFD, or with Helm alone. Nor does it count a model `l8s models load` adds beside the engines. An engine past the GPU's memory still loads, into the host's, and runs slower ([findings](../findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)).

### Lemonade's host memory

With the gateway, Lemonade's pod requests 512 MiB of host memory. On a device, it adds `engineMemoryMiB` per engine, 1,024 by default, for the engine's process; that isn't measured. On the CPU, it adds each model's `weightsMiB` once, for its files' page cache, and for each engine ([findings](../findings.md#on-the-cpu-each-engine-holds-its-own-copy-of-its-weights-its-kv-cache-and-a-compute-buffer-its-batch-sizes-beside-one-page-cached-copy-of-the-files)):

- the model's `weightsMiB` again, for the copy each llama.cpp engine repacks, or another recipe's engine loads;
- `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`, and `kvCacheMiBPerSlot` times `engineParallel`, the fixed cache of sliding-window layers, such as Gemma's, a hybrid model's recurrent state, such as Qwen3.6's, and llama.cpp's output buffer, up to 1 MiB;
- for llama.cpp, a compute buffer of its batch times `computeKiBPerToken` and 2 bytes per token of `ctxSize`, 27 MiB, and for a model with an `mmproj`, its vision projector's compute buffer, `computeMiB`; for other recipes, `computeMiB`. The batch is 512, 2,048 for `moe: true`, an embedding or reranking engine's `ctxSize`, or the model's own `-ub`, at most its `-b`, or 2,048 without one, as llama.cpp caps it.

For Qwen3-4B-Instruct-2507 at the CPU's default `ctxSize`, an engine takes 2,382 MiB of weights, 2,304 MiB of KV cache, and an 87 MiB compute buffer. A recipe that takes no `ctxSize` needs no KV fields. An encoder, such as the catalog's reranker, keeps no KV cache in llama.cpp, so its `kvCacheKiBPerToken` is 0.

The catalog's larger models run on the CPU too. With one engine each at the defaults, Lemonade's pod requests 24,649 MiB for gpt-oss-20b-mxfp4-GGUF, 35,599 MiB for Qwen3-30B-A3B-Instruct-2507-GGUF, 37,845 MiB for Qwen3-Coder-30B-A3B-Instruct-GGUF, 46,052 MiB for Qwen3.6-35B-A3B-GGUF, and 122,753 MiB for gpt-oss-120b-mxfp-GGUF: about twice each model's files, since the page cache and the engine each hold a copy.

### A model the catalog hasn't measured, on the CPU

The catalog has these fields for Qwen3-0.6B-GGUF, Qwen3-4B-Instruct-2507-GGUF, Qwen3-30B-A3B-Instruct-2507-GGUF, Qwen3-Coder-30B-A3B-Instruct-GGUF, Qwen3.6-35B-A3B-GGUF, Gemma-3-4b-it-GGUF, Llama-3.2-3B-Instruct-GGUF, Phi-4-mini-instruct-GGUF, gpt-oss-20b-mxfp4-GGUF, gpt-oss-120b-mxfp-GGUF, Qwen3-Embedding-0.6B-GGUF, bge-reranker-v2-m3-GGUF, Whisper-Tiny, Whisper-Large-v3-Turbo, and kokoro-v1; `l8s models catalog` says "not measured" for the rest. They still work on a GPU, where `engineMemoryMiB` sizes each engine's host memory.

The chart doesn't guess an engine's memory. If a model you serve on the CPU lacks one of these fields, the install stops before it changes anything, with a message such as:

```text
model Qwen3-Coder-Next-GGUF needs kvCacheMiBPerSlot: on the CPU, Lemonade's memory request holds engine qwen3-coder-next-gguf-cee0ec's fixed KV cache per slot. Name a catalog model that has it, or measure it with .github/scripts/measure-compute.py, as the models playbook's section on a model the catalog hasn't measured says
```

It means the chart can't tell Kubernetes how much memory that engine needs. You can:

- name a catalog model that has the fields, or serve the model on a GPU, which doesn't need them;
- set Lemonade's memory yourself, in `resources.requests.memory`, which the chart then requests as it is;
- or measure the model.

To measure a llama.cpp model, declare it in your values file with its pins, as [Declare models](#declare-models) shows. Then, on Linux on x86-64 with Python 3 and Docker, from the repository's root, run:

```bash
python3 .github/scripts/measure-compute.py --cache ~/l8s-measure --logs ~/l8s-measure/logs --values models.yaml --model my-model
```

It downloads the model's pinned files into `~/l8s-measure`, starts llama.cpp as Lemonade's engines would, at two contexts, keeps each run's log in `~/l8s-measure/logs`, and prints the lines to add to the model's entry: `weightsMiB`, `kvCacheKiBPerToken`, `kvCacheMiBPerSlot`, `computeKiBPerToken`, and for a model with an `mmproj`, `computeMiB`. The machine needs memory for the model's files, plus its KV cache for 4 slots of 8,192 tokens. With too little memory for llama.cpp's own copy of the weights, add `--no-repack`, which keeps them mapped. It refuses a model with a draft model, or the `mtp` or `dflash` label, since Lemonade starts speculative decoding for those, which the script doesn't. Add the lines, and install with the file again.

For a whisper.cpp, Kokoro, or stable-diffusion.cpp model, the script doesn't apply. Serve the model on the CPU with `resources.requests.memory` set, and restart Lemonade's pod. Read the container's `/sys/fs/cgroup/memory.current`, send the model the largest request the gateway takes, and read `/sys/fs/cgroup/memory.peak`. Set `computeMiB` to the rise, minus `weightsMiB`, rounded up.
