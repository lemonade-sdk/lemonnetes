# How Lemonnetes works, and why

The first four sections give you the model in five minutes; the rest cover one part each. [security.md](security.md) covers the risks that remain, [findings.md](findings.md) every measurement, and [ROADMAP.md](../ROADMAP.md) what comes next. To try it, [run the demo](playbooks/run-the-demo.md).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/architecture.dark.svg">
  <img alt="alice's apps, with a key for research, and bob's browser, through Open WebUI and a Coder workspace holding a public key, reach the gateway on the K3s server. The gateway sends MCP calls to the tools and each request only to Lemonade engines of its key's exact label: the server's research and public engines, or host-2's public engine. Prometheus and Perses chart every host and the gateway." src="assets/architecture.light.svg" width="720">
</picture>

## The pieces

Lemonnetes runs [Lemonade](https://github.com/lemonade-sdk/lemonade), AMD's local LLM server, on Kubernetes for a team.

- **Lemonade:** one pod per host, holding its GPU and running its engines.
- **Engine:** one model loaded for one label, as its own process.
- **Replica engine:** a prototype, a server of its own in a pod of its own, with no Lemonade, such as [Plasm](playbooks/plasm.md) ([below](#replica-engines)).
- **Gateway:** Lemonnetes's own Rust program, and the only way in.
- **Control:** the policy library in the gateway, which decides each request from Kubernetes objects.
- **Tools:** shared MCP tools behind the gateway, a code runner and a docs fetcher.
- **[Coder](https://github.com/coder/coder):** a browser workspace per person, running any agent from a container image.
- **Prometheus and Perses:** a dashboard of every host and the gateway.
- **`l8s`:** the CLI that installs, joins hosts, and issues keys.

Lemonnetes's own core sits in a stack of pieces you can swap or leave out, each on its own:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/layers.dark.svg">
  <img alt="Lemonnetes's layers, from the bottom: hardware, with AMD GPUs and CPUs, and the NPU planned; Kubernetes, K3s or any Kubernetes 1.36 or 1.37, with AMD's device plugin or another, and DRA planned; engines, Lemonade in its slim image or its own, with replica engines such as Plasm coming; the core, which isn't swappable: the gateway, control, the custom resources, the l8s CLI, and the Helm chart; optional tools over MCP; and apps and agents, any client with a key, and optional Open WebUI, Coder, and blueprints. Beside them, optional Prometheus and Perses, or your own Prometheus." src="assets/layers.light.svg" width="720">
</picture>

**Words.** A **host** is a computer running Lemonnetes. A **workstation** is a host someone also uses day to day: its **owner**. On [several hosts](playbooks/several-hosts.md), the **K3s server** runs K3s's control plane, the gateway, and the registry. A **tag** names a kind of data, such as `research`. A **label** is the set of tags a conversation carries: `{research}`, `{research, hr}`, or the empty label for public data. An **operator**, in the `l8s:operators` Kubernetes group, issues keys.

## Four rules

- **The key decides, not the request.** A key binds a person and a label. The gateway routes by the key's label, never by a field the client sends.
- **Labels stay apart.** A conversation reaches only an engine whose label is exactly its own. Engines of different labels share no process and no prompt cache.
- **Agents reach models only through the gateway.** Their hardened containers' only routes out lead to the gateway and Coder, and they ask no DNS server.
- **Existing components first.** Helm values and Kubernetes YAML around existing components. Lemonnetes's own Rust only where nothing fits: the gateway, control, the CLI, and the code runner.

## A request's path

1. A client sends a request over HTTPS, with its key as `Authorization: Bearer` or `x-api-key`.
2. Before it knows the key, the gateway caps connections and bodies ([bounds](#bounds-before-and-after-the-key)). A missing or invalid key gets only `invalid_api_key`, or `unavailable` while the gateway isn't ready.
3. It finds the key's Session by its SHA-256, and refuses fields the route doesn't allow ([field rules](#field-rules-per-route)).
4. Control decides from Kubernetes objects and the request's metadata, never its prompt: the Session, its expiry, and the person's clearance.
5. The gateway picks a ready engine whose label equals the key's, and waits for a free slot ([routing](#routing-by-the-keys-exact-label)).
6. It streams the answer back with an `L8s-Label` header, and writes one content-free audit line ([audit](#audit)).

## The host and the cluster

Everything runs on one host by default. With the chart's `hostKinds`, several hosts form one K3s cluster behind one gateway; `l8s node add` switches a one-host install over, keeping its models, keys, and Users ([how](playbooks/several-hosts.md#set-up-the-hosts)).

### Several hosts

On the K3s server, `l8s node add` makes a join token for one Node; on the new Linux host, `l8s join` installs K3s as an agent at the server's version. `node add` then labels the host's kind from the hardware `join` reports, and trusts it for the tags you name.

- **Trust is a Node label** under `node-restriction.kubernetes.io/`, a prefix NodeRestriction keeps a node from setting on itself. An engine runs on every host trusted for each of its tags, and with `hostKind`, only on that kind's. Helm reads the labels at each install and upgrade; where it can't read Nodes, as with `helm template` or Argo CD, the chart refuses to render. Control reads them at each decision, so an engine whose host loses its kind or a tag takes no more work at once ([revocation](#revocation)).
- **Each host runs its own Lemonade,** with only its own engines, and one pair of Lemonade keys serves every host ([the risk](security.md#several-hosts-and-the-network)). A host's GPUs must be of one GPU family, and a Job builds a family's ROCm build on its first host.
- **Models travel through a registry.** The download Job, on the K3s server, checks each model against its pins and pushes it to zot, a registry there. Hosts mount models and builds read-only as image volumes (Kubernetes 1.36), pulled from each other through K3s's embedded registry, then from zot, and check each model's pins again ([findings](findings.md#over-1-gbe-a-25-gb-model-reached-three-hosts-in-66-s-at-once-from-the-registry-and-a-host-in-24-s-from-another-host)).
- **Keys stay on the K3s server,** with the gateway, the tools, and every other pod that holds people's keys ([which](security.md#several-hosts-and-the-network)).
- **Recipes:** hosts serve `llamacpp`, `whispercpp`, `kokoro`, and `sd-cpp` models from Hugging Face on x86-64, each of the server's architecture; the rest are issues [75](https://github.com/lemonade-sdk/lemonnetes/issues/75) to [79](https://github.com/lemonade-sdk/lemonnetes/issues/79).

### Distributions, NetworkPolicy, and Windows

[Other distributions](playbooks/other-distributions.md) gives the Kubernetes versions the chart supports, and [CONTRIBUTING](../.github/CONTRIBUTING.md#tests) the distributions CI tests. The network plugin must enforce NetworkPolicy, which draws every boundary between pods. On Windows, Rancher Desktop runs K3s in WSL2, which gives pods no GPU or NPU, so engines run on the CPU.

A host routes its pods', Services', and Docker networks' addresses to them, so a client whose VPN or Wi-Fi address falls in one loses its replies. So `l8s install` and the several-hosts playbook put pods in 198.18.0.0/16 and Services in 198.19.0.0/17, and CI's Docker networks use 198.19.128.0/17: [IANA](https://www.iana.org/assignments/iana-ipv4-special-registry/) reserves 198.18.0.0/15 for benchmarking, so no network hands clients addresses there. Rancher Desktop keeps K3s's defaults, routed only inside WSL2.

`l8s install` sets K3s up again only where config.json records that it created it; it refuses, changing nothing, any other K3s server, or a version that would go back or more than one minor on. `--no-k3s` installs on another K3s as it is.

### One CLI over K3s's installer, Helm, and the Kubernetes API

`l8s` runs one host's steps and reimplements nothing it wraps; `--dry-run` prints every step. Settings come from flags, then `L8S_` variables, then `config.json` in the XDG config directory, or `%LOCALAPPDATA%` on Windows, where `install` records its kubeconfig and context so later commands reach that cluster.

- **`install`,** on Linux, installs K3s, pinned by SHA-256, with WireGuard between hosts and K3s's CIS hardening ([which](security.md#the-clusters-own-hardening)), and gives the chart the GPU's memory from sysfs ([why](#engines-sized-under-the-gpus-memory)). On Windows, it starts Rancher Desktop's Kubernetes with `rdctl`. Then it applies the chart's CRDs, which Helm installs only once, AMD's device plugin through Helm, and the chart. First, it renders the upgrade with Helm's server-side dry run, says what the download fetches, and stops if the models outgrow their volume, or a new volume's free disk on the K3s it installed, or if Lemonade's memory request outgrows every Node its pod may run on. It sets amdgpu's `enforce_isolation` on each GPU that can ([why](#the-back-end-and-gpu-local-memory-cleared)), unless `--no-gpu-isolation`.
- **`node add`, `node token`, and `join`** join a host, with a token that pins the cluster's CA.
- **`connect`** sets up an apps' namespace: restricted Pod Security, the gateway's CA, a NetworkPolicy, and a key Secret. Only a public key reaches the internet ([how](security.md#agents-and-apps)).
- **`models add`** upgrades with a model from the chart's catalog.
- **`status`** reads each GPU's memory and each engine's slots and load, then names each problem it recognizes with its fix.

### The hardware

Lemonade serves from a GPU (Vulkan, ROCm, or CUDA), an NPU, or the CPU, and the chart requests whatever a device plugin offers. Tested with AMD's device plugin on a Strix Halo's GPU, a Radeon Pro W7900 on ROCm, and Radeon 860M and 890M GPUs on Vulkan ([findings](findings.md#7-what-does-serving-from-several-hosts-take)), and on the CPU in CI. A Strix Halo's GPU maps system memory, GTT, which Kubernetes doesn't count ([below](#engines-sized-under-the-gpus-memory)).

## Serving

The gateway carries no engine code, so Lemonnetes serves every engine Lemonade does.

### An engine per label

The chart registers each model once per label that uses it, under a name of its own, so each label's conversations run in their own process. A `{research, hr}` key reaches only the `{research, hr}` engine.

- **Why:** a shared engine's prompt cache tells one person whether another sent a given prompt ([findings](findings.md#a-shared-engine-tells-one-person-whether-another-person-sent-a-given-prompt)), measured with llama-server's `--kv-unified`, which the chart refuses.
- **The cost:** a weight copy per engine, 3,645 MiB of GTT for Qwen3-4B ([findings](findings.md#each-labels-engine-holds-its-own-copy-of-the-models-weights)), and a shared GPU: 43.3 tok/s each for two engines, against 75.1 for one ([findings](findings.md#engines-of-different-labels-split-the-gpus-decode-throughput-with-no-priority-between-them)).
- **One pod:** engines share one pod and uid, so the pod refuses to start when the host's `kernel.yama.ptrace_scope` is 0, warns without Yama, and turns core dumps off.
- **Ruled out:** a per-request cache key, which llama.cpp, FastFlowLM, and Lemonade lack; routing by subset, which puts two labels in one engine; and one shared weight copy, which llama.cpp can't load.

### The prompt cache, shared within a label

A request reuses the cache of the slot it lands on: the one sharing the longest prefix with it, else the least recently used. Agents need this: on a Strix Halo, with `--kv-unified`, reading a 17K-token turn took 17,693 ms without the cache, against 100.8 ms with it ([findings](findings.md#turning-the-cache-off-would-make-every-turn-re-read-the-whole-conversation-17693-ms-a-turn-at-17k-tokens-against-1008-ms-with-the-cache)). With [`--cache-ram 0`](#llamacpps-host-memory-cache-off), nothing is kept once a slot is reused, so with more conversations at a label than `engineParallel`, a turn may read its whole conversation again ([findings](findings.md#within-a-label-conversations-that-outnumber-an-engines-slots-evict-each-others-cache-unless-the-host-memory-cache-can-hold-them)).

### llama.cpp's host-memory cache, off

Every model on `llamacpp` and `llamacpp-hrx` runs with `--cache-ram 0`, which also stops saving idle slots to that cache. That cache, up to 8 GiB per engine by default, can put one conversation into another's answer ([llama.cpp issue 27148](https://github.com/ggml-org/llama.cpp/issues/27148)), and lies outside the pod's memory budget. The chart puts the flags after a model's own arguments, so they win, and refuses a model that sets them, quoted or not. It also refuses `--cache-reuse`, which reuses cached chunks of earlier prompts beyond their shared prefix, and `--kv-unified`, `-kvu`, `--kv-unified-per-slot`, and `--slot-save-path`: one KV cache shared across slots was the condition of the measured prompt-timing leak and of [llama.cpp issue 25992](https://github.com/ggml-org/llama.cpp/issues/25992), which returned one request's answer to another, and slots saved to disk outlive the engine and label whose cache they hold.

### A fixed context per engine

Each llama.cpp engine gets `--parallel N` and a fixed `ctx_size` of N times one request's context. N is `engineParallel`, 4 by default; `l8s install` gives 2 on the CPU, where each slot's KV cache takes host memory ([measured](playbooks/models.md#size-engines)). The chart refuses `--parallel` in an engine's model's arguments. Left alone, Lemonade sizes the context to free memory: 262,144 tokens and 40,155 MiB of GTT for Qwen3-4B on a Strix Halo ([findings](findings.md#on-a-strix-halo-the-gpus-memory-is-system-memory-capped-at-625-gib-and-lemonades-default-context-fills-it)).

An engine that sets no `ctxSize` gets its model's own on a device, or else 16,384, which holds an agent's first request, such as Claude Code's of 9,600 to 9,800 tokens. On the CPU, it gets 4,096.

Every `llamacpp` and `llamacpp-hrx` engine runs with `-fa on` unless its model sets flash attention, and a model marked `moe: true` gets `-b 2048 -ub 2048` unless it sets a batch. On a Strix Halo, flash attention off slowed decode and prefill, and the batch raised a mixture-of-experts model's prefill 25% ([findings](findings.md#two-engine-flags-changed-speed-the-others-measured-didnt-help)).

### Thinking off, and each card's sampling

A model whose chat template takes `enable_thinking` starts with thinking off, with its card's sampling for that mode: on Qwen3.6-35B-A3B, it answered as accurately in three tasks with 5 to 29 times fewer output tokens ([findings](findings.md#on-an-r9700-qwen36-35b-a3b-answered-as-accurately-with-thinking-off-as-on-in-three-tasks-with-5-to-29-times-fewer-output-tokens)). A request turns thinking on, and the gateway adds the card's sampling for it ([models playbook](playbooks/models.md#thinking-and-sampling)). Since a bot writes the catalog, the chart refuses any other argument a catalog model gives.

### The back end, and GPU local memory cleared

`backend: auto` lets Lemonade choose; on a Strix Halo it chooses Vulkan. Under Mesa's defaults, one process can read GPU local memory (LDS) that another left (CVE-2023-4969). `radv_clear_lds=true` clears it in the process that sets it, so the chart sets it in Lemonade's pod, at no detected decode cost ([findings](findings.md#on-a-strix-halo-the-gpu-leaks-its-on-chip-scratch-memory-between-processes-unless-every-writing-process-clears-it-and-no-decode-cost-of-clearing-it-was-detected)).

ROCm has no such setting, and an engine's backend can change as it loads. So amdgpu's `enforce_isolation` runs one GPU process at a time and clears local memory between them, with its cleaner shader, and a Lemonade pod given a GPU refuses to start engines of more than one label where a GPU lacks either. Engines running at once then take turns: two decoded 13.6% less in total on ROCm and 8.1% on Vulkan, and one alone no slower ([findings](findings.md#on-a-strix-halo-amdgpus-enforce_isolation-kept-a-rocm-writers-local-memory-from-a-reader-running-beside-it-and-two-engines-then-took-turns)).

AMD's device plugin gives every GPU pod `/dev/kfd`, a risk [security.md](security.md) states. ROCm's udmabuf path isn't used: it decoded 3.9% slower and once panicked a host on kernel 7.0 ([findings](findings.md#rocms-udmabuf-path-lets-kubernetes-see-gpu-memory-on-a-strix-halo-but-slowed-prefill-55-and-decode-39-and-once-crashed-the-host-on-kernel-70)).

### Lemonade's image

By default, Lemonade's pods and Jobs run Lemonnetes's slim image, for amd64 and arm64, built from [deploy/lemonade](../deploy/lemonade/Dockerfile): Lemonade's own `lemond` on Debian 13, with no compiler or apt. It's smaller, 67 MB compressed against 272 for Lemonade's amd64 image on v2026.52.0, and carries far fewer known vulnerabilities ([counts](security.md#the-supply-chain)). Its Mesa Vulkan driver is built at Lemonade's image's version, 25.2.8, since Debian 13's own 25.0.7 was 5% slower at prefill. Each pull request builds it twice, to the same digest.

A pod with a vLLM engine runs Lemonade's own image, since vLLM's Triton compiles at runtime, and with `slim: false` every pod does. That image is amd64 only, as are Lemonade's builds for every recipe but `llamacpp`, and its ROCm llama.cpp, so the chart pins those pods to amd64 nodes. Lemonade imports a vLLM model only where it sees a GPU it supports, so the download Job and, without the gateway, the import check set its `disable_model_filtering` and need no GPU; serving Lemonade keeps the check. A pod with a vLLM engine also sets `HF_HUB_OFFLINE`, so vLLM reads the downloaded files rather than retry the Hub, and puts Triton's and vLLM's caches on `/tmp`, as the models' volume is read-only there. With these, vLLM loads offline once [lemonade#4035](https://github.com/lemonade-sdk/lemonade/pull/4035) merges, which stops Lemonade's own fetch of the model's config.

### The recipes the chart accepts

The chart accepts seven of the recipes in Lemonade v2026.52.0's backend table, the checked and untested ones below:

- **Checked:** `llamacpp`, in CI on the CPU and on a Strix Halo with Vulkan and ROCm; `vllm` on ROCm on a Strix Halo, with Lemonade 2026.48.3's vLLM in a pod that could reach the internet ([findings](findings.md#on-a-strix-halo-llamacpp-and-vllm-on-rocm-ran-in-a-restricted-pod-and-a-rocm-process-left-all-of-its-gpu-local-memory-for-the-next-process-to-read)), though in Lemonade's offline pod, 2026.48.3 to v2026.52.0 fail to load an unquantized model, since Lemonade fetches its config.json from Hugging Face ([lemonade#4034](https://github.com/lemonade-sdk/lemonade/issues/4034), with a fix in [#4035](https://github.com/lemonade-sdk/lemonade/pull/4035)); and `whispercpp`, `kokoro`, `sd-cpp`, embeddings, and reranking, in CI on the CPU, all but `sd-cpp` on several hosts too.
- **Accepted, untested:** `llamacpp-hrx`, and `flm`, which also needs the NPU in the pod.
- **Refused:** `acestep`, `loom`, `onnxruntime`, `openmoss`, `strata`, `thenoise`, `thinksound`, and `trellis`.
- **Not supported yet:** Lemonade's container back ends (`ds4`, `gufo`, `halogen`, `rocmfpx`, and `llamacpp`'s nathanw and halobox), which need Podman or Docker; restricted Pod Security refuses both rootless Podman and the host's ([lemonade#4388](https://github.com/lemonade-sdk/lemonade/pull/4388)).
- **Excluded:** Ryzen AI LLM, which is Windows-only; and `moonshine`, which writes beside its model on the read-only volume.

A recipe passes once each registered name runs in its own process (measured for llama.cpp only); GPU local memory is cleared between processes and its files are pinned and checked, or each gap is stated; and, for llama.cpp, the cache flags above hold. `vllm` models pin every file of their snapshot and its commit. `flm` models are approved by name, not pinned, a risk [security.md](security.md) states.

### Replica engines

A model with a `replica` block in values is served by a server of its own, which speaks OpenAI's chat completions, with no Lemonade in front: each of its engines is a pod of its own, holding the devices it asks for, the whole GPU or none. A release serves Lemonade's models or replicas, not both, for now, and one whose models are all replicas runs no Lemonade at all: no Lemonade pod, Service, key, or download Job. Replicas run on one host, for now. [Plasm](playbooks/plasm.md), on a Strix Halo, is the first.

- **The engine:** its Model says `engine: Replica` and lists the `routes` its server serves; its ModelDeployment gives its `slots`, the requests its server takes at once, which the gateway admits to it, queueing the rest as for any engine. The gateway refuses another route at once with 400 `route_not_served`, naming those it serves, so a Messages request to Plasm, which serves chat completions alone, gets an answer, not a wait.
- **Ready by its own health:** an engine is ready once its pod is, by a readiness probe on its server's health path, and the gateway sends it its model's own name and no key; only the gateway reaches it, by NetworkPolicy, and it reaches nothing.
- **A label never meets another's pod:** the pod carries a hash of its ModelDeployment, and each such version has a Service of its own, which selects it, so a retagged engine's ModelDeployment names a Service that never listed the old label's pod, even while that pod finishes its answers.
- **Its files:** from the models' volume, read-only, in the Hugging Face cache's layout at the revision values pin; the operator places them, and a container in the server's image checks each against its SHA-256 before the server starts.
- **A client that leaves:** a stream's ends the gateway's connection to the replica, which cancels it, and its slot goes back at once. An answer that isn't streamed goes on with no one reading it, so the gateway reads it to its end, unread, before the slot goes back, and the next request waits in the gateway meanwhile; the audit line says the answer was cut.
- **Stopping:** its endpoint turns unready at once, and the pod waits `drainSeconds` for its open answers; a change replaces the pod whole, since a second can't get the first's devices.

### Models pinned file by file

Operators declare models with the SHA-256 of every file, hidden ones included ([how](playbooks/models.md#declare-models)), or name them from the chart's catalog. The download Job checks each file, and Lemonade's pod checks them again at every start, before Lemonade runs. Lemonade alone checks only against Hugging Face's listing, with no fixed revision ([its source](https://github.com/lemonade-sdk/lemonade/blob/v2026.52.0/src/cpp/server/model_registry.cpp#L408-L470)). A script writes the catalog from the models Lemonade suggests, pinned from Hugging Face's listing; a nightly check, and Dependabot's Lemonade bump, write it again. The slim image pins the engine builds the chart's backends select, by SHA-256; Lemonade's unsigned image is a risk [security.md](security.md) states.

### Lemonade's keys, and no internet

- **Keys.** Lemonade's `api-key` and `admin-api-key` sit in their own Secret. Only the gateway reaches Lemonade, with the `api-key`, and it relays Lemonade's metrics so Prometheus needs no key. Lemonade's engines inherit both keys, a risk [security.md](security.md) states. Clients never see either.
- **No internet.** Lemonade's pod holds every label's conversations, so a NetworkPolicy denies it all egress. A download Job fetches models and engine builds, checks their pins, and exits, at every install, upgrade, and rollback. It runs code its downloads bring, so it reaches only port 443 outside the private and other special ranges and `egress.extraExcludedCIDRs`, or mirrors in `egress.mirrorCIDRs`. Builds chosen by the devices Lemonade sees install only with those devices, so Lemonade stops while such a Job runs.
- **Nothing saved lasts.** Lemonade's settings and model registrations live on an emptyDir and start from values at each pod start, so nothing saved through Lemonade reaches its next start or the Job.
- **A registrar beside Lemonade** registers a model's engines once its files match their pins, and checks again whenever a file changes; while a served model differs, Lemonade's pod is unready. A changed engine gets a new name, so Lemonade never reloads one in place. A stopping Lemonade gives its engines' open answers up to `drainSeconds`, 60 by default, while the gateway holds new requests.

## The gateway

The gateway runs as one replica. A rollout starts the new pod first, and the old one gives its open answers up to `gateway.drainSeconds`, 600 s by default. Control in the old pod stops writing at its SIGTERM, and control in the new pod starts writing once the old pod is gone. `gateway.enabled=false` keeps Lemonade's own Service instead.

**One replica, and why.** What the gateway counts lives in its pod: each engine's running and waiting requests, the body budget and each person's share of it, each address's connections, the engine each key last used, and the key that began each MCP session. A second replica would admit up to `engineParallel` more requests to each engine, send a key to another engine than the one holding its cached prompt, when its label has several, and answer a `/mcp` request that reaches the other pod with 404, so MCP clients begin their session again. Control's writes agree across pods, which is why a rollout may run two for a while. More replicas would need those counts shared first; the roadmap's **No single point of failure** tracks it.

Control defines five custom resources:

| Resource | What it holds |
| --- | --- |
| **User** | A person and the tags they're cleared for |
| **Session** | One key's SHA-256, person, label, and expiry |
| **Model** | Lemonade's definition of a model, with each file's pin |
| **ModelDeployment** | A model served for one label |
| **Tool** | An MCP server ([below](#tools)) |

The chart writes Models and ModelDeployments from values. The API server refuses changes to a ModelDeployment, and to a Model's source, checkpoints, or approvals, so a new label is a new engine. By default, each declared chat model gets one engine, for keys with no tags.

### A gateway of Lemonnetes's own

Any existing proxy would need a plugin of Lemonnetes's own to read Users and Sessions, leaving it only the HTTP and TLS layer that hyper and rustls provide. On a Strix Halo's GPU, the gateway added 0.7 ms at the median to a streamed request's first event ([findings](findings.md#on-a-strix-halos-gpu-the-gateway-added-07-ms-at-the-median-to-a-streamed-requests-first-event-tls-handshake-included)). Envoy with such a plugin failed open ([findings](findings.md#on-the-cpu-a-standard-proxy-carrying-lemonnetess-checks-added-31-to-35-ms-to-the-first-token)). agentgateway lets a revoked key's requests in progress complete ([its docs](https://agentgateway.dev/docs/standalone/latest/llm/cost-controls/virtual-keys/)), while the gateway refuses one still waiting for a slot. During a rollout, though, both pods count each engine's slots for up to `gateway.drainSeconds`, since the new one doesn't know what the old one still runs. llama-server may then queue requests past its slots, already granted and outside the slot wait, where revocation can't refuse them. agentgateway and the llm-d router could replace it once llama.cpp takes a per-request cache key and agentgateway refuses a revoked key's waiting requests.

### HTTPS, and what trusting its certificate means

The gateway serves HTTPS on port 13308, behind a `LoadBalancer` Service by default. What a client that trusts its certificate also trusts depends on the source:

- **cert-manager installed:** an install's own CA, whose `nameConstraints` come from the same list as the certificate's names and addresses, so it vouches only for those, subdomains included.
- **No cert-manager:** a CA the chart makes signs one certificate for 825 days, the longest Apple's platforms accept, and its key is discarded, so trusting the CA trusts only that certificate ([renewing it](playbooks/lemonade-on-kubernetes.md#give-each-person-a-key)). Apps trust a CA rather than the certificate itself, since on Windows, Python apps that verify through the system's store, such as pip and GAIA, take a CA file only if it holds a CA. **Stated risk:** the CA has no name constraints, which Helm can't add, so its key, held only while Helm renders the chart, would sign any name.
- **`tls.existingSecret`:** the operator's certificate and CA, unconstrained.

Clients must still check that the certificate names the address they connect to ([which names](playbooks/lemonade-on-kubernetes.md#good-to-know)). In a namespace `l8s connect` set up, a MutatingAdmissionPolicy points each new container's TLS variables, such as `SSL_CERT_FILE`, at the gateway's CA and Mozilla's public CAs. Its pods then trust the CA for every name, which widens trust only with `tls.existingSecret`.

### A key per person

A key is `l8s-` and 32 random bytes in hex. Only its SHA-256 is kept, as the Session's name.

- **Issuing:** `l8s key create` runs with the operator's own Kubernetes credentials. It checks the label against the person's clearance, creates the Session, and saves the key for the operator's `l8s env`, prints it once, or writes it into a Secret ([steps](playbooks/lemonade-on-kubernetes.md#give-each-person-a-key)). An admission policy lets only `l8s:operators` create Sessions, so the API server's audit log names each key's issuer.
- **Lifetimes** are capped at `sessions.maxLifetimeDays`, 30 by default.
- **At every request,** control checks the clearance again, and each Session's owner by UID, since a deleted User's Sessions are deleted later.
- **Rotating:** `l8s key rotate` writes a Secret a new key, then closes the old one. A Session never changes, so there's no grace period: pods holding the old key get 401 until they restart.

Existing key services don't fit: ServiceAccount tokens outlive their pods, ext_authz checks a request only at its start, and LiteLLM and Portkey have no labels.

### Open WebUI in the cluster

Open WebUI runs from its own chart, with values Lemonnetes ships and tests, in a namespace `l8s connect` sets up, one install per key. It reaches only cluster DNS and the gateway, in offline mode ([why](playbooks/connect-apps.md#open-webui)). Its stored chats are a risk [security.md](security.md) states.

### Routing by the key's exact label

Control lists the ready engines whose label equals the key's and that serve the model asked for. The gateway rewrites `model` to the engine's per-label name, and restores the client's in the answer. An engine is ready once its Lemonade has registered it and every ready endpoint of its Service is on its node; the gateway connects to that endpoint, never the Service's name, and asks Lemonade to load the engine ahead of its first request.

With one label's engines on several hosts, a key stays on its last engine, for up to 1,024 keys, while that engine has a free slot or no engine has one, so it finds its cache; a request that waits then waits for that engine alone, even if another frees first. Otherwise the gateway takes the engine with the most free slots, or, with none free, the first to free one. Lemonade unloads every engine to retry a failed load, so the gateway asks only once, and logs the failure.

### The routes

The gateway serves chat completions, the model list and each model in it, the Responses API, Anthropic's Messages API, `/v1/embeddings`, `/v1/rerank`, `/v1/audio/transcriptions`, `/v1/audio/speech`, `/v1/images/generations`, and its own `/mcp`, and nothing else of Lemonade's. Each `/v1` route but `/v1/messages` also answers under `/api/v1`, as Lemonade's does. A model the key's label may not use gets 403 `no_deployment_for_label`, as one that doesn't exist does; `/v1/models/{id}` answers 404 `model_not_found` for both.

- **Bodies** are at most 16 MiB. For speech to text, the gateway rebuilds the form from the fields it allows.
- **Answers** that aren't streamed are read whole, up to 8 MiB (else `engine_answer_truncated`). The gateway drops from them, and from each streamed event, what tells how much of the prompt the cache served: `prompt_tokens_details`, `input_tokens_details`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `timings`, `prompt_progress`, and `x_lemonade_context`.
- **Unreadable answers,** such as one naming a field twice, aren't passed on: an answer ends as `engine_answer_unreadable`, and a stream is cut.
- **`/v1/messages`** serves Claude Code, which takes no OpenAI format from a gateway. Lemonade converts it to chat completions, and drops what it doesn't convert, such as `cache_control` or an image inside a tool result, listing most of it in the answer's `warnings`.

### Field rules per route

Lemonade hands fields to the engine, so on every route the gateway refuses the operator's top-level fields (`ctx_size`, `n_ctx`, `lora`, and any ending in `_args`) and the cache and slot controls (`cache_prompt` other than `true`, `n_cache_reuse`, and `id_slot`). The same rules, and the bounds below, apply inside `extra_params`, which llama-server merges into a Responses or Messages request; a copy nested anywhere else does nothing ([findings](findings.md#llama-server-took-steering-fields-only-at-a-requests-top-level-or-in-the-responses-apis-extra_params)). Other fields pass, since an allowlist would have to track every engine's fields; a new steering field passes until the list names it.

- **Passed on purpose:** `cache_salt`, which only narrows vLLM's sharing within the label, and `n_discard`, whose out-of-bounds write (CVE-2026-21869) is fixed in llama.cpp b8908; the pinned Lemonade's builds are b12973 and later.
- **Responses API:** references to stored responses and items are refused, and `store` is forced off.
- **Shapes an engine logs:** a message, tool, tool choice, or response format of a shape llama-server, or Lemonade's Messages converter, would log as it refused it gets `invalid_body`. Media from anywhere but inline gets `unsupported_input`, since llama-server would fetch it and log its address.
- **Chat template arguments:** `chat_template_kwargs` takes only `enable_thinking`, at the top level, since other keys change the prompt the engine renders. Anything else gets `template_argument`.
- **The other engines' routes:** only the fields Lemonade's API reference lists, less `ctx_size`, or `field_not_served`.
- **Nesting** more than 64 deep, on every route and `/mcp`, gets `nesting_too_deep`, since it can exhaust an engine's parser.
- **The work one request starts,** past the bound `field_out_of_range`: one answer per chat request (`n`, `n_cmpl`, and `best_of` are 1), since each takes a slot; at most 20 alternatives per token; one image of at most 1,024 × 1,024 pixels, wide or tall, its sides multiples of 64 up to 2,048, in at most 50 steps; at most 4,096 characters to speak, at a speed from 0.25 to 4.
- **Settings in a prompt:** stable-diffusion.cpp reads the first `<sd_cpp_extra_args>` block in a prompt, so a prompt holding one gets `prompt_control`.

### The label on answers to a valid key

Once the gateway knows a request's Session, the answer, refusals included, carries an `L8s-Label` header, such as `{"version":1,"confidentiality":["research"],"integrity":"untrusted"}`, valid against a JSON Schema in the chart. `confidentiality` lists the answer's data tags, so an agent harness can track flows. `integrity` is always `untrusted`, since input can steer a model. No versioned standard exists, so the schema is Lemonnetes's own, shaped like MCP's `_meta` label convention. Missing or invalid keys, unserved routes, and the readiness check get none.

### Bounds before and after the key

- **Before the key:** a client has 10 s to send its headers, and one address holds at most 64 of 512 connections (`gateway.connectionsPerSource`). Bodies held at once total at most 128 MiB; a body counts twice its size while it's checked, then the size the gateway sends on. The gateway closes the connection after any answer before a valid key.
- **Per person:** a quarter of the body budget, and 16 bodies at once, else 429 `user_bodies_busy`.
- **Per label:** requests waiting for a slot hold at most a quarter of the body budget, else 503 `engine_busy` at once.
- **Per engine:** `engineParallel` running (4 by default, 2 from `l8s install` on the CPU) and 32 of each class waiting, each up to 300 s (`gateway.slotWaitSeconds`), else 503 `engine_busy`, with `Retry-After`.
- **Timeouts:** 120 s waiting for an engine to be ready (`gateway.holdSeconds`), then 503 `not_ready`; 600 s to an unstreamed answer's headers (`gateway.headersTimeoutSeconds`); and 60 s of a stream's silence, or of a client reading none (`gateway.idleTimeoutSeconds`), then the connection is cut.

An `engine_busy` message names only the key's label's engine, so it reveals no other. A slot frees when its answer ends, while the gateway holds up to 256 KiB for a slow client. The gateway's pod requests 128 MiB, under a limit of 1 GiB.

Waiting requests are served by class, `interactive`, `completion`, `agent`, then `background`, and in the order they came within one. Each waits for its key's last engine, which has its prompt cached, or, without one, takes the first slot that frees on any engine that serves its model at its key's label. On an engine with 2 slots or more, the last two classes never hold every slot, and a request rises a class for each 30 s it waits, though never to hold that last slot. A key's class is set when it's issued (`l8s key create --class`, `interactive` by default), and a request may lower its own with an `l8s-class` header, as another gateway that sends everyone's requests with one key does; the answer's `l8s-class` says which it was served as. Caps per person and fairness within a class aren't built ([issue 30](https://github.com/lemonade-sdk/lemonnetes/issues/30)). The gateway doesn't cap output, but prompt and answer together stop at `ctxSize`. Claude Code's capped answers ([below](#claude-codes-settings)) hold a slot for about 117 s to 199 s (derived) at Qwen3-4B's speeds on a Strix Halo ([findings](findings.md#on-a-strix-halos-gpu-with-the-engine-alone-qwen3-4b-decodes-at-7019-toks-and-qwen3-30b-a3b-at-8000-toks-after-a-2k-token-prompt-after-a-16k-token-prompt-the-first-token-takes-16157-s-and-19974-s)). A client with no cap can hold one until its answer reaches `ctxSize`.

### Revocation

The gateway refuses a key's new requests, and withholds answers not yet streamed, at once when:

- the key closes or expires;
- its User is deleted, or loses clearance for its label;
- its engine comes to serve another label, by a retag or its Model's approvals;
- with several hosts, its engine's host loses its kind's label or a tag of the engine's label, even once an upgrade removes their ModelDeployments.

Deleting an engine's ModelDeployment or Model, as an upgrade does, refuses new requests to it at once, and lets its open answers finish, unstreamed ones included, within the gateway's timeouts. An answer already streaming runs to its end, bounded by `max_tokens`; [live cuts](https://github.com/lemonade-sdk/lemonnetes/issues/31) would end it.

Once a watch of the API server has failed for 60 seconds, control refuses everything, within 75 seconds of the API server going silent, so a brief stall isn't an outage.

### Audit

The gateway writes one content-free JSON line per decision to stdout, in OpenTelemetry's field names where they exist, naming a tool call's tool but never its arguments.

- **Refusals:** every refusal of a request under a valid key writes exactly one line, with its code.
- **Tool calls:** a `tools/call`'s decision, and its refusal when its key already runs 2 calls, name the call by its JSON-RPC id (`jsonrpc.request.id`, left out past 64 characters, and quoted when a string reads as JSON, so `"7"` and `7` stay two calls), which [MCP 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic) keeps unique in a session, and its MCP session by the SHA-256 of the session's ID (`mcp.session.id`), never the ID, which lets the key's holder use the session. The names are OpenTelemetry's [MCP conventions](https://github.com/open-telemetry/semantic-conventions-genai/blob/56cac97c800e7b669d0328098cf036583083690d/docs/mcp/registry/spans/mcp.server.md).
- **Delivered or withheld:** a completed request's line says whether its answer was `delivered` or `withheld` (`l8s.answer`). A streamed answer goes out as it comes, so one whose key closed before its end is refused but delivered.
- **Failures** end `request_failed`, with the error's kind (`error.type`) when the engine names one, never its message.
- **Moves:** a request taken off an engine that failed before it answered writes `request_requeued`, naming that engine, then another `granted` for the one it goes to.
- **Request IDs:** every answer carries a random ID in `x-request-id`, and on `/v1/messages` in `request-id` and a refusal's `request_id` too. Each line of its request carries it as `trace_id`.

A log collector ships the lines off the host, and must rejoin lines containerd splits at 16 KiB; without one, they last only until the gateway's pod is replaced, as every upgrade to a new version does, or its container restarts twice, and within that for the kubelet's rotation, 5 files of 10 MiB by default. Root on the host controls the writer, so tamper evidence belongs to the collector.

## Tools

Keys reach shared tools at the gateway's `/mcp`, in MCP's streamable HTTP. The gateway checks the key and sets the session's tags; agentgateway, an existing MCP proxy, passes a call only if its tool is approved for every tag. [Give keys shared tools](playbooks/shared-tools.md) installs them and adds tools of your own; per-label tools are in [issue 53](https://github.com/lemonade-sdk/lemonnetes/issues/53).

### Who a tool serves

A Tool lists the tags it's approved for and the server's tools it approves, by name. agentgateway lists and calls no other tool, lists each with only its name and the description and input schema the Tool states, and passes on no server's `initialize` instructions.

- **A per-call tool** keeps nothing between calls, so it serves a session whose every tag it's approved for: one approved for `[research, hr]` serves `{}`, `{research}`, `{hr}`, and `{research, hr}`.
- **A tool that reaches the internet** serves public sessions only.

### `/mcp` on the gateway

`/mcp` takes POST, one JSON-RPC 2.0 message of at most 1 MiB, and DELETE. GET gets 405, since an idle server stream would outlive a revoked key. An MCP session belongs to the key that began it, and expires after 30 minutes unused. The gateway refuses batches, and passes `initialize`, `ping`, `tools/list`, `tools/call`, and their notifications and responses, so clients speak MCP 2025-11-25 or earlier. Control decides each `tools/call` before it leaves, and audits it; a refusal is a JSON-RPC error the model reads. The gateway sets `l8s-tags` to the key's tags, dropping any such header a client sends. agentgateway v1.8.1 allows each Tool by a CEL rule on that header, from a ConfigMap control writes, up to about a minute after a Tool changes; control refuses a deleted Tool's calls as soon as its watch sees the deletion. Only the gateway reaches agentgateway, which reaches only DNS and pods labeled `l8s.lemonade-server.ai/tool-server: "true"`.

### The code runner, and a sandbox per call

The code runner is Lemonnetes's own MCP server, since no open-source one ran each call in a fresh sandbox. Its tool, `run`, takes a Python program or a shell script. Each call claims a pod from an agent-sandbox warm pool, writes the program to its stdin through the API server's exec, so the sandbox has no port, returns the exit code and output, and deletes the pod at once, even when the call is dropped. The runner keeps nothing, logs no program or output, and reaches only the API server and DNS. With several hosts, it and its sandboxes run on the K3s server, so model-written code never runs on a workstation. A program runs at most `tools.codeRunner.runSeconds`, 30 by default. One key runs at most 2 calls at once.

- **The sandbox.** Sandboxes run in `<namespace>-sandboxes` under restricted Pod Security, denying all traffic, so the runner's exec right reaches only them. Each has its own user namespace, no token, a read-only root, and CPU and memory limits. They share the host's kernel, a risk [security.md](security.md) states; `tools.codeRunner.sandbox.runtimeClassName` can name a VM runtime instead.
- **Cut off before use.** A network plugin may apply NetworkPolicy only after a pod's network is up: in kind, a new sandbox reached the internet and the API server first. So a sandbox is ready only once it reaches neither cluster DNS nor the internet, checked as it starts and each 30 s after. `tools.codeRunner.warmSandboxes`, 1 by default, hides the wait ([findings](findings.md#a-new-sandbox-reached-the-internet-and-the-api-server-before-its-networkpolicy-applied-waiting-until-it-reaches-neither-cluster-dns-nor-the-internet-made-a-sandboxs-start-290-s)).

### The docs fetcher

The docs fetcher fetches pages from the hosts in `tools.docsFetch.hosts`, for public sessions only; with no hosts, there's none. It's the MCP project's mcp-server-fetch, unchanged, and checks every request against the list, redirects and robots.txt included, refuses private addresses, and reads at most 5 MiB of a body.

The network enforces the list too. The fetcher reaches only DNS and an egress proxy, Envoy 1.40.2, which tunnels only to port 443 of a listed host, for at most 60 seconds. The proxy reaches only DNS, and port 443 outside the private and other special ranges and `egress.extraExcludedCIDRs`, so a listed name resolving into the cluster or the LAN is refused. Only agentgateway reaches the fetcher, and only the fetcher reaches the proxy.

## Metrics and the dashboard

The gateway serves Prometheus metrics in plain HTTP on port 13310, without a key, only to the pods in `metrics.namespace` with the labels in `metrics.prometheusLabels`. They count requests, latency, and each engine's slots and queue, by route, tags, HTTP status, and engine. No label names a person, key, Session, or request, or holds a prompt or an answer. Time to first token and request duration carry OpenMetrics exemplars: each bucket's last request's random ID, which finds its audit lines in a Prometheus that stores exemplars. The gateway relays Lemonade's metrics at `/metrics/lemonade`, keeping only labels that name a model or an engine's kind.

With the gateway's PodMonitor, the chart adds the alerts [the dashboards playbook lists](playbooks/dashboards.md#what-each-graph-shows). The dashboard is Perses, not Grafana, because its dashboard is a file the chart ships and it needs no database. It runs read-only, without accounts, behind a port-forward.

## Hosted agents

An agent calls a model in a loop and acts with tools. Each person gets a Coder workspace: a pod built from a Terraform template, reached from a browser, running whatever agent its image carries. Claude Code is the documented example; agents that speak chat completions, such as Goose, don't need `/v1/messages`. [Host agents with Coder](playbooks/agents-with-coder.md) installs it from `deploy/coder/`.

### Coder hosts the agents

Coder 2.40.4, from its own chart, hosts any agent with no Lemonnetes code: a Terraform template, a namespace with its admission and network policies, and Coder's chart values (measured on 2.40.0: [findings](findings.md#coder-hosted-claude-code-in-a-restricted-container-with-no-lemonnetes-code-and-the-shared-prompt-cache-cut-a-repeated-calls-first-token-from-10150-s-to-0041-s)). coderd's ServiceAccount creates Deployments, pods, and PVCs only in the workspace namespace. Its footprint beside the engines isn't measured. Coder's core is AGPL-3.0 and needs PostgreSQL, so Lemonnetes's chart doesn't bundle it. Of the alternatives, JupyterHub's pods don't meet restricted Pod Security as shipped, code-server serves one person per install, agent-sandbox leaves the way in to the platform, and PrimusClaw puts the caller's model key in every sandbox. Coder's free tier caps "Active Coder Agents" at 5, which by Coder's docs, not yet confirmed in writing, counts its own agent product, not workspace agents.

### The hardened workspace pod

A workspace is one pod in a namespace enforcing restricted Pod Security: uid and gid 1000, no privilege escalation, every capability dropped, no ServiceAccount token, and a PVC for the home directory.

- **Network:** the namespace denies all traffic by default. Workspaces reach only the gateway on 13308 and Coder's control plane.
- **No DNS server,** since cluster DNS forwards other names to the host's resolvers. A MutatingAdmissionPolicy sets `dnsPolicy: None`, and writes Coder's and the gateway's addresses to `/etc/hosts`.
- **Settings locked:** Claude Code takes its settings, MCP server, endpoint, and its commands' environment only from the image and the template, never the home folder or a repository ([what each locks](playbooks/agents-with-coder.md#open-codex-or-claude-code)).
- **Its own user namespace:** a MutatingAdmissionPolicy sets `hostUsers: false` on every workspace pod, so no template can opt out. It needs containerd 2.0 or later, and idmap mounts (Linux 6.3 or later).

The pod is a container, so agents share the host's kernel, a risk [security.md](security.md) states. Kata and Firecracker need `/dev/kvm`, which no option gives on every distribution and on Windows ([Firecracker agents](https://github.com/lemonade-sdk/lemonnetes/issues/53)). Claude Code's license bars redistribution, so the operator builds the image, from `deploy/coder/claude-code`, with Claude Code checked by its SHA-256.

Each person's key sits in a Secret named for their Coder user ID, and the template passes it only to that person's workspaces ([who else reads it](security.md#agents-and-apps)). A person logs in to Coder, with Coder's accounts or OIDC, through `kubectl port-forward`, and opens the workspace's browser terminal, `coder ssh`, or VS Code Remote.

### Claude Code's settings

The template sets:

- `ANTHROPIC_BASE_URL` to the gateway, and `ANTHROPIC_AUTH_TOKEN` to the person's key;
- `L8S_KEY` to the same key, for Claude Code's `/mcp` headers;
- `ANTHROPIC_MODEL`, `ANTHROPIC_DEFAULT_OPUS_MODEL`, `ANTHROPIC_DEFAULT_SONNET_MODEL`, `ANTHROPIC_DEFAULT_HAIKU_MODEL`, and `CLAUDE_CODE_SUBAGENT_MODEL` to the label's one model, so background calls need no second engine;
- `CLAUDE_CODE_MAX_CONTEXT_TOKENS` to one request's context, since Claude Code assumes 1,000,000 for an unknown model, and `CLAUDE_CODE_MAX_OUTPUT_TOKENS` to an eighth of it, at most 8,192;
- `CLAUDE_CODE_ATTRIBUTION_HEADER=0`, without which the prompt changes every call and the cache misses;
- `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` and `DISABLE_AUTOUPDATER=1`;
- `NODE_EXTRA_CA_CERTS` to the gateway's CA.

Without the output cap, at 32,768 tokens, Claude Code compacted in all 15 task runs on a Strix Halo's GPU. With it, Qwen3.6-35B-A3B passed 15 of 15 and never compacted ([findings](findings.md#through-the-gateway-on-a-strix-halos-gpu-with-claude-codes-answers-capped-qwen36-35b-a3b-passed-15-of-15-tasks-at-each-of-four-settings-and-never-compacted-in-60-runs)), so it's the demo's GPU model, with Qwen3-Coder-30B-A3B as the fallback ([findings](findings.md#on-a-strix-halos-gpu-qwen36-35b-a3b-and-gpt-oss-120b-each-passed-15-of-15-claude-code-tasks-and-recalled-a-planted-code-after-compaction)).

## Resources

Kubernetes divides CPU and host memory by requests and limits, and can't see GPU memory.

### Host memory and CPU

With the gateway, Lemonade's pod requests 512 MiB of host memory plus `engineMemoryMiB`, 1,024 by default, per engine on a device, or on the CPU, each engine's weights, KV cache, and compute buffer ([Size engines](playbooks/models.md#size-engines)). Control resizes the request in place as engines change, so the pod never restarts for it, and a new engine registers only once the kubelet has given the pod its memory. It shares the gateway's PriorityClass, so a node short of memory evicts ordinary pods first, and requests half a CPU. Busy agents also slow the engine through CPU time, memory bandwidth, and power, and Kubernetes controls only CPU ([findings](findings.md#cpu-priority-for-the-engine-and-a-cpu-cap-on-the-agents-recover-part-of-the-loss-at-a-cost-to-the-agents)). Workspaces request 250m of CPU and 512 MiB, with limits of 2 CPUs and 2 GiB. Published agent sandboxes held a median of 396–635 MB, and one peaked at 28 GB ([findings](findings.md#published-agent-sandboxes-are-small-and-mostly-idle-at-the-median-with-a-large-tail)), so each team sets its own memory limit.

### Engines sized under the GPU's memory

The gateway loads every engine at once, so the chart refuses a host's engines whose weights, KV cache, and `engineOverheadMiB` together exceed its `gpuMemoryMiB`. `l8s install` reads that from amdgpu ([how](playbooks/models.md#on-a-gpu)). Kubernetes doesn't see that memory ([findings](findings.md#on-a-strix-halo-kubernetes-doesnt-see-the-gpus-memory)). Past the cap, an engine spilled silently into ordinary memory, decoding slower ([findings](findings.md#past-the-gtt-cap-a-new-engine-still-loads-with-no-warning-and-runs-slower-from-ordinary-memory)). The [GPU memory ledger](https://github.com/lemonade-sdk/lemonnetes/issues/32) proposes a GPU-memory resource Kubernetes counts.

### Under memory pressure

The kernel's OOM killer and the kubelet act alone, and an OOM kill in Lemonade's pod ends every engine on the host. GTT counts in no process's memory, so on a workstation the OOM killer can pick the owner's desktop before the engine (from the kernel's rules, not measured). The [eviction ladder](https://github.com/lemonade-sdk/lemonnetes/issues/32) adds gentler steps.

## Releases and tests

- **CI:** every Check and Release job runs on every pull request, the distributions other than K3s, and several hosts, with the `smoke` tests only. Every night, the full suite runs on every distribution ([CONTRIBUTING.md](../.github/CONTRIBUTING.md#tests)).
- **Releases:** versions are `0.MINOR.PATCH-alpha.N` while Lemonnetes is an alpha, marked as a prototype everywhere a release shows. Each is built twice and published only where both builds match byte for byte, never from main ([RELEASING.md](../.github/RELEASING.md), [verify a release](playbooks/lemonade-on-kubernetes.md#verify-a-release)). An admin tags it, and it starts as a draft, since a published release can't take new files. It's attested, since Helm's `.prov` files need a long-lived PGP key.
- **Upgrades:** from v0.1.0-alpha on, no Deployment's or StatefulSet's selector changes, since Kubernetes can't change one in place. Pods carry Kubernetes' recommended labels, which "should be applied on every resource object", except `app.kubernetes.io/version` and `helm.sh/chart`, so a chart release alone restarts no pod.
