# Serve models

## Declare models

Lemonade runs with `offline` on, and its pod reaches nothing, so it serves only models you declare. The chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml) pins the models Lemonade suggests on the recipes CI serves. List them, see one's files and memory, and add it, on Linux or in PowerShell:

```bash
l8s models catalog --lemonade-label vision
l8s models show Llama-3.2-3B-Instruct-GGUF
l8s models add Llama-3.2-3B-Instruct-GGUF
```

`add` keeps the install's other models and settings, and upgrades it as `l8s install --values` does. With the chart's default engines, each chat model gets one, for keys with no tags. With `engines` declared, or with `--label`, `add` declares one for each new model, for keys with `--label`'s tags, or none. `--label` first writes the default engines into the install's values, so a model added later gets an engine only from `add` or `engines`. On [several hosts](several-hosts.md), each engine runs on every host its tags trust. `l8s models list` shows the install's models and engines.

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
        revision: "50968a4468ef4233ed78cd7c3de230dd1d61a56b"
        files:
          Qwen3-0.6B-Q4_0.gguf: "33bcc57074ec7b6eada5a90651ee546ec0c2b271002c22baf9f1b2dd1e8f75cb"
```

Upgrade with the file:

```bash
l8s install --values models.yaml
```

Through Helm's hooks, a download Job runs at every install, upgrade, and rollback. Only it, the ROCm build Jobs on several hosts, and the [docs fetcher](shared-tools.md) reach the internet:

1. When the engine builds change and installing them needs Lemonade's devices, as with a `backend` of `auto`, `rocm`, or `cuda`, or an `flm` model, a Job first stops Lemonade, which drains its open answers, and waits for its pod to go, so the download Job can take its devices. A renderer that doesn't read the cluster, such as Argo CD, can't tell whether they changed, so this stop comes at every sync. With `cpu` or `vulkan`, Lemonade keeps serving.
2. The download Job runs Lemonade on the volume to download the models the volume lacks, installs each new set of engine builds in a directory of its own, beside the builds Lemonade runs, and checks that each pinned model has exactly the pinned files, each matching its pin. It deletes a model values no longer declare at the next upgrade, once its engines have stopped.
3. Helm applies the release. Helm 4's `--wait` then waits until Lemonade's pod is ready, each Job has finished, the volume is bound, and each ModelDeployment is `Ready`, which it is once its engine serves. Helm 3's `--wait` reads no ModelDeployment, and waits for Jobs only with `--wait-for-jobs`, so after it, `l8s status` says when the engines serve. On one host with Helm 4, an install's download runs before this, so `helm install --wait` ends with the models serving; with several hosts, or with Helm 3, it runs after, so install without `--wait` ([Troubleshooting](troubleshooting.md)). New engine builds restart it once, onto them, after a drain; otherwise it keeps running. After a rollback, or with several hosts an install, that stopped Lemonade, a last Job starts it. With the gateway, a container in Lemonade's pod checks each model's files against their pins before it registers the model, then registers its engines, once the kubelet delivers the new list. It checks a model again within 10 s whenever any of its files changes, and while one that Lemonade serves differs from its pins, Lemonade's pod is unready, so no request reaches it. Without it, the pod checks every pin before Lemonade starts.

- **Time:** `l8s install` waits up to 30 minutes for the download. With Helm, `--timeout` defaults to 5 minutes, so give a large model longer. `l8s install` shows its progress as it waits, and `l8s logs download -f` shows the Job's log.
- **A failed download,** such as a wrong pin, leaves Lemonade serving its previous models, unless it stopped for engine builds that need its devices. `l8s install` then prints why and rolls back to the last revision that deployed, as [Troubleshooting](troubleshooting.md) says.
- **The catalog:** [catalog.py](../../.github/scripts/catalog.py) writes it from Lemonade's model list at the chart's Lemonade, with each file's pin and size from Hugging Face, and a GGUF's KV cache and expert count from its header, or a comment saying why not. It records what it read, and every pull request checks the catalog against that record, offline. A check nightly, and a workflow on Dependabot's Lemonade bump, write it again from Lemonade and Hugging Face.
- **Model and ModelDeployment objects:** the chart writes them from values, one for each served model and each engine, and the gateway routes by them. Lemonade's registration and download come from the same values, so change values, by hand, with `l8s`, or with a [GitOps tool](other-distributions.md#gitops-tools), never the objects.
- **Fields:** `weightsMiB`, `kvCacheKiBPerToken`, `kvCacheMiBPerSlot`, `computeKiBPerToken`, and `computeMiB` size Lemonade's memory request on the CPU, and the first three, the check against a host's GPU memory on a device; `ctxSize` is an engine's default context on a device ([Size engines](#size-engines)). `thinking`, `sampling`, and `thinkingSampling` set how its engines start ([Thinking and sampling](#thinking-and-sampling)). `moe: true` marks a mixture-of-experts model, for [the batch size it takes](#what-lemonade-features-work-and-how-to-set-them). `recipe`, `checkpoints`, `labels`, `recipeOptions`, and `source` are Lemonade's [custom models](https://github.com/lemonade-sdk/lemonade/blob/main/docs/guide/configuration/custom-models.md) fields. A vision model adds an `mmproj` role beside `main`.
- **Recipes:** `recipe` is one of the [seven the chart accepts](../design.md#the-recipes-the-chart-accepts). With [several hosts](several-hosts.md), `llamacpp`, `whispercpp`, `kokoro`, and `sd-cpp` work.
  - Chat: `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm`.
  - Embeddings and reranking: `llamacpp`, labeled `embeddings` or `reranking`.
  - Speech to text: `whispercpp`, such as the catalog's `Whisper-Large-v3-Turbo`, or `Whisper-Tiny` for tests.
  - Text to speech: `kokoro`, such as the catalog's `kokoro-v1`.
  - Images: `sd-cpp`.

  With `backend: cpu`, the chart runs `whispercpp` and `sd-cpp` on the CPU too, where Lemonade would pick their Vulkan build; with several hosts, each host's kind sets their backend.
- **`vllm` models run Lemonade's own image:** vLLM's Triton compiles at runtime, and Lemonnetes's slim image, which every other engine runs by default, has no compiler, so a pod with a `vllm` engine runs `image`.
- **`vllm` models pin their whole snapshot:** Lemonade lists a vLLM model as one snapshot directory, so its `files` name every file in it, and its `revision` is required. The download's error lists the files it found, when they differ from the pins. A vLLM engine needs a GPU: Lemonade refuses to download one where it finds none.
- **`flm` models have no `files`:** FastFlowLM keeps its own downloads. Approving one approves a name: each new download, as onto a new volume, fetches what the repository holds then. `flm` needs the NPU in [`devices`](lemonade-on-kubernetes.md#change-a-setting), and CI doesn't test it. Engine slot and cache settings apply only to `llamacpp` and `llamacpp-hrx`.
- **Engine builds:** when they change, the Job runs `lemonade backends install` with Lemonade's devices. It installs the llama.cpp build `backend` names, or with `auto`, one already on the volume, or else Vulkan's. A newer chart's image pins newer builds.
- **Pins:** name each file by its path in the repository. Pin every file a role loads, each shard of a split GGUF included. A `kokoro` model pins its `index.json`, and the `model` and `voices` files it names. Quote each pin, so YAML reads it as text.
  - A file's pin is the SHA-256 Hugging Face lists as its `lfs.oid`:

    ```bash
    curl -s "https://huggingface.co/api/models/unsloth/Qwen3-0.6B-GGUF/tree/main?recursive=true"
    ```

  - For a file with no `lfs` entry, pin a downloaded copy's `sha256sum`.
- **Revision:** a checkpoint's `revision`, the Hugging Face commit its files must come from, which `vllm` models require and the others may give. Lemonade downloads a repository as its `main` branch stands, and can't fetch a chosen revision, so the check fails when `main` has moved past the pin, naming both, as a changed file fails its pin. The commit is the repository's `sha`, quoted, as for the pins:

  ```bash
  curl -s "https://huggingface.co/api/models/unsloth/Qwen3-0.6B-GGUF" | jq -r .sha
  ```

- **When Hugging Face's `main` moves,** a model pinned to its old revision or files fails its next download, and the upgrade with it, while Lemonade keeps serving what it served. Read the new revision and the files' pins from Hugging Face's API, as above, check what changed in the repository, and install with the new ones; with a new revision, the download Job downloads that repository's models again.
- **Cost of the checks:** hashing runs at about 1.9 GB/s on a Strix Halo's local NVMe. So a 20 GB model adds about 10 seconds to each Job run, and to each check in Lemonade's pod: at each start, and whenever its files change. Network storage takes longer.
- **A file that differs from its pin** at download fails the Job and the upgrade at once. Lemonade keeps serving what it served, and `l8s logs download` shows a `FAILED` line. Hugging Face's copy may have changed since you took the pin, and Lemonade can't fetch an older revision. `helm -n lemonade rollback lemonade <revision>`, with the revision before the failed one from `helm -n lemonade history lemonade`, restores the previous models.

  A file changed later keeps its model's engines unready, with the reason `NotRegistered` in `kubectl -n lemonade get modeldeployments -o wide`, and a `FAILED` line in `kubectl -n lemonade logs deploy/lemonade -c register`, or with several hosts, `deploy/lemonade-<node>`. Lemonade's other engines keep serving. Without the gateway, it keeps Lemonade's pod from starting, with the line in `-c import`. Check the pin, or rerun `l8s install`, with the flags you installed with, such as `--cpu` or `--no-k3s`, to download each differing file again.
- **A model deleted through Lemonade's API** keeps its files, which only the download Job deletes, and is registered again when Lemonade's pod restarts.
- **Changing a model:** declared models never update on their own: Lemonade refuses `lemonade pull`, `lemonade update-models`, and update checks. When an upgrade changes a model's checkpoint or recipe, in values or in the catalog, the download Job deletes its old registration, then downloads and checks the new files, and Lemonade's pod drops its own old registration before it registers the new one. Its engines get new names, so they're added and the old ones removed. A changed `source` fails the import, so give that model a new name.
- **Removing a model** from `models` leaves its files on the volume until the upgrade after, which deletes them, except files another model uses, so its engines can finish their answers first. With no models left, no Job runs, and the files stay until an upgrade declares one.

## What restarts Lemonade

With the gateway, adding, removing, or changing a model or an engine leaves Lemonade running: its pod registers new engines, and unloads removed ones once their answers end. A new engine registers once those have unloaded, so Lemonade's memory holds no more engines than its request counts; the gateway holds requests for it meanwhile, up to `gateway.holdSeconds`. With several hosts, that holds on a host that already has the engine's model. The rest restarts Lemonade, which first gives its open answers up to `drainSeconds`, while the gateway holds new requests up to `gateway.holdSeconds`:

| Change | Restarts |
| --- | --- |
| `image`, `backend`, `settings`, `devices`, `deviceGroups`, `resources`, `priority`, or `drainSeconds` | Each Lemonade whose pod the value reaches |
| A change of engine builds, such as `settings.llamacpp.vulkan_bin` | Lemonade, once, after a drain, onto builds the download Job installed beside it; with builds Lemonade picks by its devices, it stops while the Job installs them instead. With several hosts, each host whose build changes |
| A rollback to the install's revision, with builds Lemonade picks by its devices | On one host, Lemonade stops while the download Job runs: Helm runs that revision's hooks as it rendered them at install, when it found no Lemonade to compare |
| With several hosts, a model new to a host | That host's Lemonade, since its models are its pod's image volumes |
| With several hosts, a host added or removed | That host's Lemonade. A first `rocm` kind in `hostKinds` also restarts every other host's, whose settings then name ROCm's install method |

`engineParallel` and `engineMemoryMiB` restart nothing; a new `engineParallel` renames every llama.cpp engine, so each is added and the old one removed.

### Engine builds, by backend

On one host, what a change of engine builds costs depends on `backend`, and on each model's own backend in its `recipeOptions`:

| Builds | When they change | Under Argo CD, or any tool that renders without reading the cluster |
| --- | --- | --- |
| `cpu` and `vulkan` | The download Job installs them beside a serving Lemonade, and Lemonade restarts once onto them, after a drain | The same: a sync that changes nothing stops nothing |
| `auto`, `rocm`, `cuda`, and an `flm` model's | Lemonade picks these by the devices it sees, so the Job installs them holding those devices, and Lemonade stops while it runs | Lemonade stops at every sync, since the chart can't read whether they changed |

The second row lasts until Lemonade can install a ROCm or CUDA build for a named GPU; today it installs one only where it sees that GPU. `l8s install` leaves `backend` at `auto`; to sync without a stop, set `backend: vulkan` or `cpu` yourself.

### Gated models

A gated repository, such as Google's MedGemma, downloads only with a Hugging Face token from an account that accepted the repository's terms on its page. Put the token in a Secret in Lemonnetes's namespace, under the key `token`, and name the Secret in your values file:

```yaml
huggingFace:
  existingSecret: hf-token
