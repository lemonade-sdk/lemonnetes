# AutoGen Studio

[AutoGen Studio](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/autogen-studio) is Microsoft's no-code studio for teams of AutoGen agents, version 0.4.2.2. It's for people who build agents. A person builds a team from agents, models, tools, and rules for when to stop, in the browser, then gives it a task in the playground and watches the agents work. AMD's blueprint adds a gallery of ready teams: one assistant with a calculator, a team that picks who speaks next, a web-browsing team, and a deep-research team.

Checked with its chart 0.5.9, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags. What a team sends depends on the team: each agent's turn is a request with the task, the conversation so far, and the agent's tools. The teams, sessions, and every message stay in AutoGen Studio's database, in its pod.

## Models

AMD's teams need a chat model that calls tools: Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/autogen-studio/chart/values.yaml): the start script writes it into each model of AMD's gallery. CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.

A model you add in the studio yourself needs the base URL `http://127.0.0.1:13309/v1`, the key sidecar's, and any key: the sidecar replaces it with bob's.

## Install it

You need `kubectl`, Helm, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/autogen-studio/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell:

   ```bash
   ns=bp-studio
   ```

   ```powershell
   $ns = "bp-studio"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it. bash prints `aimsb-autogenstudio-0.5.9.tgz: OK`:

   ```bash
   mkdir -p deploy/blueprints/autogen-studio/chart/charts
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-autogenstudio --version 0.5.9 -d deploy/blueprints/autogen-studio/chart/charts
   (cd deploy/blueprints/autogen-studio/chart/charts && echo "3a612ed14943ba25dc4834dd47bf0b2e6c2ec6e514382510ce9ed9bcad2b1b88  aimsb-autogenstudio-0.5.9.tgz" | sha256sum -c && tar -xzf aimsb-autogenstudio-0.5.9.tgz)
   ```

   ```powershell
   New-Item -ItemType Directory -Force deploy/blueprints/autogen-studio/chart/charts | Out-Null
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-autogenstudio --version 0.5.9 -d deploy/blueprints/autogen-studio/chart/charts
   if ((Get-FileHash deploy/blueprints/autogen-studio/chart/charts/aimsb-autogenstudio-0.5.9.tgz).Hash -ne "3a612ed14943ba25dc4834dd47bf0b2e6c2ec6e514382510ce9ed9bcad2b1b88") { throw "aimsb-autogenstudio-0.5.9.tgz doesn't match its SHA-256" }
   tar -xzf deploy/blueprints/autogen-studio/chart/charts/aimsb-autogenstudio-0.5.9.tgz -C deploy/blueprints/autogen-studio/chart/charts
   ```

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/autogen-studio/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then load it into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-autogen-studio.tar,rewrite-timestamp=true,name=l8s-bp-autogen-studio:0.5.9 deploy/blueprints/autogen-studio/image
   tar -xOf l8s-bp-autogen-studio.tar index.json | jq -e '.manifests[0].digest == "sha256:2743c013ec01df3812cd5ab44068e5acfcae808e7d4ecc3d520b46bba431c1e9"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-autogen-studio.tar,rewrite-timestamp=true,name=l8s-bp-autogen-studio:0.5.9 deploy/blueprints/autogen-studio/image
   if ((tar -xOf l8s-bp-autogen-studio.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:2743c013ec01df3812cd5ab44068e5acfcae808e7d4ecc3d520b46bba431c1e9") { throw "l8s-bp-autogen-studio.tar isn't the image this playbook names" }
   ```

   The first build downloads about 1.2 GiB: the 43 MiB `python:3.12-slim-bookworm`, Playwright's 886 MiB image for its Chromium, 216 MiB of Python packages, and 114 MB of Debian packages. It writes a 649 MiB archive, and took 2 minutes 41 seconds here.

4. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/autogen-studio -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-autogenstudio-ag --timeout=15m
   ```

   `kubectl` warns that the Deployment would violate restricted Pod Security: [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) gives its pod the settings as Kubernetes creates it. To change a setting later, edit the folder's files and run the same lines again.

[The blueprint's folder](../../../deploy/blueprints/autogen-studio) sets, in [chart/values.yaml](../../../deploy/blueprints/autogen-studio/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/autogen-studio/chart/kustomization.yaml):

- **The model server:** `llm.existingService`, the key sidecar's address, and the model, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says. `llm.apiKey` is a placeholder: the sidecar replaces it with bob's key. The chart writes the key it's given into each model of AMD's gallery, in AutoGen Studio's database, so the database holds only the placeholder.
- **The image,** `l8s-bp-autogen-studio:0.5.9`, which step 3 builds: `python:3.12-slim-bookworm`, by digest, without the compilers and kernel headers of the chart's `python:3.12-bookworm`, which nothing here runs, with what the chart's start script installs as root: `gettext-base`, the packages of its `requirements.txt`, pinned by hash, and Playwright's Chromium with the libraries it needs, but not pip, which AutoGen Studio doesn't run, and whose vendored setuptools 70.3.0 Trivy flags. `imagePullPolicy: Never`, so Kubernetes never pulls it: a node without it shows `ErrImageNeverPull`. The chart names `python:3.12-bookworm` by tag alone, and pulls it at every start.
- **Memory:** 512 MiB requested, and 2 GiB at most, with a tenth of a CPU, in place of the chart's 2 GiB and a CPU. The app's peak under [Measured](#measured) was 312 MiB; the code the model writes, and the browsing team's Chromium, run in the same container.
- **A start script without the installs.** The chart's script runs `apt-get`, `pip install`, and `playwright install` first, which fail as user 1000. The kustomization carries the rest of the script: make the database, add AMD's gallery, and start AutoGen Studio. It needs `llm.model`, so it never asks `/v1/models` for the first model.
- **The key sidecar** in AutoGen Studio's pod, through the label `l8s.lemonade-server.ai/key-sidecar`.

## Run a team

Forward AutoGen Studio's port. On Windows, run it in a second PowerShell window, without `>/dev/null &`:

```bash
kubectl -n "$ns" port-forward svc/aimsb-autogenstudio-ag 8081:8081 >/dev/null &
```

Open `http://localhost:8081`. **Gallery** holds AMD's teams, agents, models, and tools, **Team Builder** builds and edits teams, and **Playground** runs a team on a task and shows each agent's turn.

