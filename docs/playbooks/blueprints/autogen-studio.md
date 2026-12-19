# AutoGen Studio

[AutoGen Studio](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/autogen-studio) is Microsoft's no-code studio for teams of AutoGen agents, version 0.4.2.2, for people who build agents. You build a team from agents, models, tools, and stop rules in the browser, give it a task, and watch the agents work; AMD adds a gallery of ready teams, from an assistant with a calculator to a deep-research team.

Checked with its chart 0.5.9, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that calls tools,** for AMD's teams: Qwen3-VL-8B-Instruct-GGUF, from the [catalog](../models.md#declare-models), AMD's own choice for Radeon GPUs. Name it in `llm.model` in [values.yaml](../../../deploy/blueprints/autogen-studio/chart/values.yaml): the start script writes it into each model of AMD's gallery. CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.
- **For a model you add in the studio yourself:** the base URL `http://127.0.0.1:13309/v1`, the key sidecar's, and any key, which the sidecar replaces with bob's.
- **An image you build,** with Docker, as [Build a blueprint's image](README.md#build-a-blueprints-image) says.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/autogen-studio/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-studio
   ```

   ```powershell
   $ns = "bp-studio"
   ```

2. Download the blueprint's chart beside its kustomization, check its SHA-256, and unpack it:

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

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/autogen-studio/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then [load it into your cluster](README.md#build-a-blueprints-image):

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-autogen-studio.tar,rewrite-timestamp=true,name=l8s-bp-autogen-studio:0.5.9 deploy/blueprints/autogen-studio/image
   tar -xOf l8s-bp-autogen-studio.tar index.json | jq -e '.manifests[0].digest == "sha256:2743c013ec01df3812cd5ab44068e5acfcae808e7d4ecc3d520b46bba431c1e9"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-autogen-studio.tar,rewrite-timestamp=true,name=l8s-bp-autogen-studio:0.5.9 deploy/blueprints/autogen-studio/image
   if ((tar -xOf l8s-bp-autogen-studio.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:2743c013ec01df3812cd5ab44068e5acfcae808e7d4ecc3d520b46bba431c1e9") { throw "l8s-bp-autogen-studio.tar isn't the image this playbook names" }
   ```

4. Install it, and wait for it. The same lines run in either shell:

   ```bash
   kubectl kustomize --enable-helm deploy/blueprints/autogen-studio -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/aimsb-autogenstudio-ag --timeout=15m
   ```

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

**What you should see:** on kind on the CPU, with an engine of Qwen3-4B-Instruct-2507 for keys with no tags, at `engineParallel` 1 and a `ctxSize` of 32,768, each of 10 runs took 3 to 5 seconds. The model's first call named the operator `multiply` 6 times and `乘` 4 times, which the calculator refuses, then `*`, and all 10 answered 7,006,652. Asked for `1234 times 5678` instead, its first call named `times` in 4 of 10 runs, and none of those 4 got 7,006,652 from the calculator.

## How it's wired

Each agent's turn is a request, through the [key sidecar](README.md#point-a-blueprint-at-the-gateway), with the task, the conversation so far, and the agent's tools.

- **One user for everyone:** AutoGen Studio has no sign-in here, so everyone who reaches its port shares its teams and sessions.
- **Other pages on localhost:** its API answers pages at `http://localhost:8000`, `:8001`, and `:8081`, and `http://127.0.0.1:8000`, by its CORS settings. While the port-forward runs, another app you serve at one of those addresses can use it. Stop the port-forward when you're done.
- **Code the model writes:** the gallery's Python tool runs it in AutoGen Studio's own container, as user 1000, in `/app/.coding`, with the pod's access: no internet, but the namespace, the gateway, and DNS. It's contained by Kubernetes, not sandboxed.
- **The internet:** none, so the web-browsing and deep-research teams, and the webpage, Bing, and Google tools, can't reach the web.
- **The teams, sessions, and messages:** in AutoGen Studio's database in `/app`, with no volume, so a restart of its pod loses them.

[The blueprint's folder](../../../deploy/blueprints/autogen-studio) sets, in [chart/values.yaml](../../../deploy/blueprints/autogen-studio/chart/values.yaml) and [chart/kustomization.yaml](../../../deploy/blueprints/autogen-studio/chart/kustomization.yaml):

- **The image,** `l8s-bp-autogen-studio:0.5.9`, which step 3 builds: `python:3.12-slim-bookworm`, by digest, in place of the chart's larger `python:3.12-bookworm` by tag. It holds what the chart's start script installs as root, pinned by hash, with Playwright's Chromium, and drops pip, which Trivy flags.
- **A start script without the installs.** The chart's script runs `apt-get`, `pip install`, and `playwright install` first, which fail as user 1000. The kustomization keeps the rest, which needs `llm.model`.
- **Memory:** 512 MiB requested, and 2 GiB at most, with a tenth of a CPU, in place of the chart's 2 GiB and a CPU. Its peak on kind was 312 MiB.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
