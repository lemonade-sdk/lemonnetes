# AutoGen Studio

[AutoGen Studio](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/autogen-studio) is Microsoft's no-code studio for teams of AutoGen agents, version 0.4.2.2. You build a team from agents, models, tools, and stop rules in the browser, give it a task, and watch the agents work. AMD adds a gallery of ready teams. Checked with its chart 0.5.9, from the commit [Run AMD's solution blueprints](README.md) names.

## What it needs

- **A chat model that calls tools:** Qwen3-VL-8B-Instruct-GGUF, AMD's own choice for Radeon GPUs, named in `llm.model` in [values.yaml](../../../deploy/blueprints/autogen-studio/chart/values.yaml), which the start script writes into each model of AMD's gallery. CI uses Qwen3-4B-Instruct-2507-GGUF on the CPU.
- **For a model you add in the studio yourself:** the base URL `http://127.0.0.1:13309/v1`, the key sidecar's, and any key.
- **Docker,** to build the image.

## Install it

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/autogen-studio/kustomization.yaml) does, then follow [Set up a namespace](README.md#set-up-a-namespace) in the same shell:

   ```bash
   ns=bp-studio
   ```

   ```powershell
   $ns = "bp-studio"
   ```

2. Download the blueprint's chart by its digest, and unpack it beside its kustomization. The same lines run in either shell:

   ```bash
   helm pull oci://registry-1.docker.io/amdenterpriseai/aimsb-autogenstudio@sha256:112d7c7d82b3afd16f06d6c7f28ce47fd1117072f0a7e40bcda85e4b7b2f31af -d deploy/blueprints/autogen-studio/chart
   tar -xzf deploy/blueprints/autogen-studio/chart/aimsb-autogenstudio@sha256-112d7c7d82b3afd16f06d6c7f28ce47fd1117072f0a7e40bcda85e4b7b2f31af.tgz -C deploy/blueprints/autogen-studio/chart
   ```

3. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/autogen-studio/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then [load it into your cluster](README.md#build-a-blueprints-image):

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-autogen-studio.tar,rewrite-timestamp=true,name=l8s-bp-autogen-studio:0.5.9 deploy/blueprints/autogen-studio/image
   tar -xOf l8s-bp-autogen-studio.tar index.json | jq -e '.manifests[0].digest == "sha256:4ee861b4aa72fae0ad1b43f4e6219d38422e5f74ceb02890c6ac816d81ed8113"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-autogen-studio.tar,rewrite-timestamp=true,name=l8s-bp-autogen-studio:0.5.9 deploy/blueprints/autogen-studio/image
   if ((tar -xOf l8s-bp-autogen-studio.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:4ee861b4aa72fae0ad1b43f4e6219d38422e5f74ceb02890c6ac816d81ed8113") { throw "l8s-bp-autogen-studio.tar isn't the image this playbook names" }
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

Open `http://localhost:8081`. **Gallery** holds AMD's teams, agents, models, and tools, **Team Builder** builds and edits teams, and **Playground** runs a team on a task and shows each agent's turn. Or run the gallery's first team, one assistant with a calculator, from the shell, through AutoGen Studio's own API in its pod, and print what each agent did:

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
for agent in team["config"]["participants"]:
    agent["config"]["model_client"]["config"].update(temperature=0, seed=42)
session = call("/sessions/", {"user_id": user, "name": "calculator"})["id"]
run = call("/runs/", {"session_id": session, "user_id": user})["run_id"]
messages = []
async def main():
    async with websockets.connect(f"ws://127.0.0.1:8081/api/ws/runs/{run}") as ws:
        await ws.send(json.dumps({"type": "start", "task": "Use the calculator with a=1234, b=5678, and operator *, then say the result.", "team_config": team}))
        async for raw in ws:
            messages.append(json.loads(raw))
            if messages[-1]["type"] in ("result", "completion", "error"):
                return
asyncio.run(main())
json.dump({"messages": messages}, sys.stdout)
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
for agent in team["config"]["participants"]:
    agent["config"]["model_client"]["config"].update(temperature=0, seed=42)
session = call("/sessions/", {"user_id": user, "name": "calculator"})["id"]
run = call("/runs/", {"session_id": session, "user_id": user})["run_id"]
messages = []
async def main():
    async with websockets.connect(f"ws://127.0.0.1:8081/api/ws/runs/{run}") as ws:
        await ws.send(json.dumps({"type": "start", "task": "Use the calculator with a=1234, b=5678, and operator *, then say the result.", "team_config": team}))
        async for raw in ws:
            messages.append(json.loads(raw))
            if messages[-1]["type"] in ("result", "completion", "error"):
                return
asyncio.run(main())
json.dump({"messages": messages}, sys.stdout)
'@
$team = $script | kubectl -n $ns exec -i deployment/aimsb-autogenstudio-ag -c aimsb-autogenstudio -- python3 - | ConvertFrom-Json
$team.messages | Where-Object type -eq "message" | ForEach-Object { $_.data | Select-Object source, type, content }
```

**What you should see:** the calculator's call with `*`, and the answer, 7,006,652, in 3 to 5 seconds with Qwen3-4B-Instruct-2507 on kind on the CPU. The task names the operator, which the calculator takes only as `+`, `-`, `*`, or `/`, and the agent's model answers at temperature 0 with a seed, so each run asks the same.

## How it's wired

Each agent's turn is a request through the [key sidecar](README.md#point-a-blueprint-at-the-gateway), with the task, the conversation so far, and the agent's tools.

- **One user for everyone:** AutoGen Studio has no sign-in here, so everyone who reaches its port shares its teams and sessions.
- **Other pages on localhost:** while the port-forward runs, an app you serve at `http://localhost:8000`, `:8001`, or `:8081`, or `http://127.0.0.1:8000`, can use its API. Stop the port-forward when you're done.
- **Code the model writes:** the gallery's Python tool runs it in AutoGen Studio's own container, as user 1000, in `/app/.coding`, with the pod's access: no internet, but the namespace, the gateway, and DNS. It's contained by Kubernetes, not sandboxed.
- **The internet:** none, so the web-browsing and deep-research teams, and the webpage, Bing, and Google tools, can't reach the web.
- **The teams, sessions, and messages:** in AutoGen Studio's database in `/app`, with no volume, so a restart of its pod loses them.

## Remove it

Follow [Remove a blueprint](README.md#remove-a-blueprint).
