# AI report generator

[AI report generator](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/ai-report-generator) writes a technical report, with citations, for anyone who writes up a technical subject. You name a topic and the report's structure; the app plans the sections, finds sources for each, writes each section from them, and then the introduction and conclusion.

Checked with its chart 0.3.0 and image 0.3.0, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that follows instructions and returns JSON when asked.** [chart/values.yaml](../../../deploy/blueprints/ai-report-generator/chart/values.yaml) names AMD's own choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), in `llm.model`. It hasn't run this blueprint on a GPU yet. Qwen3-30B-A3B-Instruct-2507-GGUF did, and CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU. To use another, change `llm.model` there before you install.
- **A `ctxSize` of 16,384.** The introduction and summary read the whole draft: at the CPU's default of 4,096, a request of 4,340 tokens failed, and the introduction read "Content generation failed for this section."
- **Patience with models that think first.** They work, since the answer comes apart from the thinking, so its JSON parses, but slowly: with Qwen3.6-35B-A3B, a report took 17 minutes 18 seconds, and one section 7 minutes 26 seconds. gpt-oss-20b, the blueprint's own default, thinks first too, and wasn't tried.
- **Patience on the CPU.** Qwen3-4B-Instruct-2507 wrote reports of 4 sections in 9 minutes 4 seconds and 4 minutes 42 seconds, on a 32-core host shared with other work. Qwen3-0.6B is faster, but failed a report with `Could not generate report sections`.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/ai-report-generator/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-report
   ```

   ```powershell
   $ns = "bp-report"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it:

   ```bash
   cd deploy/blueprints/ai-report-generator/chart
   mkdir -p charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-ai-report-generator --version 0.3.0 -d charts
   echo "0e7e798cb3ee6a24fffda741e2ce17112937e2ea76f2f5a75b9aac92c03721fd  charts/aimsb-ai-report-generator-0.3.0.tgz" | sha256sum -c &&
   tar -xzf charts/aimsb-ai-report-generator-0.3.0.tgz -C charts
   cd - >/dev/null
   ```

   ```powershell
   Push-Location deploy/blueprints/ai-report-generator/chart
   New-Item -ItemType Directory -Force charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-ai-report-generator --version 0.3.0 -d charts
   if ((Get-FileHash charts/aimsb-ai-report-generator-0.3.0.tgz).Hash -ne "0e7e798cb3ee6a24fffda741e2ce17112937e2ea76f2f5a75b9aac92c03721fd") { throw "aimsb-ai-report-generator-0.3.0.tgz doesn't match its SHA-256" }
   tar -xzf charts/aimsb-ai-report-generator-0.3.0.tgz -C charts
   Pop-Location
   ```

3. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/ai-report-generator -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-ai-report-generator-rg --timeout=15m
   ```

## Write a report

Forward the app's ports: 8501 for its web page, and 8000 for its API. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-ai-report-generator-rg 8501 8000 >/dev/null &
```

Open `http://localhost:8501`. Its topic and structure are filled in: a comparison of EPYC CPUs and Instinct GPUs for AI inference, which the bundled sources cover. Press **Generate Report**. When it's done, the page shows the report, to read or download as Markdown.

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

**What you should see:** the answer comes when the report is done. On a Strix Halo host, with an engine of Qwen3-30B-A3B-Instruct-2507 for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 16,384, the report above took 2 minutes 5 seconds, then 2 minutes 3 seconds, each of 5 sections and about 3,300 words. The reports added no GPU memory: they shared the engine already serving their tags.

## How it's wired

Without a Tavily key, as here, the app's sources are 17 summaries of AMD's pages on EPYC CPUs, Instinct GPUs, and ROCm, bundled in its image. It writes a section on any other subject from the model's own knowledge, without citations. Every model call goes through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway, one at a time: search queries and the sections' plan, as JSON, then one request per section. The prompts carry the topic, the structure, the bundled sources, and, for the introduction and conclusion, the sections already written.

- **The reports:** the API returns each in its answer and keeps none. The web page keeps its reports in the app's memory while the page is open.
- **The internet:** none. As it starts, the web page asks a public site for the pod's address, and `l8s connect`'s NetworkPolicy blocks it, so its log shows `Did not auto detect external IP.`

[The blueprint's folder](../../../deploy/blueprints/ai-report-generator) sets, in [chart/values.yaml](../../../deploy/blueprints/ai-report-generator/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/ai-report-generator/chart/kustomization.yaml):

- **The image,** by digest, pulled only when the node lacks it, in place of a tag pulled at every start. It runs as user 1000 through [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml), and as root otherwise.
- **No liveness probe.** While the app waits for each answer from the model, its API answers nothing, `/health` included. The chart's probe, 3 misses 30 seconds apart, then restarts the app mid-report. On the CPU, with Qwen3-4B-Instruct-2507, it did so 97 seconds into a report: the pod showed exit code 137, and the report was lost.
- **No storage class.** An empty `storage.ephemeral.storageClassName` gives the pod an `emptyDir`, in place of a 20 GiB volume from AMD's `mlstorage`. The app writes nothing to it.
- **Memory:** 256 MiB requested, and 1 GiB at most, with a tenth of a CPU, in place of the chart's 4 GiB and 2 CPUs. Its peak was 150 MiB.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
