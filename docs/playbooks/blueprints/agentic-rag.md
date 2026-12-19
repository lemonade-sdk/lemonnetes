# Agentic RAG

[Agentic RAG](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-rag) answers questions from documents you give it, with citations. You upload PDFs or text files into a collection and ask a question; an agent searches the collection as often as it needs, and answers from the passages it found.

Checked with its chart 0.7.1, from the commit `bb233d0cc997c3da39fd8f5d1263103f2140c466`.

## What it needs

- **A chat model that calls tools:** [chart/values.yaml](../../../deploy/blueprints/agentic-rag/chart/values.yaml) names AMD's choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, in `llm.model`. It hasn't run this blueprint on a GPU yet. CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU.
- **An embedding model, with an engine at the key's tags:** Qwen3-Embedding-0.6B-GGUF, in place of AMD's multilingual-e5-large-instruct, which has no GGUF from its authors for Lemonade's llama.cpp. The chart's default engines serve chat models alone, as [Declare models](../models.md#declare-models) says. One collection can't mix two embedding models: change the model, and upload the documents again.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-rag/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-rag
   ```

   ```powershell
   $ns = "bp-rag"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it:

   ```bash
   cd deploy/blueprints/agentic-rag/chart
   mkdir -p charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-rag --version 0.7.1 -d charts
   echo "98880c3e735a416aac5797b07afaa426d94fc5058d58ba50cffc31e37e96a3fc  charts/aimsb-agentic-rag-0.7.1.tgz" | sha256sum -c &&
   tar -xzf charts/aimsb-agentic-rag-0.7.1.tgz -C charts
   cd - >/dev/null
   ```

   ```powershell
   Push-Location deploy/blueprints/agentic-rag/chart
   New-Item -ItemType Directory -Force charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-rag --version 0.7.1 -d charts
   if ((Get-FileHash charts/aimsb-agentic-rag-0.7.1.tgz).Hash -ne "98880c3e735a416aac5797b07afaa426d94fc5058d58ba50cffc31e37e96a3fc") { throw "aimsb-agentic-rag-0.7.1.tgz doesn't match its SHA-256" }
   tar -xzf charts/aimsb-agentic-rag-0.7.1.tgz -C charts
   Pop-Location
   ```

3. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/agentic-rag -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/rag-chromadb deployment/aimsb-agentic-rag-rag-knowledge-mcp deployment/aimsb-agentic-rag-rag-agent-app --timeout=15m
   ```

## Ask a question

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-agentic-rag-rag-agent-app 7860:80 >/dev/null &
```

Open `http://localhost:7860`. Upload a document into a collection, and ask about it. The answer cites the passages it used.

Or from the shell: upload a short document, ask about it, and print the answer and how many passages it cites:

```bash
printf 'The Lemon Grove clinic keeps its on-call roster here. On Tuesdays, the on-call nurse is alice, at extension 4417. On Thursdays, it is bob, at extension 5520.\n' > roster.txt
curl -sf --retry 30 --retry-delay 2 --retry-all-errors -o /dev/null http://localhost:7860/healthz
curl -sf -F files=@roster.txt -F collection=default http://localhost:7860/api/kb/upload > upload.ndjson
curl -sf -H "Content-Type: application/json" -d '{"question": "Who is the on-call nurse at the Lemon Grove clinic on Tuesdays, and at what extension?"}' http://localhost:7860/process > answer.json
jq -r '.answer' answer.json
jq '.citations | length' answer.json
```

```powershell
"The Lemon Grove clinic keeps its on-call roster here. On Tuesdays, the on-call nurse is alice, at extension 4417. On Thursdays, it is bob, at extension 5520." | Set-Content roster.txt
curl.exe -sf --retry 30 --retry-delay 2 --retry-all-errors -o NUL http://localhost:7860/healthz
curl.exe -sf -F files=@roster.txt -F collection=default http://localhost:7860/api/kb/upload > upload.ndjson
$answer = Invoke-RestMethod -Method Post -ContentType application/json -Body '{"question": "Who is the on-call nurse at the Lemon Grove clinic on Tuesdays, and at what extension?"}' http://localhost:7860/process
$answer.answer
$answer.citations.Count
```

**What you should see:** on kind on the CPU, with engines of Qwen3-4B-Instruct-2507 (a `ctxSize` of 16,384) and Qwen3-Embedding-0.6B (8,192) for keys with no tags, the steps took 90 seconds, from the chart's download to the answer. The answer read "The on-call nurse at the Lemon Grove clinic on Tuesdays is alice, at extension 4417.", citing `roster.txt`'s one chunk. Bob's key made 7 requests, each granted, with no 429s, and no pod restarted.

## How it's wired

The agent searches through an MCP server over a ChromaDB vector store. Every model call goes through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway: the agent's chat, and an embedding of each chunk and each search. The documents, their chunks, and their embeddings stay on ChromaDB's volume until you clear the collection or delete the namespace. The pods have no internet.

[The blueprint's folder](../../../deploy/blueprints/agentic-rag) sets, in [chart/values.yaml](../../../deploy/blueprints/agentic-rag/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/agentic-rag/chart/kustomization.yaml):

- **The key sidecar** in the agent's pod and the MCP server's. The app's embedding requests and model lookups send no key, and get bob's from the sidecar.
- **The embedding model's address:** the app takes the first model `/v1/models` lists as its embedding model, with no setting for it. So `embedding.existingService` is the sidecar's `/m/Qwen3-Embedding-0.6B-GGUF`, which lists that model alone. On kind, five malformed paths in its place, such as `..` and encoded slashes, went on to the gateway, which answered 404.
- **The MCP server's image:** the agent's, by digest, in place of Python's own. Its start-up `pip install` reads the same `requirements.txt` the agent's image was built from, so it finds each package installed, and reaches nothing.
- **No init containers.** Both pods' init containers install curl with `apk add`, which needs root and the internet. Without them, Kubernetes restarts a pod until what it needs answers.
- **ChromaDB's volume** from `local-path`, in place of AMD's `mlstorage`, and its image by digest.
- **`HF_HUB_OFFLINE`:** the app looks up a tokenizer by the embedding model's name, which Hugging Face doesn't have. Offline, the lookup fails at once, and the app counts characters instead.
- **Memory:** 256 MiB requested for each of the agent, the MCP server, and ChromaDB, with a tenth of a CPU, and at most 1 GiB, or 2 GiB for ChromaDB, whose use grows with the collections. AMD's chart reserves 4, 2, and 4 GiB. On kind, with the roster above, their peaks were 159, 132, and 16 MiB.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
