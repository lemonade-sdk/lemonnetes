# Agentic testing

[Agentic testing](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-testing) tests a website from plain-language scenarios. It's for people who test web apps. A person writes scenarios in Gherkin, each with a `When` and a `Then`, such as "When I type Ryzen into the search field, Then the URL contains /wiki/Ryzen". For each scenario, the model drives a headless Chromium through Playwright's MCP server, a tool call at a time, and says whether it passed. Then the model writes a pytest module from the scenarios that finished, to run in CI.

Checked with its chart 0.5.4, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags, one at a time:

- one request per step of each scenario, at most 20 per scenario, each with Playwright's tools and the whole scenario so far: the steps, the model's tool calls, and what each returned, such as the page's accessibility tree, up to 15,000 characters each;
- one request for the pytest module, with each finished scenario's steps and the Playwright code it ran.

So the tested pages' text reaches the model. The scenarios, logs, and pytest module stay in the UI's pod.

## It needs the internet

The browser opens the sites the scenarios name, so connect the namespace with `--internet`, at no tags: the empty label, for public data. `l8s connect` refuses `--internet` with `--label`, so tagged data can't reach a namespace whose pods reach the internet. `--internet` lets the UI's pod, too, reach any HTTPS site.

The model chooses each URL the browser opens, so a page the model reads, or a scenario, can send what the model has seen to any website. Test sites that may see what the model sees.

## Models

It needs a chat model that calls tools: Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/agentic-testing/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.

