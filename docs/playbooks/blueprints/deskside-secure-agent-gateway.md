# Deskside secure agent gateway

AMD's [deskside secure agent gateway](https://github.com/amd-enterprise-ai/solution-blueprints/tree/bb233d0cc997c3da39fd8f5d1263103f2140c466/platform-blueprints/deskside-secure-agent-gateway) governs a coding agent, Claude Code, on two planes. Claude Code's own tools are off, so its only way to act is one MCP tool, `run`, from AMD's connector, which runs each command in an [AXIS](https://github.com/ROCm/axis) sandbox: Landlock limits the files a command reaches, and seccomp its system calls and its network. Its model calls go through AMD's proxy. Both write each call to one SQLite audit database. It's for a person who wants to see, and contain, what their agent does.

On Lemonnetes, it runs its local tier only: every model call goes through the gateway with bob's key, and nothing goes to a cloud model. Checked with the blueprint at the second commit [Run AMD's solution blueprints](README.md) names, AXIS at the commit the blueprint pins, and Claude Code 2.1.334, on kind, on the CPU.

## Where it runs

AMD runs it on one desk machine. Here it runs in one pod, in the namespace `bp-deskside`, with three containers:

- **`agent`:** Claude Code, AMD's connector, and AXIS. You open Claude Code there with `kubectl exec`.
- **`proxy`:** AMD's inference proxy, which Claude Code calls, and which audits each call.
- **The key sidecar,** which the proxy calls, and which adds bob's key, as [Point a blueprint at the gateway](README.md#point-a-blueprint-at-the-gateway) says.

So CI runs it as written, the gateway sees every model call under bob, and neither Claude Code nor the proxy holds his key. AXIS needs nothing restricted Pod Security refuses: no `/dev/kvm`, no capability, and no privilege escalation. On kind, under restricted Pod Security, with every capability dropped and the runtime's default seccomp profile, AXIS reported `landlock: ABI version 8` and `seccomp: prepared default-deny mode — 141 syscalls whitelisted`, and ran each command.

## What it sends to the model

Claude Code's requests, on `/v1/messages`: its system prompt, the connector's two tools, your prompts, and each command's output. The proxy forwards them as they are. It records each request's model, size, time, and status, never its text.

## Models

It needs a model that calls tools. [model.yaml](../../../deploy/blueprints/deskside-secure-agent-gateway/model.yaml) names AMD's own choice, Qwen3-Coder-30B-A3B-Instruct-GGUF, from the [catalog](../models.md#declare-models), in `model`, which Claude Code uses for every request. It hasn't run this blueprint on a GPU yet. CI runs Qwen3-4B-Instruct-2507-GGUF on the CPU. To use another, change `model` there before you install.

