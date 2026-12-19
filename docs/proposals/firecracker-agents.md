# Proposal: agents in Firecracker microVMs

**Problem:** A hosted agent runs in a hardened container ([design.md](../design.md#the-hardened-workspace-pod)) that shares the host's kernel, so an escape reaches the host ([security.md](../security.md#threats)). And a steered agent can read the key in its container and use it until it expires, though only against the gateway, Coder, and DNS.

**Proposal:** Each agent, loop included since the loop reads untrusted data, runs in its own microVM with no network device and no key. A relay outside adds the key.

**Status:** on the [roadmap](../../ROADMAP.md#tools-and-agents), referenced by [RFC #53](https://github.com/lemonade-sdk/lemonnetes/issues/53); not built.

## The design

### The pod: a relay and a VMM

Each pod runs one microVM with one agent, in two containers with separate uids that share only the VM's vsock socket directory:

- **`relay`** mounts the key's Secret, has no `/dev/kvm`, and forwards each request to the gateway over TLS, adding the key.
- **`vmm`** runs Firecracker and the supervisor, with `/dev/kvm` and no Secret.

A VMM escape gets no key and can't reach the relay's memory. The pod also:

- **runs with `hostUsers: false`;**
- **gives nobody `pods/exec`, `pods/attach`, or `pods/portforward`,** since exec reaches the VMM's API socket;
- **reaches only the gateway's port:** `dnsPolicy: None` with an unreachable nameserver, and `hostAliases` for the gateway;
- **is the jail:** Firecracker runs without its jailer, which needs root, SYS_ADMIN, and syscalls the default seccomp profile blocks.

The relay listens on the Unix socket where Firecracker delivers vsock connections: a Rust relay on hyper (about 150 lines), nginx, or Envoy's credential injector (16.4 MiB idle), chosen by memory per pod at 10 and 50 pods. Its access log tells the supervisor when gateway calls happen.

### Inside the VM

The agent sees an ordinary base URL and a placeholder key: the guest's socat (`TCP-LISTEN:<port>,fork VSOCK-CONNECT:2:<port>`) forwards the gateway's port over vsock to the relay. Any OCI image whose entrypoint runs an agent works, with `/workspace`, `OPENAI_BASE_URL`, and `OPENAI_API_KEY`, or its framework's own variables.

### The supervisor and the run's bounds

The supervisor (about 250 lines) cold-boots the VM with transparent huge pages, root filesystem and workspace drives, a vsock device, and a balloon device for the eviction ladder. A run has two bounds, both AWS Bedrock AgentCore Runtime's defaults (`maxLifetime` 28,800 s, `idleRuntimeSessionTimeout` 900 s):

- **At most 8 hours:** each run is a Job with `activeDeadlineSeconds: 28800`, `backoffLimit: 0`, and `podReplacementPolicy: Failed`; one Job name per agent keeps one run per agent.
- **An idle stop after 15 minutes** with no gateway call in flight or finished, and the `vmm` container's CPU under 5% of one vCPU for a minute, read from its cgroup's `cpu.stat`, so the stop works while the API server is down.

On a stop or SIGTERM, the supervisor stops the agent, waits up to the pod's 30-second grace period for the workspace to flush and unmount, and ends the VM. The next run cold-boots from the image and the workspace's files; snapshots come in only if frameworks can't resume from their files.

The pod is Burstable: CPU request 50m, CPU limit the VM's vCPUs, and memory request equal to its limit. The VM's child cgroup has a lower `memory.max`, so an OOM kill takes the VM and spares the supervisor to flush and report.

### The root filesystem, built from the agent's image

An unprivileged Job with no network streams the agent's image into ext4 in about 50 lines of shell: `crane export` through a filter into `mke2fs -t ext4 -d -` (e2fsprogs 1.47.1 or newer). The filter clears and logs setuid and setgid bits (`debian:trixie` carries 12) and fails the Job on a device or fifo entry. debugfs then adds the guest's init without mounting anything.

### `/dev/kvm` for the pod

A device plugin, built from source so Lemonnetes can scan and attest its image, hands out `/dev/kvm`: squat/generic-device-plugin if it passes the test of two engines sharing the GPU from separate pods ([engine pods](engine-pods.md)), so there's one plugin to build, scan, and attest; otherwise analogsea's kvm-device-plugin v0.2.0. containerd's `device_ownership_from_security_context` keeps the pod non-root.

No other route gives a restricted pod `/dev/kvm`:

- **hostPath:** cgroup v2 blocks the device.
- **CDI by pod annotation:** never delivered it on kind or K3s.
- **NRI's device injector:** grants any device an annotation names.
- **DRA:** no driver exists for KVM.

### The host

- **Kernel:** Firecracker supports host kernels 5.10, 6.1, and 6.18, tested only on AWS servers, so Lemonnetes tests each kernel or Firecracker bump.
- **CPU:** an agent host needs `constant_tsc` and `nonstop_tsc` in `/proc/cpuinfo`: since Linux 6.19, without an invariant TSC, KVM can storm vCPUs with interrupts (3–24% guest steal time on Firecracker hosts, still in 7.0.3).
- **Firecracker:** releases are unsigned, so Lemonnetes pins 1.18 by SHA-256, checks it in CI, and never runs 1.16.1 or earlier ([GHSA-48ww-rqpp-2mgm](https://github.com/firecracker-microvm/firecracker/security/advisories/GHSA-48ww-rqpp-2mgm)).

### The agent controller

Control's library runs in its own Deployment, whose ServiceAccount holds every right over agents' lifecycle; the LAN-facing gateway holds none. It:

- creates agent-band keys from an object a person creates under their own Kubernetes identity; an admission policy checks each key is agent-band, theirs, and within their clearance;
- creates `l8s-agents-<person>` on a person's first agent, with a ResourceQuota, a LimitRange, default-deny NetworkPolicy, and restricted Pod Security, and deletes it with their User, so a later namesake can't inherit it;
- deletes a run's pod when its key or person is revoked or the key expires; the VM ends within the 30-second grace period;
- resizes agent pods in place, which ResourceQuota re-checks, and runs the [eviction ladder](gpu-memory-ledger.md#the-eviction-ladder)'s steps 1 to 4.

Self-service needs each person's Kubernetes identity, through OIDC; without it, an operator creates the request.

### Placement

Agent pods run only on always-on hosts, only beside engines of their own [trust group](several-hosts.md#labels-only-an-admin-can-set), and off the control-plane host once there are two always-on hosts. On one host they run there, as [security.md](../security.md) states.

For density, `kubelet-arg: ["max-pods=300"]` raises K3s's 110 pods per node, and `kube-controller-manager-arg: ["node-cidr-mask-size=22"]` widens the pod range, which a node takes only at join.

### Checked instead

- **A node daemon or Virtual Kubelet running every VM:** VM memory escapes ResourceQuota, and the daemon is a privileged target outside RBAC.
- **Kata Containers 4.4.0 and Agent Substrate v1.0.1:** a tap device per VM puts the key in the guest; Kata's Firecracker RuntimeClass reserves 130 MiB and 0.25 CPU per pod; Agent Substrate needs root workers with SYS_ADMIN and NET_ADMIN.
- **OpenShell v0.1.10:** a second control plane, enforcing file, process, and network rules, not labels.
- **gVisor:** a weaker boundary than a VM.

Cloud Hypervisor is the fallback VMM.

## Tests

On kind, on GitHub's x64 runners, which give `/dev/kvm` after a udev rule:

- an agent reaches its exact-label engine, and nothing else: not the internet, another pod, or CoreDNS;
- the `vmm` container can't read the Secret, and the guest has no key;
- deleting the Session or the User cuts the run's streams;
- after an idle stop, the deadline, or eviction, the next run keeps the workspace's files;
- a CPU-busy agent that makes no gateway calls isn't stopped at 15 minutes;
- Goose's Lemonade provider completes a chat from inside the VM.

## The evidence

On a Strix Halo, with Firecracker 1.18 and a Linux 6.18.66 guest. No real agent framework has run in these VMs yet.

- **Memory:** an awake synthetic agent (1 vCPU, 1 GiB guest, 300 MiB of unique data touched, 5 ms of work every 10 s) cost 370.0–371.3 MiB of host memory, at 100 agents and at the largest counts that fit. Pausing freed none.
- **Density:** keeping 16 GiB available, 272 awake agents fit with no model, and 176 beside Qwen3-4B at 262,144 tokens (about 40 GiB of GTT), on Firecracker and Cloud Hypervisor (one ramp each, steps of 16). The next step ended in OOM kills, not stalls.
- **Inference beside idle agents:** with 0 to 176 awake agents beside Qwen3-4B, no slowdown was detected ([findings](../findings.md#the-engine-uses-little-cpu-and-idle-agents-beside-it-caused-no-slowdown-that-could-be-detected)).
- **Boot:** transparent huge pages cut a cold boot from 1,207 ms to 199 ms, for a guest touching 300 MiB before it reports ready.
- **In a pod:** in a privileged K3s pod without the jailer, 15 Firecracker medians rerun there were within −12.5% to +1.0% of the host's, in sessions 4 hours apart, so session and pod effects aren't separated.
- **Resizing:** in the [ladder's evidence](gpu-memory-ledger.md#the-evidence).
- **`/dev/kvm` in a restricted pod:** reached on kind, as a functional check only.
- **The root filesystem:** an image streamed through the filter booted in Firecracker 3 of 3 times, with `docker export` for `crane export`. Unprivileged, with no network, mke2fs built `debian:trixie` in 0.26 and 0.32 s; a planted device node failed the build.
- **The host kernel:** on Linux 7.0 with an invariant TSC, boot, vsock, the balloon, and virtio-mem worked without kernel warnings.

## Open questions

- **How a person reaches a microVM agent.** Coder's workspace agent connects out to Coder, which a guest with no network device can't: run agents unattended from the CLI, or carry Coder's connection over vsock.
- Whether `hostUsers: false` works with `/dev/kvm` on a real node; every run in a pod so far was privileged.
- Whether agent frameworks resume a task from their files after a cold start, and how long a start through a pod takes.
- How the filter handles hostile entries (links, path traversal, huge files), and whether `crane export` matches `docker export`.
- How an agent's key is renewed, and who may start a run.
- SMT off, as Firecracker recommends between tenants, or core scheduling per VMM.
- Several agents in one run: workers in one VM share a key and audit identity; separate VMs have no channel between them.
- Whether GitHub's hosted runners run nested Firecracker reliably enough for CI.
- Windows: this needs Linux with KVM, since WSL2's nested virtualization broke on AMD after KB5127648 ([microsoft/WSL issue 41947](https://github.com/microsoft/WSL/issues/41947)).

## What brings it in

A review that requires no network device in the agent's VM, or a published container escape for the pinned kernel and container runtime.
