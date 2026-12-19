# Proposal: engines as their own pods

Status: built in part, as [replica engines](../design.md#replica-engines): a server that holds its devices whole, such as Plasm, runs each engine as a pod of its own, with no Lemonade, which Kubernetes places, stops, and restarts, and whose labels share no process. What remains is below, for Lemonade's engines: pods that share one GPU, and scaling them to zero. On the [roadmap](../../ROADMAP.md#engines-and-hardware), discussed in [issue 32](https://github.com/lemonade-sdk/lemonnetes/issues/32).

## The problem

One Lemonade pod holds the GPU, and every engine runs in it as a process ([design.md](../design.md#an-engine-per-label)). So:

- **Labels in the pod trust each other against a compromised engine:** engines share a uid, an environment, and sibling ports, and Lemonade's `api-key` opens every engine ([security.md](../security.md)).
- **Kubernetes can't place, stop, or scale an engine.** Every engine loads with Lemonade, and an idle engine holds its GTT.
- **An OOM kill in the pod ends every engine on the host.**

## The design

Each engine, a label and a model, becomes its own pod, which Kubernetes places by its GPU-memory request ([the ledger](gpu-memory-ledger.md)). The pods must share the GPU, and the device plugin used on the Strix Halo, AMD's, gives the GPU to one pod only, so a test decides between two designs: two Vulkan engines in separate restricted pods sharing the gfx1151 GPU through squat/generic-device-plugin, built from source, with a clean Trivy scan of the build by digest. The same test runs the two engine pods with `hostUsers: false`, and a ROCm pair, as separate results that don't decide it. HAMi's amd-dra-driver is a second arm: it shared a Radeon 860M between two pods, but runs privileged and caps neither Vulkan's GTT nor `hipHostMalloc`.

### If the GPU can be shared across pods: a Lemonade per engine pod

Each engine pod runs its own offline Lemonade with one engine, `max_loaded_models: 1`, and the engine's fixed `ctx_size`. Labels are then separated by pod isolation, and each engine gets its own Lemonade key. The plugin's `count`, 1 by default, caps how many pods share the device, so it's set to at least the most engines a host fits. It also hands out `/dev/kvm` for [microVM agents](firecracker-agents.md#devkvm-for-the-pod).

### If not: engine pods that load into a shared Lemonade

One Lemonade per GPU holds the device, as a DaemonSet per trust group ([several hosts](several-hosts.md#labels-only-an-admin-can-set)). Each engine is a Deployment whose pod requests its GPU memory and runs a shell loop of about 30 lines in Lemonade's image:

1. register the engine's per-label name with `"source": "local_path"` and the model file's path;
2. load it, pinned, with its `ctx_size`;
3. report status to an exec readiness probe, and register and load again if Lemonade restarts;
4. unload it in `preStop`.

The gateway dials each ready engine's host Lemonade directly. That Lemonade runs with `max_loaded_models: -1` and idle eviction off, requests no GPU memory, and requests host memory as the sum of its engines'. Its costs:

- Labels in one trust group still share the Lemonade process.

- A spill lands in Lemonade's container and ends every engine on the host, unless the kubelet sets `singleProcessOOMKill: true`.
- Engine pods' CPU requests go to their shell loops, not to llama-server.
- Adding a model restarts every Lemonade in the trust group ([several hosts](several-hosts.md#models-as-images)).
- The DaemonSet rolls with `maxSurge: 0`, since a surge pod can't get the GPU, and `maxUnavailable: 100%`, since a lower value stalls whenever a host sleeps.

### Scale to zero

KEDA polls the gateway's demand for each engine, running plus waiting requests (running alone would scale a busy engine to zero), through its `metrics-api` trigger every 2 seconds, with `minReplicaCount: 0` and a 300-second cooldown. [The queue's hold](queue-by-band.md#admission) covers the wait from zero (scheduling, then loading a model already on the host), but not a pull: 17.4 GB from a peer took 158 s on 1 GbE ([several hosts](several-hosts.md#the-evidence)). KEDA is a pinned prerequisite; without it, engines stay at one replica. Lemonade's `auto_evict` stays off in both designs.

### Engines on a host that sleeps or loses a tag

Engine pods tolerate `unreachable` and `not-ready` for about 30 s, not the default 300 s. Affinity is `IgnoredDuringExecution`, so the descheduler evicts engines from a host that loses a tag. Every engine pod belongs to a Deployment, since a bare pod can stay Failed after a kubelet restart ([several hosts](several-hosts.md#the-evidence)).

### Engines nobody claims

A reconciler of about 80 lines in the gateway unloads any engine no pod claims, such as one whose pod died before `preStop`. An engine is claimed while any pod of its Deployment exists on its host, ready or not, since it loads before its pod is ready and readiness can blip; it's unloaded after a grace period with no such pod. An owner on a Lemonade registration, requested upstream, would replace the reconciler.

## The evidence

On a Strix Halo, with Vulkan, load and unload take seconds ([findings](../findings.md#loading-a-model-through-lemonade-took-1573-to-6589-ms-on-a-strix-halo-and-unloading-took-2103-to-2203-ms)), and one Lemonade pod ran a separate engine, with its own weights, per registered name once `max_loaded_models` was raised from its default of 1 ([findings](../findings.md#each-labels-engine-holds-its-own-copy-of-the-models-weights)).

Scaling from zero isn't measured.

## Open questions

- The GPU-sharing test's result, which picks the design.
- Readiness with a Lemonade per engine pod, since `/live` missed a stopped engine for 37.1 s ([live cuts](live-cuts.md#open-questions)).
- How the shared Lemonade's memory request tracks its engines.
- A first request to a host without the model's image: pre-pull on every host trusted for the label, or hold longer.
- KEDA claims the cluster's only `external.metrics.k8s.io` APIService, which clashes with any other external-metrics server.
- KEDA's real delay from zero at 2-second polling, against the hold.
- Whether the loop can use Lemonade's CLI or needs `curl`.

## What brings it in

A host whose engines don't all fit in its GPU's memory, an engine that Kubernetes places, or labels that mustn't trust each other against a compromised engine. A uid per engine (a Lemonade feature) or a DRA driver that shares one GPU between pods ([ROCm/k8s-gpu-dra-driver issue 141](https://github.com/ROCm/k8s-gpu-dra-driver/issues/141)) would narrow the shared design.
