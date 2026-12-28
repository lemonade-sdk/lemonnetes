# How Lemonnetes keeps data apart, and what it doesn't protect against

This page is for anyone deciding whether to trust Lemonnetes with a team's data. It states what Lemonnetes protects, from whom, what it trusts, and what remains, so you can check each claim against [design.md](design.md), [findings.md](findings.md), and the [roadmap](../ROADMAP.md). To report a vulnerability, follow [SECURITY.md](../.github/SECURITY.md).

## What Lemonnetes protects, and from whom

Lemonnetes protects conversations, the caches and GPU memory derived from them, keys, and policy. It defends them against:

- **another person with a key,** at any label, sending any request their key allows, including by mistake;
- **a steered agent,** following instructions it read in a document, web page, or tool result;
- **an author of injected content,** with no key, whose text a model later reads;
- **an unauthenticated client** on the LAN;
- **the supply chain:** a tampered model, image, binary, or dependency;
- **an operator acting outside policy** by mistake: for accountability, not against a malicious admin;
- **a revoked person or agent,** with answers still streaming.

It protects only in part against a **compromised engine**, running an attacker's code from a malicious model file or a bug its input triggers, since engines of different labels share one pod; and a **LAN observer**, who sees and may alter traffic, since TLS hides what crosses the LAN, but not when and how much. llama.cpp has had both kinds of engine bug, such as CVE-2025-52566 and CVE-2026-33298; the pinned Lemonade's build, b12973, is past them.