- **Context:** each step's request carries the scenario so far, with each page's accessibility tree. In the run under [Measured](#measured), AMD's first Wikipedia scenario's second request was 7,579 tokens, so it failed at the CPU's default `ctxSize` of 4,096, with `request (7579 tokens) exceeds the available context size`. Give its engine a `ctxSize` of 32,768, as [Size engines](../models.md#size-engines) says. A scenario of 20 steps can need more.
- **Small models can claim a pass:** in the runs under [Measured](#measured), Qwen3-4B-Instruct-2507 answered `PASS` without the browser ever opening a page of results: once after typing `Ryzen` without submitting it, citing a URL the browser never opened, and once after opening the AMD page alone. Read the log's `Page URL` lines, not the verdict alone. So CI checks the plumbing, not the verdict: that the scenario's status is `completed`, that the pytest module has a `def test_`, and that the log shows the browser on Wikipedia's AMD page.

## Install it

You need `kubectl`, Helm, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-testing/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell, with `--internet` added to `l8s connect`, as [It needs the internet](#it-needs-the-internet) says:

   ```bash
   ns=bp-testing
   ```

   ```powershell
   $ns = "bp-testing"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it. bash prints `aimsb-agentic-testing-0.5.4.tgz: OK`:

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

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/agentic-testing/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then load it into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-testing.tar,rewrite-timestamp=true,name=l8s-bp-agentic-testing:0.5.4 deploy/blueprints/agentic-testing/image
   tar -xOf l8s-bp-agentic-testing.tar index.json | jq -e '.manifests[0].digest == "sha256:38ddd481a2384998517b47aa6b85b8c177d2150f17e5dea87ca395b34136b1ff"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-agentic-testing.tar,rewrite-timestamp=true,name=l8s-bp-agentic-testing:0.5.4 deploy/blueprints/agentic-testing/image
   if ((tar -xOf l8s-bp-agentic-testing.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:38ddd481a2384998517b47aa6b85b8c177d2150f17e5dea87ca395b34136b1ff") { throw "l8s-bp-agentic-testing.tar isn't the image this playbook names" }
   ```

   The first build downloads about 185 MiB: the 41 MiB `python:3.13-slim`, 123 MiB of Python packages, and 20 MB of Debian's package lists and updates. It writes a 167 MiB archive, and took 71 seconds here.

4. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/agentic-testing -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-agentic-testing-at-ui deployment/aimsb-agentic-testing-at-playwright-mcp --timeout=15m
   ```

   `kubectl` warns that the Deployments would violate restricted Pod Security: [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) gives their pods the settings as Kubernetes creates them. To change a setting later, edit the folder's files and run the same lines again.

[The kustomization](../../../deploy/blueprints/agentic-testing/chart/kustomization.yaml) and [its values](../../../deploy/blueprints/agentic-testing/chart/values.yaml) set:

- **The model server:** the UI points at the key sidecar, `http://127.0.0.1:13309`, which adds bob's key to every request, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. The UI holds no key.
- **The UI's image,** `l8s-bp-agentic-testing:0.5.4`, which step 3 builds: `python:3.13-slim`, by digest, with `imagePullPolicy: Never`, so Kubernetes never pulls it, and with the packages the chart installs from PyPI as it starts, pinned by hash, and Debian's updates. It has no pip, whose vendored setuptools 70.3.0 Trivy flags. It has Pillow 13.0.0, which fixes critical vulnerabilities in the 12.3.0 that Streamlit 1.61.0 asks for.
- **A start command without `pip install`.** The chart's runs it first, for the packages the image already holds. The kustomization starts the UI alone.
- **The browser's image,** Playwright's MCP server, by digest. The chart names both images by tag alone.
- **No usage statistics:** `STREAMLIT_BROWSER_GATHER_USAGE_STATS=false`, so the page sends none from your browser.
- **The UI's wait on the browser's server:** `ui.sseReadTimeout`, 900 seconds, the gateway's 300 seconds' wait for a slot and 600 for the answer, in place of 120. The UI holds one connection to Playwright's MCP server through a scenario, and its first browser step comes after the model's first answer. On a runner's 4 cores, that answer's prompt alone took 122 seconds, the connection closed with `Error in sse_reader`, and the browser opened no page.
- **Probes for the browser's server,** which the chart has none of: it gets traffic once its port answers, and restarts after its port misses 3 checks 20 seconds apart.
- **Memory:** 256 MiB requested for the UI, and 1 GiB at most, and 512 MiB for the browser, and 2 GiB at most, each with a tenth of a CPU, in place of the chart's 2 GiB and a CPU each. Their peaks under [Measured](#measured) were 164 MiB and 456 MiB.

## Run a test

Forward the UI's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-agentic-testing-at-ui 8501:8501 >/dev/null &
```

Open `http://localhost:8501`. The box holds AMD's two scenarios, on Wikipedia's AMD page. Press **Run Tests**. The page shows each step as it runs, then each scenario's verdict and the pytest module.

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

## What stays outside Lemonnetes

- **The internet:** any HTTPS site, from the browser's pod and the UI's, as [It needs the internet](#it-needs-the-internet) says.
- **Who uses it:** the app has no sign-in. Anyone who reaches its port runs tests as bob, and sends the browser anywhere. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it. Stop the port-forward when you're done.
- **The verdicts:** the model's own. Check them against the steps the log shows.
- **The scenarios, logs, and pytest module:** in the UI's memory, with no volume, so a restart of its pod loses them. Copy the pytest module out.

## Measured

On kind on the CPU, on a 32-core host shared with other work, with an engine of Qwen3-4B-Instruct-2507 for keys with no tags, at `engineParallel` 1 and a `ctxSize` of 32,768, with bob's key, the shell's scenario above, on Wikipedia's live pages:

- **Time:** 50 seconds, from the request to the pytest module.
- **Requests:** 3 from bob's key, one at a time: 2 steps, of 3,636 and 7,691 tokens, and one for the pytest module, of 580. In an earlier run, the scenario took 5 steps, the longest of 8,661 tokens.
- **The verdicts:** `PASS` both times, though the browser opened only the AMD page, as [Models](#models) says.
- **Memory:** at most 164 MiB in the UI's container, 456 MiB in the browser's, and 20 MiB in the key sidecar, sampled every 10 seconds.
- **The image:** step 3 under [Install it](#install-it).

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint).
