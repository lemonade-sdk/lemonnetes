# Host agents with Coder

Give each person on your team a coding agent of their own. [Coder](https://coder.com), an open-source platform for development workspaces, gives each person a pod with [Codex](https://developers.openai.com/codex), [Claude Code](https://code.claude.com), and a persistent home folder, in the browser or over SSH. Codex is the default, listed first. Both call models only through the gateway, with the person's key, so each conversation stays on the engines for that key's tags. The files are in [deploy/coder](../../deploy/coder).

## What it gives a team

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/coder-workspace.dark.svg">
  <img alt="A person, in the browser or with coder ssh, reaches Coder, which starts the person's workspace pod in the agents namespace: Codex and Claude Code, non-root, with no Kubernetes token and its own user namespace. The pod takes the person's key from the Secret l8s-key-&lt;Coder user ID&gt; and the gateway's CA from the ConfigMap l8s-ca, and calls the gateway over HTTPS with the key, on /v1 and /mcp; the gateway sends each request to the engines of the key's tags. The internet, Lemonade's pods, and other pods are blocked." src="../assets/coder-workspace.light.svg" width="720">
</picture>

## Run the demo

[demo.sh](../../deploy/coder/demo.sh) sets up Codex and Claude Code in a Coder workspace, answering through the gateway, on the distributions [Run it on other distributions](other-distributions.md) lists, k3d, or Windows with Rancher Desktop. You need:

- **Tools:** `kubectl`, [Helm](https://helm.sh/docs/intro/install/) 3.17.0 or later, [jq](https://jqlang.org/download/), `curl`, `openssl`, and the [`l8s` CLI](quickstart.md#1-install).
- **BuildKit,** for the Dockerfile's `COPY --chmod`: Docker 23.0 or later on Linux, or Rancher Desktop's `nerdctl` on Windows, with the script in Git Bash.
- **Nodes** on Linux 6.3 or later, with containerd 2.0 or later, and volumes that support idmap mounts, for each workspace's [user namespace](../design.md#the-hardened-workspace-pod).

Run the script from a clone at the release's tag. On kind, minikube, and k3d, their own CLI loads the images; on K3s, RKE2, kubeadm, and k0s, `sudo` does:

```bash
git clone --branch v0.1.0-alpha.2 https://github.com/lemonade-sdk/lemonnetes
cd lemonnetes
deploy/coder/demo.sh --distribution k3s
```

Its flags:

- **`--distribution`:** `k3s`, `rke2`, `kubeadm`, `k0s`, `kind`, `minikube`, `k3d`, or `rancher-desktop`.
- **`--release` and `--namespace`:** the release to install, or add its gateway and engine to, and its namespace, both `lemonade` by default. Naming a release the script didn't install, such as the Quickstart's, is your consent to change it.
- **`--build`:** builds the gateway's image and the `l8s` CLI from the clone, and installs the clone's chart with them.

It keeps its files, including Coder's password, in `.demo`, so only you should read it. Run it again to continue after a failure, or at a new release's tag. It:

1. Builds the workspace's image, whose [Dockerfile](../../deploy/coder/claude-code/Dockerfile) downloads Codex and Claude Code from npm and checks their SHA-256.
2. Installs Lemonnetes on the CPU with [demo.yaml](../../deploy/coder/demo.yaml)'s Qwen3-0.6B, or with `--release lemonade` adds its engine to the Quickstart's install. It replaces the install's models and engines, so use a test cluster, or run it before you declare your own.
3. Installs PostgreSQL, the `agents` namespace with its NetworkPolicy, and Coder 2.40.4, with path-based apps off. [postgres.yaml](../../deploy/coder/postgres.yaml) is a 1 GiB trial database; for a team, put a backed-up one's URL in the `coder-db` Secret's `url`.
4. Copies the gateway's certificate into `agents`, gives alice a Lemonnetes User, and makes alice Coder's first admin. It issues alice's key into the Secret named for alice's Coder user ID, and pushes the [template](../../deploy/coder/template/main.tf) with the engine's `ctxSize` as `context_tokens` ([why](../design.md#claude-codes-settings)).
5. Creates or updates alice's workspace, `demo`, and checks the wiring: Codex and Claude Code each get an answer through the gateway, the managed settings are read-only, and the workspace reaches the gateway, but not the internet or Lemonade's pod:

   ```text
   From the workspace, the gateway answers 200, the internet 000, and Lemonade's pods 000, where 000 is no answer.
   ```

Then sign in to Coder as the script's last lines say, and [open Codex](#open-codex-or-claude-code) in `demo`. `demo.sh --sign-ins` prints them again, and each run leaves Coder's port-forward in the background, its process ID in `.demo/port-forward.pid`. From another computer, forward the port [over SSH](lemonade-on-kubernetes.md#run-it-without-the-gateway). For a team, give Coder its own HTTPS address, as its [Kubernetes guide](https://coder.com/docs/install/kubernetes) shows.

### On a GPU

Qwen3-0.6B is too small for real work. On a GPU, install Lemonnetes as the [Quickstart](quickstart.md#1-install) does, and put Qwen3.6-35B-A3B-GGUF ([why](../design.md#claude-codes-settings)) in place of `demo.yaml`'s `models`, `engines`, and `engineParallel`:

```yaml
models: [Qwen3.6-35B-A3B-GGUF]
engines:
  - name: agents
    model: Qwen3.6-35B-A3B-GGUF
    tags: []
    ctxSize: 131072
    thinking: true
engineParallel: 2
```

Then run the script again with `--release lemonade`. It downloads the model's 23.3 GB within its 30-minute timeout.

- **Slots:** a second slot runs a subagent or another session beside a turn, for another `ctxSize` of KV cache ([findings](../findings.md#at-the-demos-two-slots-of-131072-on-a-strix-halos-gpu-claude-code-finished-the-demos-task-in-3-of-3-runs-and-never-compacted)). Requests beyond the slots wait up to `gateway.slotWaitSeconds`, then get 503 `engine_busy`.
- **Thinking:** `thinking: true` keeps the engine thinking, as when Claude Code passed its tasks ([Thinking and sampling](models.md#thinking-and-sampling)). Claude Code can't turn it on.
- **Another model:** take its pins as in [Declare models](models.md#declare-models), with a `ctxSize` of 32,768 or more for the agents' instructions and tools.
- **The prompt cache:** people with the same tags share it ([security.md](../security.md#threats)).

How fast it runs, at this setting ([findings](../findings.md#through-the-gateway-on-a-strix-halos-gpu-codex-passed-three-tasks-in-3-of-3-runs-each-faster-than-claude-code-at-two-and-claude-code-counted-its-context-152-times-low)):

- **Codex or Claude Code:** Codex fixed a failing test in 101 s at the median, against Claude Code's 331 s, and explained and refactored a function in 370 s against 522 s; Claude Code added an option faster, in 322 s against 414 s.
- **Room in the slot:** a request, compaction's included, must fit the agent's slot, and `demo.sh` sets `context_tokens` to the whole slot. Codex counts real tokens. Claude Code counts on its own estimate, which ran 1.52 times low, until Lemonade reports streamed usage ([lemonade#4613](https://github.com/lemonade-sdk/lemonade/pull/4613)), and it compacted with 3,076 tokens of the slot left. Give it a `context_tokens` below `ctxSize` for sessions that read large files.
- **A first read is slow:** reading a new 64,450 tokens of files took 101.6 s to the first token. Later turns reuse the cache, and their first token came in under 1.1 s at the median.
- **Agents per engine:** more sessions than slots evict each other's cache, so each turn re-reads its whole context: 17.4 s a turn at 17K tokens, against 0.49 s alone ([findings](../findings.md#within-a-label-conversations-that-outnumber-an-engines-slots-evict-each-others-cache-unless-the-host-memory-cache-can-hold-them)). An engine's slots, not its people, set how many agents it serves at speed.

## Give a person an agent

Here you give bob a workspace with bob's own key. From the repository's root, set up the CLIs in `.demo`, and act as `l8s-demo` in `l8s:operators`, as `demo.sh` does, which needs the right to impersonate the group:

```bash
export CODER_CONFIG_DIR=$PWD/.demo/coder-config
export CODER_USE_KEYRING=false
export PATH=$PWD/.demo/bin:$PATH
export L8S_AS=l8s-demo
export L8S_AS_GROUPS=l8s:operators
```

1. Add bob to Coder, in **Admin settings**, **Users**, or with the CLI, which prints bob's password:

   ```bash
   coder users create --username bob --email bob@example.com
   ```

2. Add bob as a Lemonnetes User, with `--clearance` for tags, as in [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key), and issue bob's key into the Secret named for bob's Coder user ID:

   ```bash
   l8s user add bob
   id=$(coder users show bob -o json | jq -b -r .id)
   l8s key create --user bob --class agent --expires 7d --secret "agents/l8s-key-$id"
   ```

   It never prints the key, and runs as written in Git Bash on Windows too. For tags, add `--label`, and an engine that serves the template's model for exactly those tags.
3. bob creates a workspace from the `claude-code` template, in the dashboard or with `coder create --template claude-code <name>`.

To take an agent's access away, close its key, then delete the Secret:

```bash
id=$(coder users show bob -o json | jq -b -r .id)
kubectl -n agents get secret "l8s-key-$id" -o jsonpath='{.data.key}' | base64 -d | l8s key close
kubectl -n agents delete secret "l8s-key-$id"
```

Good to know:

- **Keys last 7 days** here, since the agent can read its key. To renew bob's, run `l8s key rotate --expires 7d --secret "agents/l8s-key-$id"` before it expires, or the `l8s key create` above after it has closed or expired, then restart bob's workspaces. `demo.sh` renews alice's.
- **Agents' keys need `--class agent`,** so people's requests go first ([the queue](../design.md#bounds-before-and-after-the-key)): `l8s key create` issues `interactive` keys by default, and `l8s connect` always does. Agents then leave one slot of an engine's 2 or more to people.
- **Restart the workspaces** after reinstalling Coder or the gateway, and after copying a new gateway certificate into the `l8s-ca` ConfigMap, as `demo.sh` does.

## Open Codex or Claude Code

Open either in the browser or from a terminal. The parts below say what the workspace lets them do.

- **In the browser:** the workspace's **Codex** and **Claude Code** buttons open them, and **Terminal** opens a shell.
- **From a terminal:** `coder ssh -t demo -- codex`, or for one answer, `coder ssh demo -- 'codex exec --skip-git-repo-check "<question>"'`. For Claude Code, `claude` and `claude -p "<question>"`.
- **Fullscreen:** the image keeps the classic renderer, which always shows a permission prompt at the bottom. For fullscreen, run `CLAUDE_CODE_NO_FLICKER=1 claude`, where a prompt shows only as `Waiting for your answer (ctrl+End)` while you've scrolled up.
- **Code in and out:** workspaces can't reach the internet, so [Work on a repository](#work-on-a-repository) moves code. For your own Git server, add its address to the egress in [agents.yaml](../../deploy/coder/agents.yaml), and its name to the template's `host_aliases`.
- **Tools:** a minimal Debian, `git`, `curl`, `python3` with `pytest` but no `pip`, Helm, helm-unittest, and typos. A workspace can't install tools, so add yours, and a team's shell startup lines, to the [Dockerfile](../../deploy/coder/claude-code/Dockerfile).

### Permissions

The workspace's `permissions` parameter picks the mode:

- **`ask`:** Codex can't run with the approval policy `never`, and asks before each `/mcp` tool call, so `codex exec` can't make one; for that, switch with `coder restart demo --parameter permissions=agentic --yes`, which restarts the workspace in that mode. Claude Code asks first, before every Git command too, with no "don't ask again".
- **`agentic`:** Codex's button runs every command unasked. Claude Code runs edits, Git, Helm, Python, pytest, typos, and `/mcp` tools unasked, and refuses the rest. Git and Python run any program, so the pod, not the list, is the boundary.

**Codex** takes the gateway, its key, and these from `/etc/codex/requirements.toml`, which no `config.toml` overrides ([requirements](https://developers.openai.com/codex/enterprise/managed-configuration)): no web search, OpenTelemetry export, feedback uploads, update checks, login shell, or hooks; and no MCP server but the gateway's `/mcp`, which it calls with `L8S_KEY`. The image's [codex.toml](../../deploy/coder/claude-code/codex.toml) gives Codex's commands only an allowlist of variables, so not the key, but a `config.toml` in the home folder, or in a repository's `.codex` once trusted, can change it and the model.

**Claude Code:** nothing in the home folder or a repository loosens it ([settings](https://code.claude.com/docs/en/settings-reference#allowmanagedpermissionrulesonly)):

- **From the image only:** hooks, permission rules, skills, subagents, status line and file suggestion commands, and the helpers for its key, a proxy's login, and telemetry headers.
- **The gateway only:** for requests, and for MCP, the server the template sets up; no plugin marketplace.
- **No memory from `~/.claude`.** A repository's own `CLAUDE.md` files still load, so a later session in that checkout reads what an earlier one wrote there.
- **Its own environment for commands:** shell, home and config folders, `PATH`, `LD_*`, `BUN_OPTIONS`, `BUN_INSPECT_PRELOAD`, and `NODE_OPTIONS`, whatever a settings file's `env` or the starting terminal sets.
- **No auto mode,** which needs Claude models.

**Git** still runs programs a repository's own config names, even on `git status`. The image's [Dockerfile](../../deploy/coder/claude-code/Dockerfile) overrides the one-value keys, such as `core.fsmonitor` and `credential.helper`, and blanks every filter and textconv, but not `diff.external`, diff and merge drivers, a remote's `uploadpack`, `core.gitProxy`, or `!` aliases. So use repositories whose `.git` you made in the workspace, as [Work on a repository](#work-on-a-repository) does.

## Work on a repository

Git over `coder ssh` moves your checkout into `demo` and the agent's commits out, so your push credentials stay with you. Run these from your clone's root, after the `export` lines in [Give a person an agent](#give-a-person-an-agent):

1. Make the repository in the workspace, and send it your checkout as `main` and a new branch, `my-change`. With `GIT_SSH_COMMAND`, Git runs `coder ssh` in place of `ssh`, so `demo:lemonnetes` is `lemonnetes` in `demo`:

   ```bash
   coder ssh demo -- git init -q -b my-change lemonnetes
   coder ssh demo -- git -C lemonnetes config receive.denyCurrentBranch updateInstead
   GIT_SSH_COMMAND="coder ssh" GIT_SSH_VARIANT=simple git push demo:lemonnetes HEAD:refs/heads/main HEAD:refs/heads/my-change
   ```

2. The agent's commits carry your Coder account's name and email. To change them, set the workspace's parameters, which restarts it:

   ```bash
   coder restart demo --yes --always-prompt --parameter "git_name=Alice Example" --parameter git_email=alice@example.com
   ```

   Pass both: with `--always-prompt`, Coder's CLI 2.40.4 asks for any left out. `--parameter permissions=agentic` sets the mode.
3. Open Codex in the repository, or Claude Code with `claude`:

   ```bash
   coder ssh -t demo -- 'cd lemonnetes && codex'
   ```

   It can't reach the issue tracker, so paste the issue's text, and ask as you'd ask a person:

   ```text
   Fix this issue: <the issue's text>
   First write tests that fail without the fix, and run them. Then make the change, and run the chart's checks from
   .github/CONTRIBUTING.md that work offline here: helm lint, helm unittest, and typos with its config. Commit on this
   branch, and write a pull request description to ~/pr.md.
   ```

4. Take the branch and the description out, and review them:

   ```bash
   GIT_SSH_COMMAND="coder ssh" GIT_SSH_VARIANT=simple git fetch demo:lemonnetes my-change:my-change
   coder ssh demo -- cat pr.md > .demo/pr.md
   git log -p HEAD..my-change
   ```

   **Read the whole diff before you push:** a steered agent can hide the key in a commit or `pr.md`, and a workflow it changes runs with the repository's secrets, so read `.github/` closely, or push to a fork first. Open the pull request as your own, crediting the agent and showing what you ran, as [CONTRIBUTING.md](../../.github/CONTRIBUTING.md#ai-tools) asks.

## Add another agent

- **The image:** build it as [deploy/coder/claude-code](../../deploy/coder/claude-code/Dockerfile) does: uid 1000, home `/home/coder`, and `/etc/claude-code/ask.json` and `agentic.json`, which can hold `{}` for another agent. Coder's registry modules that install an agent at start need the internet.
- **The API:** point an OpenAI-API agent at `https://lemonade.lemonade.svc:13308/v1`, for `/v1/chat/completions` or `/v1/responses`, with the key from the same Secret, trusting `/etc/l8s/ca.crt` for the gateway only. Responses takes only messages, function calls and their outputs, and reasoning, so not Codex's `custom_tool_call`; its tools are functions, or namespaces of functions, as Codex sends an MCP server's.
- **Update checks:** turn them off, such as OpenClaw's `update.checkOnStart`; the network blocks them.

Then copy [deploy/coder/template](../../deploy/coder/template) under another name for people to pick, or add a `coder_app` for the agent to the template, beside Codex's and Claude Code's.

## Risks

- **Anthropic doesn't support it:** Anthropic [doesn't support routing Claude Code to non-Claude models](https://code.claude.com/docs/en/llm-gateway), so a new release may break it, and the image pins one. Check its [terms for hosting Claude Code](https://code.claude.com/docs/en/legal-and-compliance) before offering it.
- **Agents share the host's kernel, and the key is in the workspace** ([security.md](../security.md#threats)). Coder's owners can't open another person's workspace (`CODER_DISABLE_OWNER_WORKSPACE_ACCESS`), but Coder's control plane and template editors can mount any key. The template limits Coder's workspace token, so it can't fetch the person's Git SSH key or tokens.
- **Keep Coder's MCP server off:** it acts in every workspace of the person whose login it holds. [values.yaml](../../deploy/coder/values.yaml) leaves it off; `coder exp mcp server` on a person's computer still uses their login.
- **The home folder's size isn't enforced** on K3s's default storage, so an agent can fill the host's disk. A stopped workspace keeps its home; `coder delete <workspace>` deletes both.

## Uninstall

Remove Coder, its database, and every workspace, with their volumes, keys, and CA:

```bash
helm -n coder uninstall coder
kubectl delete namespace coder
kubectl delete -f deploy/coder/agents.yaml
```

The keys work until you close them or delete their Users. End the port-forwards in `.demo/port-forward.pid`, checking first that each is still `kubectl`, then remove `.demo`. [Uninstall](lemonade-on-kubernetes.md#uninstall) removes Lemonnetes.

## Troubleshooting

**A workspace never connects.** `demo.sh` waits 5 minutes, then shows the pod. `kubectl -n agents describe pod` shows why:

- **`CreateContainerConfigError`, with `secret "l8s-key-<id>" not found`:** that Coder user has no key. [Issue one](#give-a-person-an-agent).
- **`ErrImagePull` or `ImagePullBackOff`:** run `demo.sh` again, to load the image.
- **`FailedScheduling`, with `Insufficient cpu` or `Insufficient memory`:** free room on the node. `kubectl describe node` shows its pods' requests.
- **No pod, and `kubectl -n agents get events` shows `FailedCreate` with `no params found for policy binding`:** a Service a binding in [agents.yaml](../../deploy/coder/agents.yaml) names is missing. Point `agents-hosts-gateway` at your release and namespace, as `demo.sh` does.
- **`FailedScheduling`, with `didn't match PersistentVolume's node affinity`, on [several hosts](several-hosts.md):** the home folder is on another host, from before workspaces ran on the server. Stop the workspace, delete its `-home` PersistentVolumeClaim, and start it, with an empty home.
- **`FailedCreatePodSandBox`, with `mounting "sysfs"`, on kind or minikube:** the node restarted. Run `demo.sh` again.

**Claude Code says "SSL certificate verification failed".** The `l8s-ca` ConfigMap is missing or old. Copy the certificate into it again, as `demo.sh` does, and restart the workspace.

**Claude Code says "Not logged in · Please run /login",** after about three minutes of retries. The key is closed or expired, or its User was deleted. Issue a new one, and restart the workspace.

**`claude -p` prints `[claude-code:unrecognized_model]`.** Claude Code doesn't know the model. Its fixes, `modelOverrides` and `behavesAs`, would give it a Claude model's context over `context_tokens`.

**Another API error,** such as 403 `no_deployment_for_label`: [Troubleshooting](troubleshooting.md#errors-from-the-gateway) explains the gateway's code.
