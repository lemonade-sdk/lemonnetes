# MRI analysis

[MRI analysis](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/mri-analysis) drafts a report on an MRI scan, which you can then ask about in a chat. You upload one slice, as DICOM, NIfTI, PNG, or JPEG, and the app measures it, then has a vision model write the report; its README says it's for research and education, not for diagnosis or treatment.

Checked with its chart 0.4.1 and image 0.4.1, from the commit [Run AMD's solution blueprints](README.md) names. Before real patient data, read [Patient data](README.md#patient-data).

## What it needs

- **A vision model that answers without thinking first:** [chart/values.yaml](../../../deploy/blueprints/mri-analysis/chart/values.yaml) names AMD's choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, in `llm.model`. It hasn't run this blueprint on a GPU yet. CI runs Gemma-3-4b-it-GGUF on the CPU. To use another, change `llm.model` before you install.
- **Models that think first fail it,** such as Qwen3.6-35B-A3B, the catalog's other vision model. The app gives the report 2,048 tokens, and the thinking counts against them. On a Strix Halo host, Qwen3.6-35B-A3B used all 2,048 in both of 2 analyses: one report stopped at its third heading, and the other came back empty, as the error `MRI Analysis Completed Successfully`.
- **Models without an `mmproj` file** can't read the scan, and Lemonade refuses the request, as [security.md](../../security.md) says.
- **A tag of its own, for patients' scans:** a scan reaches only the engines at the key's tags. At the empty label, as for bob here, every key without tags shares them. Connect the namespace with `--label`, at a tag served by an engine of a vision model, as [Give each person a key](../lemonade-on-kubernetes.md#give-each-person-a-key) says.

## Install it

1. Name the namespace, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-mri
   ```

   ```powershell
   $ns = "bp-mri"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it:

   ```bash
   cd deploy/blueprints/mri-analysis/chart
   mkdir -p charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-mri-analysis --version 0.4.1 -d charts
   echo "4f8010ffaf1e1a619310a90d706e7bc2c921d1ea6ff44462b77abc2e7e5b429d  charts/aimsb-mri-analysis-0.4.1.tgz" | sha256sum -c &&
   tar -xzf charts/aimsb-mri-analysis-0.4.1.tgz -C charts
   cd - >/dev/null
   ```

   ```powershell
   Push-Location deploy/blueprints/mri-analysis/chart
   New-Item -ItemType Directory -Force charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-mri-analysis --version 0.4.1 -d charts
   if ((Get-FileHash charts/aimsb-mri-analysis-0.4.1.tgz).Hash -ne "4f8010ffaf1e1a619310a90d706e7bc2c921d1ea6ff44462b77abc2e7e5b429d") { throw "aimsb-mri-analysis-0.4.1.tgz doesn't match its SHA-256" }
   tar -xzf charts/aimsb-mri-analysis-0.4.1.tgz -C charts
   Pop-Location
   ```

3. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/mri-analysis -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-mri-analysis-mri --timeout=15m
   ```

## Analyze a scan

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-mri-analysis-mri 7861:80 >/dev/null &
```

Open `http://localhost:7861`. Upload a scan, add notes on the patient, pick the scan's type, and press **Analyze MRI scan**. The page shows the scan with its boxes, the measurements, the report, and a chat about it.

Or analyze the image's sample from the shell, `MR_small.dcm`, a 64 by 64 pixel head slice from pydicom's tests, and print the summary and the report:

```bash
pod=$(kubectl -n "$ns" get pod -l app=aimsb-mri-analysis-mri -o jsonpath='{.items[0].metadata.name}')
kubectl -n "$ns" cp "$pod:/usr/local/lib/python3.12/site-packages/pydicom/data/test_files/MR_small.dcm" MR_small.dcm
id=$(curl -sf --retry 30 --retry-delay 2 --retry-all-errors -F file=@MR_small.dcm -F "patient_info=Made-up patient" -F "image_type=MRI Brain" http://localhost:7861/api/analyze | jq -er .job_id)
for _ in $(seq 360); do curl -sf "http://localhost:7861/api/analyze/$id" | jq -e '.state != "running"' >/dev/null && break; sleep 5; done
curl -sf "http://localhost:7861/api/analyze/$id" > analysis.json
jq '{state, step, error, summary: .result.summary}' analysis.json
jq -r .result.report analysis.json
```

```powershell
$pod = kubectl -n $ns get pod -l app=aimsb-mri-analysis-mri -o jsonpath='{.items[0].metadata.name}'
kubectl -n $ns cp "${pod}:/usr/local/lib/python3.12/site-packages/pydicom/data/test_files/MR_small.dcm" MR_small.dcm
$id = (curl.exe -sf --retry 30 --retry-delay 2 --retry-all-errors -F file=@MR_small.dcm -F "patient_info=Made-up patient" -F "image_type=MRI Brain" http://localhost:7861/api/analyze | ConvertFrom-Json).job_id
$tries = 0
do { Start-Sleep 5; $run = Invoke-RestMethod "http://localhost:7861/api/analyze/$id"; $tries++ } while ($run.state -eq "running" -and $tries -lt 360)
$run | Select-Object state, step, error | ConvertTo-Json
$run.result.report
```

**What you should see:** with Gemma-3-4b-it on the CPU, in kind on a Strix Halo host's 32 threads, the report came 122 seconds after the upload, from 1 request, and the app used at most 207 MiB.

- **On a busier CPU,** it took about 15 minutes: the first request passed 600 seconds and got 502 `engine_timeout`, and the OpenAI library's second try finished. It tries three times, so a CPU slower still fails.
- **With Qwen3.6-35B-A3B** on Strix Halo GPUs, each analysis took about 50 seconds, and failed as [What it needs](#what-it-needs) says.

## How it's wired

The app measures the scan on the CPU, with OpenCV, scikit-learn, and SciPy: it enhances the contrast, sorts the pixels into 4 tissue clusters, and boxes regions much brighter or darker than the tissue around them. Then it calls the model through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway:

- **One request per scan,** for the report, with the measurements, the notes on the patient, and a DICOM file's patient ID, study date, modality, body part, slice thickness, and pixel spacing.
- **One request per chat question,** with the report and the last 10 messages.

Each carries the scan, contrast-enhanced, as a JPEG of at most 896 pixels a side. The gateway's audit lines name bob's User and the engine for each request, never the scan.

- **The scans** stay in the app's pod: each upload in `/tmp` until its analysis ends, and the last 8 results in memory, which a restart loses. Anyone who reaches the app's port can read a result with its ID.
- **Web pages:** its API lets only pages from `http://localhost:5173`, its developers' web server, read its answers. While the port-forward runs, a page open in your browser can still send it a scan, as bob, though it can't read the result. Stop the port-forward when you're done.
- **No internet.** The image downloads nothing as it starts.

[The blueprint's folder](../../../deploy/blueprints/mri-analysis) sets, in [chart/values.yaml](../../../deploy/blueprints/mri-analysis/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/mri-analysis/chart/kustomization.yaml):

- **The key sidecar** in the app's pod.
- **The image** by digest, in place of the chart's tag, run as user 1000 rather than root.
- **The volume** at `/workload`, from `local-path`, in place of AMD's `mlstorage`. Name your cluster's class: an empty one makes the chart render a volume Kubernetes refuses.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
