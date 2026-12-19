# MRI analysis

[MRI analysis](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/mri-analysis) drafts a report on an MRI scan. A person uploads one slice, as DICOM, NIfTI, PNG, or JPEG, with optional notes on the patient. The app measures it on the CPU, with OpenCV, scikit-learn, and SciPy: it enhances the contrast, sorts the pixels into 4 tissue clusters, and boxes regions much brighter or darker than the tissue around them. A vision model then reads the scan beside the measurements and writes the report, which the person can ask questions about in a chat. Its README says it's for research and education, not for diagnosis or treatment.

Checked with its chart 0.4.1 and image 0.4.1, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags:

- one request per scan, for the report;
- one request per question in the chat, with the report and the last 10 messages.

Each carries the scan, contrast-enhanced, as a JPEG of at most 896 pixels a side. The report's request also carries the measurements, the notes on the patient, and a DICOM file's patient ID, study date, modality, body part, slice thickness, and pixel spacing. The scans, the measurements, and the reports stay in the app's pod.

A scan reaches only the engines at the key's tags. At the empty label, as for bob here, that's the engines that every key without tags shares. For patients' scans, connect the namespace at a tag of their own, with `--label`, served by an engine of a vision model, as [Give each person a key](../lemonade-on-kubernetes.md#give-each-person-a-key) says. The gateway's audit lines name bob's User and the engine for each request, never the scan.

## Models

It needs a vision model that answers without thinking first. [chart/values.yaml](../../../deploy/blueprints/mri-analysis/chart/values.yaml) names AMD's own choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), in `llm.model`. It hasn't run this blueprint on a GPU yet. CI runs Gemma-3-4b-it-GGUF on the CPU, as under [Measured](#measured). To use another, change `llm.model` there before you install.

- **Models that think first** fail it, such as Qwen3.6-35B-A3B, the catalog's other vision model. The app gives the report 2,048 tokens, and the thinking counts against them. On a Strix Halo host, Qwen3.6-35B-A3B used all 2,048 in both of 2 analyses of the sample scan below: one report stopped at its third heading, and the other came back empty, as the error `MRI Analysis Completed Successfully`. Without the limit, its 3 answers to the same request took 2,996 to 3,867 tokens.
- **Models without an `mmproj` file** can't read the scan, and Lemonade refuses the request, as [security.md](../../security.md) says.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell:

   ```bash
   ns=bp-mri
   ```

   ```powershell
   $ns = "bp-mri"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it. bash prints `aimsb-mri-analysis-0.4.1.tgz: OK`:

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

3. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/mri-analysis -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-mri-analysis-mri --timeout=15m
   ```

   `kubectl` warns that the Deployment would violate restricted Pod Security: [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) gives its pod the settings as Kubernetes creates it. To change a setting later, edit the folder's files and run the same lines again.

[The blueprint's folder](../../../deploy/blueprints/mri-analysis) sets, in [chart/values.yaml](../../../deploy/blueprints/mri-analysis/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/mri-analysis/chart/kustomization.yaml):

- **The model server:** `llm.existingService`, the key sidecar's address, and the model, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. `llm.apiKey` is a placeholder: the sidecar replaces it with bob's key, so the app's container never holds the key.
- **The key sidecar** in the app's pod, through the label `l8s.lemonade-server.ai/key-sidecar`.
- **The image,** by digest, pulled only when the node lacks it. The chart names it by tag alone, pulled at every start.
- **Memory:** 256 MiB requested, and 1 GiB at most, with a tenth of a CPU, in place of the chart's 4 GiB and half a CPU, which it reserves whether the app uses them or not. The app's peak under [Measured](#measured) was 207 MiB.
- **The volume** the chart mounts at `/workload`, from `local-path`, K3s's storage class. The chart's default class, `mlstorage`, is AMD's own. Name your cluster's class. An empty one makes the chart render a volume Kubernetes refuses.

[restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) runs the app as user 1000, with the settings restricted Pod Security needs. The image runs as root otherwise.

## Analyze a scan

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-mri-analysis-mri 7861:80 >/dev/null &
```

Open `http://localhost:7861`. Upload a scan, add notes on the patient, pick the scan's type, and press **Analyze MRI scan**. When it's done, the page shows the scan with its boxes, the measurements, and the report, and a chat about it.

Or analyze one from the shell. The app's image carries a sample: `MR_small.dcm`, a 64 by 64 pixel slice of a head, from pydicom's tests. Copy it out, analyze it, and print the summary and the report:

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

## What stays outside Lemonnetes

Before real patient data, read [Patient data](README.md#patient-data).

- **The scans:** the app keeps each upload in `/tmp` until its analysis ends, and its last 8 results in memory, which a restart loses.
- **Who uses it:** the app has no sign-in. Anyone who reaches its port sends scans as bob, and reads a result with its ID. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **Web pages:** its API lets only pages from `http://localhost:5173`, its developers' web server, read its answers. While the port-forward runs, a page open in your browser can still send it a scan, as bob, though it can't read the result. Stop the port-forward when you're done.
- **The internet:** none. The image downloads nothing as it starts, and `l8s connect`'s NetworkPolicy lets it reach only DNS, the gateway, and its own namespace.

## Measured

With Gemma-3-4b-it on the CPU, in kind on a Strix Halo host's 32 threads, with an engine for keys with no tags and bob's key, the shell's analysis above:

- **Time:** 122 seconds from the upload to the report. The model read the 896-token prompt, the scan among it, in 15 seconds, and wrote the report's 861 tokens in 103, at 8.3 a second.
- **Requests:** 1 from bob's key, with no 429s.
- **The app's memory:** at most 207 MiB, its container's peak.
- **On a busier CPU,** with other programs taking most of the host's threads, the same analysis took about 15 minutes. Its first request reached 600 seconds, the OpenAI library's timeout and the gateway's wait for an answer that isn't streamed, after which the gateway answers 502 `engine_timeout`. The library sent it again, and that one wrote 876 tokens at 3.9 a second. The library tries three times, so a CPU slower still fails the analysis.

With Qwen3.6-35B-A3B on two Strix Halo hosts' GPUs, each with an engine for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 131,072, the same analysis twice, which failed as [Models](#models) says:

- **Time:** about 50 seconds each, nearly all of it the model's 2,048 tokens, at 43 a second.
- **Requests:** 2 from bob's key, one per scan, both to one host's engine, with no 429s.
- **The app's memory:** at most 201 MiB, and 78m of CPU, sampled every 10 seconds.
- **GPU memory:** none added. The analyses shared the engine already serving their tag. That host's GPU memory in use stayed at 37.0 GiB throughout.

## Remove it

Close the key and delete the namespace, with everything the install made in it, as [Remove a blueprint](README.md#remove-a-blueprint) says.
