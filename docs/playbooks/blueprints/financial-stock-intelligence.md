# Financial stock intelligence

[Financial stock intelligence](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/financial-stock-intelligence) writes a report on a stock, such as `AMD`, for an investor profile, such as `Moderate`, and answers questions about it in a chat. It's a web page for anyone who follows the market. It reads the stock's prices, figures, analysts' ratings, and headlines from Yahoo Finance over a date range, computes indicators such as the 20-day average, and has the model write the report, ending in BUY, SELL, or HOLD. Its README says it's for education and research, not financial advice.

Checked with its chart 0.6.1, from the commit [Run AMD's solution blueprints](README.md) names. The chart runs Python's own image, and installs the app's packages from PyPI at every start. Here they're installed in an image you build.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags:

- one request per stock in an analysis, with Yahoo Finance's data for it;
- one request per chat question, streamed, with the latest analysis, its data, and the chat so far.

The analyses and the chat stay in the app's pod.

## It needs the internet

The app's pod reaches the internet, so connect its namespace with `--internet`, at no tags: the empty label, for public data. Give it only public data.

- **Public data leaves through it:** each analysis sends Yahoo Finance the stock's symbol, and Yahoo can see the cluster's public address. A pod with the internet can send anything it holds to any site, so it must never hold tagged data. Don't add `--label` to `l8s connect`, and don't type private data, such as your holdings, into its chat.
- **What it reaches:** Yahoo Finance, at each analysis. `--internet` lets the namespace's pods reach any HTTPS site, not just those. On kind, through a start, an analysis, and a chat question, the pod looked up only `fc.yahoo.com`, `query1.finance.yahoo.com`, `query2.finance.yahoo.com`, `feeds.finance.yahoo.com`, and the gateway.
- **When the app can't read Yahoo Finance,** the report reads `No data is available for AMD in the selected date range.`, no request reaches the model, and the app's log shows `market_data_failed`.

## Models

It needs a chat model that follows a fixed outline. [chart/values.yaml](../../../deploy/blueprints/financial-stock-intelligence/chart/values.yaml) names AMD's own choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), in `llm.model`. It hasn't run this blueprint on a GPU yet. AMD's default for Instinct GPUs, gpt-oss-120b, took 61,055 MiB of a Strix Halo's 64,043 MiB of GPU memory ([findings](../../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)), so it can't share one with another engine. Qwen3-30B-A3B-Instruct-2507-GGUF ran it under [Measured](#measured), and CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU. To use another, change `llm.model` there before you install.

- **Models that think first** work too, more slowly, since the app sets no token limit. With Qwen3.6-35B-A3B, 2 of 2 analyses took 78 and 85 seconds, and each answer about 36, with nothing on the page while it thought. With Qwen3-30B-A3B-Instruct-2507, under [Measured](#measured), they took 20 and 25 seconds, and the answers 3 and 5.
- **gpt-oss-20b,** the default's smaller sibling, wasn't tried.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell, with `--internet` added to `l8s connect`, as [It needs the internet](#it-needs-the-internet) says:

   ```bash
   ns=bp-stocks
   ```

   ```powershell
   $ns = "bp-stocks"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it. bash prints `aimsb-financial-stock-intelligence-0.6.1.tgz: OK`:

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

   The first build downloads about 175 MiB: the 41 MiB `python:3.12-slim-trixie`, 116 MiB of Python packages, and 20 MB of Debian's package lists and updates. It writes a 166 MiB archive, and took 1 minute 33 seconds here.

4. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/financial-stock-intelligence -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-financial-stock-intelligence-fsi --timeout=15m
   ```

   `kubectl` warns that the Deployment would violate restricted Pod Security: [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) gives its pod the settings as Kubernetes creates it. To change a setting later, edit the folder's files and run the same lines again.

[The blueprint's folder](../../../deploy/blueprints/financial-stock-intelligence) sets, in [chart/values.yaml](../../../deploy/blueprints/financial-stock-intelligence/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/financial-stock-intelligence/chart/kustomization.yaml):

- **The model server:** `llm.existingService`, the key sidecar's address, and the model, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. `llm.apiKey` is a placeholder: the sidecar replaces it with bob's key, so the app's container never holds the key.
- **The key sidecar** in the app's pod, through the label `l8s.lemonade-server.ai/key-sidecar`.
- **The image,** `l8s-bp-financial-stock-intelligence:0.6.1`, which step 3 builds: `python:3.12-slim-trixie`, by digest, with the packages of the chart's `requirements.txt` and their dependencies, pinned by hash, and Debian's updates. Where a newer version fixes a vulnerability a scan finds, it's past the chart's pins, among them Gradio 6.33.1, LangChain 1.7.0, and Pillow 13.0.0. `imagePullPolicy: Never`, so Kubernetes never pulls it: a node without it shows `ErrImageNeverPull`. It sets `HOME` to `/tmp`, where yfinance keeps its cookies and time zones. The chart names `python:3.12` by tag alone, and pulls it at every start. The app's code comes from the chart.
- **A start command without `pip install`.** The chart's runs it first, at every start, and needs PyPI. The kustomization starts the app alone.
- **Memory:** 512 MiB requested, and 2 GiB at most, with a tenth of a CPU, in place of the chart's 4 GiB and a CPU, which it reserves whether the app uses them or not. The app's peak under [Measured](#measured) was 292 MiB.
- **A liveness probe that allows 3 misses of 5 seconds,** in place of the chart's one miss of 1 second, after which it restarts the app, which clears its analyses and chat.
- **The volume** the chart mounts at `/workload`, from `local-path`, K3s's storage class. The chart's default class, `mlstorage`, is AMD's own. Name your cluster's class. An empty one makes the chart render a volume Kubernetes refuses.
- **`GRADIO_ANALYTICS_ENABLED`, off.** Gradio otherwise reports to `api.gradio.app` as the app starts.

[restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) runs the app as user 1000, with the settings restricted Pod Security needs. The image runs as user 1000 too, where Python's own runs as root.

## Run an analysis

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-financial-stock-intelligence-fsi 7860:80 >/dev/null &
```

Open `http://localhost:7860`. Enter one or more symbols, such as `AMD`, the dates, and the investor profile, and press **Analyze stocks**. When it's done, the page shows the report and a chart of the prices. Below them, ask about the report in the chat.

Or run one from the shell, through Gradio's API, and print the report, then ask a question in the same session, and print the answer:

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

The chat answers about the analysis its session ran last, so both requests name the same `session_hash`. The app runs one analysis at a time, and one chat answer at a time, for everyone who uses it. Others wait in Gradio's queue.

## What stays outside Lemonnetes

- **The internet:** the pod reaches any HTTPS site, as [It needs the internet](#it-needs-the-internet) says.
- **Who uses it:** the app has no sign-in. Anyone who reaches its port runs analyses and asks questions as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **Web pages:** by Gradio's CORS settings, its API answers pages at any `localhost` address, such as another app you serve on your computer, and no other site's. Stop the port-forward when you're done.
- **The analyses and the chat:** in the app's memory, which a restart clears.

## Measured

On a Strix Halo host, with an engine of Qwen3-30B-A3B-Instruct-2507 for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 16,384, with bob's key, the shell's analysis and question above, twice:

- **Time:** the analyses took 20 and 25 seconds, from the request to the report, 3 to 5 of them before the model's request, reading Yahoo Finance, and the answers 3 and 5. On kind on the CPU, with the image from step 3, the app's pod was ready 25 seconds after Kubernetes created it.
- **Requests:** 4 from bob's key, one per analysis and one per question, each to the same engine, with no 429s, while another key's requests shared it.
- **The app's memory:** at most 292 MiB in use, and 84m of CPU, sampled every 10 seconds, through the two runs with Qwen3.6-35B-A3B. On kind, through a start, an analysis, and a question, the app's container peaked at 227 MiB, its page cache included, with no restart.
- **GPU memory:** none added. The analyses shared the engine already serving its tag. The host's GPU memory in use stayed at 47.6 GiB throughout.

## Remove it

Close the key and delete the namespace, with everything the install made in it, as [Remove a blueprint](README.md#remove-a-blueprint) says.
