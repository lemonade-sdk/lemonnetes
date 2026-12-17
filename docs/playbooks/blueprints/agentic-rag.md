# Agentic RAG

[Agentic RAG](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-rag) answers questions from documents you give it. A person uploads PDFs or text files into a collection, and asks a question. An agent searches the collection, through an MCP server over a ChromaDB vector store, as many times as it needs, and answers with citations to the passages it used.

Checked with its chart 0.7.1, from the commit `bb233d0cc997c3da39fd8f5d1263103f2140c466`.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags:

- the agent's chat, which decides what to search for, and writes the answer from the passages it found;
- an embedding of each chunk of each uploaded document, and of each search.

The documents, their chunks, and their embeddings stay in the namespace: on ChromaDB's volume, and in the app's pods while they work.

## Models

- **Chat:** a model that calls tools. [chart/values.yaml](../../../deploy/blueprints/agentic-rag/chart/values.yaml) names AMD's own choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), in `llm.model`. It hasn't run this blueprint on a GPU yet. CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU.
- **Embeddings:** Qwen3-Embedding-0.6B-GGUF, from the catalog, in place of AMD's choice, multilingual-e5-large-instruct, which has no GGUF from its authors for Lemonade's llama.cpp to load. Every chunk and search goes through the same model, so the collection works with any embedding model, but one collection can't mix two: change the model, and upload the documents again.
- **Engines:** the embedding model needs an engine at the key's tags, since the chart's default engines serve chat models alone, as [Declare models](../models.md#declare-models) says.
- **The first model `/v1/models` lists:** the app takes it as its embedding model, with no setting for it. So `embedding.existingService` names the model in the key sidecar's address, `/m/Qwen3-Embedding-0.6B-GGUF`, and the sidecar lists that model alone there ([Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway)).

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-rag/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell:

   ```bash
   ns=bp-rag
   ```

   ```powershell
   $ns = "bp-rag"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it. bash prints `charts/aimsb-agentic-rag-0.7.1.tgz: OK`:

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

3. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/agentic-rag -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/rag-chromadb deployment/aimsb-agentic-rag-rag-knowledge-mcp deployment/aimsb-agentic-rag-rag-agent-app --timeout=15m
   ```

   `kubectl` warns that the Deployments would violate restricted Pod Security: [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) gives their pods the settings as Kubernetes creates them. To change a setting later, edit the folder's files and run the same lines again.

[The blueprint's folder](../../../deploy/blueprints/agentic-rag) sets, in [chart/values.yaml](../../../deploy/blueprints/agentic-rag/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/agentic-rag/chart/kustomization.yaml):

- **The model server and the embeddings:** `llm.existingService` and `embedding.existingService`, the key sidecar's address, and the chat model. `llm.apiKey` is a placeholder: the sidecar replaces it with bob's key, so no app container holds the key. The app's embedding requests and model lookups send no key at all, and get bob's from the sidecar.
- **The key sidecar** in the agent's pod and the MCP server's, through the label `l8s.lemonade-server.ai/key-sidecar`.
- **The MCP server's image:** the agent's, by digest, in place of Python's own image. The MCP server installs its packages with pip as it starts, from the same `requirements.txt` the agent's image was built from, so pip finds each one installed, and reaches nothing.
- **No init containers.** Both pods' init containers install curl with `apk add`, which needs root and the internet, before they wait for their dependencies. Without them, Kubernetes restarts a pod until what it needs answers.
- **ChromaDB's volume** from `local-path`, K3s's storage class, in place of `mlstorage`, AMD's own, and its image by digest.
- **`HF_HUB_OFFLINE`:** the app looks up a tokenizer by the embedding model's name, which Hugging Face doesn't have; offline, the lookup fails at once, and the app counts characters instead.
- **Memory:** 256 MiB requested for each of the agent, the MCP server, and ChromaDB, with a tenth of a CPU, and 1 GiB at most, or 2 GiB for ChromaDB, whose use grows with the collections. AMD's chart reserves 4, 2, and 4 GiB. On kind, with the roster below, their peaks were 159, 132, and 16 MiB.

## Ask a question

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-agentic-rag-rag-agent-app 7860:80 >/dev/null &
```

Open `http://localhost:7860`. Upload a document into a collection, and ask about it. The answer cites the passages it used.

Or from the shell: upload a short document, then ask about it, and print the answer and how many passages it cites:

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

## What stays outside Lemonnetes

- **The documents:** their chunks and embeddings stay on ChromaDB's volume until you clear the collection or delete the namespace.
- **Who uses it:** the app has no sign-in. Anyone who reaches its port reads every collection, uploads, and asks as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **The internet:** none. `l8s connect`'s NetworkPolicy lets the pods reach only DNS, the gateway, and each other.

## Measured

On kind on the CPU, with engines of Qwen3-4B-Instruct-2507 (a `ctxSize` of 16,384) and Qwen3-Embedding-0.6B (8,192) for keys with no tags, bob's key, and the shell's upload and question above:

- **Time:** 90 seconds for the playbook's steps, from the chart's download to the answer.
- **Answer:** "The on-call nurse at the Lemon Grove clinic on Tuesdays is alice, at extension 4417.", citing `roster.txt`'s one chunk.
- **Requests:** 7 from bob's key, the upload's embeddings, the search's, and the agent's chat, each `granted` and completed, with no 429s.
- **Pods:** the agent's, the MCP server's, and ChromaDB's ran under restricted Pod Security, with no restarts.
- **The key sidecar's per-model path:** it listed Qwen3-Embedding-0.6B-GGUF alone, and left five malformed paths, `..`, `.`, and encoded slashes in place of the model, to the gateway, which answered 404.

## Remove it

Close the key and delete the namespace, with everything the install made in it, as [Remove a blueprint](README.md#remove-a-blueprint) says.
