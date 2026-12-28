# Financial stock intelligence

[Financial stock intelligence](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/financial-stock-intelligence) writes a report on a stock, such as `AMD`, for an investor profile, such as `Moderate`, ending in BUY, SELL, or HOLD, and answers questions about it in a chat. It reads prices, figures, analysts' ratings, and headlines from Yahoo Finance, and its README says it's for education and research, not financial advice. Checked with its chart 0.6.1, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that follows a fixed outline:** [chart/values.yaml](../../../deploy/blueprints/financial-stock-intelligence/chart/values.yaml) names AMD's choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, in `llm.model`, not yet run here on a GPU. Qwen3-30B-A3B-Instruct-2507-GGUF ran it on a GPU, and CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU. To use another, change `llm.model` before you install.
- **Models that think first** work too, more slowly: with Qwen3.6-35B-A3B, analyses took 78 and 85 seconds. AMD's default for Instinct GPUs, gpt-oss-120b, takes nearly all of a Strix Halo's GPU memory ([findings](../../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)), so it can't share one with another engine.
- **The internet, for public data only.** The app reads Yahoo Finance, so its namespace is connected with `--internet`, at no tags. Each analysis sends Yahoo the stock's symbol, and Yahoo can see the cluster's public address. A pod with the internet can send anything it holds to any site, so don't add `--label`, and don't type private data, such as your holdings, into its chat.
- **An image you build,** with Docker.

## Install it

1. Name the namespace, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell, with `--internet` added to `l8s connect`:

   ```bash
   ns=bp-stocks
   ```

   ```powershell
   $ns = "bp-stocks"
   ```

2. Download the blueprint's chart by its digest, and unpack it beside its kustomization. The same lines run in either shell:

   ```bash
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-financial-stock-intelligence@sha256:0ffc80d7e35e700b6a4a8f2f411641d0f23cd9d86295be9a56198ac20a630566 -d deploy/blueprints/financial-stock-intelligence/chart
   tar -xzf deploy/blueprints/financial-stock-intelligence/chart/aimsb-financial-stock-intelligence@sha256-0ffc80d7e35e700b6a4a8f2f411641d0f23cd9d86295be9a56198ac20a630566.tgz -C deploy/blueprints/financial-stock-intelligence/chart
   ```

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/financial-stock-intelligence/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then load it into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-financial-stock-intelligence.tar,rewrite-timestamp=true,name=l8s-bp-financial-stock-intelligence:0.6.1 deploy/blueprints/financial-stock-intelligence/image
   tar -xOf l8s-bp-financial-stock-intelligence.tar index.json | jq -e '.manifests[0].digest == "sha256:bce4e8d218eeee5e188623e92ac47340edfe5569512f921fdd2d5cfba3947886"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-financial-stock-intelligence.tar,rewrite-timestamp=true,name=l8s-bp-financial-stock-intelligence:0.6.1 deploy/blueprints/financial-stock-intelligence/image
   if ((tar -xOf l8s-bp-financial-stock-intelligence.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:bce4e8d218eeee5e188623e92ac47340edfe5569512f921fdd2d5cfba3947886") { throw "l8s-bp-financial-stock-intelligence.tar isn't the image this playbook names" }
   ```

4. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/financial-stock-intelligence -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-financial-stock-intelligence-fsi --timeout=15m
   ```

## Run an analysis

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-financial-stock-intelligence-fsi 7860:80 >/dev/null &
```

Open `http://localhost:7860`. Enter one or more symbols, such as `AMD`, the dates, and the investor profile, and press **Analyze stocks**. The page shows the report and a chart of the prices, with a chat below them for questions about the report. The app runs one analysis and one chat answer at a time, for everyone; others wait in Gradio's queue. Or run one from the shell, through Gradio's API, and ask about it. Both requests name the same `session_hash`, since the chat answers about the analysis its session ran last:

```bash
id=$(curl -sf --retry 30 --retry-delay 2 --retry-all-errors -H "Content-Type: application/json" -d '{"data": ["AMD", "2025-12-01", "2026-11-30", "Moderate"], "session_hash": "shell"}' http://localhost:7860/gradio_api/call/run_analysis | jq -r .event_id)
curl -sfN "http://localhost:7860/gradio_api/call/run_analysis/$id" | sed -n 's/^data: //p' | tail -n 1 > analysis.json
jq -r '.[0]' analysis.json
id=$(curl -sf -H "Content-Type: application/json" -d '{"data": ["What is the largest risk in this report, in two sentences?", []], "session_hash": "shell"}' http://localhost:7860/gradio_api/call/chat_reply | jq -r .event_id)
curl -sfN "http://localhost:7860/gradio_api/call/chat_reply/$id" | sed -n 's/^data: //p' | tail -n 1 > chat.json
jq -r '.[1][-1].content[0].text' chat.json
```

```powershell
$analysis = '{"data": ["AMD", "2025-12-01", "2026-11-30", "Moderate"], "session_hash": "shell"}'
curl.exe -s --retry 30 --retry-delay 2 --retry-all-errors -o NUL http://localhost:7860/
$id = (Invoke-RestMethod -Method Post -ContentType application/json -Body $analysis http://localhost:7860/gradio_api/call/run_analysis).event_id
$report = (curl.exe -sfN "http://localhost:7860/gradio_api/call/run_analysis/$id" | Select-String "^data: " | Select-Object -Last 1).Line.Substring(6) | ConvertFrom-Json
$report[0]
$question = '{"data": ["What is the largest risk in this report, in two sentences?", []], "session_hash": "shell"}'
$id = (Invoke-RestMethod -Method Post -ContentType application/json -Body $question http://localhost:7860/gradio_api/call/chat_reply).event_id
$chat = (curl.exe -sfN "http://localhost:7860/gradio_api/call/chat_reply/$id" | Select-String "^data: " | Select-Object -Last 1).Line.Substring(6) | ConvertFrom-Json
$chat[1][-1].content[0].text
```

**What you should see:** on a Strix Halo host, with an engine of Qwen3-30B-A3B-Instruct-2507 for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 16,384, analyses took 20 and 25 seconds, and answers 3 and 5, with no 429s. If the app can't read Yahoo Finance, the report reads `No data is available for AMD in the selected date range.`, and the app's log shows `market_data_failed`.

## How it's wired

Each analysis sends the model, through the [key sidecar](README.md#point-a-blueprint-at-the-gateway), one request per stock with Yahoo Finance's data for it, and each chat question one with the latest analysis, its data, and the chat so far. The analyses and the chat stay in the app's memory, which a restart clears.

- **What it reaches:** `--internet` lets the namespace's pods reach any HTTPS site. On kind, through a start, an analysis, and a chat question, the pod looked up only Yahoo's hosts and the gateway.
- **Web pages:** by Gradio's CORS settings, its API answers pages at any `localhost` address, such as another app you serve on your computer, and no other site's. Stop the port-forward when you're done.
- **[The blueprint's folder](../../../deploy/blueprints/financial-stock-intelligence)** builds the image with the chart's packages pinned by hash, so the app installs nothing as it starts, and turns off Gradio's analytics, which otherwise report to `api.gradio.app`.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
