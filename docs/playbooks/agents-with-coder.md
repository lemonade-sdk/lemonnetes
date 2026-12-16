# Host agents with Coder

[Coder](https://coder.com), an open-source platform for development workspaces, gives each person a workspace on the cluster: a pod with [Claude Code](https://code.claude.com) and a persistent home folder, opened in the browser or over SSH. Claude Code calls models only through the gateway, with the person's key. So each conversation stays on the engine for that key's tags. The files are in [deploy/coder](../../deploy/coder).

## What it gives a team

```mermaid
flowchart LR
  person["A person, in the browser or with coder ssh"] --> coder["Coder"]
  coder -->|"starts and connects to"| workspace["The person's workspace in the agents namespace: Claude Code, non-root, no Kubernetes token"]
  workspace -->|"HTTPS, with the person's key"| gateway["Lemonnetes gateway"]
  gateway --> lemonade["Lemonade and its engines"]
  workspace -.-x|"blocked"| other["The internet, Lemonade directly, other pods"]
```

Each workspace is a [hardened pod](../design.md#the-hardened-workspace-pod). It reaches only Coder and the gateway, and looks up no names but theirs. Nothing reaches it except through Coder.

## Run the demo

[demo.sh](../../deploy/coder/demo.sh) sets up Claude Code in a Coder workspace, answering through the gateway, on a distribution that [Run it on other distributions](other-distributions.md) lists, K3s in Docker with k3d, or Windows with Rancher Desktop. CI runs it, with a small workspace in place of Claude Code's, everywhere but Rancher Desktop, and on Windows in WSL2.

You need:

- `kubectl`, [Helm](https://helm.sh/docs/intro/install/), [jq](https://jqlang.org/download/), `curl`, and `openssl`.
- Docker on Linux, 23.0 or later, whose default builder, BuildKit, the workspace's Dockerfile needs for `COPY --chmod`, or Rancher Desktop's `nerdctl` on Windows, which builds with BuildKit, where the script runs in Git Bash.
- The `l8s` CLI on your PATH, from the README's [Try it](../../README.md#try-it).
- Nodes on Linux 6.3 or later, with containerd 2.0 or later, and volumes whose filesystem supports idmap mounts, for each workspace's own [user namespace](../design.md#the-hardened-workspace-pod).

On kind, minikube, and k3d, their own CLI loads the images. On K3s, RKE2, kubeadm, and k0s, `sudo` does. Run the script from a clone at the release's tag, so it installs the release's chart:

```bash
git clone --branch v0.1.0-alpha https://github.com/lemonade-sdk/lemonnetes
cd lemonnetes
deploy/coder/demo.sh --distribution k3s
```

- **`--distribution`:** `k3s`, `rke2`, `kubeadm`, `k0s`, `kind`, `minikube`, `k3d`, or `rancher-desktop`.
- **`--release`:** the release the demo installs, or adds its gateway and engine to, `lemonade` by default. The script changes a release it didn't install, such as the README's, only when you name it here, which is your consent.
- **`--namespace`:** that release's namespace, `lemonade` by default.
- **`--host`:** on [several hosts](several-hosts.md), the agents' engine's host, the release's first by default.
- **`--build`:** builds the gateway's image and the `l8s` CLI from the clone, and installs its chart with them, in place of the release's.

The script keeps its files in `.demo`, including the CLIs and Coder's password. Only you should read it. After a failure, or at a new release's tag, running it again continues from what's there. It:

1. Builds the workspace's image and loads it into the cluster. Claude Code's license bars redistribution, so its [Dockerfile](../../deploy/coder/claude-code/Dockerfile) downloads it from npm and checks its SHA-256 when you build.
2. Installs Lemonnetes on the CPU, with [demo.yaml](../../deploy/coder/demo.yaml)'s Qwen3-0.6B and an engine for keys with no tags. With `--release lemonade`, it adds its engine to the README's install instead. It replaces the install's models and engines. So run it on a test cluster, or before declaring your own. For a GPU, install Lemonnetes as the README does first.
3. Installs PostgreSQL, the `agents` namespace with its NetworkPolicy, and Coder 2.40.2 from its chart, checked by its SHA-256, with path-based apps off, since they'd serve a workspace's pages on Coder's own origin, where their scripts could call Coder's API as whoever views them. [postgres.yaml](../../deploy/coder/postgres.yaml) is one pod with a 1 GiB volume, for trying it out. For a team, put the URL of a managed or operator-run database with backups, such as [CloudNativePG](https://cloudnative-pg.io)'s, in the `coder-db` Secret's `url`.
4. Copies the gateway's certificate into `agents` for workspaces to trust, and gives alice a Lemonnetes User.
5. Forwards Coder to a free port on 127.0.0.1 that `kubectl` holds, so no other program can answer in Coder's place. It downloads Coder's CLI through the Kubernetes API, makes alice Coder's first user and admin, and issues alice's key into the Secret named for alice's Coder user ID. It pushes the [template](../../deploy/coder/template/main.tf) with the gateway's address, the model, and the engine's `ctxSize` as `context_tokens`. Without it, Claude Code assumes 1,000,000 tokens.
6. Creates alice's workspace, `demo`, or updates it, keeping its home folder. It asks Claude Code to reply "pong", with a one-line system prompt and no tools, a check of the wiring rather than the model. It checks that the template's managed settings and the shell's startup files are in place and read-only, and that the workspace reaches the gateway, but not the internet or Lemonade's pod:

   ```text
   From the workspace, the gateway answers 200, the internet 000, and Lemonade's pods 000, where 000 is no answer.
   ```

Then sign in to Coder as the script's last lines say, and open Claude Code in `demo`. `demo.sh --sign-ins` prints them again.

Each run, and `--sign-ins`, leaves a port-forward running in the background, with its process ID in `.demo/port-forward.pid`. From another computer, forward the port over SSH, as in [Run it without the gateway](lemonade-on-kubernetes.md#run-it-without-the-gateway). To serve Coder to a team, give it its own HTTPS address, as Coder's [Kubernetes guide](https://coder.com/docs/install/kubernetes) shows.

Qwen3-0.6B is too small for real work. On a GPU, use Qwen3.6-35B-A3B-GGUF ([why](../design.md#claude-codes-settings)). Install Lemonnetes on the GPU as the README does. Put these entries in place of `demo.yaml`'s `models`, `engines`, and `engineParallel`:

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

- **Slots:** a second slot runs a subagent or another session beside a turn. Claude Code 2.1.334, in interactive sessions with the template's settings, sent every request with its tools, and no title or summary calls. At two slots of 131,072, Claude Code finished the demo's task in 3 of 3 runs without compacting, in about 27.3 GiB of GPU memory ([findings](../findings.md#at-the-demos-two-slots-of-131072-on-a-strix-halos-gpu-claude-code-finished-the-demos-task-in-3-of-3-runs-and-never-compacted)). The gateway holds requests beyond the slots, and refuses one that waits 300 seconds (`gateway.slotWaitSeconds`) with 429 `engine_busy`. Each slot takes another `ctxSize` of KV cache in GPU memory. `demo.yaml`'s small CPU model keeps one slot of 32,768, within a CPU runner's memory.
- **Thinking:** `thinking: true` keeps the engine thinking, as it was when Claude Code passed its tasks, with its card's sampling for thinking. The model's other engines start without it ([Thinking and sampling](models.md#thinking-and-sampling)), and Claude Code's `/v1/messages` can't turn it on.
- **Another model:** take its pins as in [Declare models](models.md#declare-models). Give the engine a `ctxSize` of 32,768 or more. Claude Code's first request holds 9,600 to 9,800 tokens of instructions and tools.
- **The answer cap:** Claude Code keeps room for its answer inside its context. So the template's `max_output_tokens` caps each answer at an eighth of the engine's `ctxSize`, at most 8,192 tokens. Without the cap, Claude Code compacts until it stops with "Autocompact is thrashing" ([why](../design.md#claude-codes-settings)).
- **The prompt cache:** a turn reuses the engine's cache while the conversation holds a slot ([findings](../findings.md#coder-hosted-claude-code-in-a-restricted-container-with-no-lemonnetes-code-and-the-shared-prompt-cache-cut-a-repeated-calls-first-token-from-10150-s-to-0041-s)). With more people taking turns than slots, a turn processes its whole conversation again. People with the same tags share the cache, with what that lets them infer ([security.md](../security.md#threats)).

## Give a person an agent

From the repository's root, set up the CLIs in `.demo`, and act as `l8s-demo` in `l8s:operators`, as `demo.sh` does. That needs the right to impersonate the group:

```bash
export CODER_CONFIG_DIR=$PWD/.demo/coder-config
export CODER_USE_KEYRING=false
export PATH=$PWD/.demo/bin:$PATH
export L8S_AS=l8s-demo
export L8S_AS_GROUPS=l8s:operators
```

1. Add bob to Coder, in the dashboard's **Admin settings**, **Users**, or with the CLI. It prints bob's password:

   ```bash
   coder users create --username bob --email bob@example.com
   ```

2. Add bob as a Lemonnetes User with `--clearance`, as in [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key). Then issue bob's key into the Secret named for bob's Coder user ID:

   ```bash
   l8s user add bob
   id=$(coder users show bob -o json | jq -b -r .id)
   l8s key create --user bob --expires 7d --secret "agents/l8s-key-$id"
   ```

   It never prints the key, and runs as written in Git Bash on Windows too. To give the key tags, add `--label`. An engine must then serve the template's model for exactly those tags.
3. Then bob creates a workspace from the `claude-code` template, in the dashboard or with `coder create --template claude-code <name>`.

A workspace's key lasts 7 days, as `demo.sh` and these steps issue it, since the agent can read it in the workspace; other keys last up to `sessions.maxLifetimeDays`, 30 days by default. To renew bob's key, run `l8s key rotate --expires 7d --secret "agents/l8s-key-$id"` before it expires, or the `l8s key create` above once it closed or expired; running `demo.sh` again issues alice a new key once hers has. Then restart bob's workspaces. To take an agent's access away, close its key, then delete the Secret:

```bash
id=$(coder users show bob -o json | jq -b -r .id)
kubectl -n agents get secret "l8s-key-$id" -o jsonpath='{.data.key}' | base64 -d | l8s key close
kubectl -n agents delete secret "l8s-key-$id"
```

When the gateway's certificate changes, copy it into the `l8s-ca` ConfigMap again, as `demo.sh` does. Then restart the workspaces. A workspace takes Coder's and the gateway's addresses from their Services as it starts, so restart the workspaces after reinstalling either too.

## Open Claude Code

- **In the browser:** the workspace's **Claude Code** button opens it in a browser terminal. **Terminal** opens a shell.
- **From a terminal:** `coder ssh -t demo -- claude`, or `coder ssh demo`, then `claude`. For one answer: `coder ssh demo -- 'claude -p "<question>"'`.
- **The first time,** Claude Code opens ready, trusting the home folder, in the dark style `/theme` changes. It asks once to trust a repository's folder.
- **The screen:** the image keeps Claude Code's classic renderer, which always shows a permission prompt at the bottom; fullscreen shows one that comes while you've scrolled up only as `Waiting for your answer (ctrl+End)`. For fullscreen anyway, run `CLAUDE_CODE_NO_FLICKER=1 claude`.
- **Code in and out:** workspaces can't reach the internet. [Work on a repository](#work-on-a-repository) brings code in and out. To let workspaces reach your own Git server, add its address to the NetworkPolicy's egress in [agents.yaml](../../deploy/coder/agents.yaml), and its name and address to `host_aliases` in the template's pod spec, since workspaces look up no other names.
- **Permissions:** the `permissions` parameter is `ask`, where Claude Code asks first, before every Git command too, or `agentic`, where every Claude Code session in the workspace runs edits, Git, Helm, Python, pytest, typos, and `/mcp` tools unasked, and refuses other commands at once. Git and Python run any program, so `agentic` mode runs any code the pod allows: the pod, not the list, is the boundary. Claude Code takes hooks, permission rules, skills, subagents, status line and file suggestion commands, and the helper commands for its key, a proxy's login, and telemetry headers only from the image's managed settings, not from the home folder or a repository, starts only the gateway's MCP server, which the template sets up, adds no plugin marketplace, reads no memory from `~/.claude`, neither its auto memory nor `~/.claude/CLAUDE.md`, sends requests only to the gateway, keeps its own shell, home and config folders, `PATH`, `LD_*`, `BUN_OPTIONS`, and `NODE_OPTIONS` for the commands it runs, whatever a settings file's `env` says, and runs them in a bash that gets only its own variables and the pod's: neither a settings file's `env` nor what the terminal that starts Claude Code exports reaches them, and offers no "don't ask again" in `ask` mode ([Claude Code's settings](https://code.claude.com/docs/en/settings-reference#allowmanagedpermissionrulesonly)). A repository's own `CLAUDE.md`, `CLAUDE.local.md`, and `.claude/CLAUDE.md` still load, so a later session in the same checkout reads what an earlier one wrote there. Auto mode needs Claude models, so it's off.
- **Git:** a repository's own config can name programs git runs, even for `git status`, which Claude Code would otherwise run unasked. So in `ask` mode, Claude Code asks before every Git command, and the image's `GIT_CONFIG_*` variables outrank it for the keys that take one value: `core.fsmonitor`, `core.hooksPath`, the signing programs and `log.showSignature`, the editors, `core.sshCommand`, `core.askPass`, `credential.helper`, `core.attributesFile`, and `protocol.ext.allow`; `GIT_PAGER` overrides the pagers. The image's `git` also blanks every filter and textconv program the configuration names, for Claude Code's own `git status` at a session's start too. They can't cover `diff.external` without breaking `git diff`, nor a diff driver's `command`, a merge driver, a remote's `uploadpack`, `core.gitProxy`, and `!` aliases, which run on `git diff`, a merge, `git fetch`, or the alias, in `agentic` mode or a terminal. So use repositories whose `.git` you made in the workspace, as [Work on a repository](#work-on-a-repository) does. Claude Code sets the variables again before each command it runs, and the shell's startup files are the image's, so no file in the home folder can unset them.
- **Tools:** the image has Claude Code on a minimal Debian, `git`, `curl`, `python3` with `pytest` but no `pip`, and Lemonnetes's offline chart checks at CI's versions: Helm, helm-unittest, and typos. A workspace can't install tools, so add the ones your projects need to the [Dockerfile](../../deploy/coder/claude-code/Dockerfile). The shell's startup files, `~/.bashrc`, `~/.profile`, `~/.bash_profile`, and `~/.bash_logout`, come read-only from the image's `/etc/skel`, so a session can't add a command to every shell's start; add a team's own lines there in the same Dockerfile.

## Work on a repository

Git over `coder ssh` brings a repository in from your clone, and the agent's commits out. You push with your own credentials, which never enter the workspace. From your clone's root, after the `export` lines in [Give a person an agent](#give-a-person-an-agent), these steps bring your checkout into `demo`, as its `main`, on a new branch, `my-change`:

1. Make the repository in the workspace, and send it `main` and the new branch. With `GIT_SSH_COMMAND`, Git runs `coder ssh` in place of `ssh`. So `demo:lemonnetes` is `lemonnetes` in `demo`:

   ```bash
   coder ssh demo -- git init -q -b my-change lemonnetes
   coder ssh demo -- git -C lemonnetes config receive.denyCurrentBranch updateInstead
   GIT_SSH_COMMAND="coder ssh" GIT_SSH_VARIANT=simple git push demo:lemonnetes HEAD:refs/heads/main HEAD:refs/heads/my-change
   ```

2. The agent's commits carry your Coder account's name and email. To change them, set the workspace's parameters, which restarts it:

   ```bash
   coder restart demo --yes --always-prompt --parameter "git_name=Alice Example" --parameter git_email=alice@example.com
   ```

   Pass both values. Without `--always-prompt`, Coder's CLI 2.40.2 keeps the last start's; with it, it asks for any left out. `--parameter permissions=agentic` sets the mode.
3. Open Claude Code in the repository:

   ```bash
   coder ssh -t demo -- 'cd lemonnetes && claude'
   ```

   Claude Code can't reach the issue tracker. Paste the issue's text, and ask for what you'd ask of a person, such as:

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

   Read the whole diff before you push: a steered agent can hide data, such as the key, in a commit or in `pr.md`. Read its changes to `.github/` closely, or push to a fork first. A workflow it adds or changes runs with the repository's secrets once pushed. Then push the branch, and open the pull request as your own, in your own words, as [CONTRIBUTING.md](../../.github/CONTRIBUTING.md#ai-tools) asks.

## Add another agent

An agent is an image and the variables that point it at the gateway. Build its image as [deploy/coder/claude-code](../../deploy/coder/claude-code/Dockerfile) does, with uid 1000, home `/home/coder`, the agent inside, and `/etc/claude-code/ask.json` and `agentic.json`, which the template copies by mode; for an agent other than Claude Code, they can each hold `{}`. Coder's registry modules that install one at start need the internet.

An agent that speaks OpenAI's API takes `/v1/chat/completions` or `/v1/responses` at `https://lemonade.lemonade.svc:13308/v1`, with the key from the same Secret, trusting `/etc/l8s/ca.crt` for the gateway only. Codex CLI, as of rust-v0.172.0, takes only `/v1/responses`, and is untested with Lemonnetes. The gateway refuses Responses input items other than messages, function calls and their outputs, and reasoning, such as Codex's `custom_tool_call` and `local_shell_call`. Turn off its update checks, such as OpenClaw's `update.checkOnStart`, which the network blocks. Then either:

- **A template of its own:** copy [deploy/coder/template](../../deploy/coder/template) with the new image and variables, and push it under another name. Each person picks one when creating a workspace.
- **One image with both:** add a `coder_app` for the new agent to the template, beside Claude Code's.

## Risks

- **Anthropic doesn't support it:** Claude Code's documentation says Anthropic [doesn't support routing Claude Code to non-Claude models through any gateway](https://code.claude.com/docs/en/llm-gateway). Lemonnetes does that. A new release may break it, so the image pins one until you change it.
- **Anthropic's terms set conditions** for running Claude Code in hosted sandboxes or other agent infrastructure. One is running the binary unmodified, which the Dockerfile does. Check that your use meets its [Legal and compliance](https://code.claude.com/docs/en/legal-and-compliance) page before offering it.
- **Agents share the host's kernel, and the person's key is in the workspace's environment** ([security.md](../security.md#threats)). [values.yaml](../../deploy/coder/values.yaml) sets `CODER_DISABLE_OWNER_WORKSPACE_ACCESS`, so Coder's owners can't open another person's workspace and read its key there; Coder's control plane and template editors still can mount any key. The template limits Coder's own workspace token, so it can't fetch the person's Git SSH key or tokens from Coder.
- **Keep Coder's MCP server off:** its tools run commands and read and write files in every workspace of the person whose Coder login it holds, so a model steered in that MCP client steers them all. [values.yaml](../../deploy/coder/values.yaml) turns on neither the `mcp-server-http` experiment nor the OAuth2 provider it needs; `coder exp mcp server` on a person's own computer still uses their login ([Coder's MCP server](https://coder.com/docs/ai-coder/mcp-server)).
- **Claude Code's token counts read 0,** since Lemonade's Messages API reports no usage. It estimates its context itself, with `CLAUDE_CODE_MAX_CONTEXT_TOKENS`, and compacts on its own. The 0.6B test model returned an empty summary. On a Strix Halo's GPU, Qwen3.6-35B-A3B's summaries kept a planted code it recalled after compacting. Qwen3-Coder-30B-A3B's didn't ([findings](../findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).
- **Some models worked outside the project.** On a Strix Halo's GPU, they used files under the home folder instead of the repository, then reported success: Qwen3-Coder-30B-A3B in 1 of 15 runs, and Qwen3-30B-A3B-Instruct-2507 in 5. Qwen3.6-35B-A3B never did. In a workspace, the repository sits inside the home folder, which wasn't tested.
- **The home folder's size isn't enforced** on K3s's default storage, so an agent can fill the host's disk.

## Uninstall

Remove Coder, its database, and every workspace, with their volumes, keys, and CA:

```bash
helm -n coder uninstall coder
kubectl delete namespace coder
kubectl delete -f deploy/coder/agents.yaml
```

The keys work at the gateway until you close them or delete their Users. End the port-forwards whose process IDs are in `.demo/port-forward.pid`, checking first that each is still `kubectl`, since IDs get reused. Then remove `.demo`. [Uninstall](lemonade-on-kubernetes.md#uninstall) removes Lemonnetes.

## Troubleshooting

**A workspace never connects.** `demo.sh` waits 5 minutes for the agent, then shows the pod. `kubectl -n agents describe pod` shows why:

- `CreateContainerConfigError`, with `secret "l8s-key-<id>" not found` among its events: the Coder user with that ID has no key yet. Issue one, as in [Give a person an agent](#give-a-person-an-agent).
- `ErrImagePull` or `ImagePullBackOff`: the image isn't on the node. Run `demo.sh` again with your distribution.
- `FailedScheduling`, with `Insufficient cpu` or `Insufficient memory`: the node has no room left. `kubectl describe node` shows what its pods request.
- No pod, and `kubectl -n agents get events` shows `FailedCreate` with `no params found for policy binding`: a Service that a binding in [agents.yaml](../../deploy/coder/agents.yaml) names, Coder's or the gateway's, doesn't exist. Point `agents-hosts-gateway` at your release and namespace, as `demo.sh` does.
- `FailedScheduling`, with `didn't match PersistentVolume's node affinity`, on [several hosts](several-hosts.md): the workspace's home folder is on another host than the K3s server, from before workspaces ran there. Stop the workspace, delete its `-home` PersistentVolumeClaim, and start it, with a new, empty home folder on the server.
- `FailedCreatePodSandBox`, with `mounting "sysfs"`, on kind or minikube: the node restarted since `demo.sh` gave it the sysfs a workspace's user namespace needs. Run `demo.sh` again.

**`demo.sh` stops.** The lines before say which step failed. Fix it, and run the script again.

**Claude Code says "SSL certificate verification failed".** The `l8s-ca` ConfigMap is missing or old. Copy the certificate into it again, as `demo.sh` does, and restart the workspace.

**Claude Code says "Not logged in · Please run /login".** The gateway refused the key with a 401: it was closed or expired, or its User was deleted. Claude Code retries for about three minutes first. Issue a new key into the person's Secret, as in [Give a person an agent](#give-a-person-an-agent), and restart the workspace.

**Claude Code says "Failed to authenticate. API Error: 403 no_deployment_for_label: no engine serves that model at this key's tags: …".** No engine serves the template's model for exactly the key's tags. Add one, or issue a key with an engine's tags.

**`claude -p` prints `[claude-code:unrecognized_model]` on stderr.** Claude Code doesn't know the model. Its fixes, `modelOverrides` and `behavesAs`, would give it a Claude model's context, 200,000 tokens or more, over `context_tokens`.

**Claude Code reports another API error.** The gateway refused the request. [Troubleshooting](troubleshooting.md#errors-from-the-gateway) explains the error's code.