It **trusts** cluster admins, who are root on the host, the hardware, the kernel and container runtime, the network plugin's NetworkPolicy, and the host's clock ([What it trusts](#what-it-trusts)).

- **The key decides the label, and labels don't share engines.** A conversation reaches only an engine of exactly its key's label, and engines of different labels share no process and no prompt cache. One `lemond` process on each host still parses every label's requests, so a crash or a bug in it affects every label there.
- **Within a label, keys share their engine's prompt cache.** Anyone with a key at a label can check whether someone there recently sent a given prompt.
- **The host's root sees everything.** A workstation's owner is a cluster admin in effect. Root on any joined host holds the keys to every host's Lemonade, kept from the others' only by NetworkPolicy: treat it as reaching every label served anywhere.
- **Agents are contained, not isolated.** Their hardened containers reach only the gateway and Coder, and ask no DNS server, but share the host's kernel and hold their person's key.
- **Tools serve only the labels they're approved for.** The code runner runs each call in a sandbox of its own, with no network, sharing the host's kernel. The docs fetcher serves public sessions only, and reaches only the hosts an operator lists.
- **Revocation stops new requests at once, not streamed answers already under way.**

**Reading this page.** Every mitigation is built unless marked **planned**. A **stated risk** is a gap that remains, closed by a roadmap entry where one exists; an **accepted** risk is one no release plans to close. Words are as in [design.md](design.md), and a person's **clearance** is the tags they may use.

## Threats

What Lemonnetes defends in each area, and the stated risks that remain. [Threat details](#threat-details) gives each threat's mitigations, limits, and roadmap entry.

- **[Between people and labels](#between-people-and-labels):** defends against prompt-cache inference and content leaks across labels, and GPU local memory read between processes. Remaining: prompt timing within a label; engines in one pod share a uid and Lemonade's keys; pasted images and audio reach decoders in Lemonade's pod; forged turns within a conversation.
- **[Keys and stored state](#keys-and-stored-state):** defends against guessed and revoked keys, and stale authorization. Remaining: streaming answers after revocation; a restore's window; Secrets and volumes on the host's disk; clock steps; small User deletions unalerted.
- **[Availability](#availability):** bounds floods before and after the key, and divides CPU and memory. Remaining: no queue by priority or output cap; GPU memory spills; an OOM kill ends every engine.
- **[Agents and apps](#agents-and-apps):** defends against data leaving through the network, and poisoned settings. Remaining: the key in the agent's container; the person as a way out; a shared kernel; workspace files bound to no label; DNS lookups.
- **[Tools](#tools):** defends against unapproved tools and labels, forged tags, and sandboxes reaching the network. Remaining: operators' unchecked claims; a shared kernel; fetched pages unmarked; domain fronting.
- **[The gateway, monitoring, and audit](#the-gateway-monitoring-and-audit):** keeps Lemonade's key from Prometheus and content from audit lines. Remaining: DNS lookups from a compromised gateway; audit trails on the host.
- **[The supply chain](#the-supply-chain):** pins models, images by digest, and the slim image's engine builds by SHA-256. Remaining: engine builds Lemonade's own image installs; `flm` models by name; one download Job for every build.
- **[Several hosts and the network](#several-hosts-and-the-network):** protects pod traffic between hosts, and keeps untrusted hosts from tags and keys. Remaining: one pair of Lemonade keys for every host; unpinned builds hosts mount; a stolen join token; names reaching the LAN's DNS.

**Accepted,** in every release: what clients fetch from the URLs in answers; a workstation owner reading and altering what the workstation serves, and with several hosts, every label served anywhere ([assumption 1](#what-it-trusts)); and a malicious cluster admin.

## What it protects

- **Conversations:** prompts, answers, and tool results. They live in memory in flight, and only apps keep them, such as Open WebUI and an agent's workspace ([where they go](#where-your-data-goes-and-how-long-it-stays)); on disk otherwise only as an engine's core dump, where `core_pattern` pipes cores to a handler that ignores the pod's core limit of 0 (systemd-coredump honors it). The sender, the label's engine, the gateway, the host's root, and Open WebUI's admins can read them.
- **State derived from them:** prompt caches, KV caches, GPU memory, and engine logs, in the label's engine and the GPU. Others at the label can test a guessed prompt against its cache.
- **Credentials:** people's keys, Lemonade's two keys, the gateway's CA and TLS key, and service account tokens. People's keys are kept only as SHA-256 hashes, as Sessions' names, and in plaintext only on their client, in their workspace, and once on the issuing operator's terminal. Lemonade's keys sit in a Secret and its pod's environment, which every engine inherits; the `api-key` also in the gateway, and with Lemonade's PodMonitor, Prometheus. A workspace's key sits in its Secret and container, and anyone who can create a pod or Deployment in the workspace namespace reads every workspace's key.
- **Policy:** Users, Sessions, Models, ModelDeployments, and Tools, objects in etcd that admins and operators reach through RBAC; and the audit trail, the gateway's lines, which anyone reading its pod logs reads, and the API server's [audit log](#the-clusters-own-hardening), which root on the K3s server reads.
- **Availability:** the front door, one gateway replica; people's response times, the engines' slots and the GPU's memory; and a workstation owner's own use of the host's CPU.
- **Integrity of models and software:** model files pinned by SHA-256, and a `vllm` model's snapshot by its commit too, except `flm` models, approved by name; images by digest. Only the download Job, the release workflow, and admins change them.
- **Agents' workspaces:** a persistent volume each, on the host's disk, for the workspace's agent and Coder. On K3s's local-path storage, a deleted volume's files stay on disk, not overwritten.
- **A workstation owner's own data:** home directory, SSH keys, and VPN credentials, on the host outside every pod. The owner, cluster admins, and any pod that escapes can read it.

## Where your data goes, and how long it stays

The gateway and the label's engine hold a prompt and its answer only in memory, until the request ends. No log, audit line, event, or metric holds either, but for two cases below, as [CI checks](../tests/e2e) across every pod's log in the release and the code runner's sandboxes, with tool calls and keys too. The chart refuses the log levels at which Lemonade and llama-server log requests and answers: Lemonade's `debug` and `trace`, and llama-server's verbosity past trace, a log file, or a directory of prompts. The gateway refuses requests llama-server or Lemonade would log as they refused them ([field rules](design.md#field-rules-per-route)), a `grammar`, which llama-server prints whole if it can't parse it, and media from anywhere but inline, whose address llama-server logs.

Two cases remain, at llama-server's default verbosity, which Lemonade passes into the pod's log: an answer its chat-format parser can't read, which it logs from where the parser stopped, as a [warning](https://github.com/ggml-org/llama.cpp/blob/b13171/common/chat.cpp#L2055); and a JSON schema, of a tool's parameters or a response format, with a `pattern` it can't convert, which it [prints](https://github.com/ggml-org/llama.cpp/blob/b13171/common/json-schema-to-grammar.cpp#L1052) at any verbosity, or a `$ref` it can't resolve, which it names in its error.

Two things keep a conversation longer:

- **The engine's prompt cache** keeps a prompt as cached tokens after its request ends: a repeat at the same label reuses all but one of them, as CI checks.
- **Claude Code** keeps each session's transcript, prompts and answers included, under `~/.claude/projects` on the workspace's home volume. `coder stop` keeps the volume, and deleting the workspace deletes it.

A code runner call's program and output end with the call and its sandbox, and Coder's database keeps nothing sent through `coder ssh`. Open WebUI's and image generation's data aren't traced yet.

## Personal data

The operator is the controller of the people's data Lemonnetes holds, and owns its lawful basis, its records, and any impact assessment. No data leaves the operator's hardware for inference: Lemonade runs offline, and its pod reaches no network. [Back up and restore](playbooks/lemonade-on-kubernetes.md#back-up-and-restore) says which of it a backup keeps.

- **Their User,** by name, with their clearance, until removed. Export it with `kubectl -n lemonade get user alice -o yaml`; `l8s user remove alice` erases it and closes every key of alice's at once.
- **Their keys,** as Sessions: each key's SHA-256, label, and expiry, until closed or expired, at most `sessions.maxLifetimeDays`, 30 days by default. `l8s key list` shows them. A key written into a Secret stays there after it closes: delete the Secret, such as a workspace's `l8s-key-<Coder ID>` in `agents`.
- **The gateway's [audit lines](design.md#audit):** the User's and Session's UIDs, the label, model, engine, and node, a tool call's tool, and whether the answer was delivered; no content and no client address. They stay in the gateway's pod log, 5 files of 10 MiB by default, or for your log collector's retention. Note the User's UID, `kubectl -n lemonade get user alice -o jsonpath='{.metadata.uid}'`, then search the gateway's log for it, as [When something goes wrong](#when-something-goes-wrong) shows. The lines go with rotation, or by the collector's tools.
- **The API server's [audit log](#the-clusters-own-hardening):** who changed which object, naming Users and Sessions, never a body, for 14 days by default (`l8s install --audit-days` changes it), set by K3s's `audit-log-maxage`, and by `audit-log-maxbackup` files of `audit-log-maxsize`, 100 MB, enough for twice an idle install's 0.076 GB a day. Root on the K3s server reads it; the files go with rotation.
- **Recent prompts,** as cached tokens in their label's engine, in memory while a slot keeps them. `kubectl -n lemonade rollout restart deploy/lemonade` clears every engine's.
- **Open WebUI's account and every chat,** in plaintext, on its volume with no expiry. The person exports or deletes their own chats; deleting the install's namespace deletes its volume, as [Open WebUI](playbooks/connect-apps.md#open-webui) says.
- **Coder's account, and a workspace's home volume,** Claude Code's transcripts included, until deleted. The image sets Claude Code's [`cleanupPeriodDays`](https://code.claude.com/docs/en/settings-reference#cleanupperioddays) to 30, but its sweep deleted no older transcripts in our tests, so don't rely on it. `coder delete <workspace>` deletes its volume, and `coder users delete <name>` the account; to erase only the transcripts, delete the workspace's `~/.claude/projects`. On local-path storage, a deleted volume's files stay on disk.

## What it trusts

These are assumptions, not defenses; each states what follows if it fails.

1. **Cluster admins, who are root on every host, and root on the K3s server, who is a cluster admin.** Root on the K3s server reads etcd (every key's hash and every Secret), the CA, and the gateway's memory (every label's conversations in flight), so run it on a server or an admin's own workstation. With several hosts, root on any other host reads what that host serves and runs, and Lemonade's two keys, which every host's Lemonade takes: only join hosts whose owners you'd trust with every label. [A host's owner reaching tags their host isn't trusted for](#several-hosts-and-the-network) says what keeps the rest from them.
2. **Admins and editors of the release and sandbox namespaces.** Their roles read Secrets, Lemonade's keys among them, and create pods: a pod with the gateway's labels reaches every label's engines past exact-label routing, and one in the sandbox namespace the code runner's programs. A ClusterRole the chart makes adds every Lemonnetes object to `admin` in every namespace, so the release namespace's admins can also raise a User's clearance and approve a Tool for any tag; elsewhere it grants nothing, since control reads only its own namespace. Creating a Session still takes `l8s:operators`. agent-sandbox's controller, which the code runner needs, can create pods in every namespace, so its token reaches any Secret a pod there can mount.
3. **Hardware and firmware.** On the Strix Halo, the iGPU's IOMMU runs in identity mode, so only the driver confines the GPU's access to memory.
4. **Pods isolate against unknown kernel and runtime bugs.** An escape reaches the host, and with it everything in item 1.
5. **The network plugin enforces NetworkPolicy.** Traffic between a pod and its own node is always allowed, so host processes, host-network pods included, reach Lemonade's port, with Lemonade's key the only check, and the gateway's metrics port, with no check. On K3s, kube-router leaves a new pod's traffic unfiltered until it programs its rules ([k3s issue 14711](https://github.com/k3s-io/k3s/issues/14711)), and may fail to program them when policies land first in a fresh namespace ([k3s issue 15039](https://github.com/k3s-io/k3s/issues/15039)); neither is measured here.
6. **The host's clock is right.** Expiry and audit order depend on it.
7. **Clients keep their keys secret and verify the gateway's certificate by name.** An app with one key, such as Open WebUI, acts as that key's person for everyone signed in to it. Pods in a namespace `l8s connect` set up trust the gateway's CA for any name, which with a CA of your own in `tls.existingSecret` means every certificate it signs ([why](design.md#https-and-what-trusting-its-certificate-means)).
8. **Models are public.** Private models aren't supported.
9. **Labels served by one Lemonade pod trust each other against a compromised engine** ([threats](#between-people-and-labels)). An engine compromised on any host holds the keys to every host's Lemonade.
10. **The client chooses the label.** A request's label is its key's; Lemonnetes doesn't inspect content, and an answer carries no label once a client has it.
11. **Clients fetch nothing an answer names without the person's action.** Lemonnetes can't enforce this: a client that fetches an answer's link or image URL automatically carries data to that server (the EchoLeak pattern, CVE-2025-32711), which rewriting links doesn't stop. Accepted. Open WebUI, with the values Lemonnetes ships, loads images only from itself ([how](playbooks/connect-apps.md#open-webui)).
12. **Hugging Face and each model's uploader, for the catalog's pins.** The pins are Hugging Face's own SHA-256 for each file at a recorded commit, which CI checks again through a second Hugging Face path, refusing a changed file under an old name unless a maintainer allows it. A file that was malicious when first pinned, or whose uploader's account was compromised before pinning, passes both. The pin stops a later swap, not a bad first upload. Lemonade's model list, at its pinned release, chooses which repositories are pinned.

**Out of scope:** physical, firmware, and hardware attacks; confidential computing and engine attestation; a malicious cluster admin; people moving content between labels by hand; model behavior (jailbreaks and harmful or false output, but for forged turns: Lemonnetes filters no content); client devices, and code an agent asks its person to run outside every sandbox; and side channels beyond the prompt cache and GPU local memory, such as CPU cache, power, and contention between labels on one GPU.

## Trust boundaries

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/trust-boundaries.dark.svg">
  <img alt="Numbered badges mark the 14 boundaries, as the sections below number them. Outside the cluster: clients, operators and admins, and the internet. 1: clients and the gateway, with control. 2: control and the API server. 3: the gateway and the Lemonade pod. 4: engines of different labels in the pod. 5: processes sharing the GPU. 6: a workspace, in its namespace, and the gateway. 7: the workspace and Coder's control plane. 8: operators and the API server. 9: the download Job, which fetches from the internet, and Lemonade. 10: answers back to the client. 11: the gateway and agentgateway, which serves the code runner and the docs fetcher. 12: the code runner and its sandboxes, one per call, in their own namespace. 13: the docs fetcher and its egress proxy to the internet. 14: with several hosts, a joined host and the tags it isn't trusted for." src="assets/trust-boundaries.light.svg" width="720">
</picture>

### 1. Clients and the gateway

- TLS, with clients checking the name, and a key per person, stored as its hash.
- [Field rules](design.md#field-rules-per-route) on every route, and caps before the key check.
- Only `invalid_api_key` for a missing or invalid key; the route list, allowed methods, and readiness are public.

### 2. Control and the API server

- Control's RBAC, whose writes to pods an admission policy keeps to Lemonade's, to two annotations and a memory request no lower than the chart's.
- Decisions from watched caches, refused when stale.

### 3. The gateway and Lemonade

- A NetworkPolicy that admits only the gateway, which no host's static pod can pass for.
- Lemonade's `api-key`, one per install, shared by every host's Lemonade.
- Exact-label routing.

### 4. Engines of different labels in the Lemonade pod

- A process per engine, nothing more, behind one `lemond` that parses every label's requests.

### 5. Processes sharing the GPU

- `radv_clear_lds=true` on Vulkan.
- `enforce_isolation` on amdgpu, which a Lemonade pod given a GPU checks where its engines serve more than one label.
- No weights shared between engines.

### 6. A workspace and everything else

- Restricted Pod Security and its own user namespace.
- Egress only to the gateway and Coder, with no DNS server.

### 7. Coder's control plane and the workspaces

- A ServiceAccount limited to the workspace namespace, which admits only restricted pods.
- Coder's own accounts or OIDC.

### 8. Operators and the API server

- RBAC, and an [admission policy](design.md#a-key-per-person) that lets only `l8s:operators`, and whoever may impersonate it, such as a cluster admin, create Sessions, each owned by one User.
- Clearance checked at issue and at every decision.
- The API server's audit log.

### 9. The internet and Lemonade

- Egress only for the download Job, which checks each file's pin, as Lemonade's pod does again.
- Lemonade offline, with all egress denied and without the LAN beacon; its settings from values at each start, so nothing saved through it lasts.
- Its models' volume read-only.

### 10. Answers and the client

- The label header, which an engine can't forge, since the gateway copies only `Content-Type` and `Cache-Control` from Lemonade's headers.
- Lemonade's JSON error bodies pass through as written, naming the key's own engine and its backend's details.

### 11. The gateway and agentgateway

- The `l8s-tags` header, set only by the gateway.
- Control's decision on each `tools/call`.

### 12. The code runner and its sandboxes

- Their own restricted namespace, denying all traffic.
- The runner's Role there alone, to claim and delete SandboxClaims, read Sandboxes, and exec in pods.
- A sandbox per call, cut off before use and deleted after.

### 13. The docs fetcher and the internet

- The fetcher's host list, enforced again by [an egress proxy and NetworkPolicies](design.md#the-docs-fetcher).

### 14. With several hosts, a host and the tags it isn't trusted for

- Node labels only a cluster admin sets.
- Pods holding keys pinned to the K3s server, and static pods' mirrors refused.

Two boundaries have nothing holding them: the host's root and the pods on it, and, beyond Claude Code's own settings, an agent's runs and the workspace files they leave for the next run.

## Threat details

Each threat gives what Lemonnetes does, what remains, and the roadmap entry that closes it, where one exists.

### Between people and labels

**Inferring another person's prompt through the prompt cache.** On a Strix Halo, with llama-server's `--kv-unified`, which the chart doesn't set, a correct guess at another person's prompt was read in 28.0–41.1 ms, a wrong one in 931–1,152 ms ([findings](findings.md#a-shared-engine-tells-one-person-whether-another-person-sent-a-given-prompt)).

- **Across labels:** an engine per label and model, exact-label routing, and cache and slot fields refused. CI checks that a repeated prompt reuses all but one token at its label, and fewer than 8, its template's shared opening, at another.
- **Stated risk, within a label:** one request confirms a guess by its time to first token. The gateway drops the cached-token counts and timings that would confirm it without timing. Published attacks rebuild prompts piece by piece at 50–212 requests per token (PromptPeek, NDSS 2025, by its authors, on SGLang and an A100). Roadmap: [a prompt cache per Session](../ROADMAP.md#engines-and-hardware).

**One conversation's content in another's answer,** from an engine or proxy bug.

- **Mitigation:** `--cache-ram 0` on `llamacpp` and `llamacpp-hrx` engines, against [llama.cpp issue 27148](https://github.com/ggml-org/llama.cpp/issues/27148), and a new connection to Lemonade per request. In 150 runs of concurrent requests at two labels on a Strix Halo, on Vulkan and ROCm, no answer carried another's secret, including under [llama.cpp issue 25992](https://github.com/ggml-org/llama.cpp/issues/25992)'s conditions, which Lemonade's ROCm build fixes ([findings](findings.md#on-a-strix-halos-gpu-on-vulkan-and-rocm-no-answer-carried-another-requests-secret-in-150-runs-of-36-concurrent-requests-including-under-llamacpp-issue-25992s-conditions)); CI runs [the test](../tests/e2e/test_gateway.py) on the CPU.
- **Remains:** [Lemonade issue 3228](https://github.com/lemonade-sdk/lemonade/issues/3228), open, on ROCm. Untested: requests cut or dropped mid-answer, other engines, and other GPUs, which [live cuts](proposals/live-cuts.md)' tests add.

**Reading another process's GPU local memory.** On a Strix Halo, a Vulkan listener recovered a writer's canary, and a ROCm process left all of its local memory to the next ([findings](findings.md#on-a-strix-halo-llamacpp-and-vllm-on-rocm-ran-in-a-restricted-pod-and-a-rocm-process-left-all-of-its-gpu-local-memory-for-the-next-process-to-read)).

- **Mitigation:** `radv_clear_lds=true` in every Vulkan engine, after which listeners recovered nothing in the runs measured. ROCm has no such setting, so amdgpu's `enforce_isolation` runs one GPU process at a time and clears local memory between them: a ROCm reader then matched a writer beside it in 0 of 20,000 launches ([findings](findings.md#on-a-strix-halo-amdgpus-enforce_isolation-kept-a-rocm-writers-local-memory-from-a-reader-running-beside-it-and-two-engines-then-took-turns)). `l8s install` and `l8s join` set it on every amdgpu GPU that offers it with the cleaner shader, at each boot, whatever its engines, and name any that can't; `--no-gpu-isolation` sets it to 0, removing a rule l8s wrote, never one an admin wrote. A Lemonade pod given a GPU refuses to start engines of more than one label where any partition of an amdgpu GPU doesn't read 1, or lacks the cleaner shader, whatever the engines' backends, since one can change as an engine loads.
- **Cost:** engines running at once take turns ([design](design.md#the-back-end-and-gpu-local-memory-cleared)), and so does a workstation owner's desktop, at a cost not measured.
- **Stated risk:** with `--no-gpu-isolation`, or on a GPU that can't isolate, a ROCm engine's local memory and a workstation owner's GPU programs running beside it reach each other, though the pod's check keeps other labels' engines off the host. GPU state beyond local memory is untested. AMD-SB-6010 lists Strix Halo as affected by LeftoverLocals.

**A compromised engine crossing labels inside the Lemonade pod.**

- **Mitigation:** a process per engine; ptrace between them blocked by a `kernel.yama.ptrace_scope` of 1 or more, which the pod checks at start; only the gateway reaches Lemonade over the network.
- **Stated risk:** engines share Lemonade's uid, environment, and network namespace, so one can reach another's port and `/slots`, take over its port, read its open files, and, without Yama, where the pod starts with a warning, read its memory. Each inherits Lemonade's `api-key` and `admin-api-key`: enough to reach every label's engine past exact-label routing, read `/v1/stats`, `/v1/slots`, and `/logs/stream`, and load models with its own arguments, which can drop the chart's `--cache-ram 0`. The pod isn't user-namespaced. Roadmap: [engines as their own pods](proposals/engine-pods.md), [a user per engine](../ROADMAP.md#engines-and-hardware), and [Lemonade's keys kept from its engines](../ROADMAP.md#engines-and-hardware).

**An engine escaping to the host.** Engines run in a restricted pod with no capabilities and a read-only root. Every label's engines share the host, and `/dev/kfd`, which AMD's device plugin gives every GPU pod, widens an escape's reach. **Stated risk:** Lemonade's own image, which `slim: false` and `vllm` engines run, carries a compiler, so a compromised engine can build code in the pod, and kernel headers with hundreds of HIGH and CRITICAL CVEs, none with a fix, which the image scan skips. Roadmap: [engines as their own pods](proposals/engine-pods.md).

**An image or audio file reaching the engine.** On `/v1/messages`, Lemonade drops images inside tool results, so an agent reading an image file sends none. For speech to text, the gateway [rebuilds the form](design.md#the-routes) from an uploaded file, never a path on the host. **Stated risks:** an image in a person's own message reaches a vision model's image decoding; a text-only model answers it with HTTP 500. Audio reaches whisper.cpp's decoding in Lemonade's pod, where a bug makes a compromised engine. Roadmap: [engines as their own pods](proposals/engine-pods.md).

**Forging turns with a chat template's control tokens,** such as `<|im_start|>`, in a message or a tool result, which llama-server reads as the template's own ([findings](findings.md#a-chat-templates-control-tokens-in-a-message-or-tool-result-forge-turns-in-its-conversation)). The label header and audit lines come from the gateway, so nothing crosses to another person or label. **Stated risk,** until the chart sets the flag below, and for other templates: in one conversation, a forged turn steers the model, and through a tool result, an agent. llama.cpp's opt-in, Jinja-only `--no-chat-input-special` made the tokens plain text in every place measured on Qwen3-0.6B's template ([findings](findings.md#on-llamacpp-b13298---no-chat-input-special-made-a-chat-templates-control-tokens-plain-text-in-every-place-measured)), and the chart will set it once Lemonade carries b13298 or later; other templates may differ, and its help calls it [not a security feature](https://github.com/ggml-org/llama.cpp/blob/b13298/common/arg.cpp#L3888-L3896).

### Keys and stored state

**Using the service without a valid key, or with a stolen one.** [Keys](design.md#a-key-per-person) are 32 random bytes, kept only as SHA-256 hashes, and capped at 30 days by default; before a valid key, a client gets only `invalid_api_key`. A stolen key works from anywhere on the LAN until revoked or expired, within 7 days for the keys the agents playbook issues to workspaces, and audit lines omit the client's address. The issuing operator sees each key, so could act as its person; so can whoever reads the Secret `l8s connect` writes it to. Roadmap: [keys encrypted to each person](../ROADMAP.md#the-gateway).

**Sending with the wrong key:** a person cleared for two labels uses the other one. The label header on every answer shows it, but the content reaches an engine not cleared for it. Roadmap: [a front door per label](../ROADMAP.md#the-gateway).

**Content after revocation.** Closing a key, or [anything else that revokes it](design.md#revocation), refuses its new requests at once, and withholds answers not yet streamed. Removing an engine refuses its new requests, but lets its open answers finish, unstreamed ones included. **Stated risk:** a streaming answer runs to its end, up to its slot's `ctxSize`: minutes at the agents template's 8,192-token cap ([derived](design.md#bounds-before-and-after-the-key)), or until its client reads none of it for 60 s. A running tool call runs up to `tools.codeRunner.runSeconds`, and a revoked person's workspace until stopped in Coder. Roadmap: [live cuts](proposals/live-cuts.md); [self-service agents](proposals/firecracker-agents.md#the-agent-controller).

**Authorization going stale when the API server stalls.** Everything is refused within 80 s of a stalled or failed watch, so up to 80 s of decisions rest on possibly stale state. Concurrency tests check that nothing is granted after a revocation.

**A restore reviving revoked keys.** [Back up and restore](playbooks/lemonade-on-kubernetes.md#back-up-and-restore) keeps K3s's token, which decrypts backups, off the host, and deletes every Session once restored, so people get new keys. **Stated risk:** between K3s's start and that deletion, keys closed after the backup work again; nothing keeps the gateway stopped meanwhile, and no drill checks it. The [upgrade playbook](playbooks/upgrade.md#move-to-the-new-networks)'s move saves the Sessions just before it stops the cluster, and has the operator close keys before the save, and again, after the restore, any closed since: its restore revives every Session it saved, so a key closed after the save works again until then.

**Secrets read from the K3s server's disk or a copy of it.** K3s keeps every Secret, Lemonade's keys, zot's push password, and the gateway's TLS key among them, in its datastore, SQLite on the K3s server. `l8s install` on Linux and the several-hosts playbook turn on K3s's `--secrets-encryption`, with a key K3s keeps on the same disk, and set no `--cluster-init`, so there's no off-host etcd snapshot. **Stated risk:** the disk, or a copy of the datastore with the key beside it, still gives every Secret; a copy of the datastore alone doesn't. Secrets written before encryption was on, as by an older `l8s install`, stay unencrypted until `k3s secrets-encrypt reencrypt`. Rancher Desktop, on Windows, takes no K3s flags, so its Secrets stay unencrypted. Roadmap: [several hosts](proposals/several-hosts.md).

**Volumes read from a host's disk or a copy of it.** On K3s's local-path storage, the default, each volume is plain files under `/var/lib/rancher/k3s/storage`: the models, Open WebUI's accounts and chats, Coder's database, and agents' workspaces. **Stated risk:** whoever reads the host's disk, or a copy of it, reads every volume on it. Encrypt the disk under that path, such as with LUKS, or use a StorageClass that encrypts.

**Deleting Users by mistake,** such as all of a namespace's. With `metrics.gatewayPodMonitor`, `L8sUsersDropped` fires when over half of a namespace's Users go within an hour. **Stated risk:** a deleted User's keys stop at once; a smaller deletion, or no PodMonitor, raises no alert.

**Shifting the host's clock.** chrony, as distributions configure it, steps the clock only in its first updates after start and otherwise slews it, so an hour's shift takes at least 12 hours. **Stated risk:** a step forward expires every Session, and a step back revives expired ones not yet swept; restarting chronyd or the host reopens its window for steps. `l8s key create` computes a key's expiry from the operator's own clock. No fix is designed.

**Unauthenticated clients reaching the host's other listeners.** Each listener has its own authentication, such as the API server's and the kubelet's. Lemonnetes adds no host firewall, and the gateway's LoadBalancer Service also opens a NodePort on every node: the chart doesn't set `allocateLoadBalancerNodePorts: false`.

### Availability

**Floods at the front door, and one person holding an engine.** The [bounds](design.md#bounds-before-and-after-the-key) before and after the key check hold per address, person, label, and engine. One key runs 2 tool calls at once, each ending, with its sandbox, when its client leaves.

- **Remains:** 8 source addresses can hold all 512 connections, reopening each as it closes. Four people can hold the whole body budget, each with bodies that never arrive, for 30 s at a time; so can queues at four labels whose engines are full, each holding its quarter in real prompts, until slots free or the 300 s slot wait ends. Behind a load balancer that rewrites source addresses, as Kubernetes' default `externalTrafficPolicy` does on some distributions, one client without a key can hold the shared address's 64 and lock out the rest.
- **Stated risks:** with no queue by priority, an agent burst, or one key, can hold an engine's 4 running requests. With no output cap below `ctxSize`, one request can hold a slot for minutes, and a client that reads a little each minute holds it until all but the last 256 KiB of the answer, beyond what hyper and the kernel buffer, is read. Roadmap: [the queue by band](proposals/queue-by-band.md); [a per-engine output cap](../ROADMAP.md#the-gateway).

**Agents and engines starving each other.** On a Strix Halo, 48 busy synthetic agents cut decode to 0.667 of the engine alone ([findings](findings.md#busy-agents-slow-the-engine-even-when-they-move-no-memory-and-more-when-they-do)). Requests, limits, and a PriorityClass divide CPU and memory; planned, a ResourceQuota on workspaces, and a CPU weight for a workstation's owner.

- **Stated risks:** an engine past the GPU's memory that the chart's check misses, such as one `l8s models load` adds, loads anyway and spills silently, decoding slower ([findings](findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)). An OOM kill in the Lemonade pod ends every engine. A workstation owner's desktop has no CPU priority over pods. Each pod's PIDs are capped at 4,096 where `l8s install` or the several-hosts playbook installs K3s on Linux; on Windows, in Rancher Desktop, and on other distributions, nothing caps them until the kubelets set `podPidsLimit`.
- **Roadmap:** [GPU memory that Kubernetes counts](proposals/gpu-memory-ledger.md); [the eviction ladder](proposals/gpu-memory-ledger.md#the-eviction-ladder); for the owner's CPU priority, [several hosts](proposals/several-hosts.md).

### Agents and apps

**A steered agent sending data out.** A workspace reaches only the gateway and Coder's control plane, and asks no DNS server.

- **Stated risks:** the agent can read the key in its container. The person is a way out: the agent's commits and files reach their clone through `git fetch`, and wherever they push, so a steered agent can hide the key or the label's code there. In `agentic` mode, Git and Python run any program, so the pod, not Claude Code's allow list, is the boundary. Tool calls inside the workspace are neither checked nor logged. An answer's URLs reach the person's client (accepted).
- **Roadmap:** for the key, [a key-holding sidecar](../ROADMAP.md#tools-and-agents) and [Firecracker agents](proposals/firecracker-agents.md); none yet for the rest.

**An app in the cluster sending data out.** `l8s connect`'s NetworkPolicy allows egress only to cluster DNS, the gateway, and the namespace's own pods. `--internet` adds HTTPS for a public key only: `connect` refuses it with `--label`, or with a tagged key, or one it can't check, in its Secret, before it applies anything. It writes a key only if the Secret is as it read it. Without `--internet`, it closes the policy to the internet before it writes; with it, it opens the policy after, reads the Secret again, and closes the policy if the key changed or the read fails.

- **Stated risks:** `l8s connect` checks only the Secret it writes, as it runs, so a tagged key that `l8s key create --secret` writes later, there or in another Secret, or a policy of the namespace's own, reaches the internet. Cluster DNS forwards external names, so lookups can carry data out. Roadmap: [the DNS allowlist](proposals/dns-allowlist.md).

**An agent escaping its container.** Workspaces run under restricted Pod Security, with no ServiceAccount token, limits, and their own user namespace, the mitigation runc's advisory GHSA-9493-h29p-rfm2 names. A node whose kernel lacks idmap mounts (Linux 6.3 or later) fails every workspace pod, rather than silently running it in the host's user namespace. **Stated risk:** until workspaces run under a VM runtime, agents share the host's kernel, so an escape reaches the host, its Secrets, the cluster's database, and the CA. Roadmap: [agents in Firecracker microVMs](proposals/firecracker-agents.md).

**Poisoning an agent's workspace** for later runs, such as allow rules in Claude Code's `.claude/settings.local.json` or a `CLAUDE.md`. Claude Code takes its settings, MCP server, endpoint, and its commands' environment only from the image and the template ([what each locks](playbooks/agents-with-coder.md#open-claude-code)). The shell's startup files are the image's, read-only. In `ask` mode, Claude Code asks before every Git command. The workspace's environment outranks a repository's config for the git keys that run programs and take one value. **Stated risk:** workspace files persist across runs, bound to no label: a repository's own `CLAUDE.md` files, which a later session in that checkout reads, and its `.git`, whose diff and merge drivers, `diff.external`, and aliases still run programs on `git diff`, a merge, and the alias, in `agentic` mode or a person's terminal. Roadmap: [wiping a workspace when its label changes](../ROADMAP.md#tools-and-agents).

**Reading workspaces' keys through Coder.** Coder's ServiceAccount is limited to the workspace namespace, and `CODER_DISABLE_OWNER_WORKSPACE_ACCESS` keeps Coder's owners from opening another person's workspace. Still, Coder's control plane, and anyone who can edit templates, can mount any Secret there, so read every workspace's key. No signatures or attestations for Coder's chart and images were found (checked 2026-12-01).

### Tools

**A tool passing one label's data to another, or out.** Control, then agentgateway, allow a call only of a tool a Tool names, for a session whose label [the Tool serves](design.md#who-a-tool-serves). agentgateway shows each tool only as the Tool states it, so a tool a server adds after approval stays hidden and refused, and no server's `initialize` instructions reach a client. Each code runner call gets a new sandbox, with no network, deleted after it.

- **Stated risks:** the code runner's process sees every label's programs and output in flight, as the gateway does, and keeps none. A call running when its Tool is deleted runs to its end, up to `tools.codeRunner.runSeconds`. agentgateway's tool list lags a Tool's change by up to about a minute; control refuses a deleted Tool's calls as soon as its watch sees the deletion. A `perLabel` Tool that doesn't reach the internet is refused until built. A Tool's `isolation` and `internet` are its operator's claims, which nothing checks: the operator writes the tool server's NetworkPolicy, and a server that keeps state, declared `perCall`, carries one label's data into another's answers. A Tool's `inputSchemas` have no size limit, and Tools whose configuration passes a ConfigMap's 1 MiB leave agentgateway on its last configuration until one shrinks or goes.
- **Roadmap:** [tools beyond the code runner](proposals/tools.md).

**Using another key's MCP session.** The gateway refuses an MCP session to any key but the one that began it.

**Forging the tags header to agentgateway.** The gateway sets `l8s-tags` from the key's Session, passes on only `Accept` and MCP's session and version headers of a client's, and alone reaches agentgateway through NetworkPolicy. A pod that reaches it despite the policy, such as a process on its node, can claim any tags ([assumption 5](#what-it-trusts)).

**Code from a tool call reaching the network or the cluster.** The sandbox namespace, and agent-sandbox's own policy for it, deny all traffic, and sandboxes have no token or service links. A program runs only once its sandbox reaches neither cluster DNS nor the internet ([assumption 5](#what-it-trusts)), checked each second as it starts, then each 30 s, so one that reaches either again leaves the ready sandboxes within about 30 s. **Remains:** the check tries two addresses, so it shows the policy applies, not that every address is refused, and counts a path slower than 2 s as cut off. It holds only while cluster DNS answers, which the runner checks from its own pod before each call, up to 30 s after the sandbox's last check.

**Code from a tool call escaping its sandbox.** Each sandbox runs under restricted Pod Security, with its own user namespace, a read-only root, no capabilities or token, and CPU and memory limits, and is deleted after the call; with `hostKinds`, sandboxes run on the K3s server alone, and the runner's exec reaches only their namespace. **Stated risk:** a sandbox shares the host's kernel, so a kernel or container-runtime exploit reaches the host, as for agents; `tools.codeRunner.sandbox.runtimeClassName` takes a VM runtime class once one is installed. Roadmap: [agents in Firecracker microVMs](proposals/firecracker-agents.md).

**Instructions in a fetched page,** on a listed site, or one an attacker can edit there, such as a forum post. The docs fetcher serves public sessions only, so a model steered there holds no tagged data, and fetches only listed hosts.

- **Stated risk:** fetched pages reach the model unmarked, with only the tool's description to say they're not the person's instructions. Every answer's `L8s-Label` header says `integrity` `untrusted`, but no client reads it. A steered model acts with whatever else its key allows: in a workspace, the person's repository and shell, and fetches to listed hosts, whose URLs land in those sites' logs. Claude Code, in its default mode, asks the person before each tool call and command; Open WebUI, and Claude Code with edits accepted automatically or permissions bypassed, don't. Roadmap: [tools beyond the code runner](proposals/tools.md).

**The docs fetcher reaching past its list,** through a bug in it or a page that exploits its HTML parsing. The fetcher checks the list, and [the network](design.md#the-docs-fetcher) checks it again through the egress proxy, as CI checks; it runs restricted, with no token and a read-only root. **Stated risk:** inside a tunnel to a listed host, the fetcher chooses the TLS server name and HTTP `Host` header, so a compromised fetcher reaches any site on a CDN that a listed host shares and that routes by them (domain fronting). It holds only public sessions' requests. Its DNS lookups reach the host's resolvers through cluster DNS. A LAN or cluster outside the private and other special ranges must be added to `egress.extraExcludedCIDRs`, or the proxy reaches it.

### The gateway, monitoring, and audit

**Compromising the gateway,** which carries every label in flight. It's Rust, with caps before the key check, and egress only to cluster DNS, Lemonade, the API server, and, with tools on, agentgateway. Every pull request fuzzes its parsing of keys, body limits, JSON fields, forms, `/mcp` messages, and engines' answers and event streams, but not of Lemonade's `/health` and `/metrics` answers, nor HTTP and TLS, left to hyper and rustls; `cargo deny` checks its dependencies. A compromised gateway reads every label's conversations in flight and holds Lemonade's key. **Stated risk:** it, or a compromised engine, can send data out in DNS lookups. Roadmap: [the DNS allowlist](proposals/dns-allowlist.md).

**Lemonade's key through monitoring.** Lemonade's PodMonitor is off by default, and the chart refuses it with the gateway, which [relays](design.md#metrics-and-the-dashboard) Lemonade's metrics with no key. Without the gateway, the PodMonitor gives Prometheus Lemonade's `api-key`, which in the pinned Lemonade release can load models with its own engine arguments, and the playbook's NetworkPolicy for it opens Lemonade's whole port to Prometheus. Roadmap: [a metrics-only key for Lemonade](../ROADMAP.md#engines-and-hardware).

**Tampering with or denying the audit trail.** [Audit lines](design.md#audit) say whether each completed request's answer was delivered or withheld. Every refusal of a request under a valid key writes exactly one line with its code, which unit tests check for chat completions, the model list, and `/mcp`; one refused before a valid key writes none. **Stated risk:** both trails stay on the host. The gateway's lines are its pod's log, and the API server's audit log keeps [14 days](#the-clusters-own-hardening), unless `--audit-days` says otherwise; root can alter either, and a loop of refused requests can push the gateway's out of the kubelet's log rotation. For longer retention or tamper evidence, ship both off the host, such as with Fluent Bit or Vector, to append-only storage.

### The supply chain

**Known vulnerabilities in Lemonade's image.** By default, Lemonade's pods and Jobs run Lemonnetes's [slim image](design.md#lemonades-image): `lemond` on Debian 13 with no compiler, apt, bash, or LLVM, and Mesa's AMD driver built from source. Each pull request fails on a fixable HIGH or CRITICAL it adds, and main's pushes and the nightly run fail on any. On 2026-12-28, Trivy 0.76.2 found 165 vulnerability IDs in it, 19 of them HIGH or CRITICAL and none with a fix, against 1,751 and 402 in Lemonade's image. `slim: false`, and every pod with a `vllm` engine, run Lemonade's own image, compiler and all. `lemond` links some libraries statically, libcurl among them, and no package names Mesa's driver, so no scanner sees them.

**Tampered models, engine builds, or images.** Images are pinned by digest, and every model file by SHA-256, checked before Lemonade registers it and again whenever it changes, with Lemonade out of rotation while a served file differs; CI checks each catalog pin through a second Hugging Face path ([assumption 12](#what-it-trusts)). Lemonade's pod can't write the models' volume. Only the download Job, with several hosts the ROCm build Jobs, and the docs fetcher's proxy reach the internet. Releases are attested, with SBOMs, Trivy scans, and zizmor.

- **Remains:** Lemonade's own image, which `slim: false` and `vllm` engines run, and from which the slim image copies `lemond`, is unsigned. The slim image pins, by SHA-256, every Linux build of llama.cpp, whisper.cpp, stable-diffusion.cpp, and Kokoro that the chart's backends select, and AMD's ROCm runtime, and Lemonade refuses other bytes under their names; CI checks the pins against GitHub's digests and AMD's ETags, downloading no build. Without them, Lemonade checks such a build against the digest GitHub reports at download, which a replaced release asset changes too, and the ROCm runtime not at all. Lemonade's own image has only Lemonade's pins, `llamacpp-hrx`'s and vLLM's among them, and in either image, FastFlowLM, and a build a `settings` `_bin` names at another release, rest on that check. The daily Trivy scan misses the llama.cpp builds the download Job fetches. A pin stops a swap, not a pin to an old, vulnerable release, and keeps the chat template a GGUF file had when pinned, where hidden instructions can hijack an agent's tool calls while the weights stay clean (Fogel et al., arXiv 2602.04653).
- **Stated risks:** `flm` models are approved by name, not pinned files, so they load whatever their source serves under that name at download; their files stay writable by Lemonade's pod, and `flm` isn't tested. On one host, one download Job installs every recipe's build and imports every model in one container, with the models' volume read-write, and the pins cover model files, not builds: code from any one download, even for a model approved only for public data, can replace the builds every label's engines run. Roadmap: [verified engine builds and a signed Lemonade image](../ROADMAP.md#engines-and-hardware).

### Several hosts and the network

**Reading or injecting pod traffic between hosts.** With `hostKinds`, each request crosses the LAN from the gateway on the K3s server to the engine's host, and a tool call may cross it to agentgateway. `l8s install` and the playbook install K3s with `--flannel-backend=wireguard-native`, which encrypts and authenticates all pod traffic between hosts, so a LAN observer can neither read it nor send packets into it. **Stated risk:** on a K3s server installed without it, as with K3s's default VXLAN backend, pod traffic between hosts is neither encrypted nor authenticated: a LAN observer reads prompts, answers, tool calls, and Lemonade's `api-key`, and can send packets with the gateway's pod address as their source, which NetworkPolicies, matching by address, admit: with the `api-key`, to every label's engines on other hosts, past exact-label routing; and to agentgateway, when it runs on another host than the gateway, with any `l8s-tags`.

**A client's replies routed into the cluster,** when its VPN or Wi-Fi address falls in a pod, Service, or Docker network. `l8s install`, the several-hosts playbook, and CI put them in 198.18.0.0/15, which no network hands clients ([design](design.md#distributions-networkpolicy-and-windows)), and the chart's egress to the internet excludes it. **Stated risk:** a cluster `l8s install --no-k3s` installs on keeps its own networks, and Docker's own networks stay in 172.17.0.0/12 and 192.168.0.0/16 unless [daemon.json moves them](playbooks/several-hosts.md#keep-dockers-networks-off-clients-addresses).

**A LAN peer reading the registry,** which serves pulls with no credential. Its TLS comes from a CA whose key stays off the cluster, and zot's NetworkPolicy admits only `registry.clients`, the download and ROCm build Jobs, and the registry-status Job. **Stated risk:** anyone in `registry.clients` can list, pull, and copy every image, so learns which models and builds the team runs: public downloads, not conversations.

**Tampering with the images hosts mount.** Only the download Job, on the K3s server, and the ROCm build Jobs push, each with a password the chart makes, in a Secret only its push container mounts; the ROCm build Jobs' password, `l8s-rocm-push`'s, writes ROCm builds only. A Job pushes only the images it packs, and nothing at all if the downloading container left a link or a special file among them. Every host checks every model file against its pin before Lemonade starts. zot's one port can't tell a push from a pull, so the password is the gate.

- **Stated risks:** no build hosts mount carries a pin, so a build pushed with a password reaches every host that mounts it. Root on the host that builds a GPU family's ROCm builds, its family's first by Node name, can read `l8s-rocm-push`'s password, as its node may read the Secrets its pods mount, and replace every family's ROCm builds, which every ROCm host runs: that host's owner must be trusted for every tag any ROCm host serves. A ROCm build Job reaches the internet while it holds a host's GPU, though no engine runs there then.
- **The Jobs' egress:** both Jobs reach the internet as the [download Job](design.md#lemonades-keys-and-no-internet) does, or with `proxy.https`, only the proxy. A LAN or cluster outside the private and other special ranges must be added to `egress.extraExcludedCIDRs`, or the Jobs reach it. The policy can take effect a few seconds after a Job's pod starts, so code that connects at once may get through, as a new sandbox did on kind ([findings](findings.md#a-new-sandbox-reached-the-internet-and-the-api-server-before-its-networkpolicy-applied-waiting-until-it-reaches-neither-cluster-dns-nor-the-internet-made-a-sandboxs-start-290-s)); K3s's built-in policy controller isn't measured, and the Jobs have no readiness check to wait it out.

**One host serving another a changed copy** through Spegel, K3s's embedded registry. Every host checks every model file against its pin before Lemonade starts. **Stated risk:** Spegel trusts every node equally, so a host can serve any image it holds to any other, and every host learns which images each holds. A changed build isn't caught. Roadmap: [several hosts](proposals/several-hosts.md).

**A stolen or altered join token,** which `l8s node token` prints: K3s's token, which pins the cluster's CA, with the server's address, K3s version, and registry CA.

- **Mitigation:** `l8s join` reads it from a file or standard input, never the command line, and keeps K3s's token readable by root alone. It expires after 30 minutes by default. A machine joined with it serves no tagged engine until a cluster admin trusts it, and no engine at all until a cluster admin admits it, with `l8s node add` or `l8s node admit`, which record its join ID and its Node's UID where only cluster admins may write. A Node deleted and made again under its name needs admitting again. `l8s node add` admits and trusts only the Node of the name it made its token for, registered after the token and reporting the token's ID.
- **Stated risk:** whoever reads the token before it expires can join a machine of theirs under a node name that hasn't joined yet, or one whose Node was deleted, since K3s holds a name for its first machine only while the Node exists ([how](https://docs.k3s.io/architecture#how-agent-node-registration-works)), including the name `l8s node add` made it for, before its host does. Whoever alters it can join the host to their own cluster, whose admins are then root on it ([assumption 1](#what-it-trusts)), and choose the registry CA it pulls with.
- **What `join` changes:** with ufw on, it opens every port to the pods' and Services' networks on K3s's bridge and WireGuard interfaces alone, where a machine on the LAN can't forge their addresses, and K3s's ports to the LAN it shares with the server, and refuses a cluster outside those networks. It points timesyncd at `--time-server` ([assumption 6](#what-it-trusts)). Roadmap: [several hosts](proposals/several-hosts.md).

**The host's owner reading or altering what it serves.** Nothing stops it: root reads what its host serves. Accepted ([assumption 1](#what-it-trusts)). [Several hosts](proposals/several-hosts.md) would serve a label only on workstations whose owners are cleared for it.

**A host's owner reaching tags their host isn't trusted for.** With `hostKinds`, a workstation's owner is root on it.

- **Engines:** a host serves only engines whose tags its Node's labels all trust. The labels sit under `node-restriction.kubernetes.io/`, which NodeRestriction refuses to a node's own credential, so only someone who may update Nodes, a cluster admin by default, trusts a host. Control checks them at each decision, so a removed label cuts the host's engines for that tag at once.
- **Keys:** every pod that holds a person's key or carries other labels' data runs on the K3s server: the gateway, agentgateway, the code runner and its sandboxes, and pods in a namespace `l8s connect` labels or labeled `l8s.lemonade-server.ai/on-server`, as the playbooks label Coder's and its workspaces', and agent-sandbox's, whose controller can create pods in every namespace. The chart pins them, and zot, by the server's Node name, since a host's kubelet may set its own `kubernetes.io/hostname` label to the server's, and refuses there a pod that names another Node, or a binding to one, since a Node's kubelet reads the Secrets of the pods bound to it.
- **Static pods:** an admission policy refuses every pod a node creates, a static pod's mirror, in the release's namespace, its sandboxes', and those labeled `on-server`, so no NetworkPolicy takes a host's static pod for the gateway. CI checks that a host's own credential can't set a trust label, and that a static pod with the gateway's labels on an untrusted host reaches no other host's Lemonade.
- **Stated risks:** every host's Lemonade takes the same two keys, which root on any host reads from its own Lemonade's pod; only NetworkPolicy, which admits the gateway's pod alone, keeps that root from other hosts' Lemonade. A pod holding a key in a namespace no one labels runs on any host. Root on a ROCm family's first host can replace every ROCm host's builds, as above. A host's kubelet may label it `svccontroller.k3s.cattle.io/enablelb=true`, so ServiceLB publishes the gateway's address there too, and the host forwards those clients' TLS, seeing their addresses and traffic's sizes, never its content. Nothing checks a label against the owner's clearance: the admin who sets it consents for the owner. Roadmap: [several hosts](proposals/several-hosts.md).

**Traffic metadata.** Whisper Leak (arXiv 2511.03675) inferred chat topics from TLS record sizes and timing, and random padding cut one classifier's AUPRC only from 97.5% to 92.9%. TLS hides content, not streamed answers' sizes and timing, and the leak on Lemonnetes's own streams isn't measured. Roadmap: [padding for streamed answers](../ROADMAP.md#the-gateway).

**Internal names reaching the LAN's DNS,** through a pod's search domains, which end with the host's. Lemonnetes's pods, and the apps its playbooks set up, name Services so they resolve in the cluster, or from `/etc/hosts`, before any of the host's domains, and CI fails if CoreDNS's query log shows a Service's name reaching the upstream resolver. **Stated risk:** a name the cluster doesn't answer, such as a Service not made yet or a headless one with no ready pod, falls through to the host's search domains, as does an IPv6-only lookup, such as Envoy's default, past the cluster's empty answer. The full name, `<name>.<namespace>.svc.cluster.local`, reaches the host's domains first; with a trailing dot it makes one query, but httpx 0.29, the OpenAI Python SDK's client, rejects the certificate for it. Apps and blueprints should name a Service as `<name>.<namespace>.svc`, and set `publishNotReadyAddresses` on a headless Service looked up before it's ready.

## The cluster's own hardening

On Linux, `l8s install` and the several-hosts playbook set up the K3s server, and `l8s join` each other host, as [K3s's CIS hardening guide](https://docs.k3s.io/security/hardening-guide) does. On every pull request, CI runs kube-bench 0.17.0's `k3s-cis-1.11` profile on a K3s v1.37.2+k3s1 server and a joined host set up this way, and fails on any failed check but 1.2.26, below.

- **The API server's audit log,** `/var/lib/rancher/k3s/server/logs/audit.log` on the K3s server, in a directory only root may read. It records each request's user, groups, verb, object, source address, and answer's code, never a body: CI reads a Secret and finds its name there, but not its value. So a Session's name, its key's SHA-256, reaches it. It skips Leases, and the gateway's watches and their lists, three quarters of an idle install's volume, but keeps the gateway's writes and every other read, a refused one included, so a stolen gateway token probing for Secrets leaves its lines. It rotates at 100 MB and keeps 14 days by default, in at most 22 old files, 2.2 GB, twice what an idle install writes in that time; `l8s install --audit-days 30` keeps 30, in at most 46.
- **Admission:** restricted Pod Security in every namespace that sets no level of its own, but kube-system, so a namespace for other workloads, such as [the dashboards'](playbooks/dashboards.md), needs a label; a cap of 5,000 events a second; and no Service with an external IP, which can take another address's traffic (CVE-2020-8554).
- **Service account tokens** expire after an hour, rather than a year; Lemonnetes's components read theirs again every minute.
- **A kernel panic reboots the host.** Every kubelet, K3s's included, sets `kernel.panic=10` and `kernel.panic_on_oops=1` as it starts, so a host reboots about 10 s after a kernel panic, and a kernel oops panics; amdgpu has had oopses, such as [CVE-2025-40288](https://nvd.nist.gov/vuln/detail/CVE-2025-40288). The hardening keeps them, with the kubelet's other kernel settings, from boot, and passes `--protect-kernel-defaults`, so the kubelet refuses to start if they're changed. On a shared machine, `--no-panic-reboot` instead adds a unit that sets both back to 0 after each start of K3s ([how](playbooks/several-hosts.md#on-a-shared-machine-hang-rather-than-reboot-on-a-kernel-panic)): a panicked kernel then hangs the host until someone resets it, and the kubelet's kernel settings are neither kept from boot nor checked, though K3s's guide asks for both.
- **The kubelet on every host** runs every container under the runtime's seccomp profile unless its pod asks for another, serves TLS with only forward-secret, authenticated ciphers, and caps each pod at 4,096 PIDs.
- **K3s's own defaults** cover the rest: no anonymous requests, Node and RBAC authorization, no kubelet read-only port, rotated certificates, and files readable by root alone.

Not applied, and why:

- **1.2.11 AlwaysPullImages:** images loaded with `--image-archive`, or on a host without a registry, have nowhere to be pulled from.
- **1.2.20 `--request-timeout`:** K3s keeps the API server's 60 s, which the benchmark changes only if needed.
- **4.2.5 `--streaming-connection-idle-timeout=5m`:** the kubelet's default, 4 hours, doesn't fail it, as CI checks.
- **1.2.26 `--etcd-cafile`, failed:** the K3s server keeps its datastore in SQLite, through a local Unix socket, not etcd.
- **4.2.12 kubelet ciphers, warned:** set; kube-bench misreads the last cipher's name from K3s's log.
- **Section 5, warned:** a person's review of the cluster's policies. Lemonnetes's own namespaces run restricted Pod Security, and every boundary between its pods is a NetworkPolicy.

Run again on a host whose K3s it installed with pods and Services in 198.18.0.0/15, `l8s install` sets all of this and restarts K3s; `l8s install --values` changes no K3s settings. Running pods keep running; a pod that a namespace without a level of its own recreates must then be restricted. On Windows, Rancher Desktop's K3s takes no flags from `l8s`, so none of this applies there, but `l8s` still labels its namespaces for restricted Pod Security. A cluster `l8s install --no-k3s` installs on keeps its own settings.

## When something goes wrong

Audit lines name keys by their Session's UID, which closing a key deletes, so note it first.

- **A key leaks.** `l8s key list` gives its ID. Run `kubectl -n lemonade get session <ID> -o jsonpath='{.metadata.uid}'`, then `l8s key close <ID>`: its next request gets `invalid_api_key`. `kubectl -n lemonade logs deploy/lemonade-gateway | grep <UID>` lists its requests and tool calls, with each model, engine, node, and whether the answer was delivered, but not who sent them or what.
- **A workspace or its agent seems steered.** Close its key as [Give a person an agent](playbooks/agents-with-coder.md#give-a-person-an-agent) shows, then `coder stop <workspace>`, which keeps its volume to look through. Nothing records what it ran inside the workspace. If it may have escaped its container, treat its host as compromised.
- **A host seems compromised.** `kubectl cordon <node>` turns away new requests to its engines at once. Take the host off the network, and replace Lemonade's keys, which every host's Lemonade shares, as [Issue new keys](playbooks/lemonade-on-kubernetes.md#issue-new-keys) says. Audit lines with its `k8s.node.name` name the Sessions it served. If it's the K3s server, every Secret and conversation was exposed ([assumption 1](#what-it-trusts)).

## How the controls map to OWASP and NIST

OWASP's Top 10 for [LLM](https://genai.owasp.org/top-10-for-llm-applications-2026/) and [Agentic](https://genai.owasp.org/top-10-for-agentic-applications-2026/) Applications 2026, by the [threats](#threat-details) that cover each risk:

- **LLM01 Prompt injection; ASI01 Agent goal hijack:** instructions in a fetched page; a steered agent sending data out.
- **LLM02 Sensitive information disclosure; LLM08 Hidden context exposure:** inferring another person's prompt through the prompt cache; one conversation's content in another's answer; reading another process's GPU local memory.
- **LLM03 Excessive agency; ASI02 Tool misuse and exploitation; ASI03 Identity and privilege abuse:** using the service with a stolen key; a tool passing one label's data to another, or out; an app in the cluster sending data out.
- **LLM04 Supply chain; LLM05 Data and model poisoning; ASI04 Agentic supply chain vulnerabilities:** tampered models, engine builds, or images.
- **LLM06 Unbounded consumption; ASI08 Cascading failures:** floods at the front door, and one person holding an engine.
- **LLM07 Misinformation; ASI09 Human-agent trust exploitation:** none; Lemonnetes filters no content, and marks every answer untrusted.
- **LLM09 Vector and embedding weaknesses:** none; Lemonnetes keeps no vector store.
- **LLM10 Improper output handling; ASI05 Unexpected code execution:** code from a tool call escaping its sandbox; an agent escaping its container; [assumption 11](#what-it-trusts).
- **ASI06 Memory and context poisoning:** poisoning an agent's workspace.
- **ASI07 Insecure inter-agent communication:** using another key's MCP session; forging the tags header to agentgateway.
- **ASI10 Rogue agents:** content after revocation.

Against [NIST's AI RMF](https://airc.nist.gov/airmf-resources/airmf/5-sec-core/) and its [Generative AI Profile](https://nvlpubs.nist.gov/nistpubs/ai/NIST.AI.600-1.pdf), mainly its Information Security, Data Privacy, and Value Chain risks: GOVERN is Users, clearances, `l8s:operators`, and the audit trails ([boundary 8](#trust-boundaries)); MAP is this page; MEASURE is [findings.md](findings.md) and CI's tests; MANAGE is [the threats](#threats) and [what to do when something goes wrong](#when-something-goes-wrong).
