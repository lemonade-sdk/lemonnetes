# PDF to podcast

[PDF to podcast](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/pdf-to-podcast) turns a PDF into a podcast: two hosts talk through the document, or one host reads a summary. A person uploads a PDF, and optionally more PDFs for context, and picks the voices and a length in minutes. The app converts each PDF to text, has the model write an outline and then the dialogue, and speaks each line. The page shows the transcript and plays the audio, as an MP3.

Checked with its chart 0.3.0 and images 0.3.0, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags:

- **Chat,** one request at a time: a summary of each PDF, an outline, the outline again as JSON, then for each segment of the outline its text and its dialogue, a request per segment after the first to join its dialogue to the rest, and the whole dialogue as JSON. A two-minute podcast of a 4-page PDF had 4 segments, so 15 requests. The summaries' prompts carry each PDF's whole text, and the later prompts the parts written so far.
- **Speech,** one request per line of dialogue, 4 at once. Unless a person picks **Full audio**, only the lines in the first 3,000 characters are spoken.

The PDFs, their text, the transcripts, and the audio stay on the app's volume. Converting a PDF to text runs in the blueprint's own worker, with docling's models, not through the gateway.

## Models

- **Chat:** Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/pdf-to-podcast/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU, which failed 1 of 3 podcasts of the PDF below, with `Failed to structure podcast outline: empty result`. The engine's `ctxSize` must hold the longest request, prompt and answer: 5,727 tokens for the 4-page PDF below, more than the CPU's default of 4,096. A longer PDF needs more, since its summary's prompt carries its whole text.
- **Speech:** kokoro-v1, in place of AMD's Qwen3-TTS, which Lemonade doesn't serve. What changes for you:
  - **Two fixed voices,** Onyx and Echo, Kokoro's American male voices, in place of Qwen3-TTS's Ryan and Aiden. The hosts take the voices' names, so the script calls them Onyx and Echo.
  - **The page's voice list is still Qwen3-TTS's:** Vivian, Ryan, Aiden, and the rest. Kokoro answers each of those names with an error, 500 `backend returned HTTP 500`, and the podcast fails as it starts to speak. Keep the defaults, or type one of Kokoro's voices into the field: OpenAI's names, such as `nova` or `fable`, or Kokoro's own, such as `af_heart` or `bm_george`.
  - **No style:** Kokoro's voices take a speed and nothing else.
- **Engines:** kokoro-v1 gets an engine only from the install's `engines`, at the key's tags: the chart's default engines serve chat models alone, as [Declare models](../models.md#declare-models) says. Without one, the gateway answers speech with 403 `no_deployment_for_label`.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/pdf-to-podcast/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), with `--internet` added to `l8s connect`, in the same shell. Step 5 closes the internet again, once the app has its PDF models:

   ```bash
   ns=bp-podcast
   ```

   ```powershell
   $ns = "bp-podcast"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it. bash prints `aimsb-pdf-to-podcast-0.3.0.tgz: OK`:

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

3. Build the app's image from [its Dockerfile](../../../deploy/blueprints/pdf-to-podcast/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then load it into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-pdf-to-podcast.tar,rewrite-timestamp=true,name=l8s-bp-pdf-to-podcast:0.3.0 deploy/blueprints/pdf-to-podcast/image
   tar -xOf l8s-bp-pdf-to-podcast.tar index.json | jq -e '.manifests[0].digest == "sha256:abe019db44743c0067e6eb407fdefd6042a28d48782a71b3a887ae63bddf7e4d"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-pdf-to-podcast.tar,rewrite-timestamp=true,name=l8s-bp-pdf-to-podcast:0.3.0 deploy/blueprints/pdf-to-podcast/image
   if ((tar -xOf l8s-bp-pdf-to-podcast.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:abe019db44743c0067e6eb407fdefd6042a28d48782a71b3a887ae63bddf7e4d") { throw "l8s-bp-pdf-to-podcast.tar isn't the image this playbook names" }
   ```

   The first build downloads about 1,080 MiB: AMD's 841 MiB image, 219 MiB of Python packages, and 17 MiB of Debian packages. It writes a 1,063 MiB archive, and took 161 seconds here.

4. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/pdf-to-podcast -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-pdf-to-podcast-pp-app deployment/aimsb-pdf-to-podcast-pp-celery-worker deployment/aimsb-pdf-to-podcast-pp-frontend deployment/aimsb-pdf-to-podcast-pp-redis --timeout=15m
   ```

   Run the first two lines again after any change to the kustomization or its values. They put back anything changed by hand.

5. Download the models that convert PDFs to text, then close the internet: close the key, connect the namespace again without `--internet`, with `--label` if it holds tagged data, and restart the app, so its sidecar takes the new key at once. The same lines run in either shell:

   ```bash
   kubectl -n "$ns" exec deployment/aimsb-pdf-to-podcast-pp-celery-worker -- env HF_HUB_OFFLINE=0 python -c 'from docling.datamodel.base_models import InputFormat; from docling.datamodel.pipeline_options import PdfPipelineOptions; from docling.document_converter import DocumentConverter, PdfFormatOption; DocumentConverter(format_options={InputFormat.PDF: PdfFormatOption(pipeline_options=PdfPipelineOptions(do_ocr=False))}).initialize_pipeline(InputFormat.PDF)'
   kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
   l8s connect "$ns" --user bob
   kubectl -n "$ns" rollout restart deployment/aimsb-pdf-to-podcast-pp-app
   kubectl -n "$ns" rollout status deployment/aimsb-pdf-to-podcast-pp-app --timeout=15m
   ```

   The first line downloads docling's layout and table models, about 506 MiB of files from Hugging Face, the models as safetensors, onto the app's volume. The worker runs with `HF_HUB_OFFLINE=1`, so it reads them there and never reaches Hugging Face itself. Without them, a PDF fails to convert with `Cannot find an appropriate cached snapshot folder`.

[The kustomization](../../../deploy/blueprints/pdf-to-podcast/chart/kustomization.yaml) and [its values](../../../deploy/blueprints/pdf-to-podcast/chart/values.yaml) set:

- **The model server:** the chat and speech services point at the key sidecar, `http://127.0.0.1:13309`, which adds bob's key to every request, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. The app holds only a placeholder key. Its `wait-for-tts` init container asks for `/v1/models` without a key, and gets it through the sidecar.
- **The voices and speech model:** `APP_TTS_MODEL`, `APP_TTS_VOICE_1_DEFAULT`, and `APP_TTS_VOICE_2_DEFAULT` on the app, and `DEFAULT_VOICE_SPEAKER_1` and `_2` on the page.
- **The worker, without a key:** it only converts PDFs, so the kustomization removes its init containers, which wait for the model, and it gets no sidecar.
- **The app's and worker's image,** `l8s-bp-pdf-to-podcast:0.3.0`, which you build in step 3, by its tag, never pulled: AMD's, with four changes. Its chat client's limit of 150 seconds a request is 900, the gateway's 300 seconds' wait for a slot and 600 for the answer: the app sends a request again 5 times, then fails the podcast. And its Debian and Python packages are past the versions with a HIGH or CRITICAL vulnerability that has a fix, by Trivy, among them docling 2.142.0 in place of 2.64.1, and torch 2.10.0 in place of 2.9.1. And it has no pip, which neither runs, and whose vendored setuptools 70.3.0 Trivy flags. And it has no kernel headers, nor the compilers and -dev packages that need them, which neither runs.
- **AMD's other images,** by digest, pulled once. The chart names them by tag alone, pulled at every start.
- **The volumes** from `local-path`, K3s's storage class, and the app's volume as `ReadWriteOnce`. The chart's defaults, `mlstorage` and `ReadWriteMany`, are AMD's own NFS. `ReadWriteOnce` serves the app and the worker on one host.
- **Memory:** the app 512 MiB requested and 1 GiB at most, the worker 2.5 GiB and 6 GiB, the page 128 MiB and 512 MiB, and Redis 32 MiB and 256 MiB, each near its peak under [Measured](#measured), with no CPU limit. The chart asks for 2 GiB each for the app and the page, 8 GiB for the worker, and limits their CPU. The worker's peak came from converting a 4-page PDF: a longer one takes more.
- **The page without a volume:** it writes only to `/tmp`, so the kustomization drops the 20Gi volume the chart gives it at `/workload`.
- **No liveness probe.** The chart's probe restarts the app after one missed answer, 10 seconds apart, and loses the podcast in progress.
- **Redis without snapshots,** `--save ""`. It runs as user 1000, which can't write the image's `/data`, and a Redis whose snapshot fails refuses writes.

## Make a podcast

Forward the page's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-pdf-to-podcast-pp-frontend 7860:7860 >/dev/null &
```

Open `http://localhost:7860`. Upload a PDF, or pick **Use example** and **Load example** for AMD's sample text, keep the voices, and press **Generate Podcast**. The page shows each step as it runs, then a player and the transcript.

Or make one from the shell, through the app's API. Forward its port too, on Windows in another PowerShell window:

```bash
kubectl -n "$ns" port-forward svc/aimsb-pdf-to-podcast-pp-app 8000:8000 >/dev/null &
```

Then download a 4-page PDF from AMD's repository, a made-up troubleshooting guide for home routers, check its SHA-256, make a two-minute podcast of it, and print the first lines of the dialogue. The audio is in `podcast.mp3`:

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

The answer comes in steps: the status says which, such as `Generated segment 2/4`. On the CPU, under [Measured](#measured), it took 17 minutes.

## What stays outside Lemonnetes

- **The documents:** the PDFs, their text, the transcripts, and the audio are on the app's volume, which keeps them until you delete the namespace. A transcript holds every prompt the app sent and every answer.
- **Who uses it:** the app has no sign-in. Anyone who reaches its ports makes podcasts as bob, and reads any podcast with its ID and the user name it was made with, which anyone can set; the page uses `test-userid`. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **Web pages:** the API sends no CORS headers, so a web page can't read its answers, though while the port-forward runs, a page open in your browser can still start a podcast, as bob. The page on port 7860 lets pages from any `localhost` port read it. Stop the port-forwards when you're done.
- **The internet:** none after step 5. Step 5 downloads docling's models from Hugging Face once, while the namespace has `--internet`. The page sends Gradio no usage data: the app turns it off.

## Measured

On kind, on a 32-core host shared with other work, with Qwen3-4B-Instruct-2507-GGUF on the CPU at a `ctxSize` of 16,384, bob's key, and this playbook's steps as written, the shell's podcast above:

- **Time:** 1,043 seconds from the request to the podcast, and 1,178 from setting up the namespace, with the image's build and docling's models.
- **Requests:** 15 chat requests, one at a time, and 18 to kokoro-v1, one per line in the preview's 3,000 characters, with no errors. The largest took 5,727 tokens, prompt and answer. In an earlier run, on the older docling, with the host's load at 75, the app's former limit of 150 seconds a request cut off the same request 5 times, and the podcast failed with `Failed to combine dialogues`, which the image's 900 seconds prevent.
- **The podcast:** 18 lines of dialogue, and 110 seconds of audio, in a 110 KB MP3.
- **Memory, at its peak:** the worker 2,323 MiB, the app 431 MiB and its key sidecar 19 MiB, the page 101 MiB, and Redis 6 MiB, with no restarts.

Not measured yet: Qwen3-VL-8B-Instruct-GGUF on a GPU, and a PDF of more than 4 pages.

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint). Deleting the namespace deletes the app's volume, with every PDF, transcript, and podcast on it.
