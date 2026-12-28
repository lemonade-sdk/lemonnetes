# PDF to podcast

[PDF to podcast](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/pdf-to-podcast) turns a PDF into a podcast: two hosts talk through the document, or one host reads a summary. You upload a PDF and pick the voices and a length, and the page shows the transcript and plays the MP3.

Checked with its chart 0.3.0 and images 0.3.0, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model:** Qwen3-VL-8B-Instruct-GGUF, AMD's choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/pdf-to-podcast/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU, which failed 1 of 3 podcasts of the sample PDF, with `Failed to structure podcast outline: empty result`.
- **A `ctxSize` that holds the longest request,** prompt and answer: 5,727 tokens for the 4-page sample PDF, more than the CPU's default of 4,096. A longer PDF needs more, since its summary's prompt carries its whole text.
- **A speech model, with an engine at the key's tags:** kokoro-v1, in place of AMD's Qwen3-TTS, which Lemonade doesn't serve. The chart's default engines serve chat models alone, so declare one in `engines`, as [Declare models](../models.md#declare-models) says. Without one, the gateway answers speech with 403 `no_deployment_for_label`.
- **The internet once,** for step 5's PDF models, and an image you build.

> [!WARNING]
> The page's voice list is still Qwen3-TTS's: Vivian, Ryan, Aiden, and the rest. Kokoro answers each of those names with 500 `backend returned HTTP 500`, and the podcast fails as it starts to speak. Keep the defaults, Onyx and Echo, Kokoro's American male voices, or type one of Kokoro's into the field: OpenAI's names, such as `nova` or `fable`, or Kokoro's own, such as `af_heart` or `bm_george`. The hosts take the voices' names. Kokoro takes no style.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/pdf-to-podcast/kustomization.yaml) does. Then follow [Set up a namespace](README.md#set-up-a-namespace), with `--internet` added to `l8s connect`, in the same shell. Step 5 closes the internet again:

   ```bash
   ns=bp-podcast
   ```

   ```powershell
   $ns = "bp-podcast"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it:

   ```bash
   mkdir -p deploy/blueprints/pdf-to-podcast/chart/charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-pdf-to-podcast --version 0.3.0 -d deploy/blueprints/pdf-to-podcast/chart/charts
   (cd deploy/blueprints/pdf-to-podcast/chart/charts && echo "c0c4f441a4c839883a0107ad6b3b126c3f5ae570d9060a1a0aa819f64cde2233  aimsb-pdf-to-podcast-0.3.0.tgz" | sha256sum -c && tar -xzf aimsb-pdf-to-podcast-0.3.0.tgz)
   ```

   ```powershell
   New-Item -ItemType Directory -Force deploy/blueprints/pdf-to-podcast/chart/charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-pdf-to-podcast --version 0.3.0 -d deploy/blueprints/pdf-to-podcast/chart/charts
   if ((Get-FileHash deploy/blueprints/pdf-to-podcast/chart/charts/aimsb-pdf-to-podcast-0.3.0.tgz).Hash -ne "c0c4f441a4c839883a0107ad6b3b126c3f5ae570d9060a1a0aa819f64cde2233") { throw "aimsb-pdf-to-podcast-0.3.0.tgz doesn't match its SHA-256" }
   tar -xzf deploy/blueprints/pdf-to-podcast/chart/charts/aimsb-pdf-to-podcast-0.3.0.tgz -C deploy/blueprints/pdf-to-podcast/chart/charts
   ```

3. Build the app's image from [its Dockerfile](../../../deploy/blueprints/pdf-to-podcast/image/Dockerfile), check that it's the image this playbook was checked with (bash prints `true`), and load it into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-pdf-to-podcast.tar,rewrite-timestamp=true,name=l8s-bp-pdf-to-podcast:0.3.0 deploy/blueprints/pdf-to-podcast/image
   tar -xOf l8s-bp-pdf-to-podcast.tar index.json | jq -e '.manifests[0].digest == "sha256:abe019db44743c0067e6eb407fdefd6042a28d48782a71b3a887ae63bddf7e4d"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-pdf-to-podcast.tar,rewrite-timestamp=true,name=l8s-bp-pdf-to-podcast:0.3.0 deploy/blueprints/pdf-to-podcast/image
   if ((tar -xOf l8s-bp-pdf-to-podcast.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:abe019db44743c0067e6eb407fdefd6042a28d48782a71b3a887ae63bddf7e4d") { throw "l8s-bp-pdf-to-podcast.tar isn't the image this playbook names" }
   ```

4. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/pdf-to-podcast -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-pdf-to-podcast-pp-app deployment/aimsb-pdf-to-podcast-pp-celery-worker deployment/aimsb-pdf-to-podcast-pp-frontend deployment/aimsb-pdf-to-podcast-pp-redis --timeout=15m
   ```

5. Download the models that convert PDFs to text, then close the internet: close the key, connect the namespace again without `--internet`, with `--label` if it holds tagged data, and restart the app, so its sidecar takes the new key at once. The same lines run in either shell:

   ```bash
   kubectl -n "$ns" exec deployment/aimsb-pdf-to-podcast-pp-celery-worker -- env HF_HUB_OFFLINE=0 python -c 'from docling.datamodel.base_models import InputFormat; from docling.datamodel.pipeline_options import PdfPipelineOptions; from docling.document_converter import DocumentConverter, PdfFormatOption; DocumentConverter(format_options={InputFormat.PDF: PdfFormatOption(pipeline_options=PdfPipelineOptions(do_ocr=False))}).initialize_pipeline(InputFormat.PDF)'
   kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
   l8s connect "$ns" --user bob
   kubectl -n "$ns" rollout restart deployment/aimsb-pdf-to-podcast-pp-app
   kubectl -n "$ns" rollout status deployment/aimsb-pdf-to-podcast-pp-app --timeout=15m
   ```

   The first line puts docling's layout and table models, about 506 MiB from Hugging Face, on the app's volume. The worker runs with `HF_HUB_OFFLINE=1` and reads them there. Without them, a PDF fails with `Cannot find an appropriate cached snapshot folder`.

## Make a podcast

Forward the page's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-pdf-to-podcast-pp-frontend 7860:7860 >/dev/null &
```

Open `http://localhost:7860`. Upload a PDF, or pick **Use example** and **Load example** for AMD's sample text, keep the voices, and press **Generate Podcast**. The page shows each step, then a player and the transcript.

Or make one from the shell, through the app's API. Forward its port too, on Windows in another PowerShell window:

```bash
kubectl -n "$ns" port-forward svc/aimsb-pdf-to-podcast-pp-app 8000:8000 >/dev/null &
```

Then download AMD's 4-page sample, a made-up troubleshooting guide for home routers, check its SHA-256, make a two-minute podcast, and print the dialogue's first lines. The audio is in `podcast.mp3`:

```bash
curl -sfLO https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/telecom-assistant/docs/demo/throubleshooting_guide/demo_router_troubleshooting_guide.pdf
echo "2a9dc30b800c2ec22b9f971110af45bd4f961504b0faa41492af6e744685cd53  demo_router_troubleshooting_guide.pdf" | sha256sum -c
curl -sf --retry 30 --retry-delay 2 --retry-all-errors -o /dev/null http://localhost:8000/health
id=$(curl -sf -F user_id=bob -F name=router -F duration=2 -F speaker_1_name=Onyx -F speaker_2_name=Echo -F target_file=@demo_router_troubleshooting_guide.pdf http://localhost:8000/podcasts/generate | jq -r .task_id)
until curl -sf "http://localhost:8000/podcasts/$id/status" | jq -e '.status != "processing" and .status != "pending"' >/dev/null; do sleep 10; done
curl -sf "http://localhost:8000/podcasts/$id/status" > status.json
curl -sf "http://localhost:8000/podcasts/$id/transcript?user_id=bob" > transcript.json
curl -sf -o podcast.mp3 "http://localhost:8000/podcasts/$id/audio?user_id=bob"
jq '{status, message}' status.json
jq -r '.steps[] | select(.step_name == "final_json") | .response | fromjson | .dialogue[:4][] | "\(.speaker): \(.text)"' transcript.json
```

```powershell
curl.exe -sfLO https://raw.githubusercontent.com/amd-enterprise-ai/solution-blueprints/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/telecom-assistant/docs/demo/throubleshooting_guide/demo_router_troubleshooting_guide.pdf
if ((Get-FileHash demo_router_troubleshooting_guide.pdf).Hash -ne "2a9dc30b800c2ec22b9f971110af45bd4f961504b0faa41492af6e744685cd53") { throw "demo_router_troubleshooting_guide.pdf doesn't match its SHA-256" }
do { Start-Sleep 2; curl.exe -sf -o NUL http://localhost:8000/health } until ($LASTEXITCODE -eq 0)
$id = (curl.exe -sf -F user_id=bob -F name=router -F duration=2 -F speaker_1_name=Onyx -F speaker_2_name=Echo -F target_file=@demo_router_troubleshooting_guide.pdf http://localhost:8000/podcasts/generate | ConvertFrom-Json).task_id
do { Start-Sleep 10; $run = Invoke-RestMethod "http://localhost:8000/podcasts/$id/status" } while ($run.status -in "processing", "pending")
$run | Select-Object status, message | ConvertTo-Json
$transcript = Invoke-RestMethod "http://localhost:8000/podcasts/$id/transcript?user_id=bob"
($transcript.steps | Where-Object step_name -eq "final_json").response | ConvertFrom-Json | ForEach-Object { $_.dialogue } | Select-Object -First 4 | ForEach-Object { "$($_.speaker): $($_.text)" }
curl.exe -sf -o podcast.mp3 "http://localhost:8000/podcasts/$id/audio?user_id=bob"
```

**What you should see:** on kind, on a 32-core host shared with other work, with Qwen3-4B-Instruct-2507-GGUF on the CPU at a `ctxSize` of 16,384:

- **Time:** 1,043 seconds from the request to the podcast.
- **The podcast:** 18 lines of dialogue, and 110 seconds of audio, in a 110 KB MP3.
- **No restarts,** with the worker's memory at 2,323 MiB at its peak.

Not measured yet: Qwen3-VL-8B-Instruct-GGUF on a GPU, and a PDF of more than 4 pages.

## How it's wired

A worker converts each PDF to text with docling's models, outside the gateway. Then the app calls the models through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway:

- **Chat,** one request at a time: a summary of each PDF, an outline, then each segment's text and dialogue, and the whole dialogue as JSON. The summaries' prompts carry each PDF's whole text.
- **Speech,** one request per line of dialogue, 4 at once. Unless you pick **Full audio**, only the lines in the first 3,000 characters are spoken.

- **The documents:** the PDFs, their text, the transcripts, and the audio stay on the app's volume until you delete the namespace. A transcript holds every prompt the app sent and every answer.
- **Who reads a podcast:** anyone who reaches the app's ports and knows its ID and user name, which anyone can set; the page uses `test-userid`.
- **Web pages:** while the port-forward runs, a page open in your browser can start a podcast, as bob, though the API's missing CORS headers keep it from reading answers. The page on port 7860 lets pages from any `localhost` port read it. Stop the port-forwards when you're done.
- **The internet:** none after step 5. The page sends Gradio no usage data: the app turns it off.

[The kustomization](../../../deploy/blueprints/pdf-to-podcast/chart/kustomization.yaml) and [its values](../../../deploy/blueprints/pdf-to-podcast/chart/values.yaml) set:

- **The key sidecar** for the chat and speech services.
- **The worker, without a key or sidecar,** and without its init containers, which wait for the model.
- **The app's and worker's image,** `l8s-bp-pdf-to-podcast:0.3.0`, from step 3: AMD's, with its chat client's limit of 150 seconds a request raised to 900, the gateway's 300 seconds' wait for a slot and 600 for the answer. The app tries a request 5 times, then fails the podcast: on a loaded host, 150 seconds once failed it with `Failed to combine dialogues`. Its packages are past every HIGH or CRITICAL vulnerability with a fix, by Trivy, and it drops pip, kernel headers, and compilers.
- **The volumes** from `local-path`, and the app's as `ReadWriteOnce`, which serves the app and the worker on one host, in place of AMD's own NFS, `mlstorage` and `ReadWriteMany`.
- **Memory** near each container's peak, with no CPU limit. The worker's peak came from a 4-page PDF: a longer one takes more.
- **No volume for the page,** which writes only to `/tmp`, in place of the chart's 20Gi.
- **No liveness probe.** The chart's restarts the app after one missed answer, losing the podcast in progress.
- **A restart that stops the old app first,** so step 5 needs no room for a second app.
- **Redis without snapshots,** `--save ""`: as user 1000, it can't write the image's `/data`, and a failed snapshot makes it refuse writes.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint). Deleting the namespace deletes the app's volume, with every PDF, transcript, and podcast on it.
