# Metal engines, scheduled by Lemonnetes

**Status: a design, not built.** Today a Mac serves on the CPU. `l8s install` runs everything in Rancher Desktop's Linux virtual machine, which gives pods no GPU ([design](design.md#distributions-networkpolicy-and-windows)). Lemonade itself runs natively on macOS, with Metal builds of llama.cpp, whisper.cpp, Kokoro, and stable-diffusion.cpp, from `brew install --cask lemonade-server` or its signed .pkg ([install](https://lemonade-server.ai/docs/guide/install/macos/), [cask](https://formulae.brew.sh/cask/lemonade-server)). This page picks how Lemonnetes reaches that GPU while it still schedules engines, rather than pointing the gateway at an endpoint nobody manages.

Claims marked **(unverified)** come from sources or reasoning, not from a measurement here.

## What must stay true

Adding a Mac, beside Rancher Desktop or to a Strix Halo's cluster, should make the shared service faster or bigger with no tuning, and keep the [four rules](design.md#four-rules). In this codebase that means:

- **Engines come from Nodes and pods.** `l8s.lemonades` in `templates/_helpers.tpl` renders one Lemonade per Node a cluster admin labeled with a host kind. Control places work from Kubernetes objects alone: `decide.rs` `endpoint()` checks the engine's Node for its trust labels, Ready, and cordon, then reads a ready EndpointSlice endpoint on that Node; `writers/lemonades.rs` reads each Lemonade pod's IP and its container's allocated memory.
- **Trust stays a Node label** under `node-restriction.kubernetes.io/`, which a node can't set on itself.
- **Models stay pinned,** checked against their SHA-256 before Lemonade starts, and arrive from the registry.
- **Memory fits before it loads:** the chart's `gpuMemoryMiB` check and `fits.rs` `memory_verdict` against the Node's allocatable memory.

## Three ways

### A. A Metal node agent (virtual kubelet)

A Rust daemon on the Mac, `l8s-node`, built on kube-rs, which every crate already uses (`kube` 5.3, `k8s-openapi` 0.29). It registers a Node with `kubernetes.io/os=darwin`, `kubernetes.io/arch=arm64`, capacity of unified memory and one `l8s.lemonade-server.ai/metal`, and the taint `l8s.lemonade-server.ai/metal=true:NoSchedule`, so only Lemonade's pod lands there. It renews the Node's Lease, watches pods bound to it, runs each as native processes, and writes the pod's status: IP, ready, container resources.

