# Agentic translation

[Agentic translation](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-translation) translates text with three agents that check each other. It's for anyone who translates documents. A person enters a text, its language, the language to translate into, and optional instructions. An action agent translates, a critique agent reviews the translation, and in the second round a judge agent says whether it's good enough. The app runs two rounds, and splits a text of 2,000 tokens or more into chunks, each translated so. The page shows each agent's words as they arrive.

Checked with its chart 0.8.10, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags, one at a time: per round, one request for the translation, one for its critique, and from the second round one for the judge's verdict. Each carries the source text, or one chunk of a long text, and the translations and critiques so far. The texts and translations stay in the app's pod and the page.

**Speech input is off.** The blueprint can transcribe recorded speech with Qwen3-ASR, which Lemonade doesn't serve, and its chart leaves that off by default, as here.

## Models

It needs a chat model that writes the target language: Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/agentic-translation/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.

Each request carries one chunk, at most about 2,000 tokens, and the round's translations and critiques, so the requests under [Measured](#measured) were at most 1,641 tokens, under the CPU's default `ctxSize` of 4,096.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-translation/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell:

   ```bash
   ns=bp-translate
   ```

   ```powershell
   $ns = "bp-translate"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it. bash prints `aimsb-agentic-translation-0.8.10.tgz: OK`:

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

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/agentic-translation/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then load it into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-translation.tar,rewrite-timestamp=true,name=l8s-bp-agentic-translation:0.8.10 deploy/blueprints/agentic-translation/image
   tar -xOf l8s-bp-agentic-translation.tar index.json | jq -e '.manifests[0].digest == "sha256:32bf3790f77f914725f3c35035492a1d0753de8ecdd96a4ba3fb43b4bfc086b5"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-translation.tar,rewrite-timestamp=true,name=l8s-bp-agentic-translation:0.8.10 deploy/blueprints/agentic-translation/image
   if ((tar -xOf l8s-bp-agentic-translation.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:32bf3790f77f914725f3c35035492a1d0753de8ecdd96a4ba3fb43b4bfc086b5") { throw "l8s-bp-agentic-translation.tar isn't the image this playbook names" }
   ```

   The first build downloads about 350 MiB: AMD's 216 MiB image, 97 MiB of Python packages, and 36 MB of Debian packages. It writes a 331 MiB archive, and took 1 minute 29 seconds here.

4. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/agentic-translation -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-agentic-translation-tr --timeout=15m
   ```

   `kubectl` warns that the Deployment would violate restricted Pod Security: [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) gives its pod the settings as Kubernetes creates it. To change a setting later, edit the folder's files and run the same lines again.

[The blueprint's folder](../../../deploy/blueprints/agentic-translation) sets, in [chart/values.yaml](../../../deploy/blueprints/agentic-translation/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/agentic-translation/chart/kustomization.yaml):

- **The model server:** `llm.existingService`, the key sidecar's address, and the model, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. `llm.apiKey` is a placeholder: the sidecar replaces it with bob's key, so the app's container never holds the key.
- **The image,** `l8s-bp-agentic-translation:0.8.10`, which step 3 builds from AMD's, by digest, with `imagePullPolicy: Never`, so Kubernetes never pulls it: a node without it shows `ErrImageNeverPull`. It adds tiktoken's `cl100k_base` encoding, which the app downloads otherwise to count and split the text, and fixes for the vulnerabilities a scan finds in AMD's image: Debian's updates, and newer Python packages, among them LangChain 1.7.0 and Transformers 5.27.1. It removes pip, which the app doesn't run, and whose vendored setuptools 70.3.0 Trivy flags.
- **Memory:** 256 MiB requested, and 1 GiB at most, with a tenth of a CPU, in place of the chart's 4 GiB and a CPU, which it reserves whether the app uses them or not. The app's peak under [Measured](#measured) was 207 MiB.
- **`HF_HUB_OFFLINE=1`,** so the app's look-up of the model's tokenizer on Hugging Face fails at once, and it counts with `cl100k_base` instead.
- **The volume** from `local-path`, K3s's storage class. The chart's default class, `mlstorage`, is AMD's own.
- **The key sidecar** in the app's pod, through the label `l8s.lemonade-server.ai/key-sidecar`.

## Translate a text

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-agentic-translation-tr 5000:5000 >/dev/null &
```

Open `http://localhost:5000`. Pick the languages, enter a text, and press **Translate**. The page shows each agent's turn as it arrives, then the final translation.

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

## What stays outside Lemonnetes

- **Who uses it:** the app has no sign-in. Anyone who reaches its port translates as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it. Stop the port-forward when you're done.
- **Web pages:** the app sends no CORS headers, and `/translate` takes only JSON, so another site's page can't run a translation through your port-forward: a `text/plain` post got 400.
- **The internet:** none. The image holds what the app downloads otherwise, and the pod's request to `https://huggingface.co` failed with `Network is unreachable`.
- **The texts and translations:** the app stores none. They pass through its memory to the model and back to the page.

## Measured

On kind on the CPU, on a 32-core host shared with other work, with an engine of Qwen3-4B-Instruct-2507 for keys with no tags, at `engineParallel` 1 and a `ctxSize` of 32,768, with bob's key, the shell's paragraph above, into French:

- **Time:** 35 seconds, from the request to the final translation.
- **Requests:** 5 from bob's key, one at a time, of 175 to 1,460 tokens: a translation and a critique in each round, and the judge's `Yes` in the second. In an earlier run, the same 5, of 174 to 1,641 tokens.
- **Memory:** at most 207 MiB in the app's container, and 16 MiB in the key sidecar, sampled every 10 seconds.
- **The image:** step 3 under [Install it](#install-it).

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint).