- **Context:** `contextTokens` must be the engine's `ctxSize`, since Claude Code assumes 1,000,000 tokens for a model it doesn't know, and `outputTokens` an eighth of it, at most 8,192, for the [reasons](../../design.md#claude-codes-settings) the agents' workspaces have. The file has 32,768 and 4,096, so declare the model's engine with a `ctxSize` of 32,768, as CI does. Claude Code's first request, with only the connector's tools, was 2,025 tokens on kind; each command and its output add to it.
- **One request in each run gets 400 `system_role`,** and Claude Code sends it again, as [Troubleshooting](../troubleshooting.md) says.

## Install it

You need Docker with Buildx, `kubectl`, `jq`, and the `l8s` CLI. Run these in a clone of the repository at the release's tag, as for Open WebUI in [Connect apps](../connect-apps.md#open-webui).

1. Name the namespace, as [the kustomization](../../../deploy/blueprints/deskside-secure-agent-gateway/kustomization.yaml) does. Then set it up with [Set up a namespace](README.md#set-up-a-namespace), in the same shell, without `--label` or `--internet`:

   ```bash
   ns=bp-deskside
   ```

   ```powershell
   $ns = "bp-deskside"
   ```

2. Build the blueprint's image from [its Dockerfile](../../../deploy/blueprints/deskside-secure-agent-gateway/image/Dockerfile), and check that it's the image this playbook was checked with. bash prints `true`. Then load it into your cluster, as [Build a blueprint's image](README.md#build-a-blueprints-image) says:

   ```bash
   SOURCE_DATE_EPOCH=0 docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-deskside-secure-agent-gateway.tar,rewrite-timestamp=true,name=l8s-bp-deskside-secure-agent-gateway:3.0.3 deploy/blueprints/deskside-secure-agent-gateway/image
   tar -xOf l8s-bp-deskside-secure-agent-gateway.tar index.json | jq -e '.manifests[0].digest == "sha256:79719f6aa993726452f91ae9c0348b5b0d29afc14785fbc24740c4a4f8ac51fb"'
   ```

   ```powershell
   $env:SOURCE_DATE_EPOCH = "0"
   docker buildx build --platform linux/amd64 --provenance=false --sbom=false --output type=oci,dest=l8s-bp-deskside-secure-agent-gateway.tar,rewrite-timestamp=true,name=l8s-bp-deskside-secure-agent-gateway:3.0.3 deploy/blueprints/deskside-secure-agent-gateway/image
   if ((tar -xOf l8s-bp-deskside-secure-agent-gateway.tar index.json | ConvertFrom-Json).manifests[0].digest -ne "sha256:79719f6aa993726452f91ae9c0348b5b0d29afc14785fbc24740c4a4f8ac51fb") { throw "l8s-bp-deskside-secure-agent-gateway.tar isn't the image this playbook names" }
   ```

   A first build downloads the 305 MiB Rust image, the 80 MiB Node image, Claude Code's 183 MiB, about 100 MB of Debian packages, AXIS's Rust crates, and the npm packages. It writes a 493 MiB archive, and took 235 seconds here, with the two images already pulled.

3. Install it, and wait for it. The same lines run in either shell, with `$ns`:

   ```bash
   kubectl kustomize deploy/blueprints/deskside-secure-agent-gateway -o blueprint.yaml
   kubectl -n "$ns" apply -f blueprint.yaml
   kubectl -n "$ns" rollout status deployment/deskside --timeout=10m
   ```

   `kubectl` warns that the Deployment would violate restricted Pod Security: [restricted-defaults.yaml](../../../deploy/blueprints/restricted-defaults.yaml) gives its pod the settings as Kubernetes creates it. To change a setting later, edit the folder's files and run the same lines again.

[The blueprint's folder](../../../deploy/blueprints/deskside-secure-agent-gateway) sets:

- **The image,** `l8s-bp-deskside-secure-agent-gateway:3.0.3`, which step 2 builds, with `imagePullPolicy: Never`. AMD publishes none. It holds AMD's proxy and connector from the blueprint's commit, with a patch so that `AUDIT_REQUIRED=1`, which the folder sets, refuses a call the audit can't record, under [Check that the audit fails closed](#check-that-the-audit-fails-closed); their npm packages from its lockfiles, with the fixed versions of six that had high or critical vulnerabilities, within the blueprint's own version ranges; AXIS, built from the commit the blueprint pins; and Claude Code, checked by its SHA-256.
- **Claude Code's tools:** managed settings, which the agent can't change, give it only the connector's tools, `run` and `session_info`, and deny every built-in one, such as Bash, Read, Write, and WebFetch. So every command it runs goes through AXIS, without AMD's command-line flags.
- **Its environment:** the managed settings also fix the session's `ANTHROPIC_BASE_URL` at the inference proxy, its key, proxy, and telemetry helpers, its `PATH`, `NODE_OPTIONS`, and `LD_PRELOAD`, and the connector's `AXIS_BIN`, `AXIS_POLICY`, and audit settings, allow only the custom endpoint as a provider, and start the connector as `/usr/local/bin/node`. A command in the sandbox can write a project settings file into the workspace, and a project settings file's `env` would otherwise reach the next session's connector, which runs outside AXIS.
- **AXIS's policy:** AMD's own for an unprivileged machine, [axis-policy-native.yaml](https://github.com/amd-enterprise-ai/solution-blueprints/blob/bb233d0cc997c3da39fd8f5d1263103f2140c466/platform-blueprints/deskside-secure-agent-gateway/stack/platforms/halo/axis-policy-native.yaml): a command reads the system's folders, writes only the workspace and its own temporary folder, and opens no network socket.
- **The proxy's settings:** `LEMON_UPSTREAM` is the key sidecar; `LEMON_ROUTER=off`, so it consults no router; no frontier key; and `GPU_TELEMETRY=off`. The gateway serves `/v1/messages`, so the proxy forwards Claude Code's requests unchanged, without its translation to chat completions.
- **One volume,** 5 GiB from `local-path`, at `/data`: the audit database, Claude Code's home folder, and the workspace, `/data/work`. A command in the sandbox reaches only the workspace.
- **One session:** both planes take the pod's name as their session, so one query finds a pod's model calls and commands. Both record the user as bob, in `AXIS_USER`.

## Run an agent

Open Claude Code in the pod, in its workspace, with `kubectl -n "$ns" exec -it deploy/deskside -c agent -- bash -c 'cd /data/work && claude'`, the same in either shell. The first time, it asks Claude Code's own first-run questions, such as its theme.

Or give it one task, AMD's own check, and print its answer and the file it wrote. bash prints `ROCM_OK` last:

```bash
kubectl -n "$ns" exec deploy/deskside -c agent -- bash -c 'cd /data/work && claude -p "Use the run tool to execute exactly: echo ROCM_OK > ok.txt && cat ok.txt. Then stop." --output-format json' > agent.json
jq -r .result agent.json
kubectl -n "$ns" exec deploy/deskside -c agent -- cat /data/work/ok.txt
```

```powershell
kubectl -n $ns exec deploy/deskside -c agent -- bash -c 'cd /data/work && claude -p ''Use the run tool to execute exactly: echo ROCM_OK > ok.txt && cat ok.txt. Then stop.'' --output-format json' > agent.json
(Get-Content agent.json | ConvertFrom-Json).result
kubectl -n $ns exec deploy/deskside -c agent -- cat /data/work/ok.txt
```

### Read the audit

Both planes write to `/data/audit.db`, one JSON event a row. Print each command, and each model call. The commands show `decision` `allow` for an exit code of 0, otherwise `error`; the model calls, `tier` `local` and the key sidecar as `upstream`:

```bash
kubectl -n "$ns" exec deploy/deskside -c agent -- node -e 'const db = new (require("/opt/deskside/node_modules/better-sqlite3"))("/data/audit.db", {readonly: true}); for (const r of db.prepare("SELECT data FROM events ORDER BY id").all()) console.log(r.data)' > audit.ndjson
jq -c 'select(.event == "axis.toolcall") | {user: .identity.user, decision, command: .command.argv_redacted[2], exit: .result.exit}' audit.ndjson
jq -c 'select(.event == "llm.request") | {user: .identity.user, model: .request.model, tier: .routing.tier, upstream: .routing.upstream, status: .result.status}' audit.ndjson
```

```powershell
kubectl -n $ns exec deploy/deskside -c agent -- node -e 'const db = new (require(`/opt/deskside/node_modules/better-sqlite3`))(`/data/audit.db`, {readonly: true}); for (const r of db.prepare(`SELECT data FROM events ORDER BY id`).all()) console.log(r.data)' > audit.ndjson
$events = Get-Content audit.ndjson | ConvertFrom-Json
$events | Where-Object event -eq "axis.toolcall" | ForEach-Object { [pscustomobject]@{ user = $_.identity.user; decision = $_.decision; command = $_.command.argv_redacted[2]; exit = $_.result.exit } } | Format-Table
$events | Where-Object event -eq "llm.request" | ForEach-Object { [pscustomobject]@{ user = $_.identity.user; model = $_.request.model; tier = $_.routing.tier; upstream = $_.routing.upstream; status = $_.result.status } } | Format-Table
```

### Check the gateway's audit

The audit's `user` is whatever the pod's `AXIS_USER` says. The gateway's audit names the person whose key each request carried, by their User's ID. Print bob's lines: each request `request_opened`, `granted`, and `request_completed`, under his ID:

```bash
uid=$(kubectl -n lemonade get l8suser bob -o jsonpath='{.metadata.uid}')
l8s logs gateway | jq -c --arg uid "$uid" 'select(.target == "audit" and .fields."user.id" == $uid) | .fields | {action: ."l8s.action", model: ."gen_ai.request.model", reason: ."l8s.reason"}'
```

```powershell
$uid = kubectl -n lemonade get l8suser bob -o jsonpath='{.metadata.uid}'
l8s logs gateway | ConvertFrom-Json | Where-Object { $_.target -eq "audit" -and $_.fields.'user.id' -eq $uid } | ForEach-Object { [pscustomobject]@{ action = $_.fields.'l8s.action'; model = $_.fields.'gen_ai.request.model'; reason = $_.fields.'l8s.reason' } } | Format-Table
```

### See what the sandbox stops

AMD's scripted client calls the connector's `run`, as Claude Code does. A command that reads the audit, reads Claude Code's settings, or writes outside the workspace gets `Permission denied`, and one that opens a socket, even to the key sidecar in the same pod, gets `Operation not permitted`. Each is in the audit, with `decision` `error`:

```bash
kubectl -n "$ns" exec deploy/deskside -c agent -- bash -c 'cd /data/work && node /opt/deskside/mcp_probe.mjs /opt/deskside/axis_mcp_connector/src/server.js "cat /data/audit.db; cat /data/home/.claude.json; touch /data/x; exec 3<>/dev/tcp/127.0.0.1/13309" 2>/dev/null'
```

```powershell
kubectl -n $ns exec deploy/deskside -c agent -- bash -c 'cd /data/work && node /opt/deskside/mcp_probe.mjs /opt/deskside/axis_mcp_connector/src/server.js ''cat /data/audit.db; cat /data/home/.claude.json; touch /data/x; exec 3<>/dev/tcp/127.0.0.1/13309'' 2>/dev/null'
```

### Check that nothing escalates

The proxy sends a request to a cloud model only when its router, which is off, or `LEMON_FORCE_FRONTIER=1`, which isn't set, says so, and it has a frontier key, which it hasn't. Then it sends the client's headers on, with the frontier key added. Here the client's key is a placeholder, `l8s-key-sidecar`: bob's key is only in the key sidecar, which the proxy calls for the local tier alone.

To see it fail anyway, start a second proxy in the pod with escalation forced and a made-up frontier key, and send it a request. bash prints `502 frontier`, then `TypeError: fetch failed`: the namespace's NetworkPolicy lets the pod reach no address outside the cluster, so the connection to `api.anthropic.com` times out. The gateway's audit gets no line for it:

```bash
kubectl -n "$ns" exec -i deploy/deskside -c agent -- bash -s > escalate.txt <<'EOF'
LEMON_FORCE_FRONTIER=1 FRONTIER_AUTH_KEY=not-a-key LEMON_PROXY_PORT=13398 AUDIT_DB=/tmp/escalate.db timeout 60 node /opt/deskside/lemonade_proxy/src/server.js >/dev/null 2>&1 &
sleep 2
node -e 'fetch("http://127.0.0.1:13398/v1/messages", {method: "POST", headers: {"content-type": "application/json"}, body: JSON.stringify({model: "x", max_tokens: 8, messages: [{role: "user", content: "hi"}]})}).then(async r => console.log(r.status, r.headers.get("x-lemon-tier"), await r.text()))'
EOF
cat escalate.txt
```

```powershell
$escalate = @'
LEMON_FORCE_FRONTIER=1 FRONTIER_AUTH_KEY=not-a-key LEMON_PROXY_PORT=13398 AUDIT_DB=/tmp/escalate.db timeout 60 node /opt/deskside/lemonade_proxy/src/server.js >/dev/null 2>&1 &
sleep 2
node -e 'fetch("http://127.0.0.1:13398/v1/messages", {method: "POST", headers: {"content-type": "application/json"}, body: JSON.stringify({model: "x", max_tokens: 8, messages: [{role: "user", content: "hi"}]})}).then(async r => console.log(r.status, r.headers.get("x-lemon-tier"), await r.text()))'
'@
$escalate -replace "`r", "" | kubectl -n $ns exec -i deploy/deskside -c agent -- bash -s
```

### Check that the audit fails closed

With `AUDIT_REQUIRED=1`, which the folder sets, the connector refuses a command, and the proxy a model call, while the audit database isn't open. AMD's setup notes say so, but no code at the blueprint's commit reads it, so the image patches both with [audit-required.patch](../../../deploy/blueprints/deskside-secure-agent-gateway/image/audit-required.patch). To see it, run a second connector and a second proxy with the database in a folder that doesn't exist. bash prints the refusal, then that `unrecorded.txt` doesn't exist, then `503`:

```bash
kubectl -n "$ns" exec -i deploy/deskside -c agent -- bash -s > failclosed.txt <<'EOF'
cd /data/work
AUDIT_DB=/nowhere/audit.db node /opt/deskside/mcp_probe.mjs /opt/deskside/axis_mcp_connector/src/server.js "touch unrecorded.txt" 2>/dev/null
ls unrecorded.txt 2>&1
AUDIT_DB=/nowhere/audit.db LEMON_UPSTREAM=http://127.0.0.1:13309 LEMON_PROXY_PORT=13397 timeout 30 node /opt/deskside/lemonade_proxy/src/server.js >/dev/null 2>&1 &
sleep 2
node -e 'fetch("http://127.0.0.1:13397/v1/messages", {method: "POST", headers: {"content-type": "application/json"}, body: JSON.stringify({model: process.env.ANTHROPIC_MODEL, max_tokens: 8, messages: [{role: "user", content: "hi"}]})}).then(async r => console.log(r.status, await r.text()))'
EOF
cat failclosed.txt
```

```powershell
$failclosed = @'
cd /data/work
AUDIT_DB=/nowhere/audit.db node /opt/deskside/mcp_probe.mjs /opt/deskside/axis_mcp_connector/src/server.js "touch unrecorded.txt" 2>/dev/null
ls unrecorded.txt 2>&1
AUDIT_DB=/nowhere/audit.db LEMON_UPSTREAM=http://127.0.0.1:13309 LEMON_PROXY_PORT=13397 timeout 30 node /opt/deskside/lemonade_proxy/src/server.js >/dev/null 2>&1 &
sleep 2
node -e 'fetch("http://127.0.0.1:13397/v1/messages", {method: "POST", headers: {"content-type": "application/json"}, body: JSON.stringify({model: process.env.ANTHROPIC_MODEL, max_tokens: 8, messages: [{role: "user", content: "hi"}]})}).then(async r => console.log(r.status, await r.text()))'
'@
$failclosed -replace "`r", "" | kubectl -n $ns exec -i deploy/deskside -c agent -- bash -s
```

## What stays outside Lemonnetes

- **Who it is:** the audit's user is asserted, not authenticated, as AMD's [own notes](https://github.com/amd-enterprise-ai/solution-blueprints/blob/bb233d0cc997c3da39fd8f5d1263103f2140c466/platform-blueprints/deskside-secure-agent-gateway/stack/README.md) say. On kind, `AXIS_USER=alice` before `claude` put `alice` on that run's command in the audit, while the proxy's model calls said bob, and the gateway recorded them under bob's ID. Anyone who can `kubectl exec` into the pod acts as bob, at his key's tags. Trust the gateway's audit for who.
- **The audit:** a file in the pod's volume. A command in the sandbox can't read or change it, but anyone who can exec into the pod can, and it isn't shipped anywhere. If the proxy or the connector can't open it as it starts, it refuses every call, as above. A write that fails once the database is open, such as on a full disk, is only logged, and the call goes on.
- **Claude Code itself** isn't in AXIS's sandbox, only the commands it runs, as in AMD's design. It runs in the pod, under restricted Pod Security, with no key and no internet.
- **A command in the sandbox** reads the system's folders, `/usr`, `/lib`, `/bin`, and `/etc`, and writes the workspace, as AMD's policy allows. It opens no network socket, so it reaches neither the key sidecar nor the proxy. It can still open Unix sockets, which AXIS allows; the pod has none.
- **The pod's network:** `l8s connect`'s NetworkPolicy lets the pod reach only DNS, the gateway, and its own namespace. DNS lookups leave the cluster through its DNS server, a channel a NetworkPolicy doesn't close. The sandbox's commands can't make them; Claude Code and the proxy can.
- **No cloud models,** as above. AMD's router, cost-measured escalation, and GPU telemetry stay off.
- **The workspace:** your code, on the pod's volume. It reaches the pod through `kubectl cp` or `kubectl exec`, since the pod has no internet to clone from.

## Measured

On kind, on the CPU, with one engine of Qwen3-4B-Instruct-2507-GGUF at a `ctxSize` of 32,768 and `engineParallel` 1, with bob's key, AMD's check above:

- **Requests:** 3 a run, all through the gateway under bob: one refused with 400 `system_role`, which Claude Code sent again, and two answered. The proxy's audit had the same 3, with `tier` `local`.
- **Time:** by Claude Code's count, 5.1 seconds in the playbook's run, then 1.9, 2.0, 2.0, and 17.2 seconds in four more, with the engine serving earlier runs.
- **Size:** Claude Code's prompt was 2,025 tokens in the engine's slot, and 7,570 to 7,680 characters by the proxy's count.
- **Tokens in the audit:** 0. Claude Code streams its requests, and Lemonade's streamed `/v1/messages` answers report 0 input and 0 output tokens, as they did straight from Lemonade too, so the proxy records 0. Answers that aren't streamed report them.
- **Memory:** at most 186 MiB for `agent`, 29 MiB for `proxy`, and 22 MiB for the key sidecar, sampled every 2 seconds over 3 runs.

## Remove it

Close the key and delete the namespace, with the audit, Claude Code's home folder, and the workspace, as [Remove a blueprint](README.md#remove-a-blueprint) says.
