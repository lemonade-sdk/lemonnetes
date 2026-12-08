# Run the demo

The demo shows one team's private AI on its own hosts:

- A person reads Kubernetes's documentation through a chat in Open WebUI.
- Claude Code fixes an issue in this repository from a Coder workspace. It runs a check in the shared code runner.
- A dashboard shows the hosts' GPUs and the gateway's traffic.

Every request goes through the gateway, with the person's own key, to Lemonade on the hosts' GPUs. No cloud model is called. Each step links to the playbook that explains it. For a smaller demo, see [On one host](#on-one-host).

## What you need

- **Two or more Linux hosts with AMD GPUs** on one LAN, with the ports open that [Run it on several hosts](several-hosts.md) lists.
- **On the K3s server:** `curl`, `git`, Docker, Helm, `kubectl`, `jq`, and `openssl`.
- **Room for the model,** which downloads 23.3 GB. [The demo's settings](#the-demos-settings) names it.
- **Without a GPU,** run the steps on one host's CPU, as in [On the CPU](#on-the-cpu). The coding task needs the GPU's model, though.

## Set it up

Run these on the K3s server, from a clone of the repository at the release's tag. The agents playbook's [Run the demo](agents-with-coder.md#run-the-demo) makes the clone.

1. Get the `l8s` CLI from the README's [Try it](../../README.md#try-it). Install Lemonnetes on the hosts with [Run it on several hosts](several-hosts.md) steps 1 to 6. Put these `models`, `engines`, and `engineParallel` in step 5's values, with your nodes' names from `kubectl get nodes` in place of `host-2` and `host-3`:

   ```yaml
   models: [Qwen3.6-35B-A3B]
   engines:
     - {name: qwen-1, model: Qwen3.6-35B-A3B, tags: [], ctxSize: 131072, host: host-2}
     - {name: qwen-2, model: Qwen3.6-35B-A3B, tags: [], ctxSize: 131072, host: host-3}
   engineParallel: 2
   ```

   The gateway keeps each conversation on an engine while it has room. Each engine has two slots of 131,072 tokens, in about 27.3 GiB of GPU memory. One Claude Code session already sends side requests beside its own ([why](agents-with-coder.md#run-the-demo)). Once the model is on both hosts, `l8s status` shows each host's Lemonade and engine ready.

   To issue keys as a cluster admin, act as a member of `l8s:operators`, as `l8s install` would. Skip this if you're in the group:

   ```bash
   export L8S_AS=$USER L8S_AS_GROUPS=l8s:operators
   ```

2. Put the same `models`, `engines`, and `engineParallel` in [demo.yaml](../../deploy/coder/demo.yaml). The demo's script replaces the release's engines with its own. Run the script with the first engine's host:

   ```bash
   deploy/coder/demo.sh --distribution k3s --release lemonade --host host-2
   ```

   It installs Coder, and gives alice a Coder account, a Lemonnetes User, and a key. Then it creates alice's workspace, `demo`. The template's `max_output_tokens` caps each answer at 8,192 tokens. Its `context_tokens` sets Claude Code's context to the engine's `ctxSize`.

3. Turn on the code runner. Install agent-sandbox with [Give keys shared tools](shared-tools.md#turn-tools-on) step 1. Then turn tools on without tags, so they serve keys with no tags, such as alice's:

   ```bash
   helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values --set tools.enabled=true
   ```

4. Turn on the docs fetcher with its example's sites, from [Give keys shared tools](shared-tools.md#turn-tools-on) step 4.
5. Install Open WebUI for alice, and make its first account, with [Connect apps](connect-apps.md#open-webui) steps 1 to 3. Then add the shared tools, as the Open WebUI line of [Give keys shared tools](shared-tools.md#turn-tools-on) step 3 says. Use the URL `https://lemonade.lemonade.svc:13308/mcp`, and the key that Connect apps step 1 left in `L8S_KEY`.
6. Install Prometheus and Perses, with the gateway's metrics and the dashboard, from [Install Prometheus and Perses](dashboards.md#install-prometheus-and-perses). Open the dashboard with [Open it](dashboards.md#open-it).
7. Set up the CLIs `demo.sh` left in `.demo`, with the `export` lines in [Give a person an agent](agents-with-coder.md#give-a-person-an-agent). Bring this repository in, and set the agent's commit name and email, with [Work on a repository](agents-with-coder.md#work-on-a-repository) steps 1 and 2. Then connect Claude Code to the [shared tools](shared-tools.md#turn-tools-on), and check that the chart's tests pass before the task:

   ```bash
   coder ssh demo -- sh -s <<'EOF'
   claude mcp add --transport http -s user l8s "$ANTHROPIC_BASE_URL/mcp" --header 'Authorization: Bearer ${L8S_KEY}'
   cd lemonnetes
   git status
   helm unittest deploy/chart/lemonnetes | grep '^Tests:'
   EOF
   ```

## What you'll see

1. **The hosts, ready:** run `l8s status` on the K3s server. It lists each host, its Lemonade, the gateway, and the two engines, each on its host and ready.
2. **A chat that reads documentation:** in Open WebUI, ask Qwen3.6-35B-A3B a question that needs a page, such as:

   ```text
   Read https://kubernetes.io/docs/concepts/overview/working-with-objects/annotations/ with the docs fetcher, and tell me when to use an annotation rather than a label.
   ```

   The chat shows its call, `l8s_docs-fetch_fetch`, named with the connection's ID. Then it streams an answer from the page.
3. **Claude Code at work:** in the workspace's **Terminal**, run:

   ```bash
   cd lemonnetes
   claude
   ```

   The **Claude Code** button opens the home folder instead ([Open Claude Code](agents-with-coder.md#open-claude-code)). Trust the folder, and paste [the task](#the-coding-task). Claude Code checks the refusal rule through `code-runner_run`, makes the change and its tests, runs the chart's checks, and commits. It finished in 3 of 3 runs on a Strix Halo, in 4 to 21 minutes ([findings](../findings.md#at-the-demos-two-slots-of-131072-on-a-strix-halos-gpu-claude-code-finished-the-demos-task-in-3-of-3-runs-and-never-compacted)). A recording may want sped-up footage.
4. **What the agent can't do:**
   - **Its reach:** `demo.sh`'s last check prints what the workspace reaches:

     ```text
     From the workspace, the gateway answers 200, the internet 000, and Lemonade's pods 000 000, where 000 is no answer.
     ```

     To show the 000 yourself, run this in the workspace's **Terminal**. It prints `000`:

     ```bash
     curl -s -m 5 -o /dev/null -w '%{http_code}\n' https://github.com
     ```

   - **The sandbox:** ask Claude Code to run this with `code-runner_run`:

     ```python
     import urllib.request; urllib.request.urlopen("https://example.com", timeout=5)
     ```

     It fails, since a sandbox has no network. The call's output ends with:

     ```text
     urllib.error.URLError: <urlopen error [Errno -3] Temporary failure in name resolution>
     ```

   - **The fetcher's sites:** in Open WebUI, ask for `https://example.com/` with the docs fetcher. It refuses a site off its list:

     ```text
     {"error":"Error executing tool fetch: Refused to fetch https://example.com/robots.txt: example.com is not one of the hosts this server is allowed to fetch from (--allowed-hosts)."}
     ```

   - **Tags:** call the docs fetcher with a key for bob, tagged `legal`. Save the call as `fetch.json`:

     ```json
     {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "docs-fetch_fetch", "arguments": {"url": "https://kubernetes.io/"}}}
     ```

     Then, on the K3s server:

     ```bash
     eval "$(l8s env)"
     l8s user add bob --clearance legal
     BOB_KEY=$(l8s key create --user bob --label legal --expires 1h)
     curl -s --cacert "$L8S_CA" "$L8S_MCP_URL" -d @fetch.json -H "Authorization: Bearer $BOB_KEY" -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream'
     ```

     The tool refuses bob's key:

     ```text
     {"error":{"code":-32602,"message":"internet_tool_public_only: this key may not call that tool"},"id":1,"jsonrpc":"2.0"}
     ```

     The dashboard's **Refused, by reason** then lists it by its code.

5. **The hosts' load:** on the dashboard, **GPU busy** and **GPU memory used** rise on the host serving Claude Code. So do the agents' lines of **Tokens per second**, **Requests in each engine**, and **Time to first token**, and **Serving's request mix** between agents and chat. A request that offers tools counts as an agent's. So Open WebUI's chats count as agents' when it sends its tools. Set the View to **People's work** for Open WebUI's CPU and memory, or **Agents' work** for the workspace's ([What each graph shows](dashboards.md#what-each-graph-shows)).
6. **The change, reviewed:** take the branch out of the workspace and review it, as in [Work on a repository](agents-with-coder.md#work-on-a-repository) step 4:

   ```bash
   GIT_SSH_COMMAND="coder ssh" GIT_SSH_VARIANT=simple git fetch demo:lemonnetes my-change:my-change
   git log -p HEAD..my-change
   ```

   Write the pull request in your own words, as [CONTRIBUTING.md](../../.github/CONTRIBUTING.md#ai-tools) asks.

### The coding task

Paste this into Claude Code. It's [issue 67](https://github.com/lemonade-sdk/lemonnetes/issues/67), for the gateway's pod only: a chart change with tests that the workspace can check offline.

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

## On one host

In place of step 1, get the CLI from the README's [Try it](../../README.md#try-it), and install with the demo's model. In place of step 2, put the Qwen3.6-35B-A3B entries from the agents playbook's [Run the demo](agents-with-coder.md#run-the-demo) in demo.yaml's `models` and `engines`. Then run the script without `--host`. Steps 3 to 7 are the same.

```bash
l8s install --model Qwen3.6-35B-A3B
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
l8s status
deploy/coder/demo.sh --distribution k3s --release lemonade
```

Ask Open WebUI's question first. The one engine has one slot, so a chat waits while Claude Code takes a turn.

## On the CPU

Follow [On one host](#on-one-host), with `--cpu --model Qwen3-0.6B` in place of `--model Qwen3.6-35B-A3B`. Leave demo.yaml as it is. Everything answers, but Qwen3-0.6B is too small for the coding task. CI runs this path on kind, through step 3 and Open WebUI's install ([CONTRIBUTING.md](../../.github/CONTRIBUTING.md#the-install-steps-as-written)).

## On Windows

Follow [On the CPU](#on-the-cpu) in Rancher Desktop, installed as in the README's [Try it](../../README.md#try-it). The install and step 5 have PowerShell commands. Run `demo.sh` in Git Bash, with `--distribution rancher-desktop`, and steps 3, 4, 6, and 7 there too. CI runs the README's Windows steps, `demo.sh`, and the code runner's tests in Rancher Desktop, but not these steps as written. The GPU graphs stay empty. A Windows host can't join GPU hosts, since WSL2 gives pods no GPU.

## The demo's settings

- **Model:** Qwen3.6-35B-A3B, unsloth's UD-Q4_K_XL GGUF with its F16 `mmproj` file. The chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml) pins it.
- **Engines:** `qwen-1` and `qwen-2`, one on each of two hosts, for keys with no tags. Step 1 gives each a `ctxSize` of 131,072 and `engineParallel` 2.
- **Claude Code:** the release the workspace's [Dockerfile](../../deploy/coder/claude-code/Dockerfile) pins. `max_output_tokens` caps its answers at 8,192 tokens, and `context_tokens` sets its context to the engine's `ctxSize`.
- **Docs fetcher:** `kubernetes.io`, `helm.sh`, and `docs.github.com`.

## Troubleshooting

**`l8s forward` says another service answers on its port.** K3s's load balancer for a gateway on port 13308 also answers `localhost:13308`. Pass another port to `l8s forward --port`, and the same one to `l8s env --gateway-url https://localhost:<port>/v1`.

## Remove it

Remove each part, in this order:

1. The dashboard, with [Remove it](dashboards.md#remove-it).
2. Open WebUI, with the end of [Connect apps](connect-apps.md#open-webui).
3. Coder and the workspace, with [Uninstall](agents-with-coder.md#uninstall).
4. Lemonnetes, with [Uninstall](lemonade-on-kubernetes.md#uninstall).
