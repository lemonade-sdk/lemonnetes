# Proposal: GPU memory as a resource, and the eviction ladder

**Problem:** Kubernetes counts neither a discrete GPU's VRAM nor a Strix Halo's GTT ([design.md](../design.md#engines-sized-under-the-gpus-memory)). So it can't refuse an engine that doesn't fit, a Strix Halo engine past the cap spills silently into host memory, and under memory pressure the OOM killer and the kubelet act alone.

**Proposal:** A GPU-memory ledger the scheduler enforces, and an eviction ladder.

**Status:** on the roadmap: GPU memory that Kubernetes counts under [engines and hardware](../../ROADMAP.md#engines-and-hardware), and the eviction ladder under [operations](../../ROADMAP.md#operations). Referenced by [RFC #32](https://github.com/lemonade-sdk/lemonnetes/issues/32); not built. Ladder steps 1 and 3 need [agents in microVMs](firecracker-agents.md); step 2, [engine pods](engine-pods.md).

## A ledger for GPU memory

- **The resource.** Each Node advertises `l8s.lemonade-server.ai/gtt-mib`: the GPU memory `l8s install` reads for `gpuMemoryMiB`, less 2 GiB, or an operator's cap. Engine pods request their engine's size; Lemonade requests none. GPU memory isn't also requested as pod memory, so nothing counts twice.
- **The writer.** A drop-in on the K3s agent's service (`ExecStartPost=`, about 20 lines of shell) writes the value to the Node's status, with the kubelet's credential, at every start, since the kubelet zeroes extended resources when its device-manager checkpoint is gone. It sends a plain PATCH: the Node authorizer refuses the read that `kubectl patch --subresource=status` makes first. Once hosts join through Node Feature Discovery ([several hosts](several-hosts.md#conformance)), a feature file and a NodeFeatureRule take over.
- **Each engine's size** is its weights, plus its `ctx_size` (covering every slot) times its KV bytes per token, plus `engineOverheadMiB`, as the chart already counts it against each host's `gpuMemoryMiB` ([design.md](../design.md#engines-sized-under-the-gpus-memory)). The scheduler refuses an engine past a host's budget.
- **Outside the ledger:** the owner's apps, the K3s server, and Lemonade's host memory per engine.
- **A spill becomes a visible failure.** On hosts whose GPU maps system memory, the kernel's GTT limit (`ttm.pages_limit`) and the kubelet's `system-reserved` sit at the same budget, so an engine that outgrows it is killed in its own pod.
- **When the kernel's limit changes,** the next start writes it. Running pods stay, since extended resources are checked only at admission.

Later, `fdinfo` gives per-engine GPU memory metrics, and Dynamic Resource Allocation with consumable capacity, or the amdgpu driver's own accounting, replaces the extended resource. Charging GTT to the memory cgroup isn't merged upstream: TheRock's [issue 9233](https://github.com/ROCm/TheRock/issues/9233) closed with ROCm's udmabuf path, which Vulkan engines don't use.

Checked instead:

- **Lemonade's own accounting** never refuses a load over its estimate, and `auto_evict` gives no lead time.
- **DRA drivers today:** HAMi's amd-dra-driver caps `hipMalloc` in GTT too, but not Vulkan's GTT or `hipHostMalloc`; dra-driver-dri only accounts; AMD's sets no per-pod memory limit on a shared GPU.

## The eviction ladder

The gentlest step that helps comes first; nothing is killed in bulk:

- **0. Prevent,** by Kubernetes and the chart: quotas per person, the GPU-memory budget, the agents' budget per host, and fixed `ctx_size`.
- **1. Reclaim,** by the driver through each agent's supervisor: idle agent VMs give memory back, by balloon or virtio-mem; nobody stops.
- **2. Scale idle engines down sooner,** by the driver through KEDA: KEDA's cooldown shortens for idle engines.
- **3. Stop idle runs early,** by the driver through each agent's supervisor: least recently active first, the largest first among equals, with a grace period to save files.
- **4. Soft eviction,** by the kubelet: one pod at a time, with a grace period.
- **5. Hard eviction or OOM,** by the kubelet and the kernel: agents before engines, by QoS class.

The driver for steps 1 to 4, about 300 lines, lives in the [agent controller](firecracker-agents.md#the-agent-controller), which holds the rights to resize and stop agents. It watches a pressure signal, Sessions' last activity, agents' CPU, and Nodes.

With `system-reserved` at the GPU-memory budget, the scheduler places runs itself, but it doesn't change the kubelet's `memory.available`, which soft eviction reads: on a Strix Halo, two Lemonade pods filling 62 GiB of GTT moved it by −619 MiB, then +247 MiB. On a discrete GPU, `system-reserved` stays at the host's own needs.

To shrink a VM, the guest shrinks first, then the pod; to grow, the pod first, then the guest, preferring virtio-mem. A pod's limit never goes below what its guest holds: the kubelet skips such a decrease, best effort, and in a test showed the error 15 s after the patch. Step 4's `evictionSoft`, `evictionSoftGracePeriod`, and `evictionMaxPodGracePeriod` wait for a measured warning signal.

Step 1 is best effort: a compromised guest can ignore the balloon, so step 0's budgets assume every VM uses all its memory, and ballooning never lowers a pod's requests.

Checked as the driver: Kueue, the descheduler, the Vertical Pod Autoscaler, and systemd-oomd. None sees GTT or reclaims before it kills.

## Tests

- An engine that doesn't fit stays Pending with "Insufficient l8s.lemonade-server.ai/gtt-mib".
- The writer sets the resource with the kubelet's credential, and again after the kubelet restarts.
- Injected pressure balloons an idle VM first, then stops the least recently active idle run, and touches no engine.

## The evidence

On a Strix Halo, with Vulkan, beside [section 4 of findings.md](../findings.md#4-what-does-kubernetes-see-and-miss-of-a-hosts-gpu-and-npu):

- **GTT is invisible to the kubelet too.** A Qwen3-4B load took 40,155 MiB of GTT and 40,482 MiB of the host's available memory, while the kubelet's `memory.available` fell 86 MiB (one snapshot).
- **The ladder's mechanisms work, one agent at a time,** with Firecracker in a K3s pod: the balloon returned 448 MiB to the host in 67.8 ms (n = 10, free page reporting off); growing a guest by 1 GiB took 112 ms with virtio-mem and 180 ms with the balloon, and shrinking it 239 and 238 ms (n = 10).
- **Free page reporting returns memory with no host action:** of 512 MiB freed in the guest, 458 MiB came back within 10 s on Firecracker.
- **No signal warns yet.** With swap off, ramps of synthetic agents ended in OOM kills, not stalls: PSI `some` stayed at or below 1.08% at the last step before the kills.

The steps together aren't measured.

## Open questions

- Which signal warns before an OOM kill: PSI, `memory.events` `high` counts, available memory less the GPU-memory reserve, or power and clocks.
- Whether `ttm.pages_limit` at the budget turns a spill into an OOM kill in the engine's pod.
- How fast Node Feature Discovery restores a value the kubelet zeroed.

## What brings it in

- **The ledger:** an engine that Kubernetes places, or a spill seen on a host.
- **The ladder:** the first OOM-killed or evicted pod, plus a signal that warns before it.