```

The token file `hf auth login` writes, `.cache/huggingface/token` in your home folder, can fill the Secret, in either shell:

```bash
kubectl -n lemonade create secret generic hf-token --from-file=token=$HOME/.cache/huggingface/token
```

- **Only the download Job gets it,** as a file, not as a variable, and Lemonade sends it to Hugging Face for each request there. Lemonade's pod, which serves the models, never mounts it.
- **Pins for a gated repository:** Hugging Face's API gives a gated repository's commit to anyone, but shows its files' `lfs.oid` as asterisks without a token, as it did for `google/medgemma-27b-it` in December 2026. Ask with a token that may read it, `-H "Authorization: Bearer $(cat ~/.cache/huggingface/token)"`, and pin each file as [Pins](#declare-models) says.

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
| `/v1/audio/transcriptions`, `/v1/audio/speech`, and `/v1/images/generations` | With a `whispercpp`, `kokoro`, or `sd-cpp` model, uploads only, with bounds on each request's work | Yes |
| Realtime transcription, image edits, and video | No | Not tried |

To configure Lemonade:

- **`backend`:** the llama.cpp build: `auto`, `vulkan`, `rocm`, `cuda`, or `cpu`.
- **`settings`:** Lemonade's settings, by their `config.json` names, such as `ctx_size` or `llamacpp.vulkan_args`.
- **`recipeOptions`:** a model's own options, such as `ctx_size` or `llamacpp_args`.
- **What the chart sets:**
  - It refuses `settings.offline`, always on, `settings.telemetry`, always off in every pod, since Lemonade's telemetry exports each request's prompt and answer, and `settings.port`. Use `service.port`.
  - Lemonade saves settings only in its pod's own `emptyDir`, so each new pod starts from the chart's, with no `model_catalogs`, `telemetry`, `cloud_providers`, or `log_level` saved before. It turns every model's `auto_update` off.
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

The gateway takes the mode the engine will use: off for an effort of `none` or `off`, which llama-server holds over `enable_thinking`, and on chat completions for Lemonade's own `enable_thinking` or `thinking` of false; else `enable_thinking`; else the effort. It fills the card's sampling for that mode, `thinkingSampling` or `sampling`, as the Model gives it when the request leaves the queue for its engine, in each field the request leaves out. Without the gateway, llama-server turns thinking off for a `reasoning_effort` of `none` or `off`, and turns it on for none ([source](https://github.com/ggml-org/llama.cpp/blob/b12973/tools/server/server-common.cpp#L1653-L1671)). On `/v1/messages`, Lemonade drops both, so an engine for clients such as Claude Code sets `thinking: true`, which the chart takes only on a `thinking: optional` model. For a model you declare, set `thinking: optional` to start its engines without thinking.

Thinking counts in `max_tokens`: at 1,024 tokens, 16 of 30 Qwen3.6-35B-A3B answers ran out while thinking ([findings](../findings.md#on-an-r9700-qwen36-35b-a3b-answered-as-accurately-with-thinking-off-as-on-in-three-tasks-with-5-to-29-times-fewer-output-tokens)).

A catalog model's `sampling` and `thinkingSampling` are its card's `temperature`, `top_p`, `top_k`, `min_p`, and `presence_penalty`, and [catalog-inputs.json](../../.github/scripts/catalog-inputs.json) links each card. `sampling` becomes llama-server's defaults, which a request's own fields override. The catalog leaves out a card's `repetition_penalty`, since llama.cpp's covers only the last 64 tokens, and takes the text set where a card gives one for images too.

A bot writes the catalog, so the chart takes from a catalog model only those fields, `ctxSize`, the recipe options the catalog uses, and `--diffusion-fa` and `--offload-to-cpu` in its arguments, and refuses any other at render. A model you declare keeps its own arguments, under the rules above.

## Size engines

Each engine is a full copy of its model, with KV cache for `engineParallel` requests at once, each of `ctxSize` tokens: 4 by default, and 2 where `l8s install` runs engines on the CPU, unless a `--values` file sets it, then or in an install before. The gateway sends it that many at a time, and each slot's prompt cache holds one conversation. A lower `engineParallel` fits more engines, with more requests waiting at the gateway.

On the CPU, 2 slots serve one person as fast as 4, in 1,154 MiB less for the default model. For Qwen3-4B-Instruct-2507 at a `ctxSize` of 4,096, with 16 threads on 8 cores of a Ryzen AI Max+ 395, each request a prompt of about 450 tokens and 256 tokens out, the medians [range] of 4 runs, taken while other work on the host left the cores used under 17% busy:

| Slots | One chat | Two chats at once | Four chats at once | A chat beside a title and tags request: chat, title | llama-server's KV and buffers (RssAnon) |
| --- | --- | --- | --- | --- | --- |
| 1 | 12.3 s [12.1-12.6] | 24.6 s [24.3-25.8] | 50.2 s [48.6-53.7] | 15.8 s, 7.9 s [0.9-16.9] | 2,378 MiB |
| 2 | 12.2 s [12.1-13.9] | 15.8 s [15.3-16.5] | 29.8 s [28.3-44.3] | 15.0 s, 1.4 s [1.3-1.4] | 2,954 MiB |
| 4 | 12.2 s [12.2-12.6] | 15.5 s [15.3-16.2] | 19.3 s [17.6-24.0] | 13.8 s, 1.6 s [1.5-1.6] | 4,107 MiB |

Each time is the last request's end. With 1 slot, Open WebUI's title and tags requests wait behind the chat. Each slot's KV cache is held from the engine's start, so memory doesn't vary with the load.

`ctxSize` sets a `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm` engine's context, and is refused on other recipes. An engine without one gets its model's `ctxSize` from the catalog on a device, or else 16,384, and 4,096 on the CPU. Agents need at least 16,384, since Claude Code's first request alone is 9,600 to 9,800 tokens ([findings](../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).

The catalog gives a chat model 65,536 or 32,768 tokens a slot where its 4 slots hold at most the 9,216 MiB of KV cache that 16,384 tokens give Qwen3-4B, its GGUF was trained on that context, and its engine, as the GPU check below counts it, fits the smallest of an R9700's 32,624 MiB and a Strix Halo's 64,042 MiB that it fit at 16,384. These fits are derived, not measured. `l8s models show` gives a model's `ctxSize`, its KV cache per token, and an engine's memory on the CPU and a GPU.

An engine's label is its tags within its model's `approvedFor`, which defaults to every tag the model's engines serve. Changing either makes a new Model and new engines under new names. Old engines keep their label until the upgrade deletes them, and once a new version of an engine serves another label, the old one's answers not yet streamed are withheld, as for a retag. Removing an engine, or changing its context or model, lets its open answers finish. New ones take work once the old Model is gone. Lemonade's pod unloads each old engine once its open answers end, ending its process and cache, so no engine holds data of two labels. The old registration stays until Lemonade's pod restarts.

### On a GPU

The gateway loads every engine at once, so the chart checks that each host's engines fit its `gpuMemoryMiB`. Each engine counts its model's `weightsMiB`, `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`, `kvCacheMiBPerSlot` times `engineParallel`, and `engineOverheadMiB`, 1,536 by default, for its compute buffer and working memory, which no run at the chart's flags has measured yet. A `kokoro` engine, or one whose model sets its recipe's backend to `cpu`, runs on the CPU, so it counts in Lemonade's memory request as on a CPU host, not here. Past `gpuMemoryMiB`, Helm stops the install or upgrade before it changes the release:

```text
the engines on host host-1 take 119096 MiB of GPU memory, more than its gpuMemoryMiB, 64042: qwen3-6-35b-a3b-gguf-98c881 29095 MiB, gpt-oss-120b-mxfp-gguf-07be7a 64619 MiB, qwen3-coder-30b-a3b-instruct-gguf-9378da 25382 MiB, each its weights, KV cache, and engineOverheadMiB. Serve fewer engines there, give them a smaller ctxSize, or lower engineParallel, each engine's slots: docs/playbooks/models.md, Size engines
```

gpt-oss-120b-mxfp-GGUF alone, for example, takes 64,619 MiB at the defaults, more than a Strix Halo's 64,042. At an `engineParallel` of 3, it takes 63,961, and with 4 slots at a `ctxSize` of 12,032, 64,007.

`l8s install` sets `gpuMemoryMiB` once, from the device memory amdgpu's compute driver, KFD, reports in `/sys/class/kfd`: on an APU, such as a Strix Halo, its GTT, 64,042 MiB at the kernel's default cap, and on a discrete GPU, its VRAM, such as an R9700's 32,624 MiB ([why](../design.md#engines-sized-under-the-gpus-memory)). With several GPUs, it takes the smallest, since Lemonade's pod may get any. After you change the GTT cap (`ttm.pages_limit`) or the BIOS carve-out, run `l8s install` again. With [several hosts](several-hosts.md), set each kind's in its `hostKinds` entry, the least `l8s join` prints among its hosts. On a host joined another way, this prints each KFD node's SIMDs and memory in bytes; a node with SIMDs is a GPU, and its `size_in_bytes` divided by 1,048,576 is its MiB:

```bash
grep -H -e simd_count -e size_in_bytes /sys/class/kfd/kfd/topology/nodes/*/properties /sys/class/kfd/kfd/topology/nodes/*/mem_banks/*/properties
```

Without `gpuMemoryMiB`, the chart checks nothing: on the CPU, on Windows, after `l8s install --no-k3s`, on a kernel built without KFD, or with Helm alone. Nor does it count a model `l8s models load` adds beside the engines. An engine past the GPU's memory still loads, into the host's, and runs slower ([findings](../findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)).

### Lemonade's host memory

With the gateway, Lemonade's pod requests 512 MiB of host memory, plus what follows. The pod starts at 512 MiB, and control resizes the request in place as engines come and go, without a restart (`kubectl -n lemonade get pod -l app.kubernetes.io/component=lemonade -o jsonpath='{.items[*].spec.containers[0].resources.requests.memory}'` shows it). A new engine registers once the node has given the pod that memory, so one that doesn't fit waits, as `kubectl -n lemonade logs deploy/lemonade -c register` says. Kubernetes refuses to resize a pod past its Node's allocatable memory, so where Helm can read the Node, the chart stops an install or upgrade whose engines need more. Otherwise, as after a Node's memory shrinks, the engines Lemonade hasn't loaded stay unready with the reason `MemoryPastNode`, whose message in `l8s status` gives both sizes, and control asks again once the engines or the Node change. On a device, it adds `engineMemoryMiB` per engine, 1,024 by default, for the engine's process; that isn't measured. On the CPU, it adds each model's `weightsMiB` once, for its files' page cache, and for each engine ([findings](../findings.md#on-the-cpu-each-engine-holds-its-own-copy-of-its-weights-its-kv-cache-and-a-compute-buffer-its-batch-sizes-beside-one-page-cached-copy-of-the-files)):

- the model's `weightsMiB` again, for the copy each llama.cpp engine repacks, or another recipe's engine loads;
- `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`, and `kvCacheMiBPerSlot` times `engineParallel`, the fixed cache of sliding-window layers, such as Gemma's, a hybrid model's recurrent state, such as Qwen3.6's, and llama.cpp's output buffer, up to 1 MiB;
- for llama.cpp, a compute buffer of its batch times `computeKiBPerToken` and 2 bytes per token of `ctxSize`, 27 MiB, and for a model with an `mmproj`, its vision projector's compute buffer, `computeMiB`; for other recipes, `computeMiB`. The batch is 512, 2,048 for `moe: true`, an embedding or reranking engine's `ctxSize`, or the model's own `-ub`, at most its `-b`, or 2,048 without one, as llama.cpp caps it.

For Qwen3-4B-Instruct-2507 at the CPU's default `ctxSize` and `l8s install`'s 2 slots, an engine takes 2,382 MiB of weights, 1,152 MiB of KV cache, and an 87 MiB compute buffer. A recipe that takes no `ctxSize` needs no KV fields. An encoder, such as the catalog's reranker, keeps no KV cache in llama.cpp, so its `kvCacheKiBPerToken` is 0.

The catalog's larger models run on the CPU too. With one engine each at `l8s install`'s defaults, Lemonade's pod requests 24,347 MiB for gpt-oss-20b-mxfp4-GGUF, 34,829 MiB for Qwen3-30B-A3B-Instruct-2507-GGUF, 37,075 MiB for Qwen3-Coder-30B-A3B-Instruct-GGUF, 45,764 MiB for Qwen3.6-35B-A3B-GGUF, and 122,301 MiB for gpt-oss-120b-mxfp-GGUF: about twice each model's files, since the page cache and the engine each hold a copy.

### A model the catalog hasn't measured, on the CPU

The catalog has these fields for Qwen3-0.6B-GGUF, Qwen3-4B-Instruct-2507-GGUF, Qwen3-30B-A3B-Instruct-2507-GGUF, Qwen3-Coder-30B-A3B-Instruct-GGUF, Qwen3.6-35B-A3B-GGUF, Gemma-3-4b-it-GGUF, Llama-3.2-3B-Instruct-GGUF, Phi-4-mini-instruct-GGUF, gpt-oss-20b-mxfp4-GGUF, gpt-oss-120b-mxfp-GGUF, Qwen3-Embedding-0.6B-GGUF, bge-reranker-v2-m3-GGUF, Whisper-Tiny, Whisper-Large-v3-Turbo, and kokoro-v1; `l8s models catalog` says "not measured" for the rest. They still work on a GPU, where `engineMemoryMiB` sizes each engine's host memory.

The chart doesn't guess an engine's memory. If a model you serve on the CPU lacks one of these fields, the install stops before it changes anything, with a message such as:

```text
model Qwen3-Coder-Next-GGUF needs kvCacheMiBPerSlot: on the CPU, Lemonade's memory request holds engine qwen3-coder-next-gguf-cee0ec's fixed KV cache per slot. Name a model that l8s models catalog sizes under ON THE CPU, serve this one on a GPU, set resources.requests.memory yourself, or measure it with .github/scripts/measure-compute.py, as the models playbook's section on a model the catalog hasn't measured says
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
