# AI report generator

[AI report generator](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/ai-report-generator) writes a technical report, with citations. It's for anyone who writes up a technical subject. A person names a topic and the report's structure. The app plans the report's sections, finds sources for each, writes each section from its sources, and then writes the introduction and conclusion from the sections. Without a Tavily key, as here, its sources are 17 summaries of AMD's pages on EPYC CPUs, Instinct GPUs, and ROCm, bundled in its image. It writes a section on any other subject from the model's own knowledge, without citations.

Checked with its chart 0.3.0 and image 0.3.0, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags, one at a time:

- requests for search queries, as JSON: for the plan, and for each section that needs sources;
- one request for the sections' plan, as JSON;
- one request per section, for its text.

The prompts carry the topic, the structure, the bundled sources, and, for the introduction and conclusion, the sections already written. The reports stay in the app's pod.

## Models

It needs a chat model that follows instructions and returns JSON when asked: from the [catalog](../models.md#declare-models), Qwen3-30B-A3B-Instruct-2507-GGUF on a GPU, or Qwen3-4B-Instruct-2507-GGUF, which CI uses on the CPU. Name it in `llm.model`.

- **Models that think first** work, but slowly. The blueprint sets no token limit, and the answer comes apart from the thinking, so its JSON parses. With Qwen3.6-35B-A3B, a report took 17 minutes 18 seconds, against about 2 minutes with Qwen3-30B-A3B-Instruct-2507 under [Measured](#measured), and one section took 7 minutes 26 seconds. gpt-oss-20b, the blueprint's own default, thinks first too, and wasn't tried.
- **On the CPU,** Qwen3-4B-Instruct-2507 wrote reports of 4 sections in 9 minutes 4 seconds and 4 minutes 42 seconds, on a 32-core host shared with other work.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell:

   ```bash
   ns=bp-report
   ```

   ```powershell
   $ns = "bp-report"
   ```

2. Download the blueprint's chart, and check its SHA-256. bash prints `aimsb-ai-report-generator-0.3.0.tgz: OK`:

   ```bash
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-ai-report-generator --version 0.3.0
   echo "0e7e798cb3ee6a24fffda741e2ce17112937e2ea76f2f5a75b9aac92c03721fd  aimsb-ai-report-generator-0.3.0.tgz" | sha256sum -c
   ```

   ```powershell
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-ai-report-generator --version 0.3.0
   if ((Get-FileHash aimsb-ai-report-generator-0.3.0.tgz).Hash -ne "0e7e798cb3ee6a24fffda741e2ce17112937e2ea76f2f5a75b9aac92c03721fd") { throw "aimsb-ai-report-generator-0.3.0.tgz doesn't match its SHA-256" }
   ```

3. Install it with the model, patch its Deployment, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   helm install rg aimsb-ai-report-generator-0.3.0.tgz --namespace "$ns" -f deploy/blueprints/ai-report-generator.yaml --set llm.model=Qwen3-30B-A3B-Instruct-2507-GGUF
   kubectl -n "$ns" patch deployment aimsb-ai-report-generator-rg --patch-file deploy/blueprints/ai-report-generator-patch.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-ai-report-generator-rg --timeout=15m
   ```

   Until the patch, the Deployment makes no pod, since restricted Pod Security refuses its pod. A `helm upgrade`, with Helm 4.3.2 or 3.22.1, keeps the settings the patch adds, since the chart doesn't set them, but puts back anything the patch removes. Run the patch again after one: it changes nothing if the upgrade kept it all.

[ai-report-generator.yaml](../../../deploy/blueprints/ai-report-generator.yaml) sets:

- **The model server:** `llm.existingService`, `llm.apiKeySecretRef`, and the model, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says.
- **The image,** by digest. The chart names it by tag alone, pulled at every start.
- **No storage class.** An empty `storage.ephemeral.storageClassName` gives the pod an `emptyDir`, in place of a 20 GiB volume from `mlstorage`, AMD's own class. The app writes nothing to it.
- **No liveness probe.** While the app waits for each answer from the model, its API answers nothing, `/health` included. The chart's probe, 3 misses 30 seconds apart, then restarts the app mid-report. On the CPU, with Qwen3-4B-Instruct-2507, it did so 97 seconds into a report: the pod showed exit code 137, and the report was lost.

[The patch](../../../deploy/blueprints/ai-report-generator-patch.yaml) runs the app as user 1000, with the settings restricted Pod Security needs. The image runs as root otherwise.

## Write a report

Forward the app's ports: 8501 for its web page, and 8000 for its API. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-ai-report-generator-rg 8501 8000 >/dev/null &
```

Open `http://localhost:8501`. Its topic and structure are filled in: a comparison of EPYC CPUs and Instinct GPUs for AI inference, which the bundled sources cover. Change them if you like, and press **Generate Report**. When it's done, the page shows the report, to read or download as Markdown.

Or write one from the shell, through the API, and print its sections and the first lines of the report:

```bash
curl -sf --retry 30 --retry-delay 2 --retry-all-errors -o /dev/null http://localhost:8000/readiness
curl -sf -H 'Content-Type: application/json' -d '{"topic": "AMD EPYC CPUs and AMD Instinct GPUs for AI inference", "report_structure": "An introduction, a section on each of the two, and a conclusion that compares them in a table"}' http://localhost:8000/generate-report > report.json
jq '{metadata, sections: [.sections[].name]}' report.json
jq -r .final_report report.json | head -n 40
```

```powershell
do { Start-Sleep 2; curl.exe -sf -o NUL http://localhost:8000/readiness } until ($LASTEXITCODE -eq 0)
$report = Invoke-RestMethod -TimeoutSec 3600 -Method Post -ContentType "application/json" -Body '{"topic": "AMD EPYC CPUs and AMD Instinct GPUs for AI inference", "report_structure": "An introduction, a section on each of the two, and a conclusion that compares them in a table"}' http://localhost:8000/generate-report
$report | Select-Object metadata, @{n = "sections"; e = { $_.sections.name }} | ConvertTo-Json
$report.final_report -split "`n" | Select-Object -First 40
```

The answer comes when the report is done: in about 2 minutes on a GPU under [Measured](#measured), and longer on the CPU, or with a model that thinks first.

## What stays outside Lemonnetes

- **The reports:** the API returns each in its answer and keeps none. The web page keeps its reports in the app's memory while the page is open.
- **Who uses it:** the app has no sign-in. Anyone who reaches its ports writes reports as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **The internet:** none. Without a Tavily key, it searches only its bundled sources. As it starts, its web page asks a public site for the pod's address, and `l8s connect`'s NetworkPolicy blocks it, so its log shows `Did not auto detect external IP.`

## Measured

On a Strix Halo host with an engine of Qwen3-30B-A3B-Instruct-2507 for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 16,384, with bob's key, the shell's report above, twice:

- **Time:** 2 minutes 5 seconds, then 2 minutes 3 seconds, from the request to the report, each of 5 sections and about 3,300 words.
- **Requests:** 21 from bob's key, 10 and 11, one at a time, with no 429. One waited 11 seconds for a slot, behind another key's requests at the same tags, which sent 17 to the same engine during the two reports.
- **The app's memory:** at most 150 MiB, and 5m of CPU, sampled every 10 seconds.
- **GPU memory:** none added. The reports shared the engine already serving their tags. The host's GPU memory in use stayed at 47.6 GiB throughout.

## Remove it

Uninstall it, then close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint):

```bash
helm -n "$ns" uninstall rg
```
