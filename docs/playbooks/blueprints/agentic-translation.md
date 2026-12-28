# Agentic translation

[Agentic translation](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-translation) translates text with three agents that check each other, for anyone who translates documents. You enter a text, its language, the language to translate into, and optional instructions; an action agent translates, a critique agent reviews it, and in the second round a judge says whether it's good enough. Checked with its chart 0.8.10, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that writes the target language:** AMD's choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, in `llm.model` in [values.yaml](../../../deploy/blueprints/agentic-translation/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU, whose requests on kind stayed under the CPU's default `ctxSize` of 4,096.
- **An image you build,** with Docker.
- **Text only:** transcribing recorded speech needs Qwen3-ASR, which Lemonade doesn't serve, so it stays off, as in AMD's chart.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-translation/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-translate
   ```

   ```powershell
   $ns = "bp-translate"
   ```

2. Download the blueprint's chart by its digest, and unpack it beside its kustomization. The same lines run in either shell:

   ```bash
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-translation@sha256:bd23c3a84c5721e0fee85f57f110f8e77d0ed36643fac39e4590fccba3681978 -d deploy/blueprints/agentic-translation/chart
   tar -xzf deploy/blueprints/agentic-translation/chart/aimsb-agentic-translation@sha256-bd23c3a84c5721e0fee85f57f110f8e77d0ed36643fac39e4590fccba3681978.tgz -C deploy/blueprints/agentic-translation/chart
   ```

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/agentic-translation/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then [load it into your cluster](README.md#build-a-blueprints-image):

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-translation.tar,rewrite-timestamp=true,name=l8s-bp-agentic-translation:0.8.10 deploy/blueprints/agentic-translation/image
   tar -xOf l8s-bp-agentic-translation.tar index.json | jq -e '.manifests[0].digest == "sha256:32bf3790f77f914725f3c35035492a1d0753de8ecdd96a4ba3fb43b4bfc086b5"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-translation.tar,rewrite-timestamp=true,name=l8s-bp-agentic-translation:0.8.10 deploy/blueprints/agentic-translation/image
   if ((tar -xOf l8s-bp-agentic-translation.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:32bf3790f77f914725f3c35035492a1d0753de8ecdd96a4ba3fb43b4bfc086b5") { throw "l8s-bp-agentic-translation.tar isn't the image this playbook names" }
   ```

4. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/agentic-translation -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-agentic-translation-tr --timeout=15m
   ```

## Translate a text

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-agentic-translation-tr 5000:5000 >/dev/null &
```

Open `http://localhost:5000`. Pick the languages, enter a text, and press **Translate**. The page shows each agent's turn as it arrives, then the final translation. Stop the port-forward when you're done: anyone who reaches the port translates as bob. Or translate one from the shell, and print the last translation and the judge's verdicts:

```bash
curl -sfN --retry 30 --retry-delay 2 --retry-all-errors -H 'Content-Type: application/json' -d '{"context": {"source_language": "English", "target_language": "French", "source_text": "Alice and Bob share a small garden behind their house. Every spring they plant tomatoes, beans, and basil, and every summer they argue about who watered the plants last."}}' http://localhost:5000/translate > translation.ndjson
jq -rs 'map(select(.agent == "action")) | last | .content' translation.ndjson
jq -r 'select(.agent == "judge") | .content' translation.ndjson
```

```powershell
$body = '{"context": {"source_language": "English", "target_language": "French", "source_text": "Alice and Bob share a small garden behind their house. Every spring they plant tomatoes, beans, and basil, and every summer they argue about who watered the plants last."}}'
curl.exe -s --retry 30 --retry-delay 2 --retry-all-errors -o NUL http://localhost:5000/
$turns = (Invoke-RestMethod -Method Post -ContentType "application/json" -Body $body http://localhost:5000/translate) -split "`n" | Where-Object { $_ } | ForEach-Object { $_ | ConvertFrom-Json }
($turns | Where-Object agent -eq "action" | Select-Object -Last 1).content
($turns | Where-Object agent -eq "judge").content
```

**What you should see:** on kind on the CPU, with an engine of Qwen3-4B-Instruct-2507 for keys with no tags, at `engineParallel` 1 and a `ctxSize` of 32,768, the paragraph above reached French in 35 seconds. The judge said `Yes` in the second round.

## How it's wired

The app runs two rounds, one model call at a time through the [key sidecar](README.md#point-a-blueprint-at-the-gateway): a translation, its critique, and in the second round the judge's verdict. A text of 2,000 tokens or more goes in chunks. Nothing is stored: texts and translations pass through the app's memory to the model and back to the page.

- **No internet.** The image holds what the app would otherwise download, such as tiktoken's `cl100k_base` encoding, which it counts tokens with.
- **Other sites' pages** can't run a translation through your port-forward: the app sends no CORS headers, and `/translate` takes only JSON.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
