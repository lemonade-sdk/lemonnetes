# Serve models

## Declare models

Lemonade runs with `offline` on, and its pod reaches nothing, so it serves only models you declare in a values file. Name a model from the chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml), which pins chat, embedding, reranking, and speech models:

```yaml
models: [Qwen3-4B-Instruct-2507, Llama-3.2-3B-Instruct]
```

Or declare a model in full, with the SHA-256 of every file it loads. A full entry under a catalog name replaces the catalog's:

```yaml
# models.yaml
models:
  - name: Qwen3-0.6B
    recipe: llamacpp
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

Through Helm's hooks, a download Job runs at every install, upgrade, and rollback. Only it, the ROCm build Jobs on several hosts, and the [docs fetcher](shared-tools.md) reach the internet:

1. When the engine builds change, as with a new `image`, `backend`, or `*_bin` setting, a Job first stops Lemonade, which drains its open answers, and waits for its pod to go, so the download Job can take Lemonade's devices. A first install creates Lemonade stopped. Otherwise Lemonade keeps serving.
2. The download Job runs Lemonade on the volume to download the models the volume lacks, and with the devices, their engine builds, and checks that each pinned model has exactly the pinned files, each matching its pin. It deletes a model values no longer declare at the next upgrade, once its engines have stopped.
3. Helm applies the release, and a last Job starts Lemonade if it stopped. With the gateway, a container in Lemonade's pod checks each model's pins again, then registers its engines, within about a minute of the upgrade, as the kubelet delivers the new list. Without it, the pod checks every pin before Lemonade starts.

- **Time:** `l8s install` waits up to 30 minutes for the download. With Helm, `--timeout` defaults to 5 minutes, so give a large model longer. `l8s logs download -f` shows progress.
- **Adding a model:** `l8s models list` shows the catalog, and which models the install declares and serves. `l8s models add Llama-3.2-3B-Instruct` declares one and upgrades, with a 30-minute timeout.
- **Fields:** `weightsMiB` and `kvCacheKiBPerToken` size Lemonade's memory request on the CPU ([Size engines](#size-engines)). `moe: true` marks a mixture-of-experts model, for [the batch size it takes](#what-lemonade-features-work-and-how-to-set-them). `recipe`, `checkpoints`, `labels`, `recipeOptions`, and `source` are Lemonade's [custom models](https://github.com/lemonade-sdk/lemonade/blob/main/docs/guide/configuration/custom-models.md) fields. A vision model adds an `mmproj` role beside `main`.
- **Recipes:** `recipe` is one Lemonade serves on Linux without a container. With `hosts`, only `llamacpp` works.
  - Chat: `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm`.
  - Embeddings and reranking: `llamacpp`, labeled `embeddings` or `reranking`.
  - Speech to text: `whispercpp`, such as the catalog's `Whisper-Large-v3-Turbo`, or `Whisper-Tiny` for tests.
  - Text to speech: `kokoro`, such as the catalog's `kokoro-v1`.
  - Images: `sd-cpp`.

  On the CPU, Lemonade picks whisper.cpp's and stable-diffusion.cpp's Vulkan builds. Set `settings.whispercpp.backend: cpu`, which covers catalog models too, or a model's `whispercpp_backend: cpu` or `sd-cpp_backend: cpu` in `recipeOptions`.
- **`vllm` and `flm` models have no `files`:** Lemonade lists a vLLM model as one snapshot directory, and FastFlowLM keeps its own downloads. Approving one approves a name: each new download, as onto a new volume, fetches what the repository holds then. `flm` needs the NPU in [`devices`](lemonade-on-kubernetes.md#change-a-setting), and CI doesn't test it. Engine slot and cache settings apply only to `llamacpp` and `llamacpp-hrx`.
- **Engine builds:** when they change, the Job runs `lemonade backends install` with Lemonade's devices. It installs the llama.cpp build `backend` names, or with `auto`, one already on the volume, or else Vulkan's. A newer chart's image pins newer builds.
- **Pins:** name each file by its path in the repository. Pin every file a role loads, each shard of a split GGUF included. A `kokoro` model pins its `index.json`, and the `model` and `voices` files it names. Quote each pin, so YAML reads it as text.
  - A file's pin is the SHA-256 Hugging Face lists as its `lfs.oid`:

    ```bash
    curl -s "https://huggingface.co/api/models/unsloth/Qwen3-0.6B-GGUF/tree/main?recursive=true"
    ```

  - For a file with no `lfs` entry, pin a downloaded copy's `sha256sum`.
- **Cost of the checks:** hashing runs at about 1.9 GB/s on a Strix Halo's local NVMe. So a 20 GB model adds about 10 seconds to each Job run and each start of Lemonade. Network storage takes longer.
- **A file that differs from its pin** at download fails the Job and the upgrade at once. Lemonade keeps serving what it served, and `l8s logs download` shows a `FAILED` line. Hugging Face's copy may have changed since you took the pin, and Lemonade can't fetch an older revision. `helm -n lemonade rollback lemonade` restores the previous models.

  A file changed later keeps its model's engines unready, with the reason `NotRegistered` in `kubectl -n lemonade get modeldeployments -o wide`, and a `FAILED` line in `kubectl -n lemonade logs deploy/lemonade -c register`, or with `hosts`, `deploy/lemonade-<node>`. Lemonade's other engines keep serving. Without the gateway, it keeps Lemonade's pod from starting, with the line in `-c import`. Check the pin, or rerun `l8s install`, with the flags you installed with, such as `--cpu` or `--no-k3s`, to download each differing file again.
- **A model deleted through Lemonade's API** keeps its files, which only the download Job deletes, and is registered again when Lemonade's pod restarts.
- **Changing a model:** declared models never update. Lemonade refuses `lemonade pull`, `lemonade update-models`, and update checks. Lemonade keeps a model's definition, so a changed checkpoint, source, or recipe under the same name fails the import. Give the new files a new name, with their pins, and point its engines at it. Or remove the old model from `models` and upgrade first.
- **Removing a model** from `models` leaves its files on the volume until the upgrade after, which deletes them, except files another model uses, so its engines can finish their answers first. With no models left, no Job runs, and the files stay until an upgrade declares one.

## What restarts Lemonade

With the gateway, adding, removing, or changing a model or an engine leaves Lemonade running: its pod registers new engines, and unloads removed ones once their answers end. With several hosts, that holds on a host that already has the engine's model. The rest restarts Lemonade, which first gives its open answers up to `drainSeconds`, while the gateway holds new requests up to `gateway.holdSeconds`:

| Change | Restarts |
| --- | --- |
| `image`, `backend`, `settings`, `devices`, `deviceGroups`, `resources`, `priority`, or `drainSeconds` | Each Lemonade whose pod the value reaches |
| A change of engine builds, such as `settings.llamacpp.vulkan_bin` | On one host, Lemonade stops while the download Job installs them. With several hosts, each host whose build changes |
| With several hosts, a model new to a host | That host's Lemonade, since its models are its pod's image volumes |
| With several hosts, a host added or removed | That host's Lemonade. The first ROCm host also restarts the others, whose settings then name ROCm's install method |

`engineParallel`, `engineMemoryMiB`, and `gpuMemoryMiB` restart nothing; a new `engineParallel` renames every llama.cpp engine, so each is added and the old one removed.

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
| `/v1/models` | The models an engine serves for the key's tags | Yes |
| `/v1/completions` | No | Yes |
| `/v1/embeddings` and `/v1/rerank` | With a `llamacpp` model labeled `embeddings` or `reranking`, on one host or several | Yes |
| Ollama's `/api/chat` and others | No | From an app that sends the key |
| Lemonade's `/mcp` | No: the gateway's `/mcp` serves [shared tools](shared-tools.md) | Yes |
| `lemonade load` and unload | No: an engine loads at its first request | Yes; backend arguments need the `admin-api-key`, which `l8s models load` uses |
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
  - An `embeddings` or `reranking` model's engine also gets `-b` and `-ub` of its `ctxSize`. llama-server can't split one input across batches, and otherwise refuses one past 512 tokens. Other `moe: true` models get `-b 2048 -ub 2048`, which raised mixture-of-experts models' prefill 21–25% in the same findings. A model that sets either keeps its own.
  - The chart refuses `--cache-ram` in any model's `llamacpp_args` or `hrx_args`, and slots or `--cache-idle-slots`, quoted or not, in a model an engine serves.
  - `l8s models load` refuses the same in `--llamacpp-args`, `--hrx-args`, or `--rocmfpx-args`, and adds `--cache-ram 0` after them, since they replace the chart's.
  - For a model an engine serves, `l8s models load` refuses `--llamacpp-args`, `--hrx-args`, `--rocmfpx-args`, and `--save-options` outright, since they'd replace the engine's. Set `recipeOptions.llamacpp_args` or `hrx_args`, and `engineParallel`, in values.

## Size engines

Each engine is a full copy of its model in GPU memory, with KV cache for `engineParallel` requests at once, 4 by default, each of `ctxSize` tokens. The gateway sends it that many at a time. Its prompt cache holds one conversation per slot. With more sessions taking turns than slots, a turn may process its whole conversation again.

`ctxSize` is required on `llamacpp`, `llamacpp-hrx`, `vllm`, and `flm` engines, and refused on `whispercpp`, `kokoro`, and `sd-cpp` ones. On a Strix Halo, with 62.5 GiB for the GPU, at a `ctxSize` of 8,192:

| Model | One request's context, measured | KV cache per further request, f16 | Per engine, 4 requests at once | Engines that fit |
| --- | --- | --- | --- | --- |
| Qwen3-4B-Instruct-2507, Q4_K_M | about 3.9 GiB | about 1.1 GiB | about 7.3 GiB | about 8 |
| Qwen3-30B-A3B-Instruct-2507, Q4_K_M | about 18.3 GiB | about 0.75 GiB | about 20.6 GiB | 3 |

KV cache is computed from each model's attention layers, KV heads, and head size. A default engine has a `ctxSize` of 16,384 on a device and 4,096 on the CPU. Agents need at least 16,384, since Claude Code's first request alone is about 9,500 tokens.

Per token, in f16, counting only the layers that attend to the whole context:

| Catalog model | KV cache per token | For 4 requests of 16,384 tokens |
| --- | --- | --- |
| Qwen3-0.6B, Llama-3.2-3B-Instruct | 112 KiB | 7 GiB |
| Qwen3-4B-Instruct-2507 | 144 KiB | 9 GiB |
| Qwen3-30B-A3B-Instruct-2507, Qwen3-Coder-30B-A3B-Instruct | 96 KiB | 6 GiB |
| Phi-4-mini-instruct | 128 KiB | 8 GiB |
| gpt-oss-120b, 18 of 36 layers | 36 KiB | 2.25 GiB |
| gpt-oss-20b, 12 of 24 layers | 24 KiB | 1.5 GiB |
| Qwen3.6-35B-A3B, 10 of 40 layers; Gemma-3-4b-it, 5 of 34 layers | 20 KiB | 1.25 GiB |

The other layers of the last four keep a fixed window or state per request, whatever the context.

With the gateway, Lemonade's pod requests 512 MiB of host memory, plus `engineMemoryMiB` per engine. It starts at 512 MiB, and control resizes the request in place as engines come and go, without a restart (`kubectl -n lemonade get pod -l app.kubernetes.io/component=lemonade -o jsonpath='{.items[*].spec.containers[0].resources.requests.memory}'` shows it). The default, 1,024, covers an engine on a device. On the CPU, weights and KV cache are host memory too, so the pod also requests:

- each model's `weightsMiB` once, however many engines share it;
- each engine's `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`.

For Qwen3-4B-Instruct-2507 at the CPU's default `ctxSize`, that's 2,382 MiB of weights and 2,304 MiB of KV cache. The catalog sets both for its models. Give yours both, or the scheduler overfills the node, and the kernel's OOM killer may end every engine.

On a GPU, the chart refuses engines past `gpuMemoryMiB`, naming each engine's size: its model's `weightsMiB`, plus `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`, plus 1,536 MiB, a margin until a lab measures what an engine takes beyond its weights and KV cache. So a model an engine serves on a GPU needs `weightsMiB` and `kvCacheKiBPerToken`. Qwen3-4B-Instruct-2507 at a `ctxSize` of 16,384 takes 2,382 + 9,216 + 1,536 = 13,134 MiB. `l8s install` sets `gpuMemoryMiB` from the GPU's own totals, on Linux with K3s: its VRAM once that's 8 GiB or more, as on a discrete GPU, else the GTT it maps, less 2 GiB for the rest of the host. Elsewhere, set it by the same rule; the [several-hosts playbook](several-hosts.md) gives a command that prints it. When the last release's engines and the new ones fit together, Lemonade loads a changed engine before it unloads the old one; otherwise the old one unloads first, and the new one's requests wait in the gateway's hold.

`engineMemoryMiB` covers the windowed layers' fixed cache, such as Gemma's, and llama.cpp's working buffers. A lower `engineParallel` fits more engines, with more requests waiting at the gateway. An engine past the GPU's memory still loads, into the host's, and runs slower ([findings](../findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)).

An engine's label is its tags within its model's `approvedFor`, which defaults to every tag the model's engines serve. Changing either makes a new Model and new engines under new names. Old engines keep their label until the upgrade deletes them, and once a new version of an engine serves another label, the old one's answers not yet streamed are withheld, as for a retag. Removing an engine, or changing its context or model, lets its open answers finish. New ones take work once the old Model is gone. Lemonade's pod unloads each old engine once its open answers end, ending its process and cache, so no engine holds data of two labels. The old registration stays until Lemonade's pod restarts.
