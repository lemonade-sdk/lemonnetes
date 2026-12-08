# Serve models

## Declare models

Lemonade runs with `offline` on, and its pod reaches nothing. So it serves only the models you declare in a values file. Name a model from the chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml), which pins about a dozen:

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

Through Helm's hooks, a download Job takes turns with Lemonade. Only it and the ROCm build Jobs on several hosts reach the internet:

1. Before every upgrade or rollback, even one that changes no model, a Job stops Lemonade, ending what it serves, and waits for its pod to go. A first install creates Lemonade stopped.
2. The download Job takes Lemonade's devices and volume. It runs Lemonade to download the models the volume lacks, and their engine builds. It checks that each pinned model has exactly the pinned files, each matching its pin.
3. Helm applies the release, and a last Job starts Lemonade. Lemonade's pod checks the pins again before serving each model.

- **Time:** `l8s install` waits up to 30 minutes for the download. With Helm, `--timeout` defaults to 5 minutes, so give a large model longer. `l8s logs download -f` shows progress.
- **Adding a model:** `l8s models list` shows the catalog, and which models the install declares and serves. `l8s models add Llama-3.2-3B-Instruct` declares one and upgrades, with a 30-minute timeout. Models already on the volume aren't downloaded again.
- **Fields:** `weightsMiB` and `kvCacheKiBPerToken` size Lemonade's memory request on the CPU ([Size engines](#size-engines)). `recipe`, `checkpoints`, `labels`, `recipeOptions`, and `source` are Lemonade's [custom models](https://github.com/lemonade-sdk/lemonade/blob/main/docs/guide/configuration/custom-models.md) fields. A vision model adds an `mmproj` role beside `main`.
- **Recipes:** `recipe` is one Lemonade serves on Linux without a container. With `hosts`, only `llamacpp` works, for now.
  - Chat: `llamacpp`, `llamacpp-hrx`, `vllm`, or `flm`.
  - Embeddings and reranking: `llamacpp`, labeled `embeddings` or `reranking`.
  - Speech to text: `whispercpp`.
  - Text to speech: `kokoro`.
  - Images: `sd-cpp`.

  On the CPU, give `whispercpp` and `sd-cpp` models `whispercpp_backend: cpu` or `sd-cpp_backend: cpu` in `recipeOptions`, or Lemonade picks their Vulkan build.
- **`vllm` and `flm` models have no `files`:** Lemonade lists a vLLM model as one snapshot directory, and FastFlowLM keeps its own downloads. Approving one approves a name. Each new download, such as onto a new volume, fetches what the repository holds then. `flm` needs the NPU in [`devices`](lemonade-on-kubernetes.md#change-a-setting), and CI doesn't test it. Engine slot and cache settings apply only to `llamacpp` and `llamacpp-hrx`.
- **Engine builds:** the Job runs `lemonade backends install` with Lemonade's devices. It installs the llama.cpp build `backend` names. With `auto`, it takes one already on the volume, or else Vulkan's. A newer chart's image pins newer builds.
- **Pins:** name each file by its path in the repository. Pin every file a role loads, each shard of a split GGUF included. A `kokoro` model pins its `index.json`, and the `model` and `voices` files it names. Quote each pin, so YAML reads it as text.
  - A file's pin is the SHA-256 Hugging Face lists as its `lfs.oid`:

    ```bash
    curl -s "https://huggingface.co/api/models/unsloth/Qwen3-0.6B-GGUF/tree/main?recursive=true"
    ```

  - For a file with no `lfs` entry, pin the `sha256sum` of a downloaded copy.
- **Cost of the checks:** hashing runs at about 1.9 GB/s on a Strix Halo's local NVMe. So a 20 GB model adds about 10 seconds to each Job run and each start of Lemonade's pod. Network storage takes longer.
- **A file that differs from its pin** at download fails the Job and the upgrade at once. Lemonade stays stopped, and `l8s logs download` shows a `FAILED` line. Hugging Face's copy may have changed since you took the pin, and Lemonade can't fetch an older revision. `helm -n lemonade rollback lemonade` restores the previous models.

  A file changed later keeps Lemonade's pod from starting. Its `FAILED` line is in `kubectl -n lemonade logs deploy/lemonade -c download`. With `hosts`, it's in `kubectl -n lemonade logs deploy/lemonade-<node> -c import`. Check the pin, or run `l8s install` again to download each differing file again.
- **A model deleted through Lemonade's API** keeps its files, and keeps Lemonade's pod from starting until an upgrade registers it again.
- **Changing a model:** declared models never update. Lemonade refuses `lemonade pull`, `lemonade update-models`, and update checks. Lemonade keeps a model's definition, so a changed checkpoint, source, or recipe under the same name fails the import. Give the new files a new name, with their pins, and point its engines at it. Or remove the old model from `models` and upgrade first.
- **Removing a model** from `models` deletes its files at that upgrade, except files another model uses. With no models left, no Job runs, and the files stay until an upgrade declares one.

## What Lemonade features work, and how to set them

Apps use a person's key through the gateway. [Without it](lemonade-on-kubernetes.md#run-it-without-the-gateway), they use the `api-key` on Lemonade's Service. With the gateway, only operators should use it, since it skips the gateway's keys and labels:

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
  - Every `llamacpp` and `llamacpp-hrx` model runs with `--cache-ram 0` after the model's own arguments, with or without the gateway ([why](../design.md#llamacpps-host-memory-cache-off)).
  - An engine of a model labeled `embeddings` or `reranking` also gets `-b` and `-ub` of its `ctxSize`. llama-server can't split one input across batches, and otherwise refuses one past 512 tokens. A model that sets either keeps its own.
  - The chart refuses `--cache-ram` in any model's `llamacpp_args` or `hrx_args`. It also refuses slots or `--cache-idle-slots`, quoted or not, in a model an engine serves.
  - `l8s models load` refuses the same in `--llamacpp-args`, `--hrx-args`, or `--rocmfpx-args`. Those arguments replace the ones the chart registered, so it adds `--cache-ram 0` after them.
  - For a model an engine serves, `l8s models load` refuses `--llamacpp-args`, `--hrx-args`, `--rocmfpx-args`, and `--save-options` outright, since they'd replace the engine's. Set `recipeOptions.llamacpp_args` or `hrx_args`, and `engineParallel`, in values instead.

## Size engines

Each engine is a full copy of its model in the GPU's memory. It has KV cache for `engineParallel` requests at once, 4 by default, each of `ctxSize` tokens. The gateway sends it that many at a time. Its prompt cache holds one conversation per slot. With more sessions taking turns than slots, a turn may process its whole conversation again.

`ctxSize` is required on `llamacpp`, `llamacpp-hrx`, `vllm`, and `flm` engines, and refused on `whispercpp`, `kokoro`, and `sd-cpp` ones. On a Strix Halo, which has 62.5 GiB for the GPU, at a `ctxSize` of 8,192:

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

With the gateway, Lemonade's pod requests 512 MiB of host memory, plus `engineMemoryMiB` per engine. The default, 1,024, covers an engine on a device. On the CPU, the weights and the KV cache are host memory too. So the pod also requests:

- each model's `weightsMiB` once, however many engines share it;
- each engine's `kvCacheKiBPerToken` times its `ctxSize` times `engineParallel`.

For Qwen3-4B-Instruct-2507 at the CPU's default `ctxSize`, that's 2,382 MiB of weights and 2,304 MiB of KV cache. The catalog sets both for its models. Give your own model both, or the scheduler places more on the node than it holds, and the kernel's OOM killer may end every engine.

`engineMemoryMiB` covers the windowed layers' fixed cache, such as Gemma's, and llama.cpp's working buffers. A lower `engineParallel` fits more engines, with more requests waiting at the gateway. An engine past the GPU's memory still loads, into the host's, and runs slower ([findings](../findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)).

An engine's label is its tags within its model's `approvedFor`, which defaults to every tag the model's engines serve. Changing either makes a new Model and new engines under new names. Old engines keep their label until the upgrade deletes them. New ones take work once the old Model is gone. The upgrade restarts Lemonade, ending the old engines' processes and caches, so no engine holds data of two labels. The old registration stays on the volume until you delete it:

```bash
kubectl -n lemonade exec deploy/lemonade -- lemonade delete user.<old model>
```
