# Use GAIA with Lemonnetes

[GAIA](https://github.com/amd/gaia) is AMD's agent framework, normally pointed at a Lemonade Server it runs itself. It reads Lemonade's `/health` before anything else, which the gateway answers with a key: the status, Lemonade's version, and the models the key may use, each with its engine's window. Every step below runs in CI against a CPU-only install, in bash on Linux and in PowerShell on Windows, with `amd-gaia` 0.28.2 and `gaiacpp` 0.28.2.

## Install GAIA

Install GAIA, with the extras its setup and documents need and [`mcp-proxy`](https://pypi.org/project/mcp-proxy/), at the versions checked here, pinned by hash, in a virtual environment of its own, from Python 3.12, which they're checked on (GAIA needs 3.10 or later). `gaia init` then finds them installed: it would otherwise download them in a shell that trusts only the gateway's certificate, and fail. `GAIA_HOME` is where GAIA keeps its state and settings, `~/.gaia` if unset; on a host whose home folder is shared, set it to a local folder of your own:

```bash
python3 -m venv ~/gaia-venv
source ~/gaia-venv/bin/activate
pip install --require-hashes -r https://raw.githubusercontent.com/lemonade-sdk/lemonnetes/v0.1.0-alpha.1/tests/gaia/requirements.txt
export GAIA_HOME=~/.gaia
```

```powershell
python -m venv $HOME\gaia-venv
$env:Path = "$HOME\gaia-venv\Scripts;$env:Path"
pip install --require-hashes -r https://raw.githubusercontent.com/lemonade-sdk/lemonnetes/v0.1.0-alpha.1/tests/gaia/requirements.txt
$env:GAIA_HOME = "$HOME\.gaia"
```

## Point GAIA at the gateway

Give GAIA the gateway's URL under `/api/v1` and a key, as [Connect apps](connect-apps.md) sets up for any app. On Windows, `gaia -p`'s native agent, gaiacpp, reads no CA file: it trusts the certificates in your Windows certificate stores, so the PowerShell steps add l8s's CA to your own account's intermediate store, which gaiacpp reads and Windows doesn't take as a root for other apps. `Remove-Item "Cert:\CurrentUser\CA\$((Get-PfxCertificate $env:L8S_CA).Thumbprint)"` removes it later:

```bash
export LEMONADE_BASE_URL="${OPENAI_BASE_URL%/v1}/api/v1"
export LEMONADE_API_KEY="$OPENAI_API_KEY"
export SSL_CERT_FILE="$L8S_CA" REQUESTS_CA_BUNDLE="$L8S_CA" NODE_EXTRA_CA_CERTS="$L8S_CA"
gaia init --remote --yes --skip-models
```

```powershell
$env:LEMONADE_BASE_URL = $env:OPENAI_BASE_URL -replace '/v1$', '/api/v1'
$env:LEMONADE_API_KEY = $env:OPENAI_API_KEY
$env:SSL_CERT_FILE = $env:L8S_CA
$env:REQUESTS_CA_BUNDLE = $env:L8S_CA
$env:NODE_EXTRA_CA_CERTS = $env:L8S_CA
Import-Certificate -FilePath $env:L8S_CA -CertStoreLocation Cert:\CurrentUser\CA | Out-Null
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

`--skip-models` matters: without it, `gaia init` tries to download its own default profile's models (`Gemma-4-E4B-it-GGUF`, `user.embeddinggemma-300m-GGUF`) through Lemonade's model-pull API, which the gateway doesn't serve (by design: [What Lemonade features work](models.md#what-lemonade-features-work-and-how-to-set-them)). That fails with the gateway's own 404:

```text
❌ Download failed for Gemma-4-E4B-it-GGUF: Error pulling model (status 404):
{"error":{"code":"route_not_served","message":"no such route: the gateway serves ...","type":"not_found_error"}}
```

Declare the models engines will actually serve ([Declare models](models.md#declare-models)), and point GAIA at one of them with `--model` on later commands, rather than letting `gaia init` pick its own default.

## Chat

`gaia -p` (gaiacpp, the native agent) talks to the gateway directly, with no daemon and no reload:

```bash
gaia -p "Say hello in five words" --base-url "$LEMONADE_BASE_URL" --model <your-model> --bare --no-memory --yes
```

```powershell
gaia -p "Say hello in five words" --base-url $env:LEMONADE_BASE_URL --model <your-model> --bare --no-memory --yes
```

```text
Hello!
  Completed in 1 steps
```

This needs the engine's `ctxSize` big enough for GAIA's own system prompt and tool definitions (close to 6,000 tokens with tools on): a 4,096-token engine answers `exceed_context_size_error` on the first real turn. 16,384 worked here.

## An agent with tool calls

Without `--bare`, GAIA's native tools (file read, file search, shell, ...) are available, and a small model can call them, here on a note in the current folder:

```bash
echo 'GAIA was here.' > note.txt
gaia -p "List the files in the current directory, then read note.txt and tell me what it says." \
  --base-url "$LEMONADE_BASE_URL" --model <your-model> --no-memory --yes --native-tools always --debug
```

```powershell
Set-Content note.txt 'GAIA was here.'
gaia -p "List the files in the current directory, then read note.txt and tell me what it says." `
  --base-url $env:LEMONADE_BASE_URL --model <your-model> --no-memory --yes --native-tools always --debug
```

```text
[LLM] POST /chat/completions, messages=2, native_tools=yes
[LLM] streamed tool_calls=1
  [1/1000] file_read
      Args: path=/note.txt
      Error: Cannot open file: /note.txt. It does not exist. ...
```

The tool call itself reached the gateway and ran (`tool_calls=1`, `file_read` executed); the wrong path (`/note.txt` instead of the relative `note.txt`) is the small model's own mistake, not a gateway issue, and a second turn tried to recover from it. Checked only with Qwen3-0.6B-GGUF; a model with stronger tool-calling was not tried.

## GAIA's background service

`gaia llm` and GAIA's background service read each model's window from `/health`, so they go straight to a chat completion:

```bash
gaia llm --no-lemonade-check --base-url "$LEMONADE_BASE_URL" --model <your-model> "Say hi"
```

```powershell
gaia llm --no-lemonade-check --base-url $env:LEMONADE_BASE_URL --model <your-model> "Say hi"
```

```text
🤖 gaia: Hello! How can I assist you today? 😊
```

GAIA sets llama.cpp's `id_slot` on each request to keep a conversation on one slot. The gateway leaves it out, since llama-server picks the slot holding the most of the prompt anyway, and the request's `request_opened` audit line says so, with `"l8s.dropped":"id_slot"`.

## Documents (RAG)

Declare an embedding model as an engine, and name it. A small model needs the prompt to tell it to call the tools, here on a document in the current folder:

```bash
echo 'The capital of Freedonia is Lemonville, founded in the year 1823.' > freedonia.txt
gaia -p "You must call the index_document tool on freedonia.txt first, then call query_documents asking about the capital and founding year. Do not answer from memory." \
  --base-url "$LEMONADE_BASE_URL" --model <your-model> --embedding-model <your-embedding-model> --native-tools always --no-memory --no-vision --yes
```

```powershell
Set-Content freedonia.txt 'The capital of Freedonia is Lemonville, founded in the year 1823.'
gaia -p "You must call the index_document tool on freedonia.txt first, then call query_documents asking about the capital and founding year. Do not answer from memory." `
  --base-url $env:LEMONADE_BASE_URL --model <your-model> --embedding-model <your-embedding-model> --native-tools always --no-memory --no-vision --yes
```

```text
  [1/1000] index_document (path=freedonia.txt) — success
  [2/1000] query_documents (query=capital and founding year) — success
The capital of Freedonia is Lemonville, founded in 1823.
```

The embeddings go through the gateway's `/v1/embeddings`. `gaia chat --index` doesn't work, with or without the gateway: GAIA's own `gaia chat` doesn't take `--index`.

## Shared tools

GAIA's MCP client runs each server as a command and speaks stdio, and the gateway serves shared tools at `/mcp`. `mcp-proxy` bridges the two, with no change to GAIA. With [shared tools](shared-tools.md) on, put it in `mcp_servers.json` under `GAIA_HOME`, with the CA file's path written with `/` on Windows too:

```json
{
  "mcpServers": {
    "lemonnetes": {
      "command": "mcp-proxy",
      "args": ["--transport=streamablehttp", "--headers", "Authorization", "Bearer <key>",
               "--verify-ssl", "<the gateway's CA file>", "https://<gateway>/mcp"]
    }
  }
}
```

```bash
gaia mcp tools lemonnetes
```

```powershell
gaia mcp tools lemonnetes
```

`gaia mcp tools` lists `code-runner_run`, and an agent's call runs in the code runner:

```bash
gaia -p "Use the code-runner_run tool to run a Python program that prints the sum of 17 and 25, then tell me the result." \
  --base-url "$LEMONADE_BASE_URL" --model <your-model> --no-memory --no-vision --no-documents --yes --mcp-config "$GAIA_HOME/mcp_servers.json"
```

```powershell
gaia -p "Use the code-runner_run tool to run a Python program that prints the sum of 17 and 25, then tell me the result." `
  --base-url $env:LEMONADE_BASE_URL --model <your-model> --no-memory --no-vision --no-documents --yes --mcp-config "$env:GAIA_HOME\mcp_servers.json"
```

```text
[1/1000] mcp_lemonnetes_code-runner_run (code=print(17 + 25), language=python)
{"exitCode":0,"stdout":"42\n", ...}
```

## Voice

Declare a speech engine, as `kokoro-v1`, and a transcription engine, as `Whisper-Tiny`. GAIA's speech client writes a WAV file through the gateway's `/v1/audio/speech`, and an agent's `transcribe_audio` tool reads it back through `/v1/audio/transcriptions`:

```bash
python -c "from gaia.audio.lemonade_tts import LemonadeTTSClient; LemonadeTTSClient(model='kokoro-v1').synthesize_to_wav('Lemonnetes serves models on Kubernetes.', 'speech.wav')"
gaia -p "You must call the transcribe_audio tool on speech.wav and report exactly what it returns, verbatim." \
  --base-url "$LEMONADE_BASE_URL" --model <your-model> --transcribe-model Whisper-Tiny --no-memory --no-vision --no-documents --yes
```

```powershell
python -c "from gaia.audio.lemonade_tts import LemonadeTTSClient; LemonadeTTSClient(model='kokoro-v1').synthesize_to_wav('Lemonnetes serves models on Kubernetes.', 'speech.wav')"
gaia -p "You must call the transcribe_audio tool on speech.wav and report exactly what it returns, verbatim." `
  --base-url $env:LEMONADE_BASE_URL --model <your-model> --transcribe-model Whisper-Tiny --no-memory --no-vision --no-documents --yes
```

`gaia talk` needs a microphone, so it isn't run here.

## Not yet

- **`gaia lemonade connect`:** it keeps the key only in the OS credential store, so on a host without one, as a server, it refuses; set `LEMONADE_API_KEY` instead.
- **`/stats`:** not run; GAIA asks for it only with `--stats` or `--show-stats`.
