# Agentic testing

[Agentic testing](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-testing) tests a website from plain-language scenarios, for people who test web apps. You write scenarios in Gherkin, such as "When I type Ryzen into the search field, Then the URL contains /wiki/Ryzen"; the model drives a headless Chromium through each one, says whether it passed, and writes a pytest module from the scenarios that finished. Checked with its chart 0.5.4, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that calls tools:** AMD's choice for Radeon GPUs, Qwen3-VL-8B-Instruct-GGUF, in `llm.model` in [values.yaml](../../../deploy/blueprints/agentic-testing/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.
- **A `ctxSize` of 32,768,** or more for long scenarios ([Size engines](../models.md#size-engines)). Each step's request carries the scenario so far, with each page's accessibility tree: at the CPU's default of 4,096, AMD's first scenario failed with `request (7579 tokens) exceeds the available context size`.
- **The internet,** at no tags. The model chooses each URL the browser opens, so a page or a scenario can send what the model has seen to any website. Test only sites that may see it.
- **An image you build,** with Docker.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-testing/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell, with `--internet` added to `l8s connect`:

   ```bash
   ns=bp-testing
   ```

   ```powershell
   $ns = "bp-testing"
   ```

2. Download the blueprint's chart by its digest, and unpack it beside its kustomization. The same lines run in either shell:

   ```bash
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-testing@sha256:817d381c9bcbf4c0fbf4c399b995473c3b3ac842522c0db238fa456005e93903 -d deploy/blueprints/agentic-testing/chart
   tar -xzf deploy/blueprints/agentic-testing/chart/aimsb-agentic-testing@sha256-817d381c9bcbf4c0fbf4c399b995473c3b3ac842522c0db238fa456005e93903.tgz -C deploy/blueprints/agentic-testing/chart
   ```

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/agentic-testing/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then [load it into your cluster](README.md#build-a-blueprints-image):

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-testing.tar,rewrite-timestamp=true,name=l8s-bp-agentic-testing:0.5.4 deploy/blueprints/agentic-testing/image
   tar -xOf l8s-bp-agentic-testing.tar index.json | jq -e '.manifests[0].digest == "sha256:38ddd481a2384998517b47aa6b85b8c177d2150f17e5dea87ca395b34136b1ff"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-testing.tar,rewrite-timestamp=true,name=l8s-bp-agentic-testing:0.5.4 deploy/blueprints/agentic-testing/image
   if ((tar -xOf l8s-bp-agentic-testing.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:38ddd481a2384998517b47aa6b85b8c177d2150f17e5dea87ca395b34136b1ff") { throw "l8s-bp-agentic-testing.tar isn't the image this playbook names" }
   ```

4. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/agentic-testing -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-agentic-testing-at-ui deployment/aimsb-agentic-testing-at-playwright-mcp --timeout=15m
   ```

## Run a test

Forward the UI's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-agentic-testing-at-ui 8501:8501 >/dev/null &
```

Open `http://localhost:8501`, where the box holds AMD's two Wikipedia scenarios, and press **Run Tests**. The page shows each step as it runs, then each scenario's verdict and the pytest module. Stop the port-forward when you're done: anyone who reaches it sends the browser anywhere, as bob. Or run AMD's first scenario from the shell, and print the verdict and the pages the browser opened:

```bash
kubectl -n "$ns" exec -i deployment/aimsb-agentic-testing-at-ui -c ui -- python3 - > testing.json 2> testing.log <<'EOF'
import asyncio, json, sys
from testing_agent import run_tests
spec = '''@search
Scenario: Search for Ryzen from AMD Wikipedia page
  Given I navigate to "https://en.wikipedia.org/wiki/AMD"
  And the page loads successfully with the search box visible
  When I find the search box in the page header
  And I type "Ryzen" into the search field
  And I submit the search
  Then the browser navigates to a new page
  And the URL contains "/wiki/Ryzen"
'''
results, pytest_module = asyncio.run(run_tests(spec, lambda line: print(line, file=sys.stderr)))
json.dump({"results": results, "pytest": pytest_module}, sys.stdout)
EOF
jq '.results[] | {scenario, status, iterations, result}' testing.json
grep 'Page URL' testing.log
```

```powershell
$script = @'
import asyncio, json, sys
from testing_agent import run_tests
spec = '''@search
Scenario: Search for Ryzen from AMD Wikipedia page
  Given I navigate to "https://en.wikipedia.org/wiki/AMD"
  And the page loads successfully with the search box visible
  When I find the search box in the page header
  And I type "Ryzen" into the search field
  And I submit the search
  Then the browser navigates to a new page
  And the URL contains "/wiki/Ryzen"
'''
results, pytest_module = asyncio.run(run_tests(spec, lambda line: print(line, file=sys.stderr)))
json.dump({"results": results, "pytest": pytest_module}, sys.stdout)
'@
$run = $script | kubectl -n $ns exec -i deployment/aimsb-agentic-testing-at-ui -c ui -- python3 - 2> testing.log | ConvertFrom-Json
$run.results | Select-Object scenario, status, iterations, result
Select-String "Page URL" testing.log
```

**What you should see:** on kind on the CPU, with an engine of Qwen3-4B-Instruct-2507 for keys with no tags, at `engineParallel` 1 and a `ctxSize` of 32,768, the scenario took 50 seconds on Wikipedia's live pages.

> [!WARNING]
> Small models can claim a pass. Qwen3-4B-Instruct-2507 answered `PASS` in two runs where the browser never opened a page of results. Read the log's `Page URL` lines, not the verdict alone.

## How it's wired

The UI drives the browser through Playwright's MCP server. Through the [key sidecar](README.md#point-a-blueprint-at-the-gateway), it sends the model one request per step, at most 20 per scenario, each carrying the tested pages' text, then one for the pytest module. The scenarios, logs, and pytest module live in the UI's memory, so a restart loses them: copy the pytest module out. `--internet` lets the UI's pod, too, reach any HTTPS site.

[The blueprint's folder](../../../deploy/blueprints/agentic-testing) builds the UI's image with its packages pinned by hash, pins the browser's image by digest, turns off Streamlit's usage statistics from your browser, and sets `ui.sseReadTimeout` to 900 seconds, in place of 120, so the UI's connection to the browser's server waits through a slow first answer instead of closing with `Error in sse_reader`.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
