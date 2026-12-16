# Agentic testing

[Agentic testing](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/agentic-testing) tests a website from plain-language scenarios. It's for people who test web apps. A person writes scenarios in Gherkin, each with a `When` and a `Then`, such as "When I type Ryzen into the search field, Then the URL contains /wiki/Ryzen". For each scenario, the model drives a headless Chromium through Playwright's MCP server, a tool call at a time, and says whether it passed. Then the model writes a pytest module from the scenarios that finished, to run in CI.

Checked with its chart 0.5.4, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags, one at a time:

- one request per step of each scenario, at most 20 per scenario, each with Playwright's tools and the whole scenario so far: the steps, the model's tool calls, and what each returned, such as the page's accessibility tree, up to 15,000 characters each;
- one request for the pytest module, with each finished scenario's steps and the Playwright code it ran.

So the tested pages' text reaches the model. The scenarios, logs, and pytest module stay in the UI's pod.

## It reaches the internet, through the browser alone

The browser opens the sites the scenarios name, so its pod, and only its pod, reaches the internet over HTTPS, by [playwright-internet.yaml](../../../deploy/blueprints/agentic-testing/chart/playwright-internet.yaml). The namespace is connected without `--internet`, so the UI, which holds the key's answers, reaches only DNS, the gateway, and its own namespace.

The model chooses each URL the browser opens, so a page the model reads, or a scenario, can send what the model has seen to any website. Connect it at the empty label, without `--label`, and test sites that may see what the model sees.

## Models

It needs a chat model that calls tools: Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/agentic-testing/chart/values.yaml). CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.

- **Context:** each step's request carries the scenario so far. AMD's first Wikipedia scenario reached 8,724 tokens in 6 steps with Qwen3-4B-Instruct-2507, so 20 steps can pass 32,768. TODO: measure on kind and on a GPU, and name the `ctxSize`.
- **Small models can claim a pass:** in that run, Qwen3-4B-Instruct-2507 typed `Ryzen` into Wikipedia's search box, never submitted it, and answered `PASS`, citing `https://en.wikipedia.org/wiki/Ryzen`, a page the browser never opened. Read the log's `Page URL` lines, not the verdict alone.

## Install it

You need `kubectl`, Helm, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/agentic-testing/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell, without `--label`:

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

3. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/agentic-testing | kubectl -n "$ns" apply -f -
   kubectl -n "$ns" rollout status deployment/aimsb-agentic-testing-at-ui deployment/aimsb-agentic-testing-at-playwright-mcp --timeout=15m
   ```

   Run the first line again after any change to the kustomization or its values. It puts back anything changed by hand.

[The kustomization](../../../deploy/blueprints/agentic-testing/chart/kustomization.yaml) and [its values](../../../deploy/blueprints/agentic-testing/chart/values.yaml) set:

- **The model server:** the UI points at the key sidecar, `http://127.0.0.1:13309`, which adds bob's key to every request, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. The UI holds no key.
- **The UI's image,** Lemonnetes's [overlay](../../../deploy/blueprints/agentic-testing/image/Dockerfile) of `python:3.13-slim`, by digest, with the packages the chart installs from PyPI as it starts, pinned by hash. So the chart's `pip install` finds them all and downloads nothing. It has Pillow 13.0.0, which fixes critical vulnerabilities in the 12.3.0 that Streamlit 1.61.0 asks for.
- **The browser's image,** Playwright's MCP server, by digest. The chart names both by tag alone.
- **No usage statistics:** `STREAMLIT_BROWSER_GATHER_USAGE_STATS=false`, so the page sends none from your browser.
- **The browser's internet,** above.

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

TODO: the PowerShell lines, run with pwsh.

## What stays outside Lemonnetes

TODO

## Measured

TODO

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint).
