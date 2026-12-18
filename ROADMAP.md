# Roadmap

What's planned after the first release; [docs/design.md](docs/design.md) describes what's built. An item's issue or proposal holds its rationale and evidence. The **chat target**: a p99 time to first token of 2.0 s or less for a request a person is waiting on, with an uncached prompt of up to 2K tokens.

## Several hosts

- **`l8s leave`, and a label added that takes effect with no `helm upgrade`:** when hosts join and leave without an operator ([proposal](docs/proposals/several-hosts.md)).
- **`llamacpp-hrx` across hosts:** when a team needs it ([#75](https://github.com/lemonade-sdk/lemonnetes/issues/75)).
- **`vllm` across hosts:** when a team needs it ([#76](https://github.com/lemonade-sdk/lemonnetes/issues/76)).
- **`flm` on the NPU:** no pod gets `/dev/accel` yet; when a team brings an NPU host ([#77](https://github.com/lemonade-sdk/lemonnetes/issues/77)).
- **Several CPU architectures:** when a team brings arm64 and x86-64 hosts ([#78](https://github.com/lemonade-sdk/lemonnetes/issues/78)).
- **ModelScope:** when a team's model is only there ([#79](https://github.com/lemonade-sdk/lemonnetes/issues/79)).
- **Registry reads over mutual TLS:** hosts pull from zot with their K3s client certificates, since reads need no credential; when a team serves private models ([proposal](docs/proposals/several-hosts.md#open-questions)).
- **More for several hosts:** owner labels, with the owner's consent, and a tag label checked against the owner's clearance; conformance; a Lemonade key per trust group; workloads kept off workstations; noticing a lost host, and saying why a label has no engine; an encrypted datastore with off-host snapshots; and the registry's egress capped. When hosts join without an operator, or a workstation joins ([#34](https://github.com/lemonade-sdk/lemonnetes/issues/34), [proposal](docs/proposals/several-hosts.md)).
- **Several kinds of hosts:** discrete GPUs, GPUs told apart by family, routing by measured speed, and NPU nodes once a DRA driver supports them; when a host has GPUs of two families (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Models larger than one host:** split by layers over llama.cpp's RPC back end, which has no authentication and [must never run on an open network](https://github.com/ggml-org/llama.cpp/tree/master/tools/rpc), so on a private network; when a team needs one.

## Tools and agents

- **Tools at a label:** per-label tool servers, starting with document search; approvals, with the Tool's `approval` field; agents' keys; and credentials in a Secret per tool server that only it mounts, plus a short-lived token per call from the gateway naming the person and the Session. When a team asks ([#53](https://github.com/lemonade-sdk/lemonnetes/issues/53), [proposal](docs/proposals/tools.md)).
- **Tools with side effects:** web search for public sessions; idempotency keys; labels in MCP's `_meta`; and links in the docs fetcher's pages. With the first tool that has side effects, or when a team asks.
- **The docs fetcher behind a proxy:** when a team behind one needs it.
- **The code runner's sandboxes in VMs:** with agents in microVMs, or code from untrusted sources.
- **Agents in Firecracker microVMs:** no network device or key in the VM; when a review requires it, or an escape is published ([proposal](docs/proposals/firecracker-agents.md)).
- **A key-holding sidecar for agents:** the key out of the workspace's container, as the blueprints' Envoy key sidecar keeps it out of their apps; when a review requires it.
- **Self-service agents:** an agent controller issuing agents' keys, whose requests wait behind people's; when per-workspace keys burden the operator ([proposal](docs/proposals/firecracker-agents.md#the-agent-controller)).
- **Wiping a workspace when its label changes:** when files a steered agent left behind turn up.
- **Coder on the LAN over TLS:** when a team reaches Coder from several computers.
- **Shared memory for agents:** notes an agent proposes and a person reviews, never memory agents write directly; when a team asks.
- **Keys for agent hosts outside Lemonnetes:** one label, requests that wait behind people's, and no tools; when one, such as PrimusClaw, an agent-hosting platform, connects.

## The gateway

- **People's requests ahead of agents':** when first tokens miss the chat target under agent load ([#30](https://github.com/lemonade-sdk/lemonnetes/issues/30), [proposal](docs/proposals/queue-by-band.md)).
- **A per-engine output cap:** `max_tokens` clamped per engine; when a long answer delays a first token past the chat target.
- **Live cuts:** revocation ending open streams, and lost engines ending streams visibly cut; when a revocation bound is below an answer's length ([#31](https://github.com/lemonade-sdk/lemonnetes/issues/31), [proposal](docs/proposals/live-cuts.md)).
- **Padding for streamed answers:** when a threat model includes LAN observers.
- **A key on the metrics port:** processes on the gateway's node reach its metrics without one; when a host runs other teams' workloads.
- **No single point of failure:** any host can run the control plane and the gateway (K3s's embedded etcd across three or more hosts, a gateway on each), so losing one host loses only its engines; when downtime is measured.
- **More routes:** `/v1/completions`; image edits, variations, and upscale; audio and 3D generation; streamed speech; Ollama's `/api`; and CORS; when a client needs one.
- **Realtime transcription:** Lemonade's WebSocket route, with the key outside the URL and an engine per label; when a client needs it.
- **Video:** Lemonade's asynchronous jobs, each job tied to the Session that made it, so another label's key can't read it back; when a team needs it.
- **Front-door protocol additions:** HTTP/2, per-key connection caps, `traceparent`, and TCP keepalive; when a client needs one.
- **Request rate limits per person,** across their keys, as the body budget already is; when one person's requests slow others'.
- **`/mcp` failures in the audit:** a line for each tool call that fails, as refusals get; when a team audits tool use.
- **JSON schemas' `pattern` and unresolved `$ref` out of logs:** llama.cpp prints an unconvertible `pattern` to stderr, and names an unresolved `$ref` in its error. The gateway can't refuse `pattern` without breaking tools that use it, so this waits for an upstream fix, or for a team that needs content-free logs to ask.
- **A front door per label:** a host name per label; when someone is cleared for several labels.
- **Keys encrypted to each person:** for example with `age` to their SSH key; when there's more than one operator.
- **Sign-in for people through OIDC:** Users and their clearances from a team's identity provider, in place of `l8s user add`; when a team has one.
- **Cloud models for public data:** when a team asks ([#35](https://github.com/lemonade-sdk/lemonnetes/issues/35), [proposal](docs/proposals/remote-providers-and-engines.md)).
- **Remote engines:** outside endpoints an admin trusts for named labels; when a label needs one ([#35](https://github.com/lemonade-sdk/lemonnetes/issues/35), [proposal](docs/proposals/remote-providers-and-engines.md#remote-engines)).

## Engines and hardware

- **Engines as their own pods:** scaled to zero by KEDA; when a host's engines don't fit its GPU's memory, or labels mustn't trust each other's engines ([#32](https://github.com/lemonade-sdk/lemonnetes/issues/32), [proposal](docs/proposals/engine-pods.md)).
- **GPU memory that Kubernetes counts:** when Kubernetes places an engine, or a host spills ([proposal](docs/proposals/gpu-memory-ledger.md)).
- **Serving the engines that fit:** control grants a host's memory to its engines in a fixed order until the Node is full, and marks the rest `MemoryPastNode`; when a user asks for it.
- **A prompt cache per Session:** when an engine takes a per-request cache key (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Lemonade's router within a label:** when a team asks.
- **Lemonade's other recipes:** `acestep`, `loom`, `onnxruntime`, `openmoss`, `thenoise`, `thinksound`, and `trellis`, each once it passes the chart's recipe checks; Loom first, for the Strix Halo and the R9700.
- **Replica engines, further:** on several hosts, by the same trust rules as Lemonade's engines; beside Lemonade's models in one release; a download Job for their files, as Lemonade's models have; Plasm's image published with each release; Plasm on the R9700 once Plasm builds its serve engine for gfx1201; the gateway's own task for a replica's exchange, which reads an answer whose client left to its end, removed once Plasm's front stops such an answer itself; Plasm's embedding table locked in memory (`PLE_RESIDENT`), with a K3s drop-in raising `LimitMEMLOCK`, which restricted pods can't get through `IPC_LOCK`, when it lands in Plasm's main branch; and a Messages and Responses API converter in the gateway, for agents such as Claude Code, which need one; each when a team needs it.
- **Lemonade's container back ends as pods:** they need `docker` or `podman`, which Lemonade's restricted pod doesn't have; when Lemonade can run them as Kubernetes pods ([lemonade-sdk/lemonade#4519](https://github.com/lemonade-sdk/lemonade/issues/4519)).
- **No grammar or schema in engines' logs:** llama.cpp prints a whole grammar on a parse error, and a JSON schema's patterns; when llama.cpp stops printing them.
- **vLLM checked again** on the pinned Lemonade's build, on a GPU, before the docs call it checked.
- **One copy of the weights for all engines:** when llama.cpp loads from dma-buf.
- **ROCm with udmabuf:** with Linux 7.2 or later (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Private models and a revision pin:** when Lemonade accepts a pin.
- **Control tokens as plain text:** the chart sets llama.cpp's `--no-chat-input-special` once Lemonade carries llama.cpp b13298 or later, so a message or tool result can't forge a turn.
- **A slim Lemonade image:** a serving image of our own for engines, with the full image kept for downloads and builds, and how we build and publish it; when its answers match the full image's in CI.
- **From Lemonade, as it adds them:** a user per engine; Lemonade's keys kept from its engines; Lemonade noticing a stopped engine; verified engine builds and a signed Lemonade image; and a metrics-only key for Lemonade (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).

## Windows

- **Windows hosts natively:** `k3s.exe` nodes running Lemonade as a HostProcess pod, then the GPU and NPU on Windows 11; when native K3s nodes on Windows pass CI ([#82](https://github.com/lemonade-sdk/lemonnetes/issues/82)).
- **K3s's CIS hardening on Windows:** Rancher Desktop's K3s takes no flags from `l8s`; with native K3s nodes.
- **macOS:** Lemonnetes in Rancher Desktop on a Mac, tested as on Windows; when a team brings Macs.
- **winget:** `winget install` for `l8s`, from manifests each release writes; when the project can publish to winget-pkgs.
- **An apt and dnf repository:** `apt upgrade` and `dnf upgrade` for `l8s`, from a repository on GitHub Pages that a key in the `release` environment signs; when a team asks to update the CLI with its distribution's packages.
- **More Windows Kubernetes distributions tested:** Docker Desktop, Podman Desktop, and minikube; when a team asks ([#83](https://github.com/lemonade-sdk/lemonnetes/issues/83)).

## Operations

- **More levers against contention:** more CPU weight for Lemonade, a workspace quota, the static CPU manager, and caps on agents' cores; when agent load slows first tokens.
- **The eviction ladder:** at the first OOM kill or eviction ([proposal](docs/proposals/gpu-memory-ledger.md#the-eviction-ladder)).
- **The owner's desktop and sleep guard:** `CPUWeight=10000` on `user.slice`, then lending a workstation only while its owner is idle; when the owner's desktop stutters while engines run.
- **GPU regression tests and alerts:** nightly, on a dedicated Strix Halo; when CI misses a GPU regression.
- **GPU memory per pod on the dashboard:** when an exporter maps DRM fdinfo to pods.
- **Timings in the audit line:** when a slow request can't be placed.
- **Token counts in the audit line:** each request's input and output tokens, so usage adds up per person.
- **OTLP traces:** an in-cluster collector, with Lemonade's options that hide content forced on; when a team runs one.
- **Air-gapped installs:** K3s, images, builds, and models from a mirror the team runs; when a team's hosts have no internet.
- **Staged downloads:** the download Job fetches a file whose pin changed beside the one Lemonade serves, checks it, and only then swaps it in, so the served file is never missing; when a request meets a missing file during a download again.
- **Rights after their policy:** at an install, Helm creates control's rights to patch pods before the admission policy that limits them to Lemonade's, so for seconds they reach every pod in the namespace; when the chart can grant them after the policy loads.
- **A DNS allowlist:** with cloud models, or when a review requires it ([proposal](docs/proposals/dns-allowlist.md)).
- **An outside security review:** before Lemonnetes is more than a prototype.

## Tests and internals

- **Fewer copies:** K3s's server configuration generated from one source; one map per Tool in place of three; one argument-spelling rule in place of three languages' copies; the APU check read from the kernel, not a copied table; and Helm's own `--rollback-on-failure` and the chart's own names in place of the CLI's copies of them.
- **Workspaces' name resolution set by the template,** in place of an admission policy, if Coder's Terraform provider takes the DNS settings.
- **More tests:** fuzz corpora kept between runs, with input sizes up to each limit; the join token's and policy files' modes, and ufw dropping a pod address from the LAN, on real hosts; placement of connected namespaces on the K3s server; Open WebUI's tool and code switches; the docs fetcher's schemas against its server; refusal tests that don't set internal fields; timing tests that hold on a fast CPU; and Argo CD's `devices: {}` and its sync's timings.
- **Negative tests of several hosts' policies,** in k3d.
- **On a GPU:** engines at the 32,768- and 65,536-token default contexts; encoders, whisper.cpp, and Kokoro; and `gpuMemoryMiB` on a discrete GPU and on a host with two.

## Docs

- **A docs site:** these pages as one site, built with a generator such as MkDocs, showing the latest docs only, with no version picker; when the docs outgrow reading them on GitHub.
