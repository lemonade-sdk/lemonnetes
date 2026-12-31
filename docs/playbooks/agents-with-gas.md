# Govern an agent with GAS

[GAS](https://github.com/silogen/GAS), Silo AI's Governed Agentic Stack, runs a coding agent on one Linux host and treats it as untrusted: Claude Code runs in a Firecracker microVM with no network device, every tool call runs in an [AXIS](https://github.com/ROCm/axis) sandbox under a lease, and GAS records each call and model call in a hash-chained ledger. Lemonnetes serves the agent's models and tools: GAS sends its model calls to the gateway with a key, and offers the gateway's tools to the agent as its own. Each call then shows up twice: in GAS's ledger, as what the agent did, and in the gateway's audit, as which key used which engine.

This is a first step: GAS runs beside Lemonnetes on a host, as its own README installs it, for one person, in GAS's development profile. Lemonnetes's chart is to deploy GAS as part of Lemonnetes's agent hosting, with each session's microVM sized and scheduled beside engines and tools. Either way, a GAS-run agent uses the gateway's models and `/mcp` under its session's key and label, like any agent Lemonnetes hosts.

**Linux only.** GAS's Windows preview runs its microVM on the Windows Hypervisor Platform and expects Lemonade on `127.0.0.1:13305` or an Anthropic-compatible endpoint; it hasn't been tried with Lemonnetes.

## What you need

- **Lemonnetes,** installed as the [Quickstart](quickstart.md) does, with an engine whose `ctxSize` is at least 16384. Claude Code's first request is about 6,200 tokens, and a CPU engine gets 4,096 unless you [declare it](models.md#declare-a-model-in-a-values-file) with `ctxSize`. Leave its `tags` empty for a key without a label.
- **Tools on,** as [Give keys shared tools](shared-tools.md) says, for the code runner.
- **A Linux x86_64 host** that reaches the gateway, with what [GAS's install](https://github.com/silogen/GAS#install) asks for: read and write access to `/dev/kvm`, bubblewrap, git, curl, Python 3 with venv, gcc, make, and pkg-config. GAS's install needs no `sudo`; on Ubuntu 24.04, an administrator may need to let bubblewrap use user namespaces once, as its README says.
- **A key** for the person who runs the agent, here alice, from [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key).

## 1. Install GAS

Download and check a GAS release, v0.2.0 here, as its README's "Install a release" says, with `get-gas.sh --no-install`. Then, in the folder it unpacks, install it without the semantic router, DefenseClaw, and the background sampler service, which Lemonnetes doesn't need:

```bash
./install.sh --no-router --no-service --no-defenseclaw
source stack/platforms/halo/env.sh
```

`./install.sh --check` then lists the session microVM as `ok`, and Lemonade as `MISSING`: GAS looks for Lemonade on `127.0.0.1:13305`, and the next step points it at the gateway instead.

## 2. Point GAS at the gateway

GAS sends no key to Lemonade, so point its other model tier, the one it calls with a key, at the gateway's `/v1/messages`. With alice's key in `L8S_KEY`, in the shell that sourced GAS's `env.sh`:

```bash
eval "$(l8s env)"
export LEMON_FORCE_FRONTIER=1 FRONTIER_UPSTREAM="${OPENAI_BASE_URL%/v1}" FRONTIER_AUTH_HEADER=x-api-key FRONTIER_AUTH_KEY="$OPENAI_API_KEY" FRONTIER_MODEL=Qwen3-0.6B
export GAS_POLICY_ENGINES=amd
```

- **`FRONTIER_MODEL`** is the gateway's model name, as `l8s status` lists it.
- **`NODE_EXTRA_CA_CERTS`,** which `l8s env` sets, makes GAS trust the gateway's certificate. Without it, its calls fail with `DEPTH_ZERO_SELF_SIGNED_CERT`.
- **`GAS_POLICY_ENGINES=amd`** judges each tool call with GAS's own rules, since step 1 skipped DefenseClaw.

GAS's ledger records these calls with `tier=frontier`, though the gateway serves them on your engines.

## 3. Offer the gateway's tools

GAS takes other MCP servers in `GAS_MCP_SERVERS` and offers their tools to the agent, as `<server>__<tool>`, through its own sandbox and ledger. Add the gateway's `/mcp`, with the key in a file only you read:

```bash
(umask 077 && printf '[{"name":"l8s","url":"%s/mcp","headers":{"authorization":"Bearer %s"}}]\n' "${OPENAI_BASE_URL%/v1}" "$OPENAI_API_KEY" > l8s-mcp.json)
export GAS_MCP_SERVERS="$PWD/l8s-mcp.json" AXIS_ALLOWED_TOOLS=mcp__axis__run,mcp__axis__l8s__code-runner_run
```

`AXIS_ALLOWED_TOOLS` lets Claude Code call the code runner without asking; GAS's own `run` tool is the default.

These steps run GAS's development profile, which screens no tool results. In its production profile, GAS screens every tool result, and a result from a server it doesn't trust taints the session, which may then call only servers it trusts ([GAS's outside servers](https://github.com/silogen/GAS/blob/main/stack/gateway/outside_mcp.js)). So with the gateway's `/mcp` untrusted, an agent gets one code-runner call, and GAS refuses the next. Lemonnetes's chart sets this with `gas.taintScreening`:

- **`whenInternet`,** the default: `/mcp` is trusted when no tool that reaches the internet may serve the agent's key, as the gateway says for the key the pod holds: a key with tags, which the gateway never lets such a tool serve, or any key while tools are off. The pod asks as GAS starts and again each minute, and restarts GAS if the answer changes, as with a rotated key.
- **`always`:** `/mcp` stays untrusted, so a session gets one call.
- **`off`:** GAS screens nothing, in its development profile only.

## 4. Run a task

Start a session: GAS boots the microVM, starts Claude Code in it, and prints Claude Code's answer when it ends:

```bash
bash stack/platforms/halo/run_vm_gateway.sh --prompt "Call the tool mcp__axis__l8s__code-runner_run with language python and code print(6*7). Reply with what it printed."
```

It prints `outside MCP l8s: offering l8s__code-runner_run`, the microVM's `boot_ms`, and Claude Code's answer, with `42` in it. GAS's `env.sh` puts the ledger at `~/axis-audit.db`, in `AUDIT_DB`.

## 5. See the call in both records

In GAS's ledger, from GAS's folder:

```bash
node stack/scripts/audit_read.mjs --store sqlite --db "$AUDIT_DB" --format table
```

It lists the session's events: `axis.outside_tools` when GAS offered the code runner, an `llm.request` for each model call, and `axis.outside_call` when the agent called the code runner. In the gateway's audit, the same calls under alice's key:

```bash
l8s logs gateway | grep -E '"l8s.action":"(granted|tool_call)"'
```

Each model call has a `granted` line naming the engine's deployment, and the code runner's call a `tool_call` line with `gen_ai.tool.name` `code-runner`.

## Warm pods for agents (proof of concept)

The chart's `gas` block can also run GAS itself, a session pod per agent with GAS's own microVM. With `gas.pools`, it keeps pods warm, each started ahead with no key, and an operator's SandboxClaim hands one an agent. This needs [agent-sandbox](shared-tools.md#turn-tools-on), a node with `/dev/kvm` offered as `devic.es/kvm`, and the GAS image built from `deploy/gas`. A pool, in your values:

```yaml
gas:
  enabled: true
  image: <your GAS image>
  profile: dev
  pools:
    - {name: small, model: Qwen3-0.6B-GGUF, vcpus: 1, memoryMiB: 2048, warm: 1}
```

Leave `warm` unset to have an autoscaler size the pool instead: SandboxWarmPool has the scale subresource, so an HPA or KEDA can set its replicas, which the chart then leaves alone.

A claim names the agent's User, its label's tags (comma-separated, empty for public), and its class, which must be `agent`. Its label marks the pod as claimed:

```yaml
apiVersion: extensions.agents.x-k8s.io/v1beta1
kind: SandboxClaim
metadata:
  name: alice-task
  namespace: lemonade
  annotations:
    l8s.lemonade-server.ai/user: alice
    l8s.lemonade-server.ai/label: ""
    l8s.lemonade-server.ai/class: agent
spec:
  warmPoolRef:
    name: lemonade-gas-small
  additionalPodMetadata:
    labels:
      l8s.lemonade-server.ai/claimed: "true"
```

Apply it with `kubectl apply -f`. Within seconds, the pod's key sidecar holds a key of alice's, for an hour, and asks for a new one ten minutes before it ends; `l8s logs gateway` shows an `l8s.sandbox_key` line naming the pod, User, label, class, and the key's ID. A label or class alice isn't cleared for gets none. Change the claim's annotations, or delete the claim, and the key stops within seconds; deleting the claim also deletes the pod and its ledger, and the pool starts another.

GAS's pods run at the PriorityClass value `gas.priority`, 50000 by default, below the `priority` of the gateway, Lemonade, and its engines, 100000: when both wait for room, the engines are placed first, and neither preempts the other. An agent of `gas.agents` runs as a StatefulSet, so at most one pod writes its ledger, which a PersistentVolumeClaim keeps across restarts. Moving the agent to another host signs its ledger with that host's TPM key, which GAS's witness refuses (`unknown_key`) until IT enrolls that key for the ledger with `witness-admin enroll`.

## Not yet

- **An agent's key,** in the agent class, so the agent's calls wait behind people's. The steps use a person's key.
- **GAS's local tier through a key sidecar,** in place of the frontier tier: GAS would then record the calls as local, and send the turn classifier's calls to the gateway too.
- **GAS's production profile,** with its own system accounts, a TPM-signed ledger, and an approver, which its `install_service_accounts.sh` sets up with `sudo`.
- **GAS's Windows preview.**
- **Steps for the rest of the chart's GAS:** an agent's own session pod, or its ledger on one host and its microVM on another, joined by mutual-TLS tunnels; and a warm pod's ledger that outlives the pod.