Or run the gallery's first team, one assistant with a calculator, from the shell, through AutoGen Studio's own API in its pod, and print what each agent did:

```bash
kubectl -n "$ns" exec -i deployment/aimsb-autogenstudio-ag -c aimsb-autogenstudio -- python3 - > team.json <<'EOF'
import asyncio, json, sys, urllib.request
import websockets
user = "guestuser@gmail.com"
api = "http://127.0.0.1:8081/api"
def call(path, body=None):
    request = urllib.request.Request(api + path, json.dumps(body).encode() if body else None, {"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(request))["data"]
team = next(g for g in call(f"/gallery/?user_id={user}") if g["id"] == 1)["config"]["components"]["teams"][0]
session = call("/sessions/", {"user_id": user, "name": "calculator"})["id"]
run = call("/runs/", {"session_id": session, "user_id": user})["run_id"]
messages = []
async def main():
    async with websockets.connect(f"ws://127.0.0.1:8081/api/ws/runs/{run}") as ws:
        await ws.send(json.dumps({"type": "start", "task": "What is 1234 * 5678? Use the calculator.", "team_config": team}))
        async for raw in ws:
            messages.append(json.loads(raw))
            if messages[-1]["type"] in ("result", "completion", "error"):
                return
asyncio.run(main())
json.dump({"run": call(f"/runs/{run}"), "messages": messages}, sys.stdout)
EOF
jq -c '.messages[] | select(.type == "message") | {source: .data.source, type: .data.type, content: .data.content}' team.json
```

```powershell
$script = @'
import asyncio, json, sys, urllib.request
import websockets
user = "guestuser@gmail.com"
api = "http://127.0.0.1:8081/api"
def call(path, body=None):
    request = urllib.request.Request(api + path, json.dumps(body).encode() if body else None, {"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(request))["data"]
team = next(g for g in call(f"/gallery/?user_id={user}") if g["id"] == 1)["config"]["components"]["teams"][0]
session = call("/sessions/", {"user_id": user, "name": "calculator"})["id"]
run = call("/runs/", {"session_id": session, "user_id": user})["run_id"]
messages = []
async def main():
    async with websockets.connect(f"ws://127.0.0.1:8081/api/ws/runs/{run}") as ws:
        await ws.send(json.dumps({"type": "start", "task": "What is 1234 * 5678? Use the calculator.", "team_config": team}))
        async for raw in ws:
            messages.append(json.loads(raw))
            if messages[-1]["type"] in ("result", "completion", "error"):
                return
asyncio.run(main())
json.dump({"run": call(f"/runs/{run}"), "messages": messages}, sys.stdout)
'@
$team = $script | kubectl -n $ns exec -i deployment/aimsb-autogenstudio-ag -c aimsb-autogenstudio -- python3 - | ConvertFrom-Json
$team.messages | Where-Object type -eq "message" | ForEach-Object { $_.data | Select-Object source, type, content }
```

## What stays outside Lemonnetes

- **Who uses it:** AutoGen Studio has no sign-in here, so everyone who reaches its port shares one user, with its teams and sessions, and sends requests as bob. [network-policy.yaml](../../../deploy/blueprints/network-policy.yaml) keeps other namespaces' pods out, but a port-forward bypasses it.
- **Web pages:** its API answers pages at `http://localhost:8000`, `:8001`, and `:8081`, and `http://127.0.0.1:8000`, by its CORS settings. While the port-forward runs, another app you serve at one of those addresses can use it. Stop the port-forward when you're done.
- **Code the model writes:** the gallery's Python tool runs it in AutoGen Studio's own pod, as user 1000, in `/app/.coding`, with the pod's access: no internet, but the namespace, the gateway, and DNS. It's contained by Kubernetes, not sandboxed.
- **The internet:** none. The pod's request to `https://www.bing.com`, the web surfer's start page, failed with `Network is unreachable`, so the gallery's web-browsing and deep-research teams, and its webpage, Bing, and Google tools, can't reach the web.
- **The teams, sessions, and messages:** in AutoGen Studio's database in `/app`, with no volume, so a restart of its pod loses them.

## Measured

On kind on the CPU, on a 32-core host shared with other work, with an engine of Qwen3-4B-Instruct-2507 for keys with no tags, at `engineParallel` 1 and a `ctxSize` of 32,768, with bob's key, the shell's team above:

- **Requests:** 4 from bob's key, one at a time, of 284 to 418 tokens, in a run that asked for `1234 times 5678`.
- **The calculator:** in 10 runs of the shell's team, the model's first call named the operator `multiply` 6 times and `乘` 4 times, which the calculator refuses, then `*`, and all 10 answered 7,006,652. Asked for `1234 times 5678` instead, its first call named `times` in 4 of 10 runs, and none of those 4 got 7,006,652 from the calculator.
- **Time:** 3 to 5 seconds a run, from `kubectl exec` to the result, in those 10 runs.
- **Memory:** at most 312 MiB in AutoGen Studio's container, and 17 MiB in the key sidecar, sampled every 10 seconds.
- **The image:** step 3 under [Install it](#install-it).

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint).
