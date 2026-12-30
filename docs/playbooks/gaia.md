# Use GAIA with Lemonnetes

[GAIA](https://github.com/amd/gaia) is AMD's agent framework, normally pointed at a Lemonade Server it runs
itself. This page is what actually ran against Lemonnetes's gateway, on the `gaia` branch
(`8829621026b5dcd536b35144c15d648bc4696ea0`, [draft PR #205](https://github.com/lemonade-sdk/lemonnetes/pull/205)),
which adds a keyed `/v1/health` (and `/api/v1/health`) the gateway answers with the key's models. Checked with
`amd-gaia` 0.28.2 (PyPI) and `gaiacpp` 0.28.2, on a CPU-only install (`l8s install --cpu`). Everything below is
from a real run; anything not run is marked so.

## Point GAIA at the gateway

Give GAIA the gateway's URL under `/api/v1` and a key, as [Connect apps](connect-apps.md) sets up for any app:

```bash
export LEMONADE_BASE_URL="$OPENAI_BASE_URL/../api/v1"  # or your gateway's own /api/v1 address
export LEMONADE_API_KEY="$OPENAI_API_KEY"
export SSL_CERT_FILE="$L8S_CA" REQUESTS_CA_BUNDLE="$L8S_CA" NODE_EXTRA_CA_CERTS="$L8S_CA"
gaia init --remote --yes --skip-models
```

```text
Step 1/4: Starting Lemonade Server...
   ✓ Using Lemonade Server v2026.52.0 at https://.../api/v1
   ⚠️  Could not ask Lemonade whether this PC has an NPU (...no such route...), so the NPU models will not be offered.
...
Step 4/4: Verifying setup...
   ✓ Server health: OK
```

`--skip-models` matters: without it, `gaia init` tries to download its own default profile's models
(`Gemma-4-E4B-it-GGUF`, `user.embeddinggemma-300m-GGUF`) through Lemonade's model-pull API, which the gateway
doesn't serve (by design: [What Lemonade features work](models.md#what-lemonade-features-work-and-how-to-set-them)).
That fails with the gateway's own 404:

```text
❌ Download failed for Gemma-4-E4B-it-GGUF: Error pulling model (status 404):
{"error":{"code":"route_not_served","message":"no such route: the gateway serves ...","type":"not_found_error"}}
```

Declare the models engines will actually serve ([Declare models](models.md#declare-models)), and point GAIA at
one of them with `--model` on later commands, rather than letting `gaia init` pick its own default.

## Chat

`gaia -p` (gaiacpp, the native agent) talks to the gateway directly, with no daemon and no reload:

```bash
gaia -p "Say hello in five words" --base-url "$LEMONADE_BASE_URL" --model <your-model> --bare --no-memory --yes
```

```text
Hello!
  Completed in 1 steps
```

This needs the engine's `ctxSize` big enough for GAIA's own system prompt and tool definitions (close to 6,000
tokens with tools on): a 4,096-token engine answers `exceed_context_size_error` on the first real turn. 16,384
worked here.

## An agent with tool calls

Without `--bare`, GAIA's native tools (file read, file search, shell, ...) are available, and a small model can
call them:

```bash
gaia -p "List the files in the current directory, then read note.txt and tell me what it says." \
  --base-url "$LEMONADE_BASE_URL" --model <your-model> --no-memory --yes --native-tools always --debug
```

```text
[LLM] POST /chat/completions, messages=2, native_tools=yes
[LLM] streamed tool_calls=1
  [1/1000] file_read
      Args: path=/note.txt
      Error: Cannot open file: /note.txt. It does not exist. ...
```

The tool call itself reached the gateway and ran (`tool_calls=1`, `file_read` executed); the wrong path
(`/note.txt` instead of the relative `note.txt`) is the small model's own mistake, not a gateway issue, and a
second turn tried to recover from it. Checked only with Qwen3-0.6B-GGUF; a model with stronger tool-calling
was not tried.

## What was not reached, or still fails

- **`gaia llm` and GAIA's background daemon** (not `gaia -p`): before a chat completion, this path checks the
  loaded model's context size from `/health`'s `all_models_loaded`, which doesn't carry a `ctx_size` field. GAIA
  reads that as `ctx=0`, decides the model needs reloading at its own expected size, and calls a model-load
  route the gateway doesn't serve:

  ```text
  Model 'Qwen3-0.6B-GGUF' loaded at ctx=0 but GAIA expects ctx=4096; reloading.
  Failed to load Qwen3-0.6B-GGUF: Request failed with status 404: {"error":{"code":"route_not_served", ...
  ```

  Not tried: whether a `ctx_size` field in `/health`'s `all_models_loaded` entries would stop GAIA from asking
  for a reload; the health route's shape only carries `model_name` and `id` today.
- **MCP** (`gaia mcp`): unchanged from before this branch. GAIA's MCP client only connects to a `command` it runs
  itself (stdio transport); the gateway's `/mcp` is an HTTP endpoint behind TLS and a bearer key, which has no
  config shape GAIA's client accepts. Not re-run on this branch, since nothing here touches `/mcp` or GAIA's MCP
  client.
- **RAG / `--index`:** not re-run. In the prior trial, `pip install amd-gaia` alone lacked the agent package
  `--index` needs, before reaching any gateway call.
- **`/stats`:** not reached in any run here; GAIA calls it only with `--stats`/`--show-stats`, and every run with
  that flag failed earlier, at the reload above.

## Versions

- GAIA: `amd-gaia` 0.28.2 (PyPI), `gaiacpp` 0.28.2
- Lemonnetes: branch `gaia` at `8829621026b5dcd536b35144c15d648bc4696ea0` (on `main`
  `3a5e066a727c80ae5576dce74307f17171b40664`), gateway image built with `docker build -t l8s-gateway crates`,
  chart `deploy/chart/lemonnetes` from the same commit, Lemonade engine image `slim=false` (the chart's own slim
  image was not rebuilt for this branch)
