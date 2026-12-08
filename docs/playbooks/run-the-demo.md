# Run the demo

The demo shows one team's private AI on its own hosts:

- a person reads Kubernetes's documentation through a chat in Open WebUI;
- Claude Code fixes an issue in this repository from a Coder workspace, running a check in the shared code runner;
- a dashboard shows the hosts' GPUs and the gateway's traffic.

Every request goes through the gateway, with the person's own key, to Lemonade on the hosts' GPUs; no cloud model is called. Each step links to the playbook that explains it; [On one host](#on-one-host) is the smaller variant.

## What you need

- **Two or more Linux hosts with AMD GPUs** on one LAN, with the ports [Run it on several hosts](several-hosts.md) lists. The K3s server needs `curl`, `git`, Docker, Helm, `kubectl`, `jq`, and `openssl`. The model, Qwen3.6-35B-A3B, unsloth's UD-Q4_K_XL GGUF with its F16 `mmproj` file, pinned by the chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml), downloads 23.3 GB.
- **Without a GPU,** the steps run on one host's CPU, as [On the CPU](#on-the-cpu) says, but the coding task needs the GPU's model.

## Set it up

Run these on the K3s server, from a clone of the repository at the release's tag, as the agents playbook's [Run the demo](agents-with-coder.md#run-the-demo) makes.

1. Download the `l8s` CLI, as the README's [Try it](../../README.md#try-it) does. Then install Lemonnetes on the hosts, as [Run it on several hosts](several-hosts.md) steps 1 to 6 do, with these `models`, `engines`, and `engineParallel` in step 5's values. Name your nodes, from `kubectl get nodes`, in place of `host-2` and `host-3`:

   ```yaml
   models: [Qwen3.6-35B-A3B]
   engines:
     - {name: qwen-1, model: Qwen3.6-35B-A3B, tags: [], ctxSize: 131072, host: host-2}
     - {name: qwen-2, model: Qwen3.6-35B-A3B, tags: [], ctxSize: 131072, host: host-3}
   engineParallel: 2
   ```

   The gateway keeps each conversation on an engine while it has room. Each engine has two slots of 131,072 tokens, since one Claude Code session already sends side requests beside its own, as [Run the demo](agents-with-coder.md#run-the-demo) says, in about 27.3 GiB of GPU memory. `./l8s status` shows each host's Lemonade and engine ready once the model is on both. Then, as a cluster admin, act as a member of `l8s:operators` to issue keys, as `l8s install` would: `export L8S_AS=$USER L8S_AS_GROUPS=l8s:operators`. A member of the group leaves this out.
2. Put the same `models`, `engines`, and `engineParallel` in [demo.yaml](../../deploy/coder/demo.yaml), since the demo's script replaces the release's engines with its own. Then run the script with the first engine's host. It installs Coder, gives alice a Coder account, a Lemonnetes User, and a key, and creates alice's workspace, `demo`, with each answer capped at 8,192 tokens, the template's `max_output_tokens`, and Claude Code's context, `context_tokens`, at the engine's `ctxSize`:

   ```bash
   deploy/coder/demo.sh --distribution k3s --release lemonade --host host-2
   ```

3. Turn on the code runner: install agent-sandbox, as [Give keys shared tools](shared-tools.md#turn-tools-on) step 1 does, then turn tools on without tags, so they serve keys with no tags, such as alice's:

   ```bash
   helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values --set tools.enabled=true
   ```

4. Turn on the docs fetcher with its example's sites, `kubernetes.io`, `helm.sh`, and `docs.github.com`, as [Give keys shared tools](shared-tools.md#turn-tools-on) step 4 does.
5. Install Open WebUI for alice and make its first account, as [Connect apps](connect-apps.md#open-webui) steps 1 to 3 do. Give it the shared tools at `https://lemonade.lemonade.svc:13308/mcp`, with the key Connect apps step 1 left in `L8S_KEY`, as the Open WebUI line of [Give keys shared tools](shared-tools.md#turn-tools-on) step 3 says.
6. Install Prometheus and Perses, with the gateway's metrics and the dashboard, as [Install Prometheus and Perses](dashboards.md#install-prometheus-and-perses) does, and open the dashboard, as [Open it](dashboards.md#open-it) does.
7. Set up the CLIs `demo.sh` left in `.demo`, as [Give a person an agent](agents-with-coder.md#give-a-person-an-agent) does. Bring this repository in and set the agent's commit name and email, as [Work on a repository](agents-with-coder.md#work-on-a-repository) steps 1 and 2 do. Then connect Claude Code to the shared tools, as the Claude Code line of [Give keys shared tools](shared-tools.md#turn-tools-on) step 3 says, and check that the chart's tests pass before the task:

   ```bash
   coder ssh demo -- sh -s <<'EOF'
   claude mcp add --transport http -s user l8s "$ANTHROPIC_BASE_URL/mcp" --header 'Authorization: Bearer ${L8S_KEY}'
   cd lemonnetes && git status && helm unittest deploy/chart/lemonnetes | grep '^Tests:'
   EOF
   ```

## What you'll see

1. **The hosts, ready:** `./l8s status` on the K3s server lists each host, its Lemonade, the gateway, and the two engines, each on its host and ready.
2. **A chat that reads documentation:** in Open WebUI, ask Qwen3.6-35B-A3B a question that needs a page, such as "Read <https://kubernetes.io/docs/concepts/overview/working-with-objects/annotations/> with the docs fetcher, and tell me when to use an annotation rather than a label." The chat shows its call, named with the connection's ID, `l8s_docs-fetch_fetch`, then streams an answer from the page.
3. **Claude Code at work:** run `cd lemonnetes && claude` in the workspace's **Terminal**, as [Open Claude Code](agents-with-coder.md#open-claude-code) says; the **Claude Code** button opens the home folder instead. Trust the folder and paste [the task](#the-coding-task). Claude Code then works through it: a check of the refusal rule through `code-runner_run`, the change and its tests, the chart's checks, and a commit. It finished in 3 of 3 runs on a Strix Halo, in 4 to 21 minutes ([findings](../findings.md#at-the-demos-two-slots-of-131072-on-a-strix-halos-gpu-claude-code-finished-the-demos-task-in-3-of-3-runs-and-never-compacted)), so a recording may want sped-up footage.
4. **What the agent can't do:**
   - **Its reach:** from the workspace, the gateway answers 200, and the internet and Lemonade's pods 000, as `demo.sh`'s last check prints. In the workspace's **Terminal**, `curl -s -m 5 -o /dev/null -w '%{http_code}\n' https://github.com` shows the 000.
   - **The sandbox:** ask Claude Code to run `import urllib.request; urllib.request.urlopen("https://example.com", timeout=5)` with `code-runner_run`. It fails: a sandbox has no network.
   - **The fetcher's sites:** in Open WebUI, ask for `https://example.com/` with the docs fetcher. It refuses a site off its list.
   - **Tags:** in the shell [Connect apps](connect-apps.md#open-webui) step 1 set up, call the docs fetcher with a tagged key, which gets `internet_tool_public_only`:

     ```bash
     ./l8s user add bob --clearance legal
     curl -s --cacert "$L8S_CA" "${OPENAI_BASE_URL%/v1}/mcp" -H "Authorization: Bearer $(./l8s key create --user bob --label legal --expires 1h)" -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' -d '{"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "docs-fetch_fetch", "arguments": {"url": "https://kubernetes.io/"}}}'
     ```

     The dashboard's **Refused, by reason** then lists it by its code.

5. **The hosts' load:** on the dashboard, **GPU busy** and **GPU memory used** rise on the host serving Claude Code, as do the agents' lines of **Tokens per second**, **Requests in each engine**, and **Time to first token**, and **Serving's request mix** between agents and chat. A request that offers tools counts as an agent's, so Open WebUI's chats count as agents' when it sends its tools. The View switches the CPU and memory graphs between **People's work**, Open WebUI, and **Agents' work**, the workspace, as [What each graph shows](dashboards.md#what-each-graph-shows) explains.
6. **The change, reviewed:** take the branch out and review it, as [Work on a repository](agents-with-coder.md#work-on-a-repository) step 4 does, without its `pr.md` line, since the demo's task writes no description. Write the pull request in your own words, as [CONTRIBUTING.md](../../.github/CONTRIBUTING.md#ai-tools) asks.

### The coding task

The task is [issue 67](https://github.com/lemonade-sdk/lemonnetes/issues/67) for the gateway's pod only, a chart change with tests that the workspace can check offline. Paste this into Claude Code:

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

Download the CLI and install as the README's [Try it](../../README.md#try-it) does, with the demo's model, in place of step 1. In place of step 2, put the Qwen3.6-35B-A3B entries from the agents playbook's [Run the demo](agents-with-coder.md#run-the-demo) in demo.yaml's `models` and `engines`, and run the script without `--host`. Steps 3 to 7 are the same.

```bash
./l8s install --model Qwen3.6-35B-A3B
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
./l8s status
deploy/coder/demo.sh --distribution k3s --release lemonade
```

The one engine has one slot, so a chat waits while a turn of Claude Code's runs: ask Open WebUI's question first.

## On the CPU

Follow [On one host](#on-one-host) with `--cpu --model Qwen3-0.6B` in place of `--model Qwen3.6-35B-A3B`, and leave demo.yaml as it is. Everything answers, but Qwen3-0.6B is too small for the coding task. CI runs this path on kind, through step 3 and Open WebUI's install, as [CONTRIBUTING.md](../../.github/CONTRIBUTING.md#the-install-steps-as-written) says.

## On Windows

Follow [On the CPU](#on-the-cpu) in Rancher Desktop, as the README's [Try it](../../README.md#try-it) installs it. The install and step 5 have PowerShell commands; run `demo.sh`, with `--distribution rancher-desktop`, and steps 3, 4, 6, and 7 in Git Bash. CI runs the README's Windows steps, `demo.sh`, and the code runner's tests in Rancher Desktop, but not these steps as written. The GPU graphs stay empty. A Windows host can't join GPU hosts, since WSL2 gives pods no GPU.

## The demo's settings

- **Model:** Qwen3.6-35B-A3B, unsloth's UD-Q4_K_XL GGUF with its F16 `mmproj` file, pinned by the chart's [catalog](../../deploy/chart/lemonnetes/catalog.yaml).
- **Engines:** `qwen-1` and `qwen-2`, one on each of two hosts, for keys with no tags, each with a `ctxSize` of 131,072 and `engineParallel` 2, as step 1 sets them.
- **Claude Code:** the release the workspace's [Dockerfile](../../deploy/coder/claude-code/Dockerfile) pins, with answers capped at 8,192 tokens (`max_output_tokens`) and its context (`context_tokens`) at the engine's `ctxSize`.
- **Docs fetcher:** `kubernetes.io`, `helm.sh`, and `docs.github.com`.

## Troubleshooting

**`l8s forward` says another service answers on its port.** K3s's load balancer for a gateway on port 13308 also answers `localhost:13308`. Give `l8s forward --port` another port, and `l8s env --gateway-url https://localhost:<port>/v1` the same one.

## Remove it

In reverse order, remove the dashboard ([Remove it](dashboards.md#remove-it)), Open WebUI (the end of [Connect apps](connect-apps.md#open-webui)), Coder and the workspace ([Uninstall](agents-with-coder.md#uninstall)), and Lemonnetes ([Uninstall](lemonade-on-kubernetes.md#uninstall)).
