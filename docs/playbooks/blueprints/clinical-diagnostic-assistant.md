# Clinical diagnostic assistant

[Clinical diagnostic assistant](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/clinical-diagnostic-assistant) reads a clinical note and proposes possible diagnoses, ranked, each with the note's evidence for it. It's for clinicians. A person pastes a note in SOAP form, the usual structure of a patient encounter, and presses **Analyze**. GLiNER-BioMed finds the symptoms, diseases, findings, and procedures in it, SapBERT groups the ones that mean the same, and the model sorts them, proposes diagnoses, reasons over the evidence, and checks itself. The page shows the entities in the note, the diagnoses with their confidence and reasoning, and the raw result to copy. AMD's documentation says it's for research and development, not for diagnosis or treatment.

Checked with its chart 0.2.3 and images 0.2.3, from the commit [Run AMD's solution blueprints](README.md) names, in its `standard` profile: without MedCAT's coding or the Neo4j knowledge graph, which need a UMLS licence.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags, one at a time:

- whether the text is a clinical note with enough to analyze, given at most 15 seconds;
- the entities, to sort into symptoms, diseases, findings, procedures, and other;
- the candidate diagnoses;
- the reasoning over the evidence, for all the candidates in one request;
- a consistency check of the ranked list.

The prompts carry the note's text and the entities found in it. GLiNER-BioMed and SapBERT run in the blueprint's own pods, and the note reaches them without the gateway.

## Models

[chart/values.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/values.yaml) names MedGemma-4b-it-GGUF in `pipeline.llmModel`. It's Unsloth's Q4_K_M quantization of Google's MedGemma 4B, which [medgemma-4b.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/medgemma-4b.yaml) declares, pinned to Unsloth's commit and the file's SHA-256. It runs on the CPU, and CI runs it.

- **No token:** Unsloth's repositories aren't gated, so the download needs no Hugging Face token, and none is used. Google's own, such as `google/medgemma-27b-it`, are gated; for those, `huggingFace.existingSecret` gives the download Job a token, as [Gated models](../models.md#gated-models) says.
- **Google's terms:** Google's [Health AI Developer Foundations terms](https://developers.google.com/health-ai-developer-foundations/terms) apply to anyone who uses MedGemma, these quantizations included.
- **Text only:** the blueprint sends the model text, so neither file declares the vision projector.
- **On a GPU:** [medgemma-27b.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/medgemma-27b.yaml) declares MedGemma 27B, the model AMD intends, as Unsloth's Q4_K_M: one file of 15,781 MiB. At a GPU's default `ctxSize` of 16,384 and 4 slots, the chart's GPU check counts 22,437 MiB: the weights, 5,120 MiB of KV cache at 80 KiB a token, and 1,536 MiB of overhead. Its 52 sliding-window layers need about 416 MiB a slot more, by the same arithmetic. These come from the file and its header: MedGemma 27B hasn't run this blueprint. To use it, declare it with that file in step 1, and set `pipeline.llmModel` to MedGemma-27b-it-GGUF.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Declare MedGemma 4B in Lemonnetes, the same in either shell. A values file's models replace the install's, so if it serves others, add them to the file first:

   ```bash
   l8s install --values deploy/blueprints/clinical-diagnostic-assistant/medgemma-4b.yaml
   ```

2. Name the namespace, as [the kustomization](../../../deploy/blueprints/clinical-diagnostic-assistant/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), with `--internet` added to `l8s connect`, in the same shell. Step 6 closes the internet again, once GLiNER-BioMed and SapBERT are downloaded:

   ```bash
   ns=bp-clinical
   ```

   ```powershell
   $ns = "bp-clinical"
   ```

3. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it. bash prints `aimsb-clinical-diagnostic-assistant-0.2.3.tgz: OK`:

   ```bash
   mkdir -p deploy/blueprints/clinical-diagnostic-assistant/chart/charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-clinical-diagnostic-assistant --version 0.2.3 -d deploy/blueprints/clinical-diagnostic-assistant/chart/charts
   (cd deploy/blueprints/clinical-diagnostic-assistant/chart/charts && echo "1686fb52e009897971d4335aa1adfadc556e59d43020aa35f67e0063f4af3c1c  aimsb-clinical-diagnostic-assistant-0.2.3.tgz" | sha256sum -c && tar -xzf aimsb-clinical-diagnostic-assistant-0.2.3.tgz)
   ```

   ```powershell
   New-Item -ItemType Directory -Force deploy/blueprints/clinical-diagnostic-assistant/chart/charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-clinical-diagnostic-assistant --version 0.2.3 -d deploy/blueprints/clinical-diagnostic-assistant/chart/charts
   if ((Get-FileHash deploy/blueprints/clinical-diagnostic-assistant/chart/charts/aimsb-clinical-diagnostic-assistant-0.2.3.tgz).Hash -ne "1686fb52e009897971d4335aa1adfadc556e59d43020aa35f67e0063f4af3c1c") { throw "aimsb-clinical-diagnostic-assistant-0.2.3.tgz doesn't match its SHA-256" }
   tar -xzf deploy/blueprints/clinical-diagnostic-assistant/chart/charts/aimsb-clinical-diagnostic-assistant-0.2.3.tgz -C deploy/blueprints/clinical-diagnostic-assistant/chart/charts
   ```

4. Build the NER and embedding services' images from their Dockerfiles, [NER's](../../../deploy/blueprints/clinical-diagnostic-assistant/image/ner/Dockerfile) and [embedding's](../../../deploy/blueprints/clinical-diagnostic-assistant/image/embedding/Dockerfile), and check that they're the images this playbook was checked with. bash prints `true` twice. Then load both into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-ner.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-ner:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/ner
   tar -xOf l8s-bp-clinical-diagnostic-assistant-ner.tar index.json | jq -e '.manifests[0].digest == "sha256:90b0714f7af304175e0d45a31823ae69fb01f957847d148912b566f777e3730d"'
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-embedding.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-embedding:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/embedding
   tar -xOf l8s-bp-clinical-diagnostic-assistant-embedding.tar index.json | jq -e '.manifests[0].digest == "sha256:7becc3721a84c1eddbf6a9660e8971380c6cc70af4702524f23deebb668c0820"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-ner.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-ner:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/ner
   if ((tar -xOf l8s-bp-clinical-diagnostic-assistant-ner.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:90b0714f7af304175e0d45a31823ae69fb01f957847d148912b566f777e3730d") { throw "l8s-bp-clinical-diagnostic-assistant-ner.tar isn't the image this playbook names" }
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-embedding.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-embedding:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/embedding
   if ((tar -xOf l8s-bp-clinical-diagnostic-assistant-embedding.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:7becc3721a84c1eddbf6a9660e8971380c6cc70af4702524f23deebb668c0820") { throw "l8s-bp-clinical-diagnostic-assistant-embedding.tar isn't the image this playbook names" }
   ```

   The first builds download about 1,570 MiB: AMD's two images, 599 and 595 MiB, of which they share 51 MiB, and for each, 196 MiB of Python packages, mostly torch, and 17 MiB of Debian packages. They write archives of 806 and 803 MiB, and took about 100 seconds each here, with AMD's images already downloaded.

5. Install it with [warm](../../../deploy/blueprints/clinical-diagnostic-assistant/warm/kustomization.yaml), which lets the NER and embedding services download their models as they start, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/clinical-diagnostic-assistant/warm -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-cda-clinical-ner deployment/aimsb-cda-clinical-embedding deployment/aimsb-cda-clinical-orchestrator deployment/aimsb-cda-clinical-ui --timeout=20m
   ```

   GLiNER-BioMed, 1.8 GB, and SapBERT, 418 MB, each go to its service's own volume, which keeps them across restarts.

6. Close the internet: close the key, connect the namespace again without `--internet`, with `--label` if it holds tagged data, and install it as it runs from now on, without warm. The same lines run in either shell:

   ```bash
   kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}' | l8s key close
   l8s connect "$ns" --user bob
   kubectl kustomize --enable-helm deploy/blueprints/clinical-diagnostic-assistant -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout restart deployment/aimsb-cda-clinical-orchestrator
   kubectl -n "$ns" rollout status deployment/aimsb-cda-clinical-ner deployment/aimsb-cda-clinical-embedding deployment/aimsb-cda-clinical-orchestrator --timeout=15m
   ```

   The NER and embedding services restart with `HF_HUB_OFFLINE=1`, so they load the models from their volumes and never reach Hugging Face. The orchestrator restarts, so its sidecar takes the new key at once. Run the third and fourth lines again after any change to the kustomization or its values. Never apply warm again: it lets the two services reach Hugging Face.

[The kustomization](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/kustomization.yaml) and [its values](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/values.yaml) set:

- **The model server:** `medgemma.enabled: false`, so the chart starts no model server of its own, and `medgemma.existingService` at the key sidecar, `http://127.0.0.1:13309`, which adds bob's key to every request, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. The orchestrator holds only a placeholder key. Its health check asks the model's `/health` without a key, and the sidecar answers it.
- **The model's time:** `pipeline.llmTimeout`, 900 seconds a request, the gateway's 300 seconds' wait for a slot and 600 for the answer, in place of 120. The page's proxy, nginx, waits 1,800 seconds for an analysis, in place of 190, through a copy of the chart's nginx settings, [ui.conf](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/ui.conf). Its ConfigMap's name carries its hash, so applying a change restarts the page's pod with it. The orchestrator answers only when every step is done.
- **No Hugging Face token:** both models are public, so the kustomization removes the services' `HUGGING_FACE_HUB_TOKEN`, and the chart's `hf-token` Secret isn't needed.
- **The page as user 1000:** nginx writes its temporary files and its process ID to empty volumes at `/var/cache/nginx` and `/run`. It listens on 8080 already.
- **Memory:** NER 3 GiB requested and 5 GiB at most, embedding 384 MiB and 1 GiB, the orchestrator 384 MiB and 1 GiB, and the page 64 MiB and 256 MiB, each near its peak under [Measured](#measured). The chart asks for 2 GiB each for NER and embedding, 512 MiB for the orchestrator, and 128 MiB for the page.
- **CPU:** 100m requested for each, as the other blueprints ask, with no limit. The chart asks for a whole core each for NER and embedding and 500m for the orchestrator, and limits their CPU: on a 4-core node beside Lemonnetes, the orchestrator then never started, for want of CPU to schedule it on.
- **Other web pages kept out:** `corsOrigins` lets only the page itself, `http://localhost:8080`, read the orchestrator's answers. The chart's default, `*`, lets any web page read them.
- **The models, by commit:** `HF_MODEL_REVISION` on each service, which its image passes to Hugging Face, and the service fails to start without it. GLiNER-BioMed's is `b4344d38e7acc73bfd88fb48c661582177e7ceb5`, the safetensors conversion Hugging Face's own bot opened as a pull request on `main`: its tensors are equal to `main`'s pickle's, all 414 of them. SapBERT's is `main`'s, `090663c3ae57bf35ffe4d0d468a2a88d03051a4d`, which holds safetensors. Both are as Hugging Face's API gave them on December 16, 2026, and Hugging Face's cache names each model's folder for its commit. To move one, read `.sha` from `https://huggingface.co/api/models/<repository>`, set it in the kustomization, and install it again from step 1.
- **The NER and embedding images,** built in step 4, by tag, never pulled: AMD's, with torch 2.10.0 in place of 2.3.1, past CVE-2025-32434's bypass of `torch.load`'s restricted loading, transformers 5.10.1 in place of 4.41.2, GLiNER 0.2.28 in place of 0.2.13, and their other Python and Debian packages past every HIGH or CRITICAL vulnerability with a fix, by Trivy.
- **The other images,** by digest. The chart names them by tag alone.
- **The volumes** from `local-path`, K3s's storage class. The chart's default is the cluster's default class. The model caches ask for 4 GiB for GLiNER-BioMed's 1.8 GB, and 1 GiB for SapBERT's 418 MB, in place of 20 GiB each.

## Analyze a note

Forward the page's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-cda-clinical-ui 8080:8080 >/dev/null &
```

Open `http://localhost:8080`. Pick one of the sample notes on the left, or add your own with **+**, and press **Analyze**. The dots at the top show each service's health.

Or analyze one from the shell, a short made-up note, and print the diagnoses with their confidence:

```bash
cat > note.txt <<'EOF'
PATIENT: Male, 34 years old. Forest ranger.

CHIEF COMPLAINT: Expanding skin rash on right thigh and bilateral knee joint pain for 10 days.

HISTORY OF PRESENT ILLNESS: Bull's-eye shaped rash on the right thigh for 8 days, expanding. Bilateral knee pain and stiffness, worse in the morning. Fatigue and low-grade fever. Hiking trip in Connecticut 3 weeks ago in wooded areas. No tick bite noticed.

VITAL SIGNS: Temperature 38.1 C, Blood Pressure 118/76 mmHg, Heart Rate 92 bpm.

PHYSICAL EXAMINATION: Annular rash about 12 cm across on the right thigh with central clearing. Mild bilateral knee effusion.

LABORATORY RESULTS: WBC 11.2 (elevated), ESR 42 mm/hr (elevated), CRP 18 mg/L (elevated). Lyme ELISA pending.
EOF
curl -sf --retry 30 --retry-delay 2 --retry-all-errors -o /dev/null http://localhost:8080/nginx-health
jq -n --rawfile note note.txt '{resourceType: "Parameters", parameter: [{name: "note", valueString: $note}]}' |
  curl -sf -H 'Content-Type: application/json' --data-binary @- 'http://localhost:8080/Composition/$analyze-note' > bundle.json
jq -r '(.entry | map({key: .fullUrl, value: .resource}) | from_entries) as $by | .entry[].resource | select(.resourceType == "RiskAssessment") | "\($by[.condition.reference].code.text): \(.prediction[0].probabilityDecimal)"' bundle.json
```

```powershell
@'
PATIENT: Male, 34 years old. Forest ranger.

CHIEF COMPLAINT: Expanding skin rash on right thigh and bilateral knee joint pain for 10 days.

HISTORY OF PRESENT ILLNESS: Bull's-eye shaped rash on the right thigh for 8 days, expanding. Bilateral knee pain and stiffness, worse in the morning. Fatigue and low-grade fever. Hiking trip in Connecticut 3 weeks ago in wooded areas. No tick bite noticed.

VITAL SIGNS: Temperature 38.1 C, Blood Pressure 118/76 mmHg, Heart Rate 92 bpm.

PHYSICAL EXAMINATION: Annular rash about 12 cm across on the right thigh with central clearing. Mild bilateral knee effusion.

LABORATORY RESULTS: WBC 11.2 (elevated), ESR 42 mm/hr (elevated), CRP 18 mg/L (elevated). Lyme ELISA pending.
'@ | Set-Content note.txt
do { Start-Sleep 2; curl.exe -sf -o NUL http://localhost:8080/nginx-health } until ($LASTEXITCODE -eq 0)
$body = @{resourceType = "Parameters"; parameter = @(@{name = "note"; valueString = Get-Content -Raw note.txt})} | ConvertTo-Json -Depth 4
$bundle = Invoke-RestMethod -TimeoutSec 3600 -Method Post -ContentType "application/json" -Body $body 'http://localhost:8080/Composition/$analyze-note'
$byUrl = @{}; $bundle.entry | ForEach-Object { $byUrl[$_.fullUrl] = $_.resource }
$bundle.entry.resource | Where-Object resourceType -eq "RiskAssessment" | ForEach-Object { "$($byUrl[$_.condition.reference].code.text): $($_.prediction[0].probabilityDecimal)" }
```

The answer comes when every step is done: in 58 seconds on the CPU under [Measured](#measured).

## What stays outside Lemonnetes

Before real patient data, read [Patient data](README.md#patient-data).

- **The notes:** the page holds them, and the results, until you reload it. The orchestrator keeps none on disk, but its log records what it finds in each, such as `bilateral knee joint pain`, and its diagnoses' reasoning, in the pod's log, which the cluster keeps by its own rules.
- **Who uses it:** the app has no sign-in. Anyone who reaches its port analyzes notes as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **Web pages:** with `corsOrigins` set, a page from another site, open in your browser while the port-forward runs, can't read results, nor start an analysis, which takes a JSON request. Stop the port-forward when you're done.
- **The internet:** none after step 6. Step 5 downloads GLiNER-BioMed and SapBERT from Hugging Face once, each at the commit the kustomization pins. Both load from safetensors, so no pickle is read: GLiNER-BioMed's `main` holds only a PyTorch pickle, `pytorch_model.bin`, so its pin is Hugging Face's safetensors conversion. Its download still brings the pickle, and two training files, which GLiNER never opens: replaced by junk, GLiNER-BioMed still loaded and found the same entities.

## Measured

On kind, on a 32-core host, with MedGemma-4b-it-GGUF on the CPU, at the CPU's default `ctxSize` of 4,096, bob's key, and this playbook's steps as written, the shell's note above:

- **Time:** 492 seconds for the steps in bash, from declaring MedGemma 4B to the answer, with its download, the images' builds, and GLiNER-BioMed's and SapBERT's downloads. The PowerShell run after took 274.
- **Requests:** 5 to the model, each completed.
- **The answer:** a FHIR bundle of 27 resources, and 3 candidate diagnoses past the confidence floor, in both shells: Lyme disease at 0.8, erythema migrans at 0.7, and Lyme at 0.7. Gemma-3-4b-it, the stand-in before, passed 2: Lyme at 0.7 and Lyme Disease at 0.6.
- **Memory, at its peak, with Gemma-3-4b-it:** NER 2,977 MiB, and 2,393 MiB in the run before, embedding 300 MiB, the orchestrator 216 MiB and its key sidecar 17 MiB, and the page 27 MiB, with no restarts.

Not measured yet: MedGemma on a GPU.

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint). Deleting the namespace deletes the NER and embedding volumes, with their models.
