# Preventative healthcare

[Preventative healthcare](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/preventative-healthcare) drafts emails that invite patients to a screening. It's for a clinic's care team. A person names a screening, such as `Colonoscopy screening`, and the clinic's contact details. Three AutoGen agents agree on who should come: an age range, a gender, and a condition. The app picks the patients in a CSV who match, and writes an email to each, for the person to review, edit, and download. Its README says it's for research and education, not for diagnosis or treatment.

Checked with its chart 0.3.1 and image 0.3.1, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags:

- the agents' chat, which agrees on the criteria;
- one request for the criteria's fields, as JSON;
- one request per patient who matches, for the email, all sent at once.

The prompts carry each matched patient's name, age, gender, condition, and diagnosis summary. The patients' data and the drafts stay in the app's pod.

## Models

It needs a chat model that follows instructions and answers without thinking first: from the [catalog](../models.md#declare-models), Qwen3-30B-A3B-Instruct-2507-GGUF on a GPU, or Qwen3-4B-Instruct-2507-GGUF, which CI uses on the CPU. Name it in `llm.model`.

- **Models that think first** can fail it, such as Qwen3.6-35B-A3B. gpt-oss-20b reasons first too, and wasn't tried. The blueprint's code gives the criteria's fields 1,024 tokens, and AutoGen gives each agent's request 120 seconds. With Qwen3.6-35B-A3B, 1 of 3 campaigns finished: twice, its thinking used up the 1,024 tokens, and the campaign failed with `LLM did not return valid JSON for filter parameters`.
- **Too small:** Qwen3-0.6B didn't pick an agent to speak, and returned no criteria.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell:

   ```bash
   ns=bp-health
   ```

   ```powershell
   $ns = "bp-health"
   ```

2. Download the blueprint's chart, and check its SHA-256. bash prints `aimsb-preventative-healthcare-0.3.1.tgz: OK`:

   ```bash
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-preventative-healthcare --version 0.3.1
   echo "9bee6965a614b85a907b3ce03af6afce53eefd02620b81cc507994c096556126  aimsb-preventative-healthcare-0.3.1.tgz" | sha256sum -c
   ```

   ```powershell
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-preventative-healthcare --version 0.3.1
   if ((Get-FileHash aimsb-preventative-healthcare-0.3.1.tgz).Hash -ne "9bee6965a614b85a907b3ce03af6afce53eefd02620b81cc507994c096556126") { throw "aimsb-preventative-healthcare-0.3.1.tgz doesn't match its SHA-256" }
   ```

3. Install it with the model, patch its Deployment, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   helm install ph aimsb-preventative-healthcare-0.3.1.tgz --namespace "$ns" -f deploy/blueprints/preventative-healthcare.yaml --set llm.model=Qwen3-30B-A3B-Instruct-2507-GGUF
   kubectl -n "$ns" patch deployment aimsb-preventative-healthcare-ph --patch-file deploy/blueprints/preventative-healthcare-patch.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-preventative-healthcare-ph --timeout=15m
   ```

   Until the patch, the Deployment makes no pod, since restricted Pod Security refuses its pod. A `helm upgrade`, with Helm 4.3.2 or 3.22.1, keeps the settings the patch adds, since the chart doesn't set them, but puts back anything the patch removes. Run the patch again after one: it changes nothing if the upgrade kept it all.

[preventative-healthcare.yaml](../../../deploy/blueprints/preventative-healthcare.yaml) sets:

- **The model server:** `llm.existingService`, `llm.apiKeySecretRef`, and the model, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says.
- **The image,** by digest. The chart names it by tag alone, pulled at every start.
- **The volume** for `/tmp`, where the app keeps each campaign, from `local-path`, K3s's storage class. The chart's default class, `mlstorage`, is AMD's own. Name your cluster's class. An empty one makes the chart render a volume Kubernetes refuses.
- **No liveness probe.** The agents' chat blocks the app's server until it ends, so `/api/health` doesn't answer, and the chart's probe, 3 misses 10 seconds apart, restarts the app mid-campaign. The pod shows exit code 137, and the campaign is lost. The chat blocked it for about 250 seconds in the run under [Measured](#measured), and AutoGen can send each request again, so no shorter probe fits.

[The patch](../../../deploy/blueprints/preventative-healthcare-patch.yaml):

- **Removes the `wait-for-llm` init container,** which asks the gateway's `/v1/models` without the key, and so waits forever on 401.
- **Runs the app as user 1000,** with the settings restricted Pod Security needs. The image runs as root otherwise.
- **Starts it in `/tmp`,** where AutoGen can write its cache. Without root, it can't write it beside the code.

## Run a campaign

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-preventative-healthcare-ph 8501:80 >/dev/null &
```

Open `http://localhost:8501`. Pick **Use default dataset (recommended)**, its 50 made-up patients, or upload a CSV with the same columns. Enter the screening and the clinic's details, and press **Generate outreach drafts**. When it's done, the page shows the criteria, each matched patient and why, and a draft for each, to edit and download.

Or run one from the shell, and print the criteria and the first draft:

```bash
id=$(curl -sf --retry 30 --retry-delay 2 --retry-all-errors -F "screening_task=Colonoscopy screening" -F "provider_name=Bob's clinic" -F "provider_email=bob@example.com" -F "provider_phone=555-0100" -F use_default_dataset=true http://localhost:8501/api/campaigns | jq -r .campaign_id)
until curl -sf "http://localhost:8501/api/campaigns/$id" | jq -e '.status != "processing"' >/dev/null; do sleep 10; done
curl -sf "http://localhost:8501/api/campaigns/$id" > campaign.json
jq '{status, error, criteria, summary}' campaign.json
jq -r '.emails[0].content' campaign.json
```

```powershell
$id = (curl.exe -sf -F "screening_task=Colonoscopy screening" -F "provider_name=Bob's clinic" -F "provider_email=bob@example.com" -F "provider_phone=555-0100" -F use_default_dataset=true http://localhost:8501/api/campaigns | ConvertFrom-Json).campaign_id
do { Start-Sleep 10; $run = Invoke-RestMethod "http://localhost:8501/api/campaigns/$id" } while ($run.status -eq "processing")
$run | Select-Object status, error, criteria, summary | ConvertTo-Json
$run.emails[0].content
```

While the agents talk, the app answers nothing, so the page and `curl` wait.

## What stays outside Lemonnetes

- **The patients' data:** the CSV, the matches, and the drafts are in the app's memory and on its volume, which Kubernetes deletes with the pod. A restart loses every campaign.
- **Who uses it:** the app has no sign-in. Anyone who reaches its port reads every campaign, and sends requests as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **Web pages:** its API answers requests from any web page, by its CORS settings. While the port-forward runs, a page open in your browser can read the campaigns. Stop the port-forward when you're done.
- **The internet:** none. The image downloads nothing as it starts, and `l8s connect`'s NetworkPolicy lets it reach only DNS, the gateway, and its own namespace.

## Measured

On two Strix Halo hosts, each with an engine of Qwen3.6-35B-A3B for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 131,072, with bob's key, the shell's campaign above on the default dataset, in the run of the three that finished:

- **Time:** 14 minutes 23 seconds, from the request to the drafts. The agents took about 4 minutes, and the 25 emails the rest.
- **Requests:** 41 from bob's key: 3 for the agents, one for the criteria's fields, and 25 for the emails, plus 12 sent again. AutoGen's 120 seconds cut one of the agents' off. The 25 emails went at once to the engines' 4 slots, so 11 waited 300 seconds and got 429 `engine_busy`, and the OpenAI library sent each again. It tries three times, so a larger CSV or busier engines can fail the campaign. More slots at the tag, or a longer `gateway.slotWaitSeconds`, give it room.
- **The app's memory:** at most 122 MiB, and 80m of CPU, sampled every 10 seconds.
- **GPU memory:** none added. The campaign shared the two engines already serving its tag. One host's GPU memory in use stayed at 37.0 GiB throughout.

## Remove it

Uninstall it, then close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint):

```bash
helm -n "$ns" uninstall ph
```
