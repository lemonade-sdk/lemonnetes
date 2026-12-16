# How Lemonnetes works, and why

Lemonnetes runs [Lemonade](https://github.com/lemonade-sdk/lemonade), AMD's local LLM server, on Kubernetes for a team. A gateway gives each person a key of their own and keeps conversations with different kinds of data on separate engines, and [Coder](https://github.com/coder/coder), an existing Helm chart, hosts each person's agents beside the engines.

- [security.md](security.md) covers the threats and the risks that remain.
- [findings.md](findings.md) gives every measurement with its device, conditions, and limits; most come from one Strix Halo, and CI runs on the CPU.
- [ROADMAP.md](../ROADMAP.md) covers what comes next.

**Words.** A **host** is a computer running Lemonnetes. A **workstation** is a host someone also uses day to day, and that person is its **owner**. Lemonnetes gives hosts no fixed roles: on [several hosts](playbooks/several-hosts.md), the **K3s server** is the node K3s runs its control plane on, where the playbook places the gateway and the registry. A **tag** names a kind of data, such as `finance` or `legal`, and a **label** is the set of tags a conversation carries: `{finance}`, `{finance, legal}`, or the empty label for public data. An **engine** is one model loaded for one label, running as its own process. A **client** is an app that calls the gateway. **Control** is the policy library inside the gateway that decides each request. A **Session** is the record of one key: its person, its label, and its expiry. An **operator** is a person in the `l8s:operators` Kubernetes group, who issues keys.

## What the first release does

With the first release, a team can:

- install the chart on one host, or on several hosts in one K3s cluster, on any Kubernetes distribution in Lemonnetes's CI, on Linux or Windows;
- serve models through Lemonade, with seven of the recipes Lemonade serves on Linux ([which ones](#the-recipes-the-chart-accepts)), and a separate engine for each label;
- give each person a key of their own at one label, which an operator can revoke;
- reach it over HTTPS from any client that speaks OpenAI's chat completions or Responses API, or Anthropic's Messages API, such as curl, the OpenAI SDKs, Open WebUI, Goose, Continue's chat, and Claude Code;
- chat in Open WebUI, hosted in the cluster, whose only way out is the gateway;
- host any agent that runs from a container image, in a browser workspace per person, with the gateway as the agent's only path to a model;
- give keys shared tools over MCP: a code runner that runs each call in a sandbox of its own, and, for public work, a docs fetcher that reaches only the sites an operator lists;
- watch each host's GPU, CPU, and memory, and the requests and tokens through the gateway, on a dashboard of their own.

Four rules shape the design:

- **The key decides, not the request.** A key binds a person and a label, and the gateway routes by the key's label, never by a field the client sends.
- **Labels stay apart.** A conversation reaches only an engine whose label is exactly its own, and engines of different labels share no process and no prompt cache.
- **Agents reach models only through the gateway,** from hardened containers whose only routes out lead to the gateway and Coder, with no DNS server.
- **Existing components first.** Helm values and Kubernetes YAML around existing components, with Lemonnetes's own Rust only where nothing existing fits: the gateway, control, the CLI, and the code runner.

```mermaid
flowchart TB
  clients["Apps on people's computers: curl, the OpenAI SDKs, Goose, Continue, Claude Code"]
  browsers["People's browsers"]
  subgraph host["A host, or several in one K3s cluster"]
    gateway["Gateway, with control in its process"]
    lemonade["Lemonade: an engine per label and model, each its own process"]
    openwebui["Open WebUI: a chat app per person, reaching only the gateway"]
    tools["Tools through /mcp: agentgateway, the code runner, and the docs fetcher"]
    coder["Coder's control plane and PostgreSQL"]
    workspaces["Workspaces: a restricted pod per person, reaching only the gateway and Coder"]
  end
  clients -->|"HTTPS on 13308, a key per person"| gateway
  openwebui -->|"HTTPS on 13308, a person's key"| gateway
  workspaces -->|"HTTPS on 13308, the person's key"| gateway
  gateway -->|"/mcp"| tools
  browsers --> openwebui
  gateway -->|"exact label"| lemonade
  workspaces -->|"Coder's workspace agent connects out"| coder
  browsers --> coder
  lemonade --- gpu["GPU"]
```

### The demo

[Run the demo](playbooks/run-the-demo.md) takes bare hosts to one team's private AI, with every request through the gateway to Lemonade on two hosts' GPUs. Anthropic doesn't support Claude Code against other models through a gateway, so the checks are Lemonnetes's own.

## The host and the cluster

Everything runs on one host by default. With the chart's `hosts`, several hosts form one K3s cluster behind one gateway ([Run it on several hosts](playbooks/several-hosts.md)).

### Several hosts

Each host runs its own Lemonade for the engines that name it, and mounts its models and llama.cpp build read-only as image volumes (Kubernetes 1.36). The download Job, on the K3s server, checks each model against its pins, packs each file as one uncompressed, reproducible layer, and pushes it to zot, a registry on the K3s server, with an hour per push or pull. Hosts pull from each other through K3s's embedded registry, then from zot, and Lemonade checks every pin again before it starts. Over 1 GbE, a 2.5 GB model reached three hosts at once in 66 s ([findings](findings.md#over-1-gbe-a-25-gb-model-reached-three-hosts-in-66-s-at-once-from-the-registry-and-a-host-in-24-s-from-another-host)). zot holds every image because the embedded registry doesn't offer images a host had before it joined, and takes pushes only from Lemonnetes's Jobs, with a password the chart makes. The [several-hosts proposal](proposals/several-hosts.md#the-evidence) gives the evidence for these choices.

A ROCm build carries ROCm's runtime for one GPU family, so a Job builds it on the first host of each family, stopping that host's Lemonade. A host's GPUs must be of one family: the pod stops before Lemonade starts if it gets another.

`hosts` serves only `llamacpp` models from Hugging Face, on x86-64 hosts, the one architecture Lemonade's image has; other recipes, architectures, and sources are issues [75](https://github.com/lemonade-sdk/lemonnetes/issues/75) to [79](https://github.com/lemonade-sdk/lemonnetes/issues/79). A one-host install moves to several by a new install that keeps its models' volume ([issue 80](https://github.com/lemonade-sdk/lemonnetes/issues/80)), and hosts join with `l8s join`. One pair of Lemonade keys serves every host. The gateway, agentgateway, the code runner and its sandboxes, and the docs fetcher run on the K3s server, as do, since they hold people's keys, pods in a namespace `l8s connect` labels or labeled `l8s.lemonade-server.ai/on-server`, which the agents demo labels Coder's and its workspaces', pinned by the server's Node name, since a host's kubelet may set its own `kubernetes.io/hostname` label to the server's, and refused if they name another Node, which would skip the pin and let that Node's kubelet read their Secrets. An admission policy refuses every pod a node creates, the mirror of a static pod, in the release's namespace, its sandboxes', and those labeled `on-server`: a static pod still runs on its host, but without a Pod, no NetworkPolicy takes it for the gateway. A host that stops answering keeps its engine's endpoints until its Node turns NotReady, after 50 s by default; until then, new requests to it fail at the gateway's 5-second connect timeout, and its streams end after 60 s of silence (10 minutes on `/v1/messages`). This isn't measured.

### Distributions, NetworkPolicy, and Windows

[Other distributions](playbooks/other-distributions.md) gives the Kubernetes versions the chart supports, and [CONTRIBUTING](../.github/CONTRIBUTING.md#tests) the distributions CI tests. Every boundary between pods is a NetworkPolicy, so the network plugin must enforce it. On Windows, Rancher Desktop runs K3s in WSL2, which gives pods no GPU or NPU, so engines run on the CPU.

A host routes its pods', Services', and Docker networks' addresses to them, so a client whose VPN or Wi-Fi address falls in one loses its replies. So `l8s install` and the several-hosts playbook put pods in 198.18.0.0/16 and Services in 198.19.0.0/17, and CI's Docker networks take free /24s of 198.19.128.0/17: [IANA](https://www.iana.org/assignments/iana-ipv4-special-registry/) reserves 198.18.0.0/15 for benchmarking (RFC 2544), so no network hands clients addresses there. K3s can't move a cluster's networks: its controller manager exits on a Node whose pod network lies outside. So where a K3s server already runs on the host, `l8s install` first reads it through a root copy of its kubeconfig: the `kubernetes` ServiceCIDR, every Node's pod networks, its version, Traefik, and its service's flags. Unless the networks lie in those, it refuses, changing nothing, and names what K3s's installer would change; it refuses too a version back, or more than one minor on. Rancher Desktop keeps K3s's defaults, routed only inside its WSL2 distribution.

### One CLI over K3s's installer, Helm, and the Kubernetes API

`l8s` runs one host's steps and reimplements nothing it wraps. On Linux, `install` runs K3s's install script, pinned by its SHA-256, with WireGuard between hosts and K3s's embedded registry, as the several-hosts playbook's server has, and the settings of K3s's CIS hardening guide, an audit log of every request's metadata among them ([which](security.md#the-clusters-own-hardening)), then AMD's device plugin through Helm, and gives the chart the GPU's memory, from sysfs ([why](#engines-sized-under-the-gpus-memory)). On Windows, it starts Rancher Desktop's Kubernetes with `rdctl`, unless that would change the Kubernetes version or container engine Rancher Desktop has. Then it applies the chart's custom resource definitions server-side, since Helm installs them only once, and the chart. `--dry-run` prints every step, the root ones first. `node token`, on the K3s server, bundles K3s's join token, which pins the cluster's CA, with the server's K3s version and registry address and CA, and whether the cluster's pods and Services keep to the networks `install` gives K3s; `join` writes them on a new Linux host, then runs the same script as an agent at that version, and waits for the agent to register its Node, as the script doesn't under OpenRC. With ufw on, `join` lets in those networks on K3s's bridge and WireGuard interfaces alone, where a machine on the LAN can't forge their addresses, and K3s's ports from the LAN the host shares with the server, and refuses a cluster outside them. The CA travels with the token, which must reach the host privately anyway, so the server serves nothing new. The other commands use the Kubernetes API through kube-rs; `connect` labels an apps' namespace for restricted Pod Security and the chart's CA policy, and applies its CA bundle, NetworkPolicy, and key Secret. As with tools, only a public key reaches the internet: `connect` refuses `--internet` with `--label`, and a Secret holding a tagged key, or a key it can't check, from another install or none recorded, before it applies anything. It writes a new key only if the Secret is as it read it, so of two runs writing at once, one stops there. Without `--internet`, it closes the NetworkPolicy to the internet before it writes, if the policy is as it read it before the Secret; with `--internet`, it opens the policy after, naming the key, then reads the Secret again, and closes the policy if the key changed or the read fails. `l8s models catalog` and `show` read the chart's catalog and values, and size an engine as the chart's memory request does; `add` upgrades as `install --values` does, so the chart writes the Model and ModelDeployment, and its download Job runs; with `--label`, it first writes the chart's default engines into values, under the names the chart gives them, so they keep their objects. `l8s models load` and `unload` run `lemonade` in Lemonade's pod with its `admin-api-key`, and `l8s status` reads there each GPU's memory, from sysfs, and each engine's context, slots, and load, for someone who may exec there. Through port-forwards, which no NetworkPolicy blocks, status reads each engine's requests from the gateway's metrics, and without a Lemonade, GPU memory from node-exporter, if [installed](playbooks/dashboards.md); it says what it can't read. `load` refuses the options the chart refuses in a model's arguments ([which](playbooks/models.md#what-lemonade-features-work-and-how-to-set-them)), and for an engine's model, any `--llamacpp-args`, `--hrx-args`, `--rocmfpx-args`, or `--save-options`, since a load's own arguments replace the engine's, the chart's slots and cache flags among them; its other options last until the model unloads or the pod restarts. Settings come from flags, then `L8S_` variables, then `config.json` in the XDG config directory, or `%APPDATA%` on Windows. `install` records there the kubeconfig and context it installs through, which its plan names first, so later commands reach that cluster whichever context is current.

### The hardware

Lemonade serves from a GPU (Vulkan, ROCm, or CUDA), an NPU, or the CPU, and the chart requests whatever a device plugin offers. Tested, with AMD's device plugin: a Strix Halo's GPU, a Radeon Pro W7900 on ROCm, and Radeon 860M and 890M GPUs on Vulkan ([findings](findings.md#9-what-does-serving-from-several-hosts-take)); and the CPU, in CI. A Strix Halo's GPU has a 512 MiB carve-out and maps system memory, GTT, up to 62.5 GiB by default. Kubernetes counts neither GTT nor VRAM ([below](#engines-sized-under-the-gpus-memory)).

## Serving

Lemonade sits in front of every engine, and the gateway carries no engine code, so Lemonnetes serves every engine Lemonade does. One Lemonade pod holds the GPU.

### An engine per label

The chart registers each model once per label that uses it, under a name of its own, so each label's conversations run in their own process: a `{finance, legal}` key reaches only the `{finance, legal}` engine. The reason is the prompt cache: a shared engine tells one person whether another sent a given prompt ([findings](findings.md#a-shared-engine-tells-one-person-whether-another-person-sent-a-given-prompt)), measured with llama-server's `--kv-unified`, which the chart doesn't set. The cost is a weight copy per engine, 3,645 MiB of GTT for Qwen3-4B ([findings](findings.md#each-labels-engine-holds-its-own-copy-of-the-models-weights)), and a shared GPU, 43.3 tok/s each for two engines against 75.1 for one ([findings](findings.md#engines-of-different-labels-split-the-gpus-decode-throughput-with-no-priority-between-them)). Engines share one pod and uid, so the pod starts only when the host's `kernel.yama.ptrace_scope` is 1 or more, and turns core dumps off.

Checked instead: a per-request cache key, which llama.cpp, FastFlowLM, and Lemonade lack; routing by subset, which puts two labels in one engine; one shared weight copy, which llama.cpp can't load; and a mixture-of-experts model's experts on the CPU, which cost 1.49 GiB per extra engine instead of 16.65 GiB but ran slower and share pages between labels.

### The prompt cache, shared within a label

Within a label's engine, a request reuses the cache of the slot it lands on: llama-server gives it the slot whose cache shares the longest prefix with it, otherwise the one least recently used. With `--cache-ram 0`, nothing is kept once a slot is reused, so with more conversations taking turns at a label than `engineParallel`, a turn may read its whole conversation again ([findings](findings.md#within-a-label-conversations-that-outnumber-an-engines-slots-evict-each-others-cache-unless-the-host-memory-cache-can-hold-them)). Agents need the reuse: on a Strix Halo, with llama-server's `--kv-unified`, which the chart doesn't set, reading a 17K-token turn took 17,693 ms without the cache, against 100.8 ms with it ([findings](findings.md#turning-the-cache-off-would-make-every-turn-re-read-the-whole-conversation-17693-ms-a-turn-at-17k-tokens-against-1008-ms-with-the-cache)). The gateway leaves `cache_prompt` unset, so llama.cpp's default (on) applies ([field rules](#field-rules-per-route)); CI checks, from Lemonade's own metrics, that a repeated prompt reuses all but one token at its label and fewer than 8, its template's shared opening, at another. Answers through the gateway carry no count of cached tokens and none of llama-server's timings, and `/v1/messages` counts the whole prompt in `input_tokens`, so an answer doesn't say whether its prompt was cached. Anyone at the label can still tell whether someone there recently sent a given prompt by its time to first token, a risk [security.md](security.md) states. A label per person, such as `{legal, alice}`, avoids it at a weight copy each.

### llama.cpp's host-memory cache, off

Engines on `llamacpp` and `llamacpp-hrx` run with `--cache-ram 0`, which also turns off saving idle slots to that cache: llama-server's host-memory prompt cache, up to 8 GiB per engine by default, can put one conversation into another's answer ([llama.cpp issue 27148](https://github.com/ggml-org/llama.cpp/issues/27148)). Every other model on those recipes, which Lemonade's Service serves without the gateway, runs with `--cache-ram 0` too, since that cache's host memory lies outside the pod's memory budget. The chart puts the flags after a model's own arguments, so they win, and refuses a model that sets them, quoted or not. It also refuses `--kv-unified`, its short form `-kvu`, `--kv-unified-per-slot`, and `--slot-save-path` in any model's arguments, read as Lemonade splits them, so a quoted flag counts too: one KV cache shared across an engine's slots was the condition of the measured prompt-timing leak ([findings](findings.md#a-shared-engine-tells-one-person-whether-another-person-sent-a-given-prompt)) and of [llama.cpp issue 25992](https://github.com/ggml-org/llama.cpp/issues/25992), which returned one request's answer to another, and slots saved to disk outlive the engine, and the label, whose cache they hold.

### Flash attention, and a mixture-of-experts model's batch size

Every `llamacpp` and `llamacpp-hrx` engine also runs with `-fa on`, unless the model sets flash attention itself: off, decode and prefill were both slower on a Strix Halo's GPU ([findings](findings.md#two-engine-flags-changed-speed-the-others-measured-didnt-help)). A model the catalog or values marks `moe: true` also gets `-b 2048 -ub 2048`, which raised a mixture-of-experts model's prefill 25% in the same findings; an embeddings or reranking model keeps its own batch of its `ctxSize`, and a model that sets a batch keeps its own.

### Thinking off, and each card's sampling

A model whose chat template takes `enable_thinking` starts with thinking off, and with its card's sampling for that mode as llama-server's defaults, since llama-server otherwise thinks on every template that supports it, and on Qwen3.6-35B-A3B, thinking off answered as accurately in three tasks with 5 to 29 times fewer output tokens ([findings](findings.md#on-an-r9700-qwen36-35b-a3b-answered-as-accurately-with-thinking-off-as-on-in-three-tasks-with-5-to-29-times-fewer-output-tokens)). A request turns thinking on, and the gateway adds the card's sampling for that mode ([models playbook](playbooks/models.md#thinking-and-sampling)). Since a bot writes the catalog, the chart refuses any other argument a catalog model gives.

### The back end, and GPU local memory cleared

`backend: auto` lets Lemonade choose; on a Strix Halo it chooses Vulkan. Under Mesa's defaults, one process can read GPU local memory (LDS) that another left (CVE-2023-4969). `radv_clear_lds=true` clears it in the process that sets it, so the chart sets it in Lemonade's pod, at no detected decode cost ([findings](findings.md#on-a-strix-halo-the-gpu-leaks-its-on-chip-scratch-memory-between-processes-unless-every-writing-process-clears-it-and-no-decode-cost-of-clearing-it-was-detected)). ROCm has no such setting, and AMD's device plugin gives every GPU pod `/dev/kfd`; both are risks [security.md](security.md) states. ROCm's udmabuf path isn't used: it decoded 3.9% slower and once panicked a host on kernel 7.0 ([findings](findings.md#rocms-udmabuf-path-lets-kubernetes-see-gpu-memory-on-a-strix-halo-but-slowed-prefill-55-and-decode-39-and-once-crashed-the-host-on-kernel-70)).

### The recipes the chart accepts

The models schema accepts seven recipes: `llamacpp`, `llamacpp-hrx`, `vllm`, `flm` (FastFlowLM, on the NPU), `whispercpp`, `kokoro`, and `sd-cpp`. Of the recipes in Lemonade v2026.50.10's backend table:

- **Checked:** `llamacpp`, in CI on the CPU and on a Strix Halo with Vulkan and ROCm; `vllm` on ROCm on a Strix Halo, with Lemonade 2026.48.3's vLLM 0.20.1, not yet v2026.50.10's 0.32.1.dev0 build, where it needed a uid in the image's `/etc/passwd`, as the chart's 10001 is ([findings](findings.md#on-a-strix-halo-llamacpp-and-vllm-on-rocm-ran-in-a-restricted-pod-and-a-rocm-process-left-all-of-its-gpu-local-memory-for-the-next-process-to-read)); and `whispercpp`, `kokoro`, `sd-cpp`, embeddings, and reranking, in CI on the CPU.
- **Accepted, untested until each passes the checks below:** `llamacpp-hrx`, and `flm`, which also needs the NPU in the pod.
- **Refused until each passes the checks below:** `acestep`, `loom`, `onnxruntime`, `openmoss`, `thenoise`, `thinksound`, and `trellis`.
- **Excluded:** Lemonade's container back ends (nathanw, halobox, DS4, Gufo, Halogen, and ROCm FPX), which need `docker` or `podman`; Ryzen AI LLM, which is Windows-only; and `moonshine`, which writes beside its model on the read-only volume.

A recipe passes once each registered name runs in its own process (measured for llama.cpp only); GPU local memory is cleared between processes, or the gap is stated; its files are pinned and checked, or the gap is stated; and, for llama.cpp, the cache flags above hold. `vllm` and `flm` models are approved by name, not pinned file by file, a risk [security.md](security.md) states.

### A fixed context per engine

Each llama.cpp engine gets `--parallel N` and a fixed `ctx_size` of N times one request's context, and the chart refuses `--parallel` in the arguments of a model an engine serves. N is `engineParallel`, 4 by default. Left alone, Lemonade sizes the context to free memory: 262,144 tokens and 40,155 MiB of GTT for Qwen3-4B on a Strix Halo ([findings](findings.md#on-a-strix-halo-the-gpus-memory-is-system-memory-capped-at-625-gib-and-lemonades-default-context-fills-it)); on the CPU, it sizes it within its container's memory limit, where one is set ([Lemonade PR 4303](https://github.com/lemonade-sdk/lemonade/pull/4303)), but an engine's fixed `ctx_size` leaves neither to chance.

### Models pinned file by file

Operators declare models with the SHA-256 of every file ([how](playbooks/models.md#declare-models)), hidden ones included, or name them from the chart's catalog. A script writes it from the models Lemonade suggests at the image's version, pinned from Hugging Face's listing, with each GGUF's KV cache from its header, since Meta's and Google's `config.json` files need an account. Pull requests check it offline against a record of those inputs, so upstream changes fail none of them; a nightly check and a workflow on Dependabot's Lemonade bump write it again live, so the bump shows the catalog's changes. Its names and checkpoints are Lemonade's own. Lemonade refuses a changed checkpoint or recipe under a name it has registered, so the download Job deletes such a registration before it imports the new one. The download Job checks each file, and Lemonade's pod checks them again at every start, before Lemonade runs. Lemonade alone checks only against Hugging Face's listing, with no fixed revision ([its source](https://github.com/lemonade-sdk/lemonade/blob/v2026.50.10/src/cpp/server/model_registry.cpp#L408-L470)). Lemonade's unsigned image and unpinned engine builds are a risk [security.md](security.md) states.

### Lemonade's keys, and no internet

Lemonade's `api-key` and `admin-api-key`, which can also change its settings, sit in their own Secret. Only the gateway reaches Lemonade; it holds the `api-key` and relays Lemonade's metrics without it, so Prometheus needs no key. The `admin-api-key` stays in Lemonade's pod, whose engines inherit both, a risk [security.md](security.md) states. Clients never see either.

Lemonade's pod holds every label's conversations, so a NetworkPolicy denies it all egress. A download Job fetches models and engine builds, checks their pins, and exits, at every install, upgrade, and rollback. It runs code its downloads bring, so it reaches only port 443, outside the private and other special ranges that hold the LAN and the cluster and any ranges `egress.extraExcludedCIDRs` adds, except on a mirror `egress.mirrorCIDRs` lists. On one host, the Job holds the pod's devices, so Lemonade stops until it exits; with several hosts, only a host building its family's ROCm build stops.

## The gateway

The gateway is Lemonnetes's own Rust program and the only way in: it terminates TLS, checks the key and the fields, routes by the key's label, and streams the answer back. Control, in its process, decides each request from Kubernetes objects and the request's metadata, never its prompt. The gateway opens a new connection to an engine for each request, so no idle connection waits on a host that stopped. It runs as one replica with a `Recreate` rollout, so a restart is a short outage; two replicas would each admit an engine's full `engineParallel`. Its liveness probe is plain HTTP on a port only its node reaches, so neither a stalled API server nor a full TLS port restarts it. `gateway.enabled=false` keeps Lemonade's own Service instead.

By default, the node is the cluster's only Node, the certificate names its InternalIP and ExternalIP, and each declared chat model gets one engine, for keys with no tags, which the gateway asks Lemonade to load once it's ready, at a `ctxSize`, as any engine that sets none, of its model's own on a device, 65,536 or 32,768 where its KV cache is small enough and the engine still fits the device it fit before ([how](playbooks/models.md#size-engines)), or else 16,384, which holds an agent's first request, such as Claude Code's of 9,600 to 9,800 tokens; or 4,096 on the CPU, where its KV cache takes host memory. The chart's or cert-manager's certificate always names the gateway's Service names, `localhost`, and 127.0.0.1, where `l8s forward` serves it; a certificate of your own must name `localhost` for `l8s forward`.

Control defines five custom resources: a **User**, a person and the tags they're cleared for; a **Session**, one key's SHA-256, person, label, and expiry; a **Model**, Lemonade's definition of a model with each file's pin; a **ModelDeployment**, a model served for one label, both written by the chart from values, never by hand; and a **Tool**, an MCP server ([below](#tools)). The API server refuses changes to a ModelDeployment and to a Model's source, checkpoints, or approvals, so a new label is a new engine.

### A gateway of Lemonnetes's own

No existing proxy reads Lemonnetes's Users and Sessions without a plugin of Lemonnetes's own, which would leave the proxy only the HTTP and TLS layer that hyper and rustls provide. On a Strix Halo's GPU, the gateway added 0.7 ms at the median to a streamed request's first event ([findings](findings.md#on-a-strix-halos-gpu-the-gateway-added-07-ms-at-the-median-to-a-streamed-requests-first-event-tls-handshake-included)). Envoy with such a plugin failed open, and the llm-d router doesn't wait for a slot among trusted engines ([findings](findings.md#on-the-cpu-a-standard-proxy-carrying-lemonnetess-checks-added-31-to-35-ms-to-the-first-token)). When a key is revoked, agentgateway lets its requests in progress complete, by [its docs](https://agentgateway.dev/docs/standalone/latest/llm/cost-controls/virtual-keys/), while the gateway refuses one still waiting for a slot, up to `gateway.slotWaitSeconds`, when its turn comes, and withholds an answer that isn't streamed. In both, a streamed request already sent to its engine runs to its end, and the gateway ends a cut stream without an error event, as agentgateway did in those findings; [live cuts](proposals/live-cuts.md) would change both. agentgateway and the llm-d router could replace the gateway once llama.cpp takes a per-request cache key and agentgateway refuses a revoked key's waiting requests.

### HTTPS, and what trusting its certificate means

The gateway serves HTTPS on port 13308, behind a `LoadBalancer` Service by default. What a client that trusts its certificate also trusts depends on the source:

- **cert-manager installed:** an install's own CA, whose `nameConstraints` come from the same list as the certificate's names and addresses, so it vouches only for those, subdomains included. Helm's `genCA` can't add constraints.
- **No cert-manager:** a self-signed certificate for 825 days, the longest Apple's platforms accept, so trusting it trusts only it ([renewing it](playbooks/lemonade-on-kubernetes.md#give-each-person-a-key)).
- **`tls.existingSecret`:** the operator's certificate and CA, unconstrained.

Clients must still check that the certificate names the address they connect to.

In a namespace `l8s connect` set up, a MutatingAdmissionPolicy points each new container's TLS variables, such as `SSL_CERT_FILE`, at the gateway's CA and Mozilla's public CAs, since each app's chart names its own trust settings. Its pods then trust the CA for every name, which widens trust only with `tls.existingSecret`.

### A key per person

A key is `l8s-` and 32 random bytes in hex. `l8s key create` runs with the operator's own Kubernetes credentials, in the `l8s:operators` group, checks the label against the person's clearance, creates the Session, and prints the key once or writes it into a Secret ([steps](playbooks/lemonade-on-kubernetes.md#give-each-person-a-key)). `l8s key rotate` writes a Secret a new key, then closes the old one: a Session never changes, so there's no grace period, and pods holding the old key get 401 until they restart. Only the key's SHA-256 is kept, as the Session's name. Clients send it as `Authorization: Bearer` or `x-api-key`. Lifetimes are capped at `sessions.maxLifetimeDays`, 30 by default. An admission policy lets only `l8s:operators` create Sessions, so the API server's audit log names each key's issuer. Control checks the clearance again at every request, and each Session's owner by UID, since a deleted User's Sessions are deleted later. Existing key services don't fit: a ServiceAccount token checks offline against the API server's keys, but there it stays valid after its ServiceAccount or pod is deleted, until it expires, unless each request asks the API server with a TokenReview; Dex and Keycloak handle logins; ext_authz checks a request only at its start; and LiteLLM and Portkey have no labels.

### Open WebUI in the cluster

Open WebUI runs from its own chart, with values Lemonnetes ships and tests, in a namespace `l8s connect` sets up, reaching only cluster DNS and the gateway, in offline mode, one install per key ([why](playbooks/connect-apps.md#open-webui)). Its stored chats are a risk [security.md](security.md) states.

### Routing by the key's exact label

Control lists the ready engines whose label equals the key's and that serve the model asked for. The gateway rewrites `model` to the engine's per-label name and restores the client's in the answer and each streamed event. An engine is ready only when every ready endpoint of its Service is on its node, and the gateway connects to that endpoint, never the Service's name. With one label's engines on several hosts, a key stays on its last engine while that engine has a free slot, or while no engine has one and that engine admits it, for up to 1,024 keys, so it finds its cache while a slot still holds it; otherwise the gateway takes the engine with the most free slots, then the one fewest keys last used, then one already loaded, and the key's prompt is read again there. Once an engine is ready, the gateway asks its Lemonade to load it, once per Lemonade pod, so its first request doesn't wait for the load, and every 5 s asks which engines are loaded. An engine's answer carries `L8s-Cold-Start: true` if the engine wasn't loaded when the request reached it. Lemonade unloads every engine to retry a load that fails, even a pinned one, so an engine that doesn't fit unloads the others; the gateway asks only once, and logs the failure.

### The routes

The gateway serves chat completions, the model list and each model in it (`/v1/models/{id}`), the Responses API, Anthropic's Messages API, `/v1/embeddings`, `/v1/rerank`, `/v1/audio/transcriptions`, `/v1/audio/speech`, `/v1/images/generations`, and its own `/mcp`, and nothing else of Lemonade's. Each `/v1` route but `/v1/messages` also answers under `/api/v1`, with the same checks, as Lemonade serves its own and its clients call them; Lemonade serves the Messages API only under `/v1`. A model the key's label may not use gets 404 `model_not_found`, as one that doesn't exist does. A request body is at most 16 MiB. A JSON answer that isn't streamed is read whole, to name the model as the client did and drop what tells how much of the prompt the engine's cache served (`prompt_tokens_details`, `input_tokens_details`, `cache_read_input_tokens`, `timings`, and `prompt_progress`), as each streamed event is, and past 8 MiB is refused with `engine_answer_truncated`. One it can't read as a JSON object, such as one naming a field twice, isn't passed on: an answer ends as `engine_answer_unreadable`, and a stream is cut. A failure Lemonade answers with no JSON body, such as an empty one, gets the gateway's own, `engine_error`, with Lemonade's status; audio, and any other answer, goes on as it comes. For speech to text, the gateway rebuilds the multipart form from the fields it allows, with the file name cut to its extension.

`/v1/messages` serves Claude Code, which takes no OpenAI format from a gateway; Lemonade's converter maps it to chat completions for every chat recipe, and drops what it doesn't convert, such as `cache_control`, `metadata`, a `document`, or an image inside a tool result, listing most of it in the answer's `warnings`. What uploaded audio and pasted images reach in Lemonade's pod is a risk [security.md](security.md) states.

### Field rules per route

On every route, the gateway refuses the operator's top-level fields (`ctx_size`, `n_ctx`, `lora`, and any ending in `_args`) and the cache and slot controls (`cache_prompt` other than `true`, the default, `n_cache_reuse`, and `id_slot`), since Lemonade hands fields to the engine. The same rules, and the bounds below, apply inside `extra_params`, which llama-server merges into a Responses or Messages request it converts; a copy nested anywhere else does nothing ([findings](findings.md#llama-server-took-steering-fields-only-at-a-requests-top-level-or-in-the-responses-apis-extra_params)). Other fields pass: an allowlist would have to track every engine's fields, so a new steering field passes until the list names it.

- **Passed on purpose:** `cache_salt`, which only narrows vLLM's sharing within the label, and `n_discard`, whose out-of-bounds write (CVE-2026-21869) is fixed in llama.cpp b8908; the pinned Lemonade runs b12973 on Vulkan, the CPU, CUDA, and ROCm's stable channel.
- **Responses API:** references to stored responses and items are refused, and `store` is forced off.
- **Shapes llama-server logs:** on chat completions, a message that isn't an object with a role, content of another type than text, an array of parts with a type, or null, a tool call without type function and a named function, a tool of another shape, or a tool choice it doesn't know, or one naming a function that isn't among the request's tools exactly once, or a response format of a type it doesn't know, gets `invalid_body`: llama-server would log the whole message, every tool, the chosen name, or the type as it refused it. Media from anywhere but inline, a data URL of an image's, audio's, or video's type or base64, gets `unsupported_input`, on chat completions and in the Responses API's images: llama-server would fetch it and log its address, or name the URL's start in its error, and the engines reach no address anyway. On the Responses API, which llama-server converts to a chat request, the same holds for a function tool without a name of text, the tool choice and response format, an input item's tool calls, and the messages, tools, tool choice, and response format in `extra_params`, which replace the converted request's. On the Messages API, which Lemonade converts, logging what it ignores, a role, block type, image media type, `thinking` type, or output format type other than Anthropic's documented ones, a `system` other than text, or a tool choice of an unknown type or of type tool naming no single one of the request's tools gets it too.
- **Chat template arguments:** `chat_template_kwargs` takes only `enable_thinking`, true or false, and only at the top level, since other keys change the prompt the engine renders, and one in `extra_params` would replace the request's own; anything else gets `template_argument`, which says the operator sets them with `--chat-template-kwargs`.
- **The other engines' routes:** only the fields Lemonade's API reference lists, less `ctx_size`; any other gets `field_not_served`.
- **Nesting:** a body, on every route and on `/mcp`, whose arrays and objects nest more than 64 deep gets `nesting_too_deep`, counted as the gateway scans its bytes, since deep nesting can exhaust an engine's parser.
- **The work one request starts,** refused past the bound with `field_out_of_range`: one answer a chat request (`n`, `n_cmpl`, and `best_of` are 1), since llama-server runs each on a slot of its own beyond the gateway's count; at most 20 alternatives per token (`top_logprobs`, `n_probs`, or a numeric `logprobs`), OpenAI's maximum, since each alternative costs the engine memory until the answer ends; one image of at most 1,024 × 1,024 pixels, wide or tall, its sides multiples of 64 up to 2,048, in at most 50 steps; at most 4,096 characters to speak, at a speed from 0.25 to 4.
- **Settings in a prompt:** stable-diffusion.cpp reads the first `<sd_cpp_extra_args>` block in a prompt, so a prompt holding one gets `prompt_control`.

### The label on answers to a valid key

Once the gateway knows a request's Session, the answer, refusals included, carries an `L8s-Label` header, such as `{"version":1,"confidentiality":["finance"],"integrity":"untrusted"}`, valid against a JSON Schema in the chart. `confidentiality` lists the answer's data tags, so an agent harness can track flows; `integrity` is always `untrusted`, since input can steer a model. No versioned standard exists, so the schema is Lemonnetes's own, shaped like MCP's `_meta` label convention. The readiness check, unserved routes and methods, and missing or invalid keys get none.

### Bounds before and after the key

Each engine admits `engineParallel` running requests (4 by default) and 32 waiting; a request that finds no place, or waits 300 s for a slot (`gateway.slotWaitSeconds`), long enough for a model's load and a long answer ahead, gets 429 `engine_busy` with `Retry-After`, and a message saying the model's engine at the key's label is full: only that label's engines are candidates, so it reveals no other. An answer that isn't streamed gets 600 s to its headers (`gateway.headersTimeoutSeconds`). Before the key check, a client has 10 seconds to send its headers, one address holds at most 64 of 512 connections (`gateway.connectionsPerSource`), and bodies held at once total at most 128 MiB. A body counts twice its `Content-Length` while it's read and checked, then only the size the gateway sends on, so padding stops counting once checked. One person, across all their keys, holds at most a quarter of the budget and reads at most 16 bodies at once, or gets 429 `user_bodies_busy`. Requests waiting for a slot hold at most a quarter of it per label; a request that would need more gets 429 `engine_busy` at once. A stream silent for 60 s (`gateway.idleTimeoutSeconds`) ends without its final event, so clients see it cut off, and a client that reads none of an answer for as long loses its connection. An engine's slot frees when its answer ends, while the gateway holds up to 256 KiB of it for a client still reading. On `/v1/messages`, where Lemonade is silent during prefill, the gateway sends Anthropic's `ping` each second and waits `gateway.headersTimeoutSeconds`, or `gateway.idleTimeoutSeconds` if longer; other routes get Lemonade's own comment each second. The gateway closes the connection after any answer before a valid key. The gateway's pod requests 100m of CPU and 128 MiB, under limits of 1 CPU and 1 GiB, with a PriorityClass; in the gateway's end-to-end tests, it peaked at 13.4 MiB. There's no queue by priority: an agent burst can fill an engine's 4 places while a person waits ([queue by band](proposals/queue-by-band.md)).

The gateway doesn't cap output, but a request can't go past its slot: prompt and answer together stop at `ctxSize`, with `length`. Claude Code asks for up to 32,000 tokens, and the agents template caps it at an eighth of `ctxSize`, at most 8,192. At Qwen3-4B's 70.19 tok/s after a 2K-token prompt and 41.11 tok/s after 16K on a Strix Halo ([findings](findings.md#on-a-strix-halos-gpu-with-the-engine-alone-qwen3-4b-decodes-at-7019-toks-and-qwen3-30b-a3b-at-8000-toks-after-a-2k-token-prompt-after-a-16k-token-prompt-the-first-token-takes-16157-s-and-19974-s)), 8,192 tokens hold a slot for about 117 s or 199 s (derived), longer as decode slows with the context; a client with no cap can hold one until its answer reaches `ctxSize`.

### Revocation

The gateway refuses a key's new requests at once, its requests still waiting for a slot when their turn comes, and its answers that aren't streamed once they're whole, when the key closes or expires; its User is deleted or loses clearance for its label; its engine's label changes; or its engine's ModelDeployment, Model, or Node is deleted or recreated. Once a watch of the API server has failed for 60 seconds, control refuses everything, within 80 seconds of the API server going silent, long enough that a brief stall isn't an outage. A slow API server isn't failing: a round-trip unanswered for 5 seconds counts as failing only until its answer comes, and never restarts a watch. Shuttle tests run control and the gateway's routing under thousands of schedules: every request ends exactly once, and nothing is granted after a revocation. A streamed request already sent to its engine runs to its end, bounded by `max_tokens` ([above](#bounds-before-and-after-the-key)), unless its client reads none of it for `gateway.idleTimeoutSeconds`; [live cuts](proposals/live-cuts.md) would end it.

### Audit

The gateway writes one content-free JSON line per decision to stdout, with OpenTelemetry's field names where they exist, and a tool call's tool but never its arguments. Every refusal of a request under a valid key writes exactly one line that forbids it, with its code: control's own refusals, such as an engine not ready, under the action refused, and the gateway's, such as for a body, a field, the byte budget, a full engine, or an MCP message it doesn't serve, as `request_refused`. A completed request's line says whether its answer was `delivered` or `withheld` (`l8s.answer`): a streamed answer goes out as it comes, so one whose key closed before its end is refused but delivered, while one not streamed is withheld. The cluster's log collector ships them off the host and must rejoin lines containerd splits at 16 KiB; without one, they share the kubelet's rotation, 5 files of 10 MiB by default. Root on the host controls the writer, so tamper evidence belongs to the collector.

## Tools

Keys reach shared tools at the gateway's `/mcp`, in MCP's streamable HTTP. The gateway checks the key and sets the session's tags; agentgateway, an existing MCP proxy, passes a call only if its tool is approved for every tag. [Give keys shared tools](playbooks/shared-tools.md) installs them and adds tools of your own; per-label tool servers and approvals are in the [tools proposal](proposals/tools.md).

```mermaid
flowchart LR
  client["A chat app or an agent"] -->|"HTTPS /mcp, a key"| gateway["Gateway"]
  gateway -->|"l8s-tags, from the key's Session"| agw["agentgateway"]
  agw --> runner["Code runner"]
  runner -->|"claims, runs in, deletes"| sandbox["A sandbox per call: no network, no token"]
  agw --> fetch["Docs fetcher, public sessions only"]
  fetch -->|"CONNECT"| proxy["Egress proxy: listed hosts, port 443"]
  proxy --> internet["The internet"]
  control["Control, in the gateway"] -->|"its configuration, from the Tools"| agw
```

### Who a tool serves

A Tool lists the tags it's approved for and the server's tools it approves, by name, and all its fields but its tools' descriptions and input schemas are fixed; agentgateway lists and calls no tool a Tool doesn't name, and lists each with only its name and the description and input schema the Tool states, none of the server's own fields, and passes on no server's `initialize` instructions. A per-call tool keeps nothing between calls, so it serves a session whose every tag it's approved for: one approved for `[finance, legal]` serves `{}`, `{finance}`, `{legal}`, and `{finance, legal}`. A tool that reaches the internet serves public sessions only. Control refuses any other `perLabel` Tool, with the reason in its status. `isolation` and `capabilities.internet` are the operator's claims, which nothing checks: the tool server's own NetworkPolicy decides what it reaches, and a server that keeps state, declared `perCall`, carries one label's data into another's answers.

### `/mcp` on the gateway

`/mcp` takes POST, one JSON-RPC 2.0 message of at most 1 MiB, and DELETE. An MCP session belongs to the key that began it and expires after 30 minutes unused. GET gets 405, since an idle server stream would outlive a revoked key. The gateway reads only a body's top-level fields and a call's tool name, refuses batches, and passes `initialize`, `ping`, `tools/list`, `tools/call`, their notifications, and responses to agentgateway's requests, so clients speak MCP 2025-11-25 or earlier. agentgateway declares prompts and resources once it serves two Tools, though no tool serves either, so the gateway answers their lists itself, empty. Control decides each `tools/call` before it leaves and audits it; a refusal is a JSON-RPC error the model reads. The gateway sets `l8s-tags` to the key's tags and `l8s-caller-kind` to `unknown`, since Sessions don't record a caller's kind, dropping any such header a client sends.

agentgateway v1.8.1 runs standalone from a ConfigMap control writes: one `/mcp` route to every Tool control serves, each allowed by a CEL rule on the tags header, such as `request.headers["l8s-tags"].split(",").all(t, t in ["finance", "legal"])`, which also filters `tools/list`. The kubelet updates the file up to about a minute after a Tool changes, while control refuses a deleted Tool's calls at once. Only the gateway reaches agentgateway, since it trusts the tags header, and agentgateway reaches only DNS and pods labeled `l8s.lemonade-server.ai/tool-server: "true"`; it waits up to 600 s for a tool, as the gateway waits for it.

### The code runner, and a sandbox per call

The code runner is Lemonnetes's own MCP server, since no open-source one ran each call in a fresh sandbox. Its tool, `run`, takes a Python program or a shell script. The default sandbox image has Python and BusyBox, whose `sh` runs the scripts with BusyBox's own commands, such as `cat`, `sed`, `awk`, and `grep`; a program can't install packages, since sandboxes have no network. `tools.codeRunner.sandbox.image` takes another image with `python3`, `sh`, `cat`, and `sleep`. Each call claims an unused pod from an agent-sandbox v1.0.12 warm pool, waits until it's ready, writes the program to its stdin through the API server's exec, so the sandbox has no port, returns the exit code and the first 64 KiB of stdout and of stderr, and deletes the pod at once, in up to 3 tries, even when the call is dropped. A program runs at most `tools.codeRunner.runSeconds`, 30 by default and at most 480, inside the gateway's 600 s; the runner runs `tools.codeRunner.parallel` programs at once, 4 by default, and one key runs at most 2 calls at once, a third getting the tool's own error, which a client shows its model, not an HTTP error it would take for a broken connection. The runner keeps nothing, logs no program or output, reaches only the API server and DNS, and with several hosts runs on the K3s server with its sandboxes, so model-written code never runs on a workstation.

Sandboxes run in `<namespace>-sandboxes` under restricted Pod Security, denying all traffic, with a pod quota, so the runner's exec right reaches only them. Each pod has its own user namespace, unless `tools.codeRunner.sandbox.runtimeClassName` names a runtime, no service-account token, no service links, a read-only root, a 64 MiB in-memory `/tmp`, CPU and memory limits, and no grace period. A network plugin may apply NetworkPolicy only after a pod's network is up: in kind, a new sandbox reached the internet and the API server first. So a sandbox is ready only once it reaches neither cluster DNS's Service nor the internet, checked each second as it starts and each 30 s after, and before each call the runner checks that cluster DNS answers its own pod. The chart reads that Service's address at install, or takes `clusterDNS.serviceIP`; where the node itself answers on it, no sandbox becomes ready, so the check fails closed. Each address gets 2 s, so a slow path doesn't read as cut off. With 0.3 s tries, the wait made a new sandbox's start 2.90 s; with 2 s tries, about 3.4 s (derived). `tools.codeRunner.warmSandboxes`, 1 by default, hides it ([findings](findings.md#a-new-sandbox-reached-the-internet-and-the-api-server-before-its-networkpolicy-applied-waiting-until-it-reaches-neither-cluster-dns-nor-the-internet-made-a-sandboxs-start-290-s)). Sandboxes share the host's kernel, a risk [security.md](security.md) states; `tools.codeRunner.sandbox.runtimeClassName` runs them under a VM runtime.

### The docs fetcher

The docs fetcher fetches pages from the hosts in `tools.docsFetch.hosts`, for public sessions only; with no hosts, there's none. It's the MCP project's mcp-server-fetch 2026.11.27, unchanged, which checks every request against the list, redirects and robots.txt included, refuses private addresses, and reads at most 5 MiB of a body; the chart replaces its tool's description with one naming the listed hosts. The network enforces the list too. The fetcher reaches only DNS and an egress proxy, Envoy 1.40.2, which tunnels with CONNECT only to port 443 of a listed host, answers 403 to anything else, and ends a tunnel after 60 seconds. The proxy reaches only DNS and port 443 outside the private, shared, loopback, link-local, IETF protocol, benchmarking, reserved, and NAT64 ranges, and any others `egress.extraExcludedCIDRs` adds, so a listed name resolving into the cluster or the LAN is refused. Only agentgateway reaches the fetcher, and only the fetcher reaches the proxy.

## Metrics and the dashboard

The gateway serves Prometheus metrics in plain HTTP on port 13310, without a key, only to the pods in `metrics.namespace` with the labels in `metrics.prometheusLabels`. They count requests by route, tags, and outcome; tokens per engine; time to first output and to the end, with agents (requests that offer tools) apart from chat; each engine's running and waiting requests, their waits, and its longest in 5 minutes; request bodies held; whether control is current; the certificate's expiry; and the Users and Sessions control knows. No label names a person, key, Session, or request, or holds a prompt or an answer. The gateway relays Lemonade's metrics at `/metrics/lemonade`, read with Lemonade's `api-key`, keeping only labels that name a model or an engine's kind.

With the gateway's PodMonitor, the chart adds alerts on mass User deletion, the certificate's expiry, stale control, unknown keys, and an unreachable Lemonade. The [dashboards playbook](playbooks/dashboards.md#what-each-graph-shows) gives each alert's threshold and meaning, installs kube-prometheus-stack and Perses, and says what each reads. Perses, not Grafana, because its dashboard is a file the chart ships and it needs no database; it runs read-only, without accounts, behind a port-forward.

## Hosted agents

An agent calls a model in a loop and acts with tools. Each person gets a Coder workspace, a pod built from a Terraform template and reached from a browser, running whatever agent its image carries. Claude Code is the documented example; agents that speak chat completions, such as Goose, don't need `/v1/messages`. [Host agents with Coder](playbooks/agents-with-coder.md) installs it from `deploy/coder/`.

```mermaid
flowchart LR
  browser["A person's browser"] -->|"Coder login"| coder["Coder's control plane"]
  subgraph ns["Workspace namespace: restricted Pod Security, default-deny"]
    ws["The person's workspace pod: the agent, its files, and the person's key"]
  end
  ws -->|"Coder's workspace agent connects out"| coder
  ws -->|"HTTPS on 13308, the key"| gateway["Gateway"]
  gateway --> lemonade["Lemonade"]
```

### Coder hosts the agents

Coder 2.40.2, from its own chart, with path-based apps off, hosts any agent with no Lemonnetes code: a Terraform template, a namespace with its admission and network policies, and Coder's chart values for its RBAC ([findings](findings.md#coder-hosted-claude-code-in-a-restricted-container-with-no-lemonnetes-code-and-the-shared-prompt-cache-cut-a-repeated-calls-first-token-from-10150-s-to-0041-s)). Of the alternatives, JupyterHub's pods don't meet restricted Pod Security as shipped, code-server serves one person per install, agent-sandbox leaves the way in to the platform, and PrimusClaw, an agent-hosting platform, puts the caller's model key in every sandbox.

Coder's core is AGPL-3.0, and it needs PostgreSQL 11 or newer, which it doesn't ship, so Lemonnetes's chart doesn't bundle Coder's. Coder's free tier caps "Active Coder Agents" at 5, which by Coder's docs counts its own agent product, not agents in workspace templates; Coder hasn't confirmed that in writing.

### Coder's template and control plane

Workspaces come from `deploy/coder/template` (Terraform, with the `coder/coder` and `hashicorp/kubernetes` providers), which needs only the right to create workspaces in one namespace; Coder's Docker template needs the host's Docker socket, which is root on the host. coderd runs with one replica (more are a Coder Enterprise feature), telemetry off, PostgreSQL on a persistent volume, and a ServiceAccount that creates Deployments, pods, and PVCs only in the workspace namespace. Coder's guidance is 2 CPUs, 4 GB of memory, and 20 GB of disk; its footprint beside the engines isn't measured.

### The hardened workspace pod

A workspace is one pod in a namespace enforcing restricted Pod Security: uid and gid 1000, `runAsNonRoot`, seccomp `RuntimeDefault`, no privilege escalation, every capability dropped, no ServiceAccount token, its own user namespace, and a PVC for the home directory. The namespace denies all traffic by default; workspaces reach only the gateway on 13308 and Coder's control plane, so the gateway is the agent's only path to a model. They ask no DNS server, since cluster DNS forwards other names to the host's resolvers: a second MutatingAdmissionPolicy sets `dnsPolicy: None`, with 127.0.0.1 as the nameserver, and writes Coder's and the gateway's names to `/etc/hosts`, with each Service's address, read from the Service itself, as the binding that names it admits the pod. A Service's fixed `clusterIP` would instead need an address in each distribution's Service range. Claude Code takes its settings, MCP server, endpoint, and its commands' environment only from the image and the template, never the home folder or a repository ([what each locks](playbooks/agents-with-coder.md#open-claude-code)); the template copies the mode's own rules onto a volume the agent's container mounts read-only, with the image's shell startup files over the home folder's: in `ask` mode, an ask rule for every Git command, since a repository's config can name programs git runs; in `agentic` mode, the allow list. The pod is a container, so agents share the host's kernel, a risk [security.md](security.md) states; Kata and Firecracker need `/dev/kvm`, which no option gives on every distribution and on Windows ([Firecracker proposal](proposals/firecracker-agents.md)). A MutatingAdmissionPolicy in `deploy/coder/agents.yaml` sets `hostUsers: false` on every pod in the workspace namespace, so no template can opt out. The template can't set it: the typed Terraform provider has no `hostUsers` ([issue 2818](https://github.com/hashicorp/terraform-provider-kubernetes/issues/2818)), and its untyped `kubernetes_manifest` lists the cluster's CustomResourceDefinitions, a cluster-wide right Coder's ServiceAccount lacks. `hostUsers: false` needs containerd 2.0 or later (K3s's `v1.37.2+k3s1` bundles 2.3.7-k3s1), and the node's kernel and every volume's filesystem to support idmap mounts (Linux 6.3 or later); on kind and minikube, `demo.sh` also mounts a whole sysfs on each node, which their nodes otherwise lack.

The image carries Claude Code 2.1.334's Linux build from npm, checked by its SHA-256, on `debian:trixie-slim` by digest. Claude Code's license bars redistribution, so the operator builds the image from `deploy/coder/claude-code`. The workspace has no internet, so nothing installs at start.

### The person's key, and reaching the agent

The operator stores each person's key in a Secret named for their Coder user ID, which survives a username change, and the template passes it only to that person's workspaces. Who else can read it there is a risk [security.md](security.md) states. A person logs in to Coder, with Coder's accounts or OIDC, and opens the workspace's browser terminal; `coder ssh` and VS Code Remote also work. Coder's Service is a ClusterIP, reached through `kubectl port-forward` on 127.0.0.1.

### Claude Code's settings

The template sets:

- `ANTHROPIC_BASE_URL` to the gateway, and `ANTHROPIC_AUTH_TOKEN` to the person's key, sent as `Authorization: Bearer`;
- `L8S_KEY` to the same key, for Claude Code's `/mcp` headers, where it leaves `ANTHROPIC_AUTH_TOKEN` empty;
- `ANTHROPIC_MODEL`, `ANTHROPIC_DEFAULT_OPUS_MODEL`, `ANTHROPIC_DEFAULT_SONNET_MODEL`, `ANTHROPIC_DEFAULT_HAIKU_MODEL`, and `CLAUDE_CODE_SUBAGENT_MODEL` to the label's one model, so background calls need no second engine;
- `CLAUDE_CODE_MAX_CONTEXT_TOKENS` to the engine's context for one request, since Claude Code assumes 1,000,000 for a model it doesn't know, and `CLAUDE_CODE_MAX_OUTPUT_TOKENS` to an eighth of it, at most 8,192, the answer room it reserves inside that context;
- `CLAUDE_CODE_ATTRIBUTION_HEADER=0`, without which the prompt changes every call and the cache misses;
- `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` and `DISABLE_AUTOUPDATER=1`;
- `NODE_EXTRA_CA_CERTS` to the gateway's CA.

Without the output cap, at 32,768 tokens, Claude Code compacted in all 15 task runs on a Strix Halo's GPU; with it, Qwen3.6-35B-A3B passed 15 of 15 and never compacted, at that context and at 65,536 ([findings](findings.md#through-the-gateway-on-a-strix-halos-gpu-with-claude-codes-answers-capped-qwen36-35b-a3b-passed-15-of-15-tasks-at-each-of-four-settings-and-never-compacted-in-60-runs)); at the demo's two slots of 131,072, it finished the demo's task 3 of 3 times ([findings](findings.md#at-the-demos-two-slots-of-131072-on-a-strix-halos-gpu-claude-code-finished-the-demos-task-in-3-of-3-runs-and-never-compacted)). gpt-oss-120b also passed 15 of 15 but left 3,076 MiB of GTT free, so Qwen3.6-35B-A3B is the demo's GPU model, with Qwen3-Coder-30B-A3B, at 14, as the fallback ([findings](findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).

## Resources

Kubernetes divides CPU and host memory by requests and limits, and can't see GPU memory.

### Lemonade's share of the host

Lemonade's pod holds the whole GPU through the vendor's device plugin and, with the gateway, requests 512 MiB of host memory plus `engineMemoryMiB`, 1,024 by default, per engine on a device; on the CPU, in its place, each model's files once and each engine's weights, KV cache, and compute buffer, from the model's sizes, which the chart then requires ([Size engines](playbooks/models.md#size-engines)). It shares the gateway's PriorityClass (`priority`, 100000), so a node short of memory evicts ordinary pods first. It requests half a CPU, which lifts its CPU weight off the minimum that pods without a request share; a readiness check waits 3 seconds for an answer, so a busy CPU alone doesn't take an engine out of rotation. Busy agents slow the engine through CPU time, memory bandwidth, and power, and Kubernetes controls only CPU: on a Strix Halo, 48 agents busy in their caches cut decode to 0.740 of the engine alone, and the CPU weight that won back 1.229 times is beyond what a CPU request sets ([findings](findings.md#cpu-priority-for-the-engine-and-a-cpu-cap-on-the-agents-recover-part-of-the-loss-at-a-cost-to-the-agents)).

### Workspaces' share

Workspaces are Burstable: 250m of CPU and 512 MiB requested, 2 CPUs and 2 GiB as limits. Published agent sandboxes held a median of 396–635 MB, and one session peaked at 28 GB ([findings](findings.md#published-agent-sandboxes-are-small-and-mostly-idle-at-the-median-with-a-large-tail)), so each team sets its own memory limit.

### Engines sized under the GPU's memory

The gateway loads every engine at once, so the chart refuses a host's engines whose weights, KV cache, and `engineOverheadMiB` together exceed its `gpuMemoryMiB`, which `l8s install` reads as the device memory amdgpu's compute driver, KFD, reports for each GPU: GTT on an APU whose VRAM is the smaller, else VRAM ([amdgpu_amdkfd.c](https://github.com/torvalds/linux/blob/v6.18/drivers/gpu/drm/amd/amdgpu/amdgpu_amdkfd.c#L489-L496), [Size engines](playbooks/models.md#on-a-gpu)). On a Strix Halo, loading Qwen3-4B at 262,144 tokens took 40,155 MiB of GTT while the pod's `memory.current` rose 158 MiB ([findings](findings.md#on-a-strix-halo-kubernetes-doesnt-see-the-gpus-memory)), and past the cap an engine spilled silently into ordinary memory, decoding slower ([findings](findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)). A GPU-memory resource Kubernetes counts is the [GPU memory ledger](proposals/gpu-memory-ledger.md).

### Under memory pressure

The kernel's OOM killer and the kubelet act alone, and an OOM kill in Lemonade's pod ends every engine on the host. GTT counts in no process's memory, so on a workstation the OOM killer can pick the owner's desktop before the engine (from the kernel's rules, not measured). The [eviction ladder](proposals/gpu-memory-ledger.md#the-eviction-ladder) adds gentler steps.

## Releases and tests

- **CI:** every Check and Release job runs on every pull request, the distributions other than K3s and several hosts with the `smoke` tests only, and the image scan on those that change the chart's images; every night, the full suite runs on every distribution ([CONTRIBUTING.md](../.github/CONTRIBUTING.md#tests)).
- **Releases:** versions are `0.MINOR.PATCH-alpha`, marked as alpha everywhere a release shows. [RELEASING.md](../.github/RELEASING.md) lists what each release publishes, built twice and published only where both builds match byte for byte, and the playbook shows how to [verify a release](playbooks/lemonade-on-kubernetes.md#verify-a-release). Nothing publishes from main. From 0.1.0-alpha on, no Deployment's or StatefulSet's selector changes between releases: Kubernetes can't change one in place, so an upgrade would fail.
  - **A draft first:** a published release can't take new files, and one published before its files are built leaves its tag behind for good if the build fails.
  - **An admin's tag:** a workflow that created the tag would need a bypass of the tag ruleset, since its bot isn't an admin.
  - **No bot-opened release pull request:** a pull request opened with `GITHUB_TOKEN` runs no checks, so a bot would need a long-lived token.
  - **Attestations, not Helm's `.prov` files:** a `.prov` file needs a long-lived PGP key, and covers only the chart.
  - **Helm checked against a pinned SHA-256:** azure/setup-helm checks its download against a `.sha256` from the same server.
  - **`--signer-workflow`:** the attestation GitHub makes for an immutable release doesn't name the workflow that built it.
- **Upgrades:** Helm never upgrades CRDs, so every upgrade first applies `crds/` with `kubectl apply --server-side`, as the upgrade job tests.
