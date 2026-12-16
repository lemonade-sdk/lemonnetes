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

[chart/values.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/values.yaml) names Gemma-3-4b-it-GGUF, from the catalog, in `pipeline.llmModel`: it needs no Hugging Face token, runs on the CPU, and is what CI runs. It isn't trained on medical text, and its diagnoses aren't MedGemma's.

The model AMD intends is Google's MedGemma 27B, `google/medgemma-27b-it`, and it needs a Strix Halo-class host: its 27.4 billion 16-bit weights take about 55 GB of GPU memory, more than a 32 GB Radeon AI PRO R9700 holds. Google publishes MedGemma only as 16-bit safetensors, behind its terms, so Lemonnetes serves it with the `vllm` recipe, on a GPU, from a token of yours:

1. Accept Google's terms on [the model's page](https://huggingface.co/google/medgemma-27b-it), with your Hugging Face account.
2. Create a read token in your Hugging Face account's settings, under Access Tokens, and put it in a Secret in Lemonnetes's namespace for the download Job, as [Gated models](../models.md#gated-models) says. Never put the token in a values file: Helm keeps a release's values, and `helm get values` prints them.
3. Pin the model. Its revision is `main`'s commit, which Hugging Face's API gives anyone; on December 16, 2026, `2d3e00ea38b50018bf5dd3aa1009457cd2d5a48f`. Its files' pins need your token: on Linux, this prints each file's line for `files`, taking a large file's pin from Hugging Face and hashing a small one's download:

   ```bash
   rev=$(curl -s https://huggingface.co/api/models/google/medgemma-27b-it | jq -r .sha)
   auth="Authorization: Bearer $(cat ~/.cache/huggingface/token)"
   curl -s -H "$auth" "https://huggingface.co/api/models/google/medgemma-27b-it/tree/$rev?recursive=true" | jq -r '.[] | select(.type == "file") | [.path, (.lfs.oid // "")] | @tsv' | while IFS=$'\t' read -r path sha; do [ -n "$sha" ] || sha=$(curl -sfL -H "$auth" "https://huggingface.co/google/medgemma-27b-it/resolve/$rev/$path" | sha256sum | cut -d' ' -f1); printf '          %s: "%s"\n' "$path" "$sha"; done
   ```

   The repository holds 25 files. Lemonade may download fewer of them into the snapshot: if the pins name a file it didn't download, or miss one it did, the download fails with both lists, and you keep the files it found.
4. Declare the model in your values file, with the revision and the lines from step 3:

   ```yaml
   huggingFace:
     existingSecret: hf-token
   models:
     - name: MedGemma-27B-it-vLLM
       recipe: vllm
       labels: [chat]
       checkpoints:
         main:
           checkpoint: google/medgemma-27b-it
           revision: "2d3e00ea38b50018bf5dd3aa1009457cd2d5a48f"
           files:
             config.json: "<its pin, from step 3>"
             # ...each file's line from step 3
   ```

5. Name it in `pipeline.llmModel` in [chart/values.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/values.yaml).

- **Not yet run:** MedGemma through Lemonnetes hasn't run this blueprint. `google/medgemma-4b-it`, 4.3 billion weights or about 9 GB, is the smaller choice, pinned the same way. The files' pins aren't in this playbook, since reading them needs a token.
- **Without a token,** Hugging Face answers 401, and the download fails on its first file, after 11 tries: `Download failed after 11 attempts. Last error: HTTP error 401 for URL: https://huggingface.co/google/medgemma-27b-it/resolve/...`, as Lemonade v2026.50.10 said when asked to pull it.
- **When Google moves `main`,** the pinned model fails its next download, naming both commits, until you repeat step 3 with the new revision, as [Pins](../models.md#declare-models) says.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/clinical-diagnostic-assistant/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), with `--internet` added to `l8s connect`, in the same shell. Step 4 closes the internet again, once GLiNER-BioMed and SapBERT are downloaded:

   ```bash
   ns=bp-clinical
   ```

   ```powershell
   $ns = "bp-clinical"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it. bash prints `aimsb-clinical-diagnostic-assistant-0.2.3.tgz: OK`:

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

3. Install it with [warm](../../../deploy/blueprints/clinical-diagnostic-assistant/warm/kustomization.yaml), which lets the NER and embedding services download their models as they start, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/clinical-diagnostic-assistant/warm -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-cda-clinical-ner deployment/aimsb-cda-clinical-embedding deployment/aimsb-cda-clinical-orchestrator deployment/aimsb-cda-clinical-ui --timeout=20m
   ```

   GLiNER-BioMed, 1.8 GB, and SapBERT, 418 MB, each go to its service's own volume, which keeps them across restarts.

4. Close the internet: close the key, connect the namespace again without `--internet`, with `--label` if it holds tagged data, and install it as it runs from now on, without warm. The same lines run in either shell:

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
- **The model's time:** `pipeline.llmTimeout`, 900 seconds a request, the gateway's 300 seconds' wait for a slot and 600 for the answer, in place of 120. The page's proxy, nginx, waits 1,800 seconds for an analysis, in place of 190, through a copy of the chart's nginx settings, [ui-nginx.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/ui-nginx.yaml). The orchestrator answers only when every step is done.
- **No Hugging Face token:** both models are public, so the kustomization removes the services' `HUGGING_FACE_HUB_TOKEN`, and the chart's `hf-token` Secret isn't needed.
- **The page as user 1000:** nginx writes its temporary files and its process ID to empty volumes at `/var/cache/nginx` and `/run`. It listens on 8080 already.
- **Memory:** NER 4 GiB requested and 6 GiB at most, embedding 1.25 GiB and 2 GiB, the orchestrator 384 MiB and 1 GiB, and the page 64 MiB and 256 MiB, each near its peak under [Measured](#measured), with no CPU limit. The chart asks for 2 GiB each for NER and embedding, 512 MiB for the orchestrator, and 128 MiB for the page, and limits their CPU.
- **Other web pages kept out:** `corsOrigins` lets only the page itself, `http://localhost:8080`, read the orchestrator's answers. The chart's default, `*`, lets any web page read them.
- **The images,** by digest. The chart names them by tag alone.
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

The answer comes when every step is done: in 65 seconds on the CPU under [Measured](#measured).

## What stays outside Lemonnetes

Before real patient data, read [Patient data](README.md#patient-data).

- **The notes:** the page holds them, and the results, until you reload it. The orchestrator keeps none on disk, but its log records what it finds in each, such as `bilateral knee joint pain`, and its diagnoses' reasoning, in the pod's log, which the cluster keeps by its own rules.
- **Who uses it:** the app has no sign-in. Anyone who reaches its port analyzes notes as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **Web pages:** with `corsOrigins` set, a page from another site, open in your browser while the port-forward runs, can't read results, nor start an analysis, which takes a JSON request. Stop the port-forward when you're done.
- **The internet:** none after step 4. Step 3 downloads GLiNER-BioMed and SapBERT from Hugging Face once. GLiNER-BioMed's weights are a PyTorch pickle, `pytorch_model.bin`, which GLiNER 0.2.13 loads with `weights_only=True` on PyTorch 2.3.1, a version whose restricted loading CVE-2025-32434 bypasses; SapBERT's are safetensors.

## Measured

On kind, on a 32-core host shared with other work, with Gemma-3-4b-it-GGUF on the CPU, as the stand-in, at the CPU's default `ctxSize` of 4,096, bob's key, and this playbook's steps as written, the shell's note above:

- **Time:** 65 seconds from the request to the answer. The steps from setting up the namespace to the answer, with GLiNER-BioMed's and SapBERT's downloads, took 231 seconds.
- **Requests:** 5 to the model, one at a time, with no errors. The largest took 2,023 tokens, prompt and answer.
- **The answer:** a FHIR bundle of 25 resources, with 16 entities, and 2 of 8 candidate diagnoses past the confidence floor: Lyme at 0.7 and Lyme Disease at 0.6.
- **Memory, at its peak:** NER 3,990 MiB, embedding 1,148 MiB, the orchestrator 281 MiB and its key sidecar 23 MiB, and the page 27 MiB, with no restarts.
- **The page's health:** every service `ok`, the model's through the sidecar's answer to `/health`.

Not measured yet: MedGemma on a GPU.

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint). Deleting the namespace deletes the NER and embedding volumes, with their models.
