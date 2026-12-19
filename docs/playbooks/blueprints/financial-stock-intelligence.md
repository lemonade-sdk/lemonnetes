# Financial stock intelligence

[Financial stock intelligence](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/financial-stock-intelligence) writes a report on a stock, such as `AMD`, for an investor profile, such as `Moderate`, ending in BUY, SELL, or HOLD, and answers questions about it in a chat. It reads prices, figures, analysts' ratings, and headlines from Yahoo Finance, and its README says it's for education and research, not financial advice.

Checked with its chart 0.6.1, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that follows a fixed outline:** [chart/values.yaml](../../../deploy/blueprints/financial-stock-intelligence/chart/values.yaml) names AMD's choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, in `llm.model`. It hasn't run this blueprint on a GPU yet. Qwen3-30B-A3B-Instruct-2507-GGUF ran it on a GPU, and CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU. To use another, change `llm.model` before you install.
- **Models that think first** work too, more slowly, since the app sets no token limit. With Qwen3.6-35B-A3B, analyses took 78 and 85 seconds, and each answer about 36. AMD's default for Instinct GPUs, gpt-oss-120b, took 61,055 MiB of a Strix Halo's 64,043 MiB of GPU memory ([findings](../../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)), so it can't share one with another engine.
- **The internet, for public data only.** The app's pod reads Yahoo Finance, so its namespace is connected with `--internet`, at no tags. Each analysis sends Yahoo the stock's symbol, and Yahoo can see the cluster's public address. A pod with the internet can send anything it holds to any site, so don't add `--label`, and don't type private data, such as your holdings, into its chat.
- **An image you build,** with Docker, as [Build a blueprint's image](README.md#build-a-blueprints-image) says.

## Install it

1. Name the namespace, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell, with `--internet` added to `l8s connect`:

   ```bash
   ns=bp-stocks
   ```

   ```powershell
   $ns = "bp-stocks"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it:

   ```bash
   cd deploy/blueprints/financial-stock-intelligence/chart
   mkdir -p charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-financial-stock-intelligence --version 0.6.1 -d charts
   echo "bed0dfcb1ed5d02c727ec0d9b5f3db32833ff1b8de73882f6120756d6e1a4f10  charts/aimsb-financial-stock-intelligence-0.6.1.tgz" | sha256sum -c &&
   tar -xzf charts/aimsb-financial-stock-intelligence-0.6.1.tgz -C charts
   cd - >/dev/null
   ```

   ```powershell
   Push-Location deploy/blueprints/financial-stock-intelligence/chart
   New-Item -ItemType Directory -Force charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-financial-stock-intelligence --version 0.6.1 -d charts
   if ((Get-FileHash charts/aimsb-financial-stock-intelligence-0.6.1.tgz).Hash -ne "bed0dfcb1ed5d02c727ec0d9b5f3db32833ff1b8de73882f6120756d6e1a4f10") { throw "aimsb-financial-stock-intelligence-0.6.1.tgz doesn't match its SHA-256" }
   tar -xzf charts/aimsb-financial-stock-intelligence-0.6.1.tgz -C charts
   Pop-Location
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

Open `http://localhost:7860`. Enter one or more symbols, such as `AMD`, the dates, and the investor profile, and press **Analyze stocks**. The page shows the report and a chart of the prices, with a chat below them for questions about the report.

Or run one from the shell, through Gradio's API, and ask about it in the same session:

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

Both requests name the same `session_hash`, since the chat answers about the analysis its session ran last. The app runs one analysis and one chat answer at a time, for everyone; others wait in Gradio's queue.

**What you should see:** on a Strix Halo host, with an engine of Qwen3-30B-A3B-Instruct-2507 for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 16,384, the shell's analysis and question, run twice:

- **Time:** the analyses took 20 and 25 seconds, 3 to 5 of them reading Yahoo Finance, and the answers 3 and 5.
- **Requests:** 4 from bob's key, one per analysis and one per question, to the same engine, with no 429s.
- **Memory:** the app used at most 292 MiB, with no restart. It added no GPU memory.
- **If the app can't read Yahoo Finance,** the report reads `No data is available for AMD in the selected date range.`, no request reaches the model, and the app's log shows `market_data_failed`.

## How it's wired

Every model call goes through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway: one request per stock in an analysis, with Yahoo Finance's data for it, and one streamed request per chat question, with the latest analysis, its data, and the chat so far. The analyses and the chat stay in the app's memory, which a restart clears.

- **What it reaches:** `--internet` lets the namespace's pods reach any HTTPS site. On kind, through a start, an analysis, and a chat question, the pod looked up only `fc.yahoo.com`, `query1.finance.yahoo.com`, `query2.finance.yahoo.com`, `feeds.finance.yahoo.com`, and the gateway.
- **Web pages:** by Gradio's CORS settings, its API answers pages at any `localhost` address, such as another app you serve on your computer, and no other site's. Stop the port-forward when you're done.

[The blueprint's folder](../../../deploy/blueprints/financial-stock-intelligence) sets, in [chart/values.yaml](../../../deploy/blueprints/financial-stock-intelligence/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/financial-stock-intelligence/chart/kustomization.yaml):

- **The key sidecar** in the app's pod.
- **The image,** `l8s-bp-financial-stock-intelligence:0.6.1`, which step 3 builds, in place of the chart's `python:3.12`, which it names by tag and pulls at every start. It's `python:3.12-slim-trixie`, by digest, with the chart's `requirements.txt` pinned by hash, past the chart's pins where that fixes a vulnerability a scan finds. It runs as user 1000, and sets `HOME` to `/tmp` for yfinance's cookies and time zones. The app's code comes from the chart.
- **A start command without `pip install`,** which the chart runs at every start, from PyPI.
- **A liveness probe that allows 3 misses of 5 seconds,** in place of the chart's one miss of 1 second, since a restart clears the analyses and chat.
- **The volume** at `/workload`, from `local-path`, in place of AMD's `mlstorage`. Name your cluster's class: an empty one makes the chart render a volume Kubernetes refuses.
- **`GRADIO_ANALYTICS_ENABLED`, off.** Gradio otherwise reports to `api.gradio.app` as the app starts.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
