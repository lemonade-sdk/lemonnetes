# Run the demo

This demo shows one team's private AI on its own hosts:

- A person reads Kubernetes's documentation through a chat in Open WebUI.
- Claude Code fixes an issue in this repository from a Coder workspace, running a check in the shared code runner.
- A dashboard shows the hosts' GPUs and the gateway's traffic.

Every request goes through the gateway, with the person's own key, to Lemonade on the hosts' GPUs, never to a cloud model.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/demo.dark.svg">
  <img alt="alice's browser opens Open WebUI and the Coder workspace with Claude Code; both call the gateway with alice's key, which has no tags, on /v1 and /mcp. The gateway sends chats to the qwen engine on each GPU host, the K3s server and host-2, and tool calls through agentgateway to the code runner, which runs each call in a sandbox with no network, and the docs fetcher, which reads only kubernetes.io, helm.sh, and docs.github.com. Prometheus reads the hosts and the gateway, and the Perses dashboard draws them." src="../assets/demo.light.svg" width="720">
</picture>

## What you need

- **Two or more Linux hosts with AMD GPUs** on one LAN, with the ports open that [Run it on several hosts](several-hosts.md) lists. [One host](#on-one-host) or [the CPU](#on-the-cpu) works too.
- **On the K3s server:** `curl`, `git`, Docker, Helm, `kubectl`, `jq`, and `openssl`.
- **Room for the [model](#the-demos-settings),** 23.3 GB.

## Set it up

Run these on the K3s server, in the clone that the agents playbook's [Run the demo](agents-with-coder.md#run-the-demo) makes.

1. Get the `l8s` CLI as the [Quickstart](quickstart.md#1-install) does. Install Lemonnetes with [Run it on several hosts](several-hosts.md) steps 1 to 6, with these in step 5's values:

   ```yaml
   models: [Qwen3.6-35B-A3B-GGUF]
   engines:
     - {name: qwen, model: Qwen3.6-35B-A3B-GGUF, tags: [], ctxSize: 131072}
   engineParallel: 2
   ```

   Each host's engine takes about 27.3 GiB of GPU memory, with a second slot for a subagent or another session ([why](agents-with-coder.md#run-the-demo)).

   To issue keys as a cluster admin outside `l8s:operators`, act as a member:

   ```bash
   export L8S_AS=$USER L8S_AS_GROUPS=l8s:operators
   ```

2. Put the same settings in [demo.yaml](../../deploy/coder/demo.yaml), since the script replaces the release's engines, and run it:

   ```bash
   deploy/coder/demo.sh --distribution k3s --release lemonade
   ```

   It installs Coder, and gives alice a Coder account, a Lemonnetes User, a key, and the workspace `demo`. `deploy/coder/demo.sh --sign-ins` prints each sign-in, with Open WebUI's and Perses's after steps 5 and 6.

3. Turn on the code runner: install agent-sandbox with [Give keys shared tools](shared-tools.md#turn-tools-on) step 1, then turn tools on for keys with no tags, such as alice's:

   ```bash
   helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values --set tools.enabled=true
   ```

4. Turn on the docs fetcher with its example's sites, from [Give keys shared tools](shared-tools.md#turn-tools-on) step 4.
5. Install Open WebUI for alice, with [Connect apps](connect-apps.md#open-webui) steps 1 to 3, and add the shared tools as [Give keys shared tools](shared-tools.md#turn-tools-on) step 3 says for Open WebUI.
6. Install and open the dashboard with [Install Prometheus and Perses](dashboards.md#install-prometheus-and-perses) and [Open it](dashboards.md#open-it).
7. Set up the CLIs `demo.sh` left in `.demo`, with the `export` lines in [Give a person an agent](agents-with-coder.md#give-a-person-an-agent). Bring this repository in with [Work on a repository](agents-with-coder.md#work-on-a-repository) steps 1 and 2, and check that the chart's tests pass:

   ```bash
   coder ssh demo -- sh -s <<'EOF'
   cd lemonnetes
   git status
   helm unittest deploy/chart/lemonnetes | grep '^Tests:'
   EOF
   ```

## What you'll see

1. **The hosts, ready:** `l8s status` shows each host, its Lemonade, the gateway, and both engines ready.
2. **A chat that reads documentation:** in Open WebUI, ask Qwen3.6-35B-A3B-GGUF a question that needs a page, such as:

   ```text
   Read https://kubernetes.io/docs/concepts/overview/working-with-objects/annotations/ with the docs fetcher, and tell me when to use an annotation rather than a label.
   ```

   The chat shows its call, `l8s_docs-fetch_fetch`, then streams an answer from the page.
3. **Claude Code at work:** in the workspace's **Terminal**, not its **Claude Code** button ([why](agents-with-coder.md#open-claude-code)), run:

   ```bash
   cd lemonnetes
   claude
   ```

   Trust the folder, and paste [the task](#the-coding-task). Claude Code checks the refusal rule through `code-runner_run`, makes the change and its tests, runs the chart's checks, and commits. On a Strix Halo, it finished 3 of 3 runs in 4 to 21 minutes ([findings](../findings.md#at-the-demos-two-slots-of-131072-on-a-strix-halos-gpu-claude-code-finished-the-demos-task-in-3-of-3-runs-and-never-compacted)).
4. **What the agent can't do:**
   - **Reach past the gateway,** as `demo.sh`'s last check prints:

     ```text
     From the workspace, the gateway answers 200, the internet 000, and Lemonade's pods 000 000, where 000 is no answer.
     ```

     To see the 000 yourself, in the workspace's **Terminal**:

     ```bash
     curl -s -m 5 -o /dev/null -w '%{http_code}\n' https://github.com
     ```

   - **Reach the network from the sandbox:** ask Claude Code to run this with `code-runner_run`, and it fails:

     ```python
     import urllib.request

     urllib.request.urlopen("https://example.com", timeout=5)
     ```

     ```text
     urllib.error.URLError: <urlopen error [Errno -3] Temporary failure in name resolution>
     ```

   - **Fetch a site off the list:** in Open WebUI, ask the docs fetcher for `https://example.com/`:

     ```text
     {"error":"Error executing tool fetch: Refused to fetch https://example.com/robots.txt: example.com is not one of the hosts this server is allowed to fetch from (--allowed-hosts)."}
     ```

   - **Send tagged data out:** save a docs-fetcher call as `fetch.json`:

     ```json
     {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "docs-fetch_fetch", "arguments": {"url": "https://kubernetes.io/"}}}
     ```

     Then call it with a key for bob, tagged `legal`, on the K3s server:

     ```bash
     eval "$(l8s env)"
     l8s user add bob --clearance legal
     BOB_KEY=$(l8s key create --user bob --label legal --expires 1h)
     printf 'Authorization: Bearer %s\n' "$BOB_KEY" | curl -s --cacert "$L8S_CA" "$L8S_MCP_URL" -d @fetch.json -H @- -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream'
     ```

     The tool refuses it, and the dashboard's **Refused, by reason** lists the code:

     ```text
     {"error":{"code":-32602,"message":"internet_tool_public_only: that tool reaches the internet, so it serves only keys without tags: call it with a key that has none"},"id":1,"jsonrpc":"2.0"}
     ```

5. **The hosts' load:** on the dashboard, Claude Code's host rises in **GPU busy**, **GPU memory used**, the engine graphs, and the agents' amber lines of **Time to first token**. Set the View to **People's work** or **Agents' work** for Open WebUI's or the workspace's CPU and memory ([What each graph shows](dashboards.md#what-each-graph-shows)).
6. **The change, reviewed,** as in [Work on a repository](agents-with-coder.md#work-on-a-repository) step 4:

   ```bash
   GIT_SSH_COMMAND="coder ssh" GIT_SSH_VARIANT=simple git fetch demo:lemonnetes my-change:my-change
   git log -p HEAD..my-change
   ```

   Write the pull request in your own words, as [CONTRIBUTING.md](../../.github/CONTRIBUTING.md#ai-tools) asks.

### The coding task

Paste this into Claude Code. It's [issue 67](https://github.com/lemonade-sdk/lemonnetes/issues/67), for the gateway's pod only.

```text
Add pod annotations and labels for the gateway's pod in this repository's Helm chart. The workspace has no internet, so here is the task in full.

Teams often need their own annotations and labels on the pods a chart runs, for a service mesh's sidecar injection, a backup tool's opt-out, or a cost-allocation label. Lemonnetes's chart has no way to add them to the gateway's pod today. The chart's own labels must win: a `podLabels` entry can't set `app.kubernetes.io/name`, `app.kubernetes.io/instance`, or `app.kubernetes.io/component`, which the Services and NetworkPolicies select on.

Do these steps in order:
1. Before reading or editing any file, call the code-runner_run tool once (the tool, not Bash): write a short Python function over a labels dict, with the data inline, and assert that {"team": "a", "app.kubernetes.io/name": "x"} refuses only the selector key.
2. Add `podAnnotations` and `podLabels` under `gateway` in `deploy/chart/lemonnetes/values.yaml` and `values.schema.json`, both maps of strings, empty by default.
3. Render them into the pod template in `deploy/chart/lemonnetes/templates/gateway.yaml`, beside the chart's own annotations and labels.
4. Refuse a `podLabels` key that is one of the three selector labels, with a clear message, using `fail` in the template.
5. Add helm-unittest tests in deploy/chart/lemonnetes/tests: each value rendered onto the gateway's pod, empty values rendering nothing, and a selector label refused.
6. Run `helm unittest deploy/chart/lemonnetes` and `helm lint --strict deploy/chart/lemonnetes`, and fix anything that fails.
7. Run `git commit` on the current branch with a short message, then run `git log -1` and check that it shows your commit. The task isn't done until it does.
```

### Watch the requests

Run `l8s watch` on the K3s server, in a terminal beside the demo. It updates live:

- **Engines:** each one's model, host, and tags, its slots, busy ● and free ○, and its latest tokens per second and time to first token, from Lemonade.
- **Requests:** each request and tool call as it starts, from its person and tags through the gateway to its engine and host, moving while it runs. A request settles with its outcome and time, a tool call as allowed once control decides it, and either with why it was refused, such as a closed key or no engine at the key's tags.
- **Hosts:** each host's GPU use over time, with its GPU memory, or on a host with no GPU, the requests that ended there.

Press **f**, **l**, or **h** for one person's, label's, or host's requests, again for the next, **p** to pause, and **q** to quit. Below 100 by 30, or with `--compact`, it draws a compact screen for a video's corner, legible at 60 by 18, beside the dashboards playbook's [`demo` dashboard](dashboards.md#open-it). Without a terminal, or with `--plain`, it prints a line as each request ends. It reads what `l8s status` reads, the gateway's audit lines, and Lemonade's metrics through the gateway, so it never shows a prompt, an answer, or a key.

## On one host

Get the CLI as the [Quickstart](quickstart.md#1-install) does, and put the Qwen3.6-35B-A3B-GGUF entries from the agents playbook's [Run the demo](agents-with-coder.md#run-the-demo) in demo.yaml. Then run these in place of steps 1 and 2:

```bash
l8s install --model Qwen3.6-35B-A3B-GGUF
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
l8s status
deploy/coder/demo.sh --distribution k3s --release lemonade
```

Steps 3 to 7 are the same. Ask Open WebUI's question first: with one engine, a chat may wait while Claude Code takes a turn.

## On the CPU

Follow [On one host](#on-one-host), with `--cpu --model Qwen3-0.6B-GGUF` in place of `--model Qwen3.6-35B-A3B-GGUF`, and leave demo.yaml as it is. Everything answers, but Qwen3-0.6B is too small for the coding task.

## On Windows

Follow [On the CPU](#on-the-cpu) in Rancher Desktop, installed as in the [Quickstart](quickstart.md#on-windows). The install and step 5 have PowerShell commands; run `demo.sh`, with `--distribution rancher-desktop`, and steps 3, 4, 6, and 7 in Git Bash. CI hasn't run these steps on Windows. WSL2 gives pods no GPU, so the GPU graphs stay empty, and a Windows host can't join GPU hosts.

## The demo's settings

- **Model:** `Qwen3.6-35B-A3B-GGUF`, unsloth's UD-Q4_K_XL GGUF with its F16 `mmproj` file, pinned by the chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml).
- **Claude Code:** the release the workspace's [Dockerfile](../../deploy/coder/claude-code/Dockerfile) pins, with answers capped at 8,192 tokens.
- **Docs fetcher:** `kubernetes.io`, `helm.sh`, and `docs.github.com`.

**If `l8s forward` says another service answers on its port,** K3s's load balancer for a gateway on port 13308 also answers `localhost:13308`. Pass another port to `l8s forward --port`, and the same to `l8s env --gateway-url https://localhost:<port>/v1`.

## Remove it

Remove each part, in order:

1. The dashboard, with [Remove it](dashboards.md#remove-it).
2. Open WebUI, with the end of [Connect apps](connect-apps.md#open-webui).
3. Coder and the workspace, with [Uninstall](agents-with-coder.md#uninstall).
4. Lemonnetes, with [Uninstall](lemonade-on-kubernetes.md#uninstall).
