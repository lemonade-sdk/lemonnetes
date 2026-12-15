# AutoGen Studio

[AutoGen Studio](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/solution-blueprints/autogen-studio) is Microsoft's no-code studio for teams of AutoGen agents, version 0.4.2.2. It's for people who build agents. A person builds a team from agents, models, tools, and rules for when to stop, in the browser, then gives it a task in the playground and watches the agents work. AMD's blueprint adds a gallery of ready teams: one assistant with a calculator, a team that picks who speaks next, a web-browsing team, and a deep-research team.

Checked with its chart 0.5.9, from the commit [Run AMD's solution blueprints](README.md) names.

## What it sends to the model

Every call goes through the gateway, with the key's person and tags. What a team sends depends on the team: each agent's turn is a request with the task, the conversation so far, and the agent's tools. The teams, sessions, and every message stay in AutoGen Studio's database, in its pod.

## Models

TODO

## Install it

TODO

## Run a team

TODO: the port-forward and the page's steps.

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
        await ws.send(json.dumps({"type": "start", "task": "What is 1234 times 5678? Use the calculator.", "team_config": team}))
        async for raw in ws:
            messages.append(json.loads(raw))
            if messages[-1]["type"] in ("result", "completion", "error"):
                return
asyncio.run(main())
json.dump({"run": call(f"/runs/{run}"), "messages": messages}, sys.stdout)
EOF
jq -c '.messages[] | select(.type == "message") | {source: .data.source, type: .data.type, content: .data.content}' team.json
```

TODO: the PowerShell lines, run with pwsh.

## What stays outside Lemonnetes

TODO

## Measured

TODO

## Remove it

Close the key and delete the namespace with [Remove a blueprint](README.md#remove-a-blueprint).
