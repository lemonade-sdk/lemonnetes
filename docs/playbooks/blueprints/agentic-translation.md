# Agentic translation

[Agentic translation](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-translation) translates text with three agents that check each other, for anyone who translates documents. You enter a text, its language, the language to translate into, and optional instructions; an action agent translates, a critique agent reviews it, and in the second round a judge says whether it's good enough.

Checked with its chart 0.8.10, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that writes the target language:** Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/agentic-translation/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU. Its requests on kind were at most 1,641 tokens, under the CPU's default `ctxSize` of 4,096.
- **An image you build,** with Docker, as [Build a blueprint's image](README.md#build-a-blueprints-image) says.
- **Text only:** the blueprint can transcribe recorded speech with Qwen3-ASR, which Lemonade doesn't serve. Its chart leaves that off by default, as here.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-translation/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-translate
   ```

   ```powershell
   $ns = "bp-translate"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it:

   ```bash
   mkdir -p deploy/blueprints/agentic-translation/chart/charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-translation --version 0.8.10 -d deploy/blueprints/agentic-translation/chart/charts
   (cd deploy/blueprints/agentic-translation/chart/charts && echo "56deb3fd80b8d9d7ff91f6d3dcebccfb67edf3e5d19adbbcb99601446572c1e4  aimsb-agentic-translation-0.8.10.tgz" | sha256sum -c && tar -xzf aimsb-agentic-translation-0.8.10.tgz)
   ```

   ```powershell
   New-Item -ItemType Directory -Force deploy/blueprints/agentic-translation/chart/charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-translation --version 0.8.10 -d deploy/blueprints/agentic-translation/chart/charts
   if ((Get-FileHash deploy/blueprints/agentic-translation/chart/charts/aimsb-agentic-translation-0.8.10.tgz).Hash -ne "56deb3fd80b8d9d7ff91f6d3dcebccfb67edf3e5d19adbbcb99601446572c1e4") { throw "aimsb-agentic-translation-0.8.10.tgz doesn't match its SHA-256" }
   tar -xzf deploy/blueprints/agentic-translation/chart/charts/aimsb-agentic-translation-0.8.10.tgz -C deploy/blueprints/agentic-translation/chart/charts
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

Open `http://localhost:5000`. Pick the languages, enter a text, and press **Translate**. The page shows each agent's turn as it arrives, then the final translation. Stop the port-forward when you're done: anyone who reaches the port translates as bob.

Or translate one from the shell, and print the last translation and the judge's verdicts:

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

The app runs two rounds, and splits a text of 2,000 tokens or more into chunks, each translated so. Every model call goes through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway, one at a time: per round, a translation, its critique, and from the second round the judge's verdict. Each carries the source text, or one chunk, and the translations and critiques so far.

- **What it stores:** nothing. The texts and translations pass through the app's memory to the model and back to the page.
- **The internet:** none. The image holds what the app downloads otherwise, and the pod's request to `https://huggingface.co` failed with `Network is unreachable`.
- **Other sites' pages:** the app sends no CORS headers, and `/translate` takes only JSON, so another site's page can't run a translation through your port-forward: a `text/plain` post got 400.

[The blueprint's folder](../../../deploy/blueprints/agentic-translation) sets, in [chart/values.yaml](../../../deploy/blueprints/agentic-translation/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/agentic-translation/chart/kustomization.yaml):

- **The image,** `l8s-bp-agentic-translation:0.8.10`, which step 3 builds from AMD's, by digest. It adds tiktoken's `cl100k_base` encoding, which the app downloads otherwise to count and split the text, and fixes for the vulnerabilities a scan finds in AMD's image: Debian's updates, and newer Python packages, among them LangChain 1.7.0 and Transformers 5.27.1. It removes pip, which the app doesn't run, and whose vendored setuptools 70.3.0 Trivy flags.
- **`HF_HUB_OFFLINE=1`,** so the app's look-up of the model's tokenizer on Hugging Face fails at once, and it counts with `cl100k_base` instead.
- **Memory:** 256 MiB requested, and 1 GiB at most, with a tenth of a CPU, in place of the chart's 4 GiB and a CPU. On kind, the app's peak was 207 MiB, and the key sidecar's 16 MiB.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
