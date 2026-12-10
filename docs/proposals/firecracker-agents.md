# Proposal: agents in Firecracker microVMs

Status: on the [roadmap](../../ROADMAP.md#tools-and-agents), referenced by [RFC #53](https://github.com/lemonade-sdk/lemonnetes/issues/53); not built.

## The problem

A hosted agent runs in a hardened container ([design.md](../design.md#the-hardened-workspace-pod)). Two risks remain:

- **The agent shares the host's kernel,** so an escape reaches the host ([security.md](../security.md#threats)).
- **The key sits in the agent's container,** where a steered agent can read it and use it until it expires, though only against the gateway, Coder, and DNS.

Each agent runs whole in its own microVM, loop included, since the loop reads untrusted data, with no network device and no key inside; a proxy outside adds the key.

## The design

### The pod: a relay and a VMM

One agent per microVM and one microVM per pod, whose containers have separate uids and share only the VM's vsock socket directory:

- **`relay`** mounts the key's Secret, has no `/dev/kvm`, and forwards each request to the gateway over TLS, adding the key.
- **`vmm`** runs Firecracker and the supervisor, with `/dev/kvm` and no Secret.

A VMM escape gets no key and can't reach the relay's memory. The pod runs with `hostUsers: false`; nobody gets `pods/exec`, `pods/attach`, or `pods/portforward` on it, since exec reaches the VMM's API socket. It reaches only the gateway's port: `dnsPolicy: None` with an unreachable nameserver, and `hostAliases` for the gateway.

Firecracker runs without its jailer, which needs root, SYS_ADMIN, and syscalls the default seccomp profile blocks; the pod is the jail.

The relay listens on the Unix socket where Firecracker delivers vsock connections: a Rust relay on hyper (about 150 lines), nginx, or Envoy's credential injector (16.4 MiB idle), chosen by memory per pod at 10 and 50 pods. Its access log tells the supervisor when gateway calls happen.

### Inside the VM

The guest's socat (`TCP-LISTEN:<port>,fork VSOCK-CONNECT:2:<port>`) forwards the gateway's port over vsock to the relay, so the agent sees an ordinary base URL and a placeholder key. Any OCI image whose entrypoint runs an agent works, with `/workspace` and `OPENAI_BASE_URL` and `OPENAI_API_KEY`, or its framework's own variables.

### The supervisor and the run's bounds

The supervisor, about 250 lines, cold-boots the VM with transparent huge pages, the root filesystem and workspace drives, a vsock device, and a balloon device for the eviction ladder. A run has two bounds:

- **At most 8 hours.** Each run is a Job with `activeDeadlineSeconds: 28800`, `backoffLimit: 0`, and `podReplacementPolicy: Failed`; one Job name per agent keeps one run per agent.
- **An idle stop after 15 minutes:** no gateway call in flight or finished within the window, and the `vmm` container's CPU under 5% of one vCPU for a minute, read from its own cgroup's `cpu.stat`, so it works while the API server is down.

Both are AWS Bedrock AgentCore Runtime's defaults (`maxLifetime` 28,800 s, `idleRuntimeSessionTimeout` 900 s).

On a stop or SIGTERM, the supervisor stops the agent, waits up to the pod's 30-second grace period for the workspace to flush and unmount, and ends the VM. The next run cold-boots from the image plus the workspace's files, with snapshots only if frameworks can't resume from their files.

The pod is Burstable: a CPU request of 50m, a CPU limit of the VM's vCPUs, and a memory request equal to its limit. The VM's child cgroup has a lower `memory.max`, so an OOM kill takes the VM and spares the supervisor to flush and report.

### The root filesystem, built from the agent's image

An unprivileged Job with no network streams the agent's image into ext4: `crane export` through a filter into `mke2fs -t ext4 -d -` (e2fsprogs 1.47.1 or newer), about 50 lines of shell. The filter clears and logs setuid and setgid bits (`debian:trixie` carries 12), and fails the Job on a device or fifo entry. debugfs then adds the guest's init without mounting anything.

### `/dev/kvm` for the pod

A device plugin built from source hands out `/dev/kvm`. If squat/generic-device-plugin passes the test of two engines sharing the GPU from separate pods ([engine pods](engine-pods.md)), it hands out `/dev/kvm` too, so there's one plugin to build, scan, and attest. If it doesn't, analogsea's kvm-device-plugin v0.2.0 does. Lemonnetes builds either one from source, so it can scan and attest the image itself. containerd's `device_ownership_from_security_context` keeps the pod non-root.

No other route gives a restricted pod `/dev/kvm`: cgroup v2 blocks a hostPath device, CDI by pod annotation never delivered it on kind or K3s, NRI's device injector grants any device an annotation names, and no DRA driver exists for KVM.

### The host

Firecracker supports host kernels 5.10, 6.1, and 6.18, tested on AWS servers only, so Lemonnetes tests each kernel or Firecracker bump. Since Linux 6.19, on a CPU without an invariant TSC, KVM can storm vCPUs with interrupts (guest steal time of 3–24% on Firecracker hosts, still in 7.0.3), so an agent host needs `constant_tsc` and `nonstop_tsc` in `/proc/cpuinfo`.

Firecracker's releases are unsigned, so Lemonnetes pins Firecracker 1.18 by SHA-256, checks it in CI, and never runs 1.16.1 or earlier, which [GHSA-48ww-rqpp-2mgm](https://github.com/firecracker-microvm/firecracker/security/advisories/GHSA-48ww-rqpp-2mgm) affects.

### The agent controller

Control's library runs in its own Deployment, whose ServiceAccount holds every right over agents' lifecycle; the gateway, which faces the LAN, holds none. It:

- creates agent-band keys from an object a person creates under their own Kubernetes identity; an admission policy checks each key is agent-band, theirs, and within their clearance;
- creates `l8s-agents-<person>` on a person's first agent, with a ResourceQuota, a LimitRange, default-deny NetworkPolicy, and restricted Pod Security, and deletes it with their User, so a later namesake can't inherit it;
- deletes a run's pod when its key or person is revoked or the key expires; the VM ends within the 30-second grace period;
- resizes agent pods in place, which ResourceQuota re-checks, and runs the [eviction ladder](gpu-memory-ledger.md#the-eviction-ladder)'s steps 1 to 4.

Self-service needs each person's Kubernetes identity, through OIDC; without it, an operator creates the request.

### Placement

Agent pods run only on always-on hosts, beside engines of their own [trust group](several-hosts.md#labels-only-an-admin-can-set) only, and, with two or more always-on hosts, off the control-plane host. On one host they run there, as [security.md](../security.md) states.

For density, K3s's 110 pods per node rises with `kubelet-arg: ["max-pods=300"]`, and the pod range with `kube-controller-manager-arg: ["node-cidr-mask-size=22"]`, which a node takes only at join.

### Checked instead

- **A node daemon or Virtual Kubelet running every VM:** VM memory escapes ResourceQuota, and the daemon is a privileged target outside RBAC.
- **Kata Containers 4.4.0 and Agent Substrate v1.0.1:** a tap device per VM puts the key in the guest; Kata's Firecracker RuntimeClass reserves 130 MiB and 0.25 CPU per pod, and Agent Substrate needs root workers with SYS_ADMIN and NET_ADMIN.
- **OpenShell v0.1.10:** a second control plane, enforcing file, process, and network rules rather than labels.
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

On a Strix Halo, with Firecracker 1.18 and a Linux 6.18.66 guest:

- **Memory:** an awake synthetic agent (1 vCPU, a 1 GiB guest, 300 MiB of unique data touched, 5 ms of work every 10 s) cost 370.0–371.3 MiB of host memory, at 100 agents and at the largest counts that fit. Pausing agents freed none of it.
- **Density:** keeping 16 GiB available, 272 awake agents fit with no model and 176 beside Qwen3-4B at 262,144 tokens (about 40 GiB of GTT), on Firecracker and on Cloud Hypervisor (one ramp each, in steps of 16); the next step ended in OOM kills, not stalls.
- **Inference beside idle agents:** with 0 to 176 agents awake beside Qwen3-4B, no slowdown was detected ([findings](../findings.md#the-engine-uses-little-cpu-and-idle-agents-beside-it-caused-no-slowdown-that-could-be-detected)).
- **Boot:** for a guest that touches 300 MiB before it reports ready, transparent huge pages cut a cold boot from 1,207 ms to 199 ms.
- **In a pod:** in a privileged K3s pod without the jailer, the 15 Firecracker medians rerun there were within −12.5% to +1.0% of the host's, in sessions 4 hours apart, so session and pod effects aren't separated.
- **Resizing:** in the [ladder's evidence](gpu-memory-ledger.md#the-evidence).
- **`/dev/kvm` in a restricted pod:** reached on kind, as a functional check only.
- **The root filesystem:** an image streamed through the filter booted in Firecracker 3 of 3 times, with `docker export` in place of `crane export`. Unprivileged, with no network, mke2fs built `debian:trixie` in 0.26 and 0.32 s, and a planted device node failed the build.
- **The host kernel:** on Linux 7.0 with an invariant TSC, boot, vsock, the balloon, and virtio-mem worked, with no kernel warnings.

No real agent framework has run in these VMs yet.

## Open questions

- **How a person reaches a microVM agent.** Coder's workspace agent connects out to Coder, which a guest with no network device can't: run agents unattended from the CLI, or carry Coder's connection over vsock.
- Whether `hostUsers: false` works with `/dev/kvm` on a real node: every run in a pod so far was privileged.
- Whether agent frameworks resume a task from their files after a cold start, and how long a start through a pod takes.
- How the filter handles hostile entries (links, path traversal, and huge files), and whether `crane export` matches `docker export`.
- How an agent's key is renewed, and who may start a run.
- SMT off, as Firecracker recommends between tenants, or core scheduling per VMM.
- Several agents in one run: workers in one VM share a key and an audit identity, and separate VMs have no channel between them.
- Whether GitHub's hosted runners run nested Firecracker reliably enough for CI.
- Windows: this needs Linux with KVM, since WSL2's nested virtualization broke on AMD after KB5127648 ([microsoft/WSL issue 41947](https://github.com/microsoft/WSL/issues/41947)).

## What brings it in

A review that requires no network device in the agent's VM, or a published container escape for the pinned kernel and container runtime.