- **Lemonnetes keeps:** placement and trust (the Node path above, unchanged), pinned models from the registry, the memory checks, exact-label routing, Lemonade's metrics through the gateway, upgrades by `helm upgrade`, and failover: a Mac that sleeps stops renewing its Lease, its Node goes NotReady, and control stops routing to it.
- **Security:** the cluster now starts native processes on a workstation, with no container around them. The agent must accept only the narrow pod the chart renders for a Metal host ([below](#what-the-agent-accepts)), as the Node's own identity, so NodeRestriction and the Node authorizer bound it to its own Node, pods, and their Secrets.
- **Effort:** a new crate of a few thousand lines, chart and CLI changes. Two or three engineers, about two months to a same-Mac MVP **(estimate)**.
- **Risks:** a native process has no namespaces or cgroups, so memory is watched, not capped; whether Metal clears GPU memory between processes isn't known; prior art is young.
- **Prior art:** [virtual-kubelet](https://github.com/virtual-kubelet/virtual-kubelet), [interLink](https://github.com/interlink-hq/interLink) (CNCF sandbox), [Liqo](https://github.com/liqotech/liqo), [Krustlet](https://krustlet.dev/), a Rust kubelet the CNCF [archived in 2024](https://www.cncf.io/projects/krustlet/), and Agoda's [macOS-vz-kubelet](https://github.com/agoda-com/macOS-vz-kubelet), which runs macOS VMs as pods. [k3sm](https://github.com/k3sm-io/k3sm) and [darwin-runner-vkube](https://github.com/changtimwu/darwin-runner-vkube) run pods as native Darwin processes in a per-pod Seatbelt sandbox, with Metal, and kill a process over its memory limit **(unverified: read from their READMEs only)**.

### B. A K3s agent in a krunkit VM

A real kubelet in a libkrun VM, whose GPU reaches Metal through Venus, virglrenderer, and MoltenVK.

- **Lemonnetes keeps** everything, unchanged: it's a Linux node with a Vulkan device.
- **Speed:** about 75–80% of native Metal for llama.cpp ([Red Hat](https://developers.redhat.com/articles/2025/09/18/reach-native-speed-macos-llamacpp-container-inference)); other tests show 40–77% ([llama.cpp #12985](https://github.com/ggml-org/llama.cpp/discussions/12985), [Kunar](https://medium.com/@andreask_75652/gpu-accelerated-containers-for-m1-m2-m3-macs-237556e5fe0b)).
- **Coverage:** llama.cpp on Vulkan only, since Lemonade's Linux builds of `whispercpp`, `kokoro`, and `sd-cpp` are x86-64 only ([design](design.md#several-hosts)).
- **Security:** a VM boundary, but libkrun's maintainer calls GPU command protocols unsuitable for untrusted workloads ([gruchalski](https://gruchalski.com/posts/2026-10-30-gpu-in-a-vm-on-apple-silicon/), **unverified quote**).
- **Effort and risks:** little code, much waiting. Stock Mesa fails on the host's 16 KiB pages without a patched build (libkrun/krunkit#114), and Rancher Desktop 2 only now learns to start krunkit ([rancher-desktop-2#1473](https://github.com/rancher-sandbox/rancher-desktop-2/issues/1473)), with no GPU support announced.

### C. Lemonade as a node, through its API

An operator in the cluster holds a `LemonadeHost` resource (address, key Secret, `gpuMemoryMiB`, tags) and drives a Lemonade the owner installed, over its HTTP API: health, load, unload.

- **Lemonnetes loses** most of what it keeps today. `decide.rs` needs a Node and EndpointSlices, and `l8s.lemonades` reads Nodes, so either the operator fakes a Node and its heartbeat, which is half of A, or control and the chart grow a second engine source. The owner upgrades Lemonade with Homebrew, so its version drifts; Lemonade fetches models from Hugging Face with no pin; the API key is copied by hand; the scheduler counts nothing.
- **Effort:** the smallest, one or two engineers for a month **(estimate)**.
- **Risk:** it's the unmanaged endpoint with a resource around it.

### Side by side

| | A: node agent | B: krunkit VM | C: `LemonadeHost` |
| --- | --- | --- | --- |
| Speed | Native Metal | ~75–80% (llama.cpp) | Native Metal |
| Recipes | All four | `llamacpp` | All four |
| Placement and trust | Node labels, unchanged | Unchanged | A second path |
| Pinned models | Yes, from the registry | Yes | No |
| Upgrades | `helm upgrade` | `helm upgrade` | The owner's Homebrew |
| Isolation | Seatbelt, a user per host | A VM | None of Lemonnetes's |
| Blocked on others | No | Mesa, krunkit, Rancher Desktop | No |

## Recommendation: A, the Metal node agent

A is the only way that gives native speed and every recipe while control, the chart, and `l8s node add` keep working on Nodes and pods as they do. Control needs no change for the same-Mac MVP: an agent that reports the pod's IP and its `lemonade` container's `http` port and memory satisfies `endpoint()` and `step()` in `writers/lemonades.rs`. B stays the fallback for clusters that must run only real kubelets, once Rancher Desktop starts krunkit.

### What the agent accepts

The agent is a trust boundary: a pod spec must not become arbitrary code on a workstation.

- **Only Lemonade's pod:** in the release's namespace, labeled `app.kubernetes.io/component=lemonade`, tolerating the Metal taint. Any other pod it marks Failed with a reason.
- **No commands from the cluster.** The agent ignores `command` and `args`. The container's image names a Lemonade version, which maps to a macOS build of `lemond` whose SHA-256 the agent itself carries, from the `l8s` release that installed it. Its registrar and pin check are the agent's own Rust, not `register.sh` or `check-pins.sh` run from a ConfigMap.
- **Data, not code, from the cluster:** the `defaults` ConfigMap (Lemonade's settings, model registrations, `engines.txt`), the API-key Secret, and image volumes, which it pulls from the registry with the registry CA from the join token, unpacks read-only, and checks against their pins.
- **Confinement:** `lemond` and its engines run as a dedicated user, `_l8s`, under a Seatbelt profile that denies network but loopback and writes but its temporary directory, as [k3sm](https://github.com/k3sm-io/k3sm) does per pod **(unverified for Metal under Seatbelt)**. Core dumps off.
- **Memory:** the agent samples each process's footprint and kills the pod past its limit, reported as `OOMKilled`; it accepts an in-place resize up to the Node's allocatable memory.
- **Labels on one Mac:** whether Metal clears threadgroup or freed GPU memory between processes isn't known, so a Metal kind counts as needing isolation, and the chart refuses engines of more than one label there, as it does for an amdgpu without `enforce_isolation`, until a measurement like [RADV's](findings.md#on-a-strix-halo-the-gpu-leaks-its-on-chip-scratch-memory-between-processes-unless-every-writing-process-clears-it-and-no-decode-cost-of-clearing-it-was-detected) says otherwise.
- **Identity:** the agent asks for a client certificate as `system:node:<name>` through a CertificateSigningRequest, which `l8s node add` approves alongside the admission it already records. The Node authorizer then lets it read only its own pods' Secrets.
- **Sleep:** while it serves, the agent holds a power assertion against idle sleep. A closed lid on battery still sleeps, and the Node goes NotReady.

**What it doesn't stop:** the Mac's owner is root and reads every label it serves, as on any host ([assumption 1](security.md#what-it-trusts)). On the same Mac, any pod in Rancher Desktop's VM reaches the Mac's loopback at `host.lima.internal`, 192.168.5.2 ([Lima](https://lima-vm.io/docs/config/network/user/)), so only NetworkPolicy and Lemonade's key stand between such a pod and `lemond`, as for host processes today ([assumption 5](security.md#what-it-trusts)).

### Where the code changes

- **New crate `crates/node`** (macOS only): Node registration and Lease, a pod watch by `spec.nodeName`, the acceptance rules above, a process supervisor, an OCI pull (`oci-client`), the pin check, the Seatbelt profile, the memory watchdog, and later `/containerLogs` on port 10250.
- **`templates/_helpers.tpl`:** `l8s.lemonades` takes `backend: metal`; it skips, for a darwin host, the check that hosts share the server's architecture and the refusal of non-llama.cpp recipes on arm64, since the Mac's builds are its own; it sets `isolated` for Metal. `l8s.arch` and `l8s.placement` add `kubernetes.io/os: darwin` and the taint's toleration for Metal hosts only.
- **`templates/deployment.yaml`:** a Metal branch with one `lemonade` container, its port named `http`, the `defaults`, key, and image volumes, and no shell script, register sidecar, or ROCm init container.
- **`templates/download.yaml` and `files/pack.sh`:** pack Lemonade's darwin-arm64 engine builds, pinned by SHA-256, as `llamacpp/metal` and the like, so Macs mount builds the way Linux hosts do.
- **`templates/networkpolicy.yaml` and the gateway's egress:** whether K3s's kube-router admits a pod IP outside the pod network by `podSelector` is **unverified**; if not, an `ipBlock` per Metal host.
- **`crates/cli/src/host/hardware.rs`:** `Report` gains `backend: metal`, the chip as its family, and `gpuMemoryMiB` from Metal's `recommendedMaxWorkingSetSize`, about 75% of memory by default ([guide](https://llmconfigurator.com/en/guides/troubleshooting/increase-metal-vram-limit-apple-silicon), **unverified**). `Report::check` accepts it.
- **`crates/cli/src/cluster/kinds.rs`:** names a Metal kind for its chip, such as `apple-m4-max`, with the Metal resource in place of `amd.com/gpu`. **`cmd/node.rs`** `offer()` and `add` approve the agent's CSR.
- **`crates/cli/src/cmd/join.rs`:** `NewHost::check` lets a Mac through to a macOS plan: no K3s or ufw, the agent as a LaunchDaemon, the CSR, then the same wait for admission.
- **`crates/cli/src/cluster/fits.rs`:** `may_run_on` reads taints and tolerations too, so Lemonade's server pod isn't counted against the Mac.
- **Later, for a Mac across the LAN:** `crates/gateway/src/lib.rs`, `forward.rs`, and `preload.rs` speak TLS to an engine whose Node is a Metal host, checking the agent's serving certificate against the cluster's CA, since its traffic leaves K3s's WireGuard ([why](security.md#several-hosts-and-the-network)).

**No new resource.** The Node and pod are the API. New values: `hostKinds.<kind>.backend: metal`, and `metal.lemonade`, the Lemonade version Macs run, which the agent refuses unless it carries its pin.

### What people see

**`l8s install` on a Mac** starts Rancher Desktop's Kubernetes as today, then:

```
This Mac's GPU: Apple M4 Max, Metal, 96 GiB of 128 GiB for engines
Install l8s-node, which runs Lemonade v2026.52.0 on Metal as user _l8s (sudo asks once)
Node mac-metal joins Rancher Desktop's cluster, kind apple-m4-max
Rancher Desktop's node runs the gateway, the registry, and the download; mac-metal runs the engines
```

Inside, a one-Mac install becomes two hosts: the VM is the K3s server and the Mac is a host of a Metal kind, so models reach the Mac through the registry as they reach any host. `l8s install --cpu` keeps today's install.

**`l8s join` from a Mac** to a Strix Halo's cluster works as for Linux: `l8s node add mac-studio --tag research` on the server, then `l8s join < token` on the Mac, which installs the agent instead of K3s. The next upgrade renders a Lemonade pod for it, and `kubectl get nodes` lists it.

### Phases

1. **MVP, one Mac:** the agent with Node, Lease, the accept rules, `lemond` under `_l8s`, the pin check, one label; `l8s install` on a Mac; CI on a macOS runner with the CPU and `mac-e2e.sh`. Plain HTTP over the Mac's loopback.
2. **Fit and operate:** memory watchdog and resize, the GPU-memory report, `kubectl logs` through port 10250, metrics, the power assertion, the drain at stop, `l8s status` naming a sleeping Mac.
3. **A Mac on the LAN:** `l8s join` from a Mac, TLS from the gateway, the CSR flow on any Kubernetes.
4. **Several labels per Mac,** once a measurement shows how Metal leaves GPU memory between processes; Seatbelt hardened by test.

## Open questions

- Does Lemonade publish a pinned standalone macOS `lemond` build, or only the .pkg and cask? Issue [lemonade#4324](https://github.com/lemonade-sdk/lemonade/issues/4324) reports the Metal backend ignoring a custom llama-server path **(unverified)**.
- Does Rancher Desktop's macOS VM keep Lima's user-mode network, with `host.lima.internal` reaching the Mac's loopback, or Lima 2.3's `hostLoopback: false`? **(unverified)**
- Does Metal run under a Seatbelt profile that denies network, with no entitlement? **(unverified)**
