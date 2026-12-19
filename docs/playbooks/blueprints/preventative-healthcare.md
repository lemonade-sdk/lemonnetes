# Preventative healthcare

[Preventative healthcare](https://github.com/amd-enterprise-ai/solution-blueprints/tree/e2126f78c665c4fe9715a153b92ff795023e2c76/solution-blueprints/preventative-healthcare) drafts emails that invite patients to a screening, for a clinic's care team to review, edit, and download. You name a screening, such as `Colonoscopy screening`; three AutoGen agents agree on who should come, and the app writes to each patient in a CSV who matches.

Checked with its chart 0.3.1 and image 0.3.1, from the commit [Run AMD's solution blueprints](README.md) names. Its README says it's for research and education, not for diagnosis or treatment. Before real patient data, read [Patient data](README.md#patient-data).

## What it needs

- **A chat model that follows instructions and answers without thinking first:** [chart/values.yaml](../../../deploy/blueprints/preventative-healthcare/chart/values.yaml) names AMD's choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, in `llm.model`. It hasn't run this blueprint on a GPU yet. CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU. To use another, change `llm.model` before you install.
- **Models that think first can fail it.** The blueprint gives the criteria's fields 1,024 tokens, and AutoGen gives each agent's request 120 seconds. With Qwen3.6-35B-A3B, 1 of 3 campaigns finished: twice, its thinking used up the 1,024 tokens, and the campaign failed with `LLM did not return valid JSON for filter parameters`. gpt-oss-20b reasons first too, and wasn't tried.
- **Not too small:** Qwen3-0.6B didn't pick an agent to speak, and returned no criteria.

## Install it

1. Name the namespace, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-health
   ```

   ```powershell
   $ns = "bp-health"
   ```

2. Download the blueprint's chart into its folder, check its SHA-256, and unpack it:

   ```bash
   cd deploy/blueprints/preventative-healthcare/chart
   mkdir -p charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-preventative-healthcare --version 0.3.1 -d charts
   echo "9bee6965a614b85a907b3ce03af6afce53eefd02620b81cc507994c096556126  charts/aimsb-preventative-healthcare-0.3.1.tgz" | sha256sum -c &&
   tar -xzf charts/aimsb-preventative-healthcare-0.3.1.tgz -C charts
   cd - >/dev/null
   ```

   ```powershell
   Push-Location deploy/blueprints/preventative-healthcare/chart
   New-Item -ItemType Directory -Force charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-preventative-healthcare --version 0.3.1 -d charts
   if ((Get-FileHash charts/aimsb-preventative-healthcare-0.3.1.tgz).Hash -ne "9bee6965a614b85a907b3ce03af6afce53eefd02620b81cc507994c096556126") { throw "aimsb-preventative-healthcare-0.3.1.tgz doesn't match its SHA-256" }
   tar -xzf charts/aimsb-preventative-healthcare-0.3.1.tgz -C charts
   Pop-Location
   ```

3. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/preventative-healthcare -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-preventative-healthcare-ph --timeout=15m
   ```

## Run a campaign

Forward the app's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-preventative-healthcare-ph 8501:80 >/dev/null &
```

Open `http://localhost:8501`. Pick **Use default dataset (recommended)**, its 50 made-up patients, or upload a CSV with the same columns. Enter the screening and the clinic's details, and press **Generate outreach drafts**. The page shows the criteria, the matched patients, and a draft for each.

Or run one from the shell, and print the criteria and the first draft:

```bash
id=$(curl -sf --retry 30 --retry-delay 2 --retry-all-errors -F "screening_task=Colonoscopy screening" -F "provider_name=Bob's clinic" -F "provider_email=bob@example.com" -F "provider_phone=555-0100" -F use_default_dataset=true http://localhost:8501/api/campaigns | jq -er .campaign_id)
for _ in $(seq 180); do curl -sf "http://localhost:8501/api/campaigns/$id" | jq -e '.status != "processing"' >/dev/null && break; sleep 10; done
curl -sf "http://localhost:8501/api/campaigns/$id" > campaign.json
jq '{status, error, criteria, summary}' campaign.json
jq -r '.emails[0].content' campaign.json
```

```powershell
$id = (curl.exe -sf --retry 30 --retry-delay 2 --retry-all-errors -F "screening_task=Colonoscopy screening" -F "provider_name=Bob's clinic" -F "provider_email=bob@example.com" -F "provider_phone=555-0100" -F use_default_dataset=true http://localhost:8501/api/campaigns | ConvertFrom-Json).campaign_id
$tries = 0
do { Start-Sleep 10; $run = Invoke-RestMethod "http://localhost:8501/api/campaigns/$id"; $tries++ } while ($run.status -eq "processing" -and $tries -lt 180)
$run | Select-Object status, error, criteria, summary | ConvertTo-Json
$run.emails[0].content
```

While the agents talk, the app answers nothing, so the page and `curl` wait.

**What you should see:** on two Strix Halo hosts, each with an engine of Qwen3.6-35B-A3B for keys with no tags, at `engineParallel` 2 and a `ctxSize` of 131,072, the campaign that finished took 14 minutes 23 seconds: about 4 for the agents, and the rest for 25 emails.

> [!WARNING]
> The emails all go at once. In that run, 11 of the 25 waited 300 seconds for a slot, got 429 `engine_busy`, and were sent again. The OpenAI library tries three times, so a larger CSV or busier engines can fail the campaign. More slots at the tag, or a longer `gateway.slotWaitSeconds`, give it room.

## How it's wired

Every model call goes through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway: the agents' chat, which agrees on an age range, a gender, and a condition; one request for those criteria as JSON; and one request per matched patient, for the email. The prompts carry each matched patient's name, age, gender, condition, and diagnosis summary.

- **The patients' data:** the CSV, the matches, and the drafts stay in the app's memory and on its volume, which Kubernetes deletes with the pod. A restart loses every campaign.
- **Web pages:** its API answers requests from any web page, by its CORS settings, so while the port-forward runs, a page open in your browser can read the campaigns. Stop the port-forward when you're done.
- **No internet.** The image downloads nothing as it starts.

[The blueprint's folder](../../../deploy/blueprints/preventative-healthcare) sets, in [chart/values.yaml](../../../deploy/blueprints/preventative-healthcare/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/preventative-healthcare/chart/kustomization.yaml):

- **The key sidecar** in the app's pod. The chart's `wait-for-llm` init container then waits on `/v1/models` with the key, and goes on once the gateway answers.
- **The volume** for `/tmp`, where the app keeps each campaign, from `local-path`, in place of AMD's `mlstorage`. Name your cluster's class: an empty one makes the chart render a volume Kubernetes refuses.
- **No liveness probe.** The agents' chat blocks the app's server, about 250 seconds in the run above, so the chart's probe would restart the app mid-campaign, with exit code 137, and lose it.
- **The app starts in `/tmp`,** so AutoGen, as user 1000, can write its cache.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
