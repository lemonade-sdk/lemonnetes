# Agentic testing

[Agentic testing](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-testing) tests a website from plain-language scenarios, for people who test web apps. You write scenarios in Gherkin, such as "When I type Ryzen into the search field, Then the URL contains /wiki/Ryzen"; the model drives a headless Chromium through each one, says whether it passed, and writes a pytest module from the scenarios that finished.

Checked with its chart 0.5.4, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that calls tools:** Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/agentic-testing/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.
- **A `ctxSize` of 32,768:** each step's request carries the scenario so far, with each page's accessibility tree. At the CPU's default of 4,096, AMD's first scenario failed with `request (7579 tokens) exceeds the available context size`. A scenario of 20 steps can need more, as [Size engines](../models.md#size-engines) says.
- **The internet,** at no tags: the browser opens the sites the scenarios name. The model chooses each URL the browser opens, so a page or a scenario can send what the model has seen to any website. Test sites that may see what the model sees.
- **An image you build,** with Docker.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-testing/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell, with `--internet` added to `l8s connect`:

   ```bash
   ns=bp-testing
   ```

   ```powershell
   $ns = "bp-testing"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it:

   ```bash
   mkdir -p deploy/blueprints/agentic-testing/chart/charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-testing --version 0.5.4 -d deploy/blueprints/agentic-testing/chart/charts
   (cd deploy/blueprints/agentic-testing/chart/charts && echo "17e04a1db3f7515293bdea70b29f20d40d4bd91c38a4c01cd1e2355b8096d63c  aimsb-agentic-testing-0.5.4.tgz" | sha256sum -c && tar -xzf aimsb-agentic-testing-0.5.4.tgz)
   ```

   ```powershell
   New-Item -ItemType Directory -Force deploy/blueprints/agentic-testing/chart/charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-agentic-testing --version 0.5.4 -d deploy/blueprints/agentic-testing/chart/charts
   if ((Get-FileHash deploy/blueprints/agentic-testing/chart/charts/aimsb-agentic-testing-0.5.4.tgz).Hash -ne "17e04a1db3f7515293bdea70b29f20d40d4bd91c38a4c01cd1e2355b8096d63c") { throw "aimsb-agentic-testing-0.5.4.tgz doesn't match its SHA-256" }
   tar -xzf deploy/blueprints/agentic-testing/chart/charts/aimsb-agentic-testing-0.5.4.tgz -C deploy/blueprints/agentic-testing/chart/charts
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

Open `http://localhost:8501`. The box holds AMD's two Wikipedia scenarios. Press **Run Tests**. The page shows each step as it runs, then each scenario's verdict and the pytest module. Stop the port-forward when you're done: anyone who reaches it sends the browser anywhere, as bob.

Or run AMD's first scenario from the shell, with the app's own agent in its pod, and print the verdict and the pages the browser opened:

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

**What you should see:** on kind on the CPU, with an engine of Qwen3-4B-Instruct-2507 for keys with no tags, at `engineParallel` 1 and a `ctxSize` of 32,768, the scenario took 50 seconds on Wikipedia's live pages, from the request to the pytest module.

> [!WARNING]
> Small models can claim a pass. Qwen3-4B-Instruct-2507 answered `PASS` in both runs without the browser opening a page of results: once after typing `Ryzen` without submitting it, and once after opening the AMD page alone. Read the log's `Page URL` lines, not the verdict alone. CI checks only that the scenario `completed`, that the pytest module has a `def test_`, and that the browser reached Wikipedia's AMD page.

## How it's wired

The UI drives the browser through Playwright's MCP server. Every model call goes through the [key sidecar](README.md#point-a-blueprint-at-the-gateway) and the gateway:

- **One request per step,** at most 20 per scenario, each with Playwright's tools and the whole scenario so far: the steps, the model's tool calls, and what each returned, such as the page's accessibility tree, up to 15,000 characters each. So the tested pages' text reaches the model.
- **One request for the pytest module,** with each finished scenario's steps and the Playwright code it ran.

The scenarios, logs, and pytest module stay in the UI's memory, so a restart of its pod loses them: copy the pytest module out. `--internet` lets the UI's pod, too, reach any HTTPS site.

[The kustomization](../../../deploy/blueprints/agentic-testing/chart/kustomization.yaml) and [its values](../../../deploy/blueprints/agentic-testing/chart/values.yaml) set:

- **The UI's image,** which step 3 builds: `python:3.13-slim`, by digest, with the packages the chart would `pip install` at every start, pinned by hash, and Debian's updates. It drops pip, which Trivy flags, and has Pillow 13.0.0, which fixes critical vulnerabilities in Streamlit's 12.3.0.
- **The browser's image,** Playwright's MCP server, by digest, in place of a tag.
- **No usage statistics** from your browser: `STREAMLIT_BROWSER_GATHER_USAGE_STATS=false`.
- **`ui.sseReadTimeout` of 900 seconds,** in place of 120: the gateway's 300 seconds' wait for a slot and 600 for the answer. The UI's connection to the browser's server waits through the model's first answer. On a runner's 4 cores, that answer took 122 seconds, and the connection closed with `Error in sse_reader`.
- **Probes for the browser's server,** which the chart has none of: it gets traffic once its port answers, and restarts after its port misses 3 checks 20 seconds apart.
- **Memory:** the UI requests 256 MiB, at most 1 GiB, and the browser 512 MiB, at most 2 GiB, each with a tenth of a CPU, in place of the chart's 2 GiB and a CPU each. On kind, their peaks were 164 MiB and 456 MiB, and the key sidecar's 20 MiB.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
