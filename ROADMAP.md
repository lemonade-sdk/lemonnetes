# Roadmap

What's planned after the first release; [docs/design.md](docs/design.md) describes what's built. An item's issue or proposal holds its rationale and evidence. The **chat target**: a p99 time to first token of 2.0 s or less for a request a person is waiting on, with an uncached prompt of up to 2K tokens.

## Several hosts

- **`l8s leave`, and engines placed by node labels:** when hosts join without an operator ([#81](https://github.com/lemonade-sdk/lemonnetes/issues/81)).
- **One host to several by an upgrade:** when a one-host team grows ([#80](https://github.com/lemonade-sdk/lemonnetes/issues/80)).
- **`llamacpp-hrx` across hosts:** when a team needs it ([#75](https://github.com/lemonade-sdk/lemonnetes/issues/75)).
- **`vllm` across hosts:** when a team needs it ([#76](https://github.com/lemonade-sdk/lemonnetes/issues/76)).
- **`flm` on NPU hosts:** when a team brings one ([#77](https://github.com/lemonade-sdk/lemonnetes/issues/77)).
- **`whispercpp`, `kokoro`, and `sd-cpp` across hosts:** when a team needs them ([#84](https://github.com/lemonade-sdk/lemonnetes/issues/84)).
- **Several CPU architectures:** when a team brings arm64 and x86-64 hosts ([#78](https://github.com/lemonade-sdk/lemonnetes/issues/78)).
- **ModelScope:** when a team's model is only there ([#79](https://github.com/lemonade-sdk/lemonnetes/issues/79)).
- **Registry reads over mutual TLS:** hosts pull from zot with their K3s client certificates, since reads need no credential; when a team serves private models ([proposal](docs/proposals/several-hosts.md#open-questions)).
- **More for several hosts:** admin-set trust and owner labels, with the owner's consent; conformance; a Lemonade key per trust group; workloads kept off workstations; noticing a lost host, and saying why a label has no engine; an encrypted datastore with off-host snapshots; and the registry's egress capped. When hosts join without an operator, or a workstation joins ([#34](https://github.com/lemonade-sdk/lemonnetes/issues/34), [proposal](docs/proposals/several-hosts.md)).
- **Several kinds of hosts:** discrete GPUs, GPUs told apart by family, routing by measured speed, and NPU nodes once a DRA driver supports them; when a host has GPUs of two families (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Models larger than one host:** split by layers over llama.cpp's RPC back end, which has no authentication and [must never run on an open network](https://github.com/ggml-org/llama.cpp/tree/master/tools/rpc), so on a private network; when a team needs one.

## Tools and agents

- **Tools at a label:** per-label tool servers, starting with document search; approvals, with the Tool's `approval` field; agents' keys; and credentials in a Secret per tool server that only it mounts, plus a short-lived token per call from the gateway naming the person and the Session. When a team asks ([#53](https://github.com/lemonade-sdk/lemonnetes/issues/53), [proposal](docs/proposals/tools.md)).
- **Tools with side effects:** web search for public sessions; pinned tool definitions and idempotency keys; labels in MCP's `_meta`; and links in the docs fetcher's pages. With the first tool that has side effects, or when a team asks.
- **The code runner's sandboxes in VMs:** with agents in microVMs, or code from untrusted sources.
- **Agents in Firecracker microVMs:** no network device or key in the VM; when a review requires it, or an escape is published ([proposal](docs/proposals/firecracker-agents.md)).
- **A key-holding sidecar:** the key out of the agent's container; when a review requires it.
- **Self-service agents:** an agent controller issuing agents' keys, whose requests wait behind people's; when per-workspace keys burden the operator ([proposal](docs/proposals/firecracker-agents.md#the-agent-controller)).
- **Wiping a workspace when its label changes:** when files a steered agent left behind turn up.
- **Coder on the LAN over TLS:** when a team reaches Coder from several computers.
- **Keys for agent hosts outside Lemonnetes:** one label, requests that wait behind people's, and no tools; when one, such as PrimusClaw, an agent-hosting platform, connects.

## The gateway

- **People's requests ahead of agents':** when first tokens miss the chat target under agent load ([#30](https://github.com/lemonade-sdk/lemonnetes/issues/30), [proposal](docs/proposals/queue-by-band.md)).
- **A per-engine output cap:** `max_tokens` clamped per engine; when a long answer delays a first token past the chat target.
- **Live cuts:** revocation ending open streams, and lost engines ending streams visibly cut; when a revocation bound is below an answer's length ([#31](https://github.com/lemonade-sdk/lemonnetes/issues/31), [proposal](docs/proposals/live-cuts.md)).
- **Padding for streamed answers:** when a threat model includes LAN observers.
- **No single point of failure:** any host can run the control plane and the gateway (K3s's embedded etcd across three or more hosts, a gateway on each), so losing one host loses only its engines; when downtime is measured.
- **More routes:** `/v1/completions`, image edits, streamed speech, and CORS; when a client needs one.
- **Front-door protocol additions:** HTTP/2, per-key connection caps, `traceparent`, and TCP keepalive; when a client needs one.
- **A front door per label:** a host name per label; when someone is cleared for several labels.
- **Keys encrypted to each person:** for example with `age` to their SSH key; when there's more than one operator.
- **Cloud models for public data:** when a team asks ([#35](https://github.com/lemonade-sdk/lemonnetes/issues/35), [proposal](docs/proposals/remote-providers-and-engines.md)).
- **Remote engines:** outside endpoints an admin trusts for named labels; when a label needs one ([#35](https://github.com/lemonade-sdk/lemonnetes/issues/35), [proposal](docs/proposals/remote-providers-and-engines.md#remote-engines)).

## Engines and hardware

- **Engines as their own pods:** scaled to zero by KEDA; when a host's engines don't fit its GPU's memory, or labels mustn't trust each other's engines ([#32](https://github.com/lemonade-sdk/lemonnetes/issues/32), [proposal](docs/proposals/engine-pods.md)).
- **GPU memory that Kubernetes counts:** when Kubernetes places an engine, or a host spills ([proposal](docs/proposals/gpu-memory-ledger.md)).
- **A prompt cache per Session:** when an engine takes a per-request cache key (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Lemonade's router within a label:** when a team asks.
- **One copy of the weights for all engines:** when llama.cpp loads from dma-buf.
- **ROCm with udmabuf:** with Linux 7.2 or later (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).
- **Private models and a revision pin:** when Lemonade accepts a pin.
- **From Lemonade, as it adds them:** a user per engine; Lemonade's keys kept from its engines; Lemonade noticing a stopped engine; verified engine builds and a signed Lemonade image; and a metrics-only key for Lemonade (waits on upstream: [#9](https://github.com/lemonade-sdk/lemonnetes/issues/9)).

## Windows

- **Windows hosts natively:** `k3s.exe` nodes running Lemonade as a HostProcess pod, then the GPU and NPU on Windows 11; when native K3s nodes on Windows pass CI ([#82](https://github.com/lemonade-sdk/lemonnetes/issues/82)).
- **More Windows Kubernetes distributions tested:** Docker Desktop, Podman Desktop, and minikube; when a team asks ([#83](https://github.com/lemonade-sdk/lemonnetes/issues/83)).

## Operations

- **More levers against contention:** more CPU weight for Lemonade, a workspace quota, the static CPU manager, and caps on agents' cores; when agent load slows first tokens.
- **The eviction ladder:** at the first OOM kill or eviction ([proposal](docs/proposals/gpu-memory-ledger.md#the-eviction-ladder)).
- **The owner's desktop and sleep guard:** `CPUWeight=10000` on `user.slice`, then lending a workstation only while its owner is idle; when the owner's desktop stutters while engines run.
- **GPU regression tests and alerts:** nightly, on a dedicated Strix Halo; when CI misses a GPU regression.
- **GPU memory per pod on the dashboard:** when an exporter maps DRM fdinfo to pods.
- **Timings in the audit line:** when a slow request can't be placed.
- **A restore runbook:** so keys revoked after a backup stay revoked on its restore, as the upgrade playbook's move closes them again by hand; when a team backs up a cluster.
- **A DNS allowlist:** with cloud models, or when a review requires it ([proposal](docs/proposals/dns-allowlist.md)).
- **An outside security review:** before a beta release.

## Docs

- **A docs site:** these pages as one site, built with a generator such as MkDocs, showing the latest docs only, with no version picker; when the docs outgrow reading them on GitHub.
