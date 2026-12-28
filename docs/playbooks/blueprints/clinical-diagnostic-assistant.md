# Clinical diagnostic assistant

[Clinical diagnostic assistant](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/clinical-diagnostic-assistant) reads a clinical note and proposes ranked diagnoses for clinicians, each with the note's evidence for it. You paste a note in SOAP form and press **Analyze**. GLiNER-BioMed finds the symptoms, diseases, findings, and procedures in it, SapBERT groups the ones that mean the same, and the model proposes diagnoses, reasons over the evidence, and checks itself. AMD's documentation says it's for research and development, not for diagnosis or treatment.

Checked with its chart 0.2.3 and images 0.2.3, from the commit [Run AMD's solution blueprints](README.md) names, in its `standard` profile: without MedCAT's coding or the Neo4j knowledge graph, which need a UMLS licence.

## What it sends to the model

Five calls a note, one at a time, through the gateway: whether the text is a note worth analyzing, the entities to sort, the candidate diagnoses, the reasoning over the evidence, and a check of the ranked list. The prompts carry the note's text and the entities found in it. GLiNER-BioMed and SapBERT run in the blueprint's own pods, and the note reaches them without the gateway.

## Models

[chart/values.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/values.yaml) names MedGemma-4b-it-GGUF in `pipeline.llmModel`: Unsloth's Q4_K_M quantization of Google's MedGemma 4B, which [medgemma-4b.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/medgemma-4b.yaml) declares, pinned to Unsloth's commit and the file's SHA-256. It runs on the CPU, and CI runs it. Unsloth's repositories aren't gated, so no Hugging Face token is used. Only text reaches the model, so neither file declares the vision projector.

- **Google's terms:** Google's [Health AI Developer Foundations terms](https://developers.google.com/health-ai-developer-foundations/terms) apply to anyone who uses MedGemma, these quantizations included.
- **On a GPU:** [medgemma-27b.yaml](../../../deploy/blueprints/clinical-diagnostic-assistant/medgemma-27b.yaml) declares MedGemma 27B, the model AMD intends, as Unsloth's Q4_K_M. At a GPU's default `ctxSize` of 16,384 and 4 slots, the chart's GPU check counts 24,937 MiB, which fits a 32 GB GPU, such as a Radeon AI PRO R9700, but not a 24 GB one. It hasn't run this blueprint. To use it, declare it with that file in step 1, and set `pipeline.llmModel` to MedGemma-27b-it-GGUF.

## Install it

You need what [Set up a namespace](README.md#set-up-a-namespace) lists, and Docker for step 4.

1. Declare MedGemma 4B in Lemonnetes, the same in either shell. A values file's models replace the install's, so add any others it serves to the file first. If the install declares `engines`, add those too, with one for MedGemma, such as `{name: medgemma, model: MedGemma-4b-it-GGUF, tags: []}`, as [Give each person a key](../lemonade-on-kubernetes.md#give-each-person-a-key) shows:

   ```bash
   l8s install --values deploy/blueprints/clinical-diagnostic-assistant/medgemma-4b.yaml
   ```

2. Name the namespace, as [the kustomization](../../../deploy/blueprints/clinical-diagnostic-assistant/kustomization.yaml) does. Then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell, with `--internet` added to `l8s connect`. Step 6 closes it again:

   ```bash
   ns=bp-clinical
   ```

   ```powershell
   $ns = "bp-clinical"
   ```

3. Download the blueprint's chart by its digest, and unpack it beside its kustomization. The same lines run in either shell:

   ```bash
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-clinical-diagnostic-assistant@sha256:8b920627b851510203c2d9d654a681dbf708d2f84d6fa451898adc02dfa0bfb0 -d deploy/blueprints/clinical-diagnostic-assistant/chart
   tar -xzf deploy/blueprints/clinical-diagnostic-assistant/chart/aimsb-clinical-diagnostic-assistant@sha256-8b920627b851510203c2d9d654a681dbf708d2f84d6fa451898adc02dfa0bfb0.tgz -C deploy/blueprints/clinical-diagnostic-assistant/chart
   ```

4. Build the NER and embedding services' images from [NER's](../../../deploy/blueprints/clinical-diagnostic-assistant/image/ner/Dockerfile) and [embedding's](../../../deploy/blueprints/clinical-diagnostic-assistant/image/embedding/Dockerfile) Dockerfiles, and check them (bash prints `true` twice). Then load both into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-ner.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-ner:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/ner
   tar -xOf l8s-bp-clinical-diagnostic-assistant-ner.tar index.json | jq -e '.manifests[0].digest == "sha256:0b2e6cceb9f03e888101c577af6f1b0963269cf1282b62b01d1c6023a043d9c6"'
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-embedding.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-embedding:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/embedding
   tar -xOf l8s-bp-clinical-diagnostic-assistant-embedding.tar index.json | jq -e '.manifests[0].digest == "sha256:5311d0c6195dc0e64c83f8001b5e5660e425d76628c080f14662ea19b281a06b"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-ner.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-ner:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/ner
   if ((tar -xOf l8s-bp-clinical-diagnostic-assistant-ner.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:0b2e6cceb9f03e888101c577af6f1b0963269cf1282b62b01d1c6023a043d9c6") { throw "l8s-bp-clinical-diagnostic-assistant-ner.tar isn't the image this playbook names" }
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-clinical-diagnostic-assistant-embedding.tar,rewrite-timestamp=true,name=l8s-bp-clinical-diagnostic-assistant-embedding:0.2.3 deploy/blueprints/clinical-diagnostic-assistant/image/embedding
   if ((tar -xOf l8s-bp-clinical-diagnostic-assistant-embedding.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:5311d0c6195dc0e64c83f8001b5e5660e425d76628c080f14662ea19b281a06b") { throw "l8s-bp-clinical-diagnostic-assistant-embedding.tar isn't the image this playbook names" }
   ```

   The first builds download about 1,570 MiB, and write archives of about 800 MiB each.

5. Install it with [warm](../../../deploy/blueprints/clinical-diagnostic-assistant/warm/kustomization.yaml), which lets the NER and embedding services download their models, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/clinical-diagnostic-assistant/warm -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-cda-clinical-ner deployment/aimsb-cda-clinical-embedding deployment/aimsb-cda-clinical-orchestrator deployment/aimsb-cda-clinical-ui --timeout=20m
   ```

   GLiNER-BioMed, 1.8 GB, and SapBERT, 418 MB, each go to its service's own volume, at the commit the kustomization pins.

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

[The kustomization](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/kustomization.yaml) and [its values](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/values.yaml) set, beyond the [key sidecar](README.md#point-a-blueprint-at-the-gateway):

- **The model's time:** 900 seconds a request, in place of 120, and 1,800 seconds for the page's nginx to wait for an analysis, through [ui.conf](../../../deploy/blueprints/clinical-diagnostic-assistant/chart/ui.conf).
- **Other web pages kept out:** `corsOrigins` lets only the page itself, `http://localhost:8080`, read the orchestrator's answers. The chart's default, `*`, lets any web page read them.
- **The models, by commit:** `HF_MODEL_REVISION` on each service. GLiNER-BioMed's is Hugging Face's safetensors conversion of `main`'s pickle, and SapBERT's is `main`'s. To move one, read `.sha` from `https://huggingface.co/api/models/<repository>`, set it in the kustomization, and install it again from step 1.
- **The NER and embedding images,** AMD's with newer torch, transformers, and GLiNER, and their other Python and Debian packages past every HIGH or CRITICAL vulnerability with a fix, by Trivy.

## Analyze a note

Forward the page's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-cda-clinical-ui 8080:8080 >/dev/null &
```

Open `http://localhost:8080`. Pick a sample note on the left, or add your own with **+**, and press **Analyze**. The dots at the top show each service's health. The page shows the entities in the note, the diagnoses with their confidence and reasoning, and the raw result to copy.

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

The answer comes when every step is done. **What you should see,** on kind on the CPU with MedGemma-4b-it-GGUF: 5 requests to the model, and 3 candidate diagnoses past the confidence floor, Lyme disease at 0.8, erythema migrans at 0.7, and Lyme at 0.7. The bash steps took 492 seconds, downloads and builds included.

## What stays outside Lemonnetes

Before real patient data, read [Patient data](README.md#patient-data).

- **The notes:** the page holds them, and the results, until you reload it. The orchestrator keeps none on disk, but its log records what it finds in each, such as `bilateral knee joint pain`, and its diagnoses' reasoning. The cluster keeps pod logs by its own rules.
- **Who uses it:** the app has no sign-in, so anyone who reaches its port analyzes notes as bob.
- **Web pages:** with `corsOrigins` set, a page from another site, open in your browser while the port-forward runs, can't read results, nor start an analysis. Stop the port-forward when you're done.
- **The internet:** none after step 6. Step 5 downloads GLiNER-BioMed and SapBERT from Hugging Face once. Both load from safetensors, so no pickle is read.

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint). Deleting the namespace deletes the NER and embedding volumes, with their models.
