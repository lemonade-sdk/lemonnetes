# Roadmap

What's planned after the first release, and when each item comes in. [docs/design.md](docs/design.md) describes what's built; an item's issue or proposal holds its rationale and evidence.

The **chat target**: a p99 time to first token of 2.0 s or less for a request a person is waiting on, with an uncached prompt of up to 2K tokens.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/roadmap.dark.svg">
  <img alt="79 items in 8 themes: the gateway 18, engines and hardware 15, operations 13, tools and agents 11, several hosts 10, Windows 6, tests and internals 5, and docs 1." src="docs/assets/roadmap.light.svg" width="720">
</picture>

## Several hosts

- **`l8s leave`, and a new label that needs no `helm upgrade`,** when hosts join and leave without an operator ([proposal](docs/proposals/several-hosts.md)).
- **`llamacpp-hrx` across hosts,** when a team needs it ([#75](https://github.com/lemonade-sdk/lemonnetes/issues/75)).
- **`vllm` across hosts,** when a team needs it ([#76](https://github.com/lemonade-sdk/lemonnetes/issues/76)).
- **`flm` on the NPU,** when a team brings an NPU host. No pod gets `/dev/accel` yet ([#77](https://github.com/lemonade-sdk/lemonnetes/issues/77)).
- **Several CPU architectures,** when a team brings arm64 and x86-64 hosts ([#78](https://github.com/lemonade-sdk/lemonnetes/issues/78)).
- **ModelScope,** when a team's model is only there ([#79](https://github.com/lemonade-sdk/lemonnetes/issues/79)).
- **Registry reads over mutual TLS,** when a team serves private models. Hosts pull from zot with their K3s client certificates, since reads need no credential ([proposal](docs/proposals/several-hosts.md#open-questions)).
- **More for several hosts,** when hosts join without an operator, or a workstation joins: owner labels, with the owner's consent; a tag label checked against the owner's clearance; conformance; a Lemonade key per trust group; workloads kept off workstations; noticing a lost host, and saying why a label has no engine; an encrypted datastore with off-host snapshots; and the registry's egress capped ([#34](https://github.com/lemonade-sdk/lemonnetes/issues/34), [proposal](docs/proposals/several-hosts.md)).
- **Several kinds of hosts,** when a host has GPUs of two families: discrete GPUs, GPUs told apart by family, routing by measured speed, and NPU nodes once a DRA driver supports them. Waits on upstream ([#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Models larger than one host,** when a team needs one: split by layers over llama.cpp's RPC back end, on a private network, since it has [no authentication](https://github.com/ggml-org/llama.cpp/tree/master/tools/rpc).

## Tools and agents

- **Tools at a label,** when a team asks: per-label tool servers, starting with document search; approvals, with the Tool's `approval` field; agents' keys; and credentials in a Secret only their tool server mounts, plus a short-lived token per call naming the person and the Session ([#53](https://github.com/lemonade-sdk/lemonnetes/issues/53), [proposal](docs/proposals/tools.md)).
- **Tools with side effects,** with the first tool that has side effects, or when a team asks: web search for public sessions; idempotency keys; labels in MCP's `_meta`; and links in the docs fetcher's pages.
- **The docs fetcher behind a proxy,** when a team behind one needs it.
- **The code runner's sandboxes in VMs,** with agents in microVMs, or code from untrusted sources.
- **Agents in Firecracker microVMs,** with no network device or key in the VM, when a review requires it, or an escape is published ([proposal](docs/proposals/firecracker-agents.md)).
- **A key-holding sidecar for agents,** keeping the key out of the workspace's container as the blueprints' Envoy key sidecar does, when a review requires it.
- **Self-service agents,** when per-workspace keys burden the operator: an agent controller issuing agents' keys, whose requests wait behind people's ([proposal](docs/proposals/firecracker-agents.md#the-agent-controller)).
- **Wiping a workspace when its label changes,** when files a steered agent left behind turn up.
- **Coder on the LAN over TLS,** when a team reaches Coder from several computers.
- **Shared memory for agents,** when a team asks: notes an agent proposes and a person reviews, never memory agents write directly.
- **Keys for agent hosts outside Lemonnetes,** when one, such as PrimusClaw, an agent-hosting platform, connects: one label, requests that wait behind people's, and no tools.

## The gateway

- **People's requests ahead of agents',** when first tokens miss the chat target under agent load ([#30](https://github.com/lemonade-sdk/lemonnetes/issues/30), [proposal](docs/proposals/queue-by-band.md)).
- **A per-engine output cap,** `max_tokens` clamped per engine, when a long answer delays a first token past the chat target.
- **Live cuts,** when a revocation bound is below an answer's length: revocation ends open streams, and a lost engine's streams end visibly cut ([#31](https://github.com/lemonade-sdk/lemonnetes/issues/31), [proposal](docs/proposals/live-cuts.md)).
- **Padding for streamed answers,** when a threat model includes LAN observers.
- **A key on the metrics port,** when a host runs other teams' workloads. Processes on the gateway's node reach its metrics without one.
- **No single point of failure,** when downtime is measured: any host can run the control plane and the gateway (K3s's embedded etcd across three or more hosts, a gateway on each), so losing one host loses only its engines.
- **More routes,** when a client needs one: `/v1/completions`; image edits, variations, and upscale; audio and 3D generation; streamed speech; Ollama's `/api`; and CORS.
- **Realtime transcription,** when a client needs it: Lemonade's WebSocket route, with the key outside the URL and an engine per label.
- **Video,** when a team needs it: Lemonade's asynchronous jobs, each tied to the Session that made it, so another label's key can't read it back.
- **Front-door protocol additions,** when a client needs one: HTTP/2, per-key connection caps, `traceparent`, and TCP keepalive.
- **Request rate limits per person,** across their keys, as the body budget already is, when one person's requests slow others'.
- **`/mcp` failures in the audit,** a line for each failed tool call, as refusals get, when a team audits tool use.
- **JSON schemas' `pattern` and unresolved `$ref` out of logs,** with an upstream fix, or when a team that needs content-free logs asks. llama.cpp prints an unconvertible `pattern` to stderr, and names an unresolved `$ref` in its error; the gateway can't refuse `pattern` without breaking tools that use it.
- **A front door per label,** a host name per label, when someone is cleared for several labels.
- **Keys encrypted to each person,** for example with `age` to their SSH key, when there's more than one operator.
- **Sign-in for people through OIDC,** when a team has an identity provider: Users and their clearances from it, in place of `l8s user add`.
- **Cloud models for public data,** when a team asks ([#35](https://github.com/lemonade-sdk/lemonnetes/issues/35), [proposal](docs/proposals/remote-providers-and-engines.md)).
- **Remote engines,** outside endpoints an admin trusts for named labels, when a label needs one ([#35](https://github.com/lemonade-sdk/lemonnetes/issues/35), [proposal](docs/proposals/remote-providers-and-engines.md#remote-engines)).

## Engines and hardware

- **Replica engines,** once the proof of concept runs on a Strix Halo: each engine a server in its own pod, with no Lemonade, starting with Plasm ([#150](https://github.com/lemonade-sdk/lemonnetes/pull/150)).
- **Engines as their own pods,** scaled to zero by KEDA, when a host's engines don't fit its GPU's memory, or labels mustn't trust each other's engines ([#32](https://github.com/lemonade-sdk/lemonnetes/issues/32), [proposal](docs/proposals/engine-pods.md)).
- **GPU memory that Kubernetes counts,** when Kubernetes places an engine, or a host spills ([proposal](docs/proposals/gpu-memory-ledger.md)).
- **Serving the engines that fit,** when a user asks for it: control grants a host's memory to its engines in a fixed order until the Node is full, and marks the rest `MemoryPastNode`.
- **A prompt cache per Session,** when an engine takes a per-request cache key. Waits on upstream ([#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Lemonade's router within a label,** when a team asks.
- **Lemonade's other recipes,** each once it passes the chart's recipe checks: `acestep`, `loom`, `onnxruntime`, `openmoss`, `thenoise`, `thinksound`, and `trellis`; Loom first, for the Strix Halo and the R9700.
- **Lemonade's container back ends as pods,** when Lemonade can run them as Kubernetes pods. They need `docker` or `podman`, which Lemonade's restricted pod doesn't have ([lemonade-sdk/lemonade#4519](https://github.com/lemonade-sdk/lemonade/issues/4519)).
- **No grammar or schema in engines' logs,** when llama.cpp stops printing them. It prints a whole grammar on a parse error, and a JSON schema's patterns.
- **vLLM checked again,** on the pinned Lemonade's build, on a GPU, before the docs call it checked.
- **One copy of the weights for all engines,** when llama.cpp loads from dma-buf.
- **ROCm with udmabuf,** with Linux 7.2 or later. Waits on upstream ([#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Private models, and downloads at a pinned revision,** when Lemonade can fetch a chosen revision.
- **Control tokens as plain text,** once Lemonade carries llama.cpp b13298 or later: the chart sets llama.cpp's `--no-chat-input-special`, so a message or tool result can't forge a turn.
- **From Lemonade, as it adds them:** a user per engine; Lemonade's keys kept from its engines; Lemonade noticing a stopped engine; verified engine builds and a signed Lemonade image; and a metrics-only key for Lemonade. Waits on upstream ([#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).

## Windows

- **Windows hosts natively,** when native K3s nodes on Windows pass CI: `k3s.exe` nodes running Lemonade as a HostProcess pod, then the GPU and NPU on Windows 11 ([#82](https://github.com/lemonade-sdk/lemonnetes/issues/82)).
- **K3s's CIS hardening on Windows,** with native K3s nodes. Rancher Desktop's K3s takes no flags from `l8s`.
- **macOS,** when a team brings Macs: Lemonnetes in Rancher Desktop on a Mac, tested as on Windows.
- **winget,** when the project can publish to winget-pkgs: `winget install` for `l8s`, from manifests each release writes.
- **An apt and dnf repository,** when a team asks to update the CLI with its distribution's packages: `apt upgrade` and `dnf upgrade` for `l8s`, from a repository on GitHub Pages that a key in the `release` environment signs.
- **More Windows Kubernetes distributions tested,** when a team asks: Docker Desktop, Podman Desktop, and minikube ([#83](https://github.com/lemonade-sdk/lemonnetes/issues/83)).

## Operations

- **More levers against contention,** when agent load slows first tokens: more CPU weight for Lemonade, a workspace quota, the static CPU manager, and caps on agents' cores.
- **The eviction ladder,** at the first OOM kill or eviction ([proposal](docs/proposals/gpu-memory-ledger.md#the-eviction-ladder)).
- **The owner's desktop and sleep guard,** when the owner's desktop stutters while engines run: `CPUWeight=10000` on `user.slice`, then lending a workstation only while its owner is idle.
- **GPU regression tests and alerts,** nightly, on a dedicated Strix Halo, when CI misses a GPU regression.
- **GPU memory per pod on the dashboard,** when an exporter maps DRM fdinfo to pods.
- **Timings in the audit line,** when a slow request can't be placed.
- **Token counts in the audit line:** each request's input and output tokens, so usage adds up per person.
- **OTLP traces,** when a team runs an in-cluster collector, with Lemonade's options that hide content forced on.
- **Air-gapped installs,** when a team's hosts have no internet: K3s, images, builds, and models from a mirror the team runs.
- **Staged downloads,** when a request meets a missing file during a download again: the download Job fetches a file whose pin changed beside the one Lemonade serves, checks it, and only then swaps it in, so the served file is never missing.
- **Rights after their policy,** when the chart can grant them after the policy loads. At an install, Helm creates control's rights to patch pods before the admission policy that limits them to Lemonade's, so for seconds they reach every pod in the namespace.
- **A DNS allowlist,** with cloud models, or when a review requires it ([proposal](docs/proposals/dns-allowlist.md)).
- **An outside security review,** before Lemonnetes is more than a prototype.

## Tests and internals

- **Fewer copies:** K3s's server configuration from one source; one map per Tool in place of three; one argument-spelling rule in place of three languages' copies; the APU check read from the kernel, not a copied table; and Helm's own `--rollback-on-failure` and the chart's own names in place of the CLI's copies.
- **Workspaces' name resolution set by the template,** in place of an admission policy, if Coder's Terraform provider takes the DNS settings.
- **More tests:** fuzz corpora kept between runs, with input sizes up to each limit; the join token's and policy files' modes, and ufw dropping a pod address from the LAN, on real hosts; placement of connected namespaces on the K3s server; Open WebUI's tool and code switches; the docs fetcher's schemas against its server; refusal tests that don't set internal fields; timing tests that hold on a fast CPU; and Argo CD's `devices: {}` and its sync's timings.
- **Negative tests of several hosts' policies,** in k3d.
- **Any CI end-to-end job run locally,** when a CI failure needs a local rerun to find its cause: from one script that CI and a contributor both run.
- **On a GPU:** engines at the 32,768- and 65,536-token default contexts; encoders, whisper.cpp, and Kokoro; and `gpuMemoryMiB` on a discrete GPU and on a host with two.

## Docs

- **A docs site,** when the docs outgrow reading them on GitHub: these pages as one site, built with a generator such as MkDocs, showing the latest docs only, with no version picker.
