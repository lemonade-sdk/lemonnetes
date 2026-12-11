# Proposal: several hosts

Status: partly built, as [design.md](../design.md#several-hosts) describes and the [several-hosts playbook](../playbooks/several-hosts.md) sets up. The rest is on the [roadmap](../../ROADMAP.md#several-hosts), discussed in [issue 34](https://github.com/lemonade-sdk/lemonnetes/issues/34).

## The problem

One host is a single point of failure, and its GPU memory caps the team: a Strix Halo's 62.5 GiB of GTT fits three Qwen3-30B-A3B engines taking 4 requests of 8,192 tokens each, since one took 19.4 GiB of GTT on the prototype (in Docker, one run). The chart's `hostKinds` serves more hosts behind one gateway, each trusted for tags by a cluster admin's labels, but leaves two questions:

- Is a workstation's owner, who is root on it and could read what it serves, cleared for the tags it's trusted for?
- How does a host leave, or a label take effect, without an operator running `helm upgrade`?

## The design

Each host joins and leaves with one command on the host, with no `helm upgrade`.

### Labels only an admin can set

NodeRestriction stops a node from setting labels under `node-restriction.kubernetes.io/` on itself, so Lemonnetes keeps its placement facts there. The chart reads two at each install and upgrade ([design.md](../design.md#several-hosts)): `l8s-host-kind`, which makes a Node a host of one of `hostKinds`, and `l8s-tag-<tag>`, which trusts it for a tag. Still to come:

| Label | Meaning |
| --- | --- |
| `node-restriction.kubernetes.io/l8s-trust-group` | The host's trust group, the hosts that may serve the same tags |
| `node-restriction.kubernetes.io/l8s-owner` | The workstation's owner, a User |
| `node-restriction.kubernetes.io/l8s-always-on` | A server: may run agents, and may serve tagged work with no owner |

ModelDeployments place engines with a `nodeSelector` over these labels only, so a label takes effect without an upgrade; a CRD rule enforces the prefix.

### The owner's clearance

An admission policy refuses a tag label the workstation's owner isn't cleared for, checking a Node only when its tag or owner labels change, so a narrowed clearance doesn't block a cordon; control checks again at every decision. An owner label naming no User is cleared for nothing, and a host with no owner serves only public work unless it's always-on.

A host trusted for tags carries a taint only its trust group's engines tolerate, so untagged engines, which need no tag label, don't share that group's Lemonade and key. The owner's [CPU weight](../../ROADMAP.md#operations) is written at join and removed at leave.

### Joining

- **`l8s node token`**, run by an admin with kubectl, creates a bootstrap token that expires in 30 minutes, bundled with the registry's CA.
- **`l8s join`**, on the host:
  1. reads the token from standard input or a file, never the command line;
  2. lists the privileged components, which make cluster admins root on the host, and warns that an engine or agent escape could reach the owner's home directory, SSH keys, and VPN credentials; the owner accepts, or the join stops;
  3. writes the conformance facts (below) and sysctl drop-ins (`kernel.yama.ptrace_scope` of 1 or more, and KSM off), and refuses a clock offset over 1 s;
  4. writes containerd's registry configuration;
  5. runs K3s's install script, pinned by SHA-256, at the cluster's exact version, with `--with-node-id` and the taint `l8s.lemonade-server.ai/unadmitted:NoSchedule`;
  6. leaves the token file, readable only by root, since K3s's agent waits for it at every start; the token expires harmlessly.

An admission policy requires that taint on every new Node, so nothing lands until an admin admits the host. Another already refuses static pods' mirrors in the release's namespace, its sandboxes', and those labeled `l8s.lemonade-server.ai/on-server`; still to come, a test that this list is complete. Cluster-wide, it would refuse kubeadm's and RKE2's control-plane static pods.

### Conformance

Node Feature Discovery's built-in sources (kernel, kconfig, swap, SMT, RDT, and the OS release) and a feature file the join writes (ptrace scope, KSM, time sync, and GPU memory) become labels, and NodeFeatureRules taint a host until it meets its kind's expected values; `k3s check-config` covers the kernel's configuration.

nfd-worker's ServiceAccount can write any node's NodeFeature, so root on one host could clear another's taint: each node writes its own facts with its kubelet credential, or an admission policy binds each NodeFeature to the writer's node.

For a Strix Halo, the expected values start from AMD's ROCm 7.2 documentation: kernel 6.18.4 or later, and a BIOS carve-out of 0.5 GB, with GTT raised through `amd-ttm` or `pages_limit`.

### Pausing and leaving

- **Pause:** the host is cordoned and its engine pods drained; if a node's own credential can't, the owner sets `l8s.lemonade-server.ai/paused` and a privileged controller drains them (engines' affinity on the label only keeps new pods off).
- **Sleep:** the kubelet's graceful shutdown doesn't cover sleep, so the host takes a logind sleep delay lock and pauses first, with `shutdownGracePeriod` at 5 s or less, since above logind's 5 s delay the kubelet raises it. The node lifecycle controller stops evicting once more than 2 nodes and 55% of them are NotReady, so sleeping workstations or stale Nodes can stop evictions everywhere.
- **`l8s leave`:** refuses while local volumes are bound; deletes its own Node with its own credential, a right an admission policy limits to that object; runs K3s's uninstall script; wipes pod logs, containerd's state, core dumps, and swap; and rotates its trust group's Lemonade key.

### Where everything runs

- **The gateway, the registry, and the control plane** stay on the server, with a stable name through DNS or kube-vip.
- **Engines** run on any admitted host trusted for every tag of their label; [engine pods](engine-pods.md) covers how they share a GPU.
- **Coder, its workspaces, and agentgateway** run on the K3s server today; with more always-on hosts, on those only, and off the control-plane host once there are two.
- **A Lemonade key per trust group,** in its own Secret, rotated when a host leaves the group.

The gateway notices a lost host with its own check, as the prototype's did ([the evidence](#the-evidence)), before NotReady; [live cuts](live-cuts.md#honest-endings) end a sleeping host's streams, and `TCP_USER_TIMEOUT` bounds a request the host never acknowledges. A label with no ready engine gets a 503 that says why (every trusted host asleep, a host still pulling, or none trusted), not today's `not_ready`.

### The front door on a LAN

ServiceLB publishes node addresses, so the playbook keeps the front door on the server with the `enablelb` label. With more always-on hosts, it's pinned to wired ones with the `lbpool` label, MetalLB in L2 mode, or kube-vip (MetalLB documents ARP failures over Wi-Fi), and its name comes from DNS, since corporate networks often filter mDNS.

Beyond the [playbook's](../playbooks/several-hosts.md#set-up-the-hosts) ports, several K3s servers need TCP 2379–2380 for etcd, and WireGuard over IPv6 needs UDP 51821.

### Models as images

Models reach hosts as images ([design.md](../design.md#several-hosts)); each host's Lemonade mounts the images of its own engines' models, so adding a model restarts the Lemonade of each host that serves it. Still to come: the registry's egress capped with the `kubernetes.io/egress-bandwidth` annotation, so a late joiner's pull doesn't crowd prompts off the server's link, and Dragonfly near 30 hosts.

### The control-plane host

The K3s server adds `--cluster-init` and off-host etcd snapshots (`--etcd-s3`) to the [playbook's](../playbooks/several-hosts.md#set-up-the-hosts) flags; until then, its SQLite datastore has no off-host snapshot. Root there reads every key's hash, every Secret, the CA, and the gateway's memory, so the host is a server or an admin's own workstation.

When it's down, so is the front door. If only K3s stops, the gateway serves from its caches until control fails closed at 80 s; meanwhile KEDA can't scale, nothing enforces [agent runs' 8-hour bound](firecracker-agents.md#the-supervisor-and-the-runs-bounds) or evicts, and hosts pull only from Spegel peers. Recovery and restore times aren't measured.

### Upgrades and credentials

`k3s token rotate`, `k3s certificate`, and `k3s secrets-encrypt` rotate K3s's own secrets, untested. Nothing rotates `HF_TOKEN`, zot's password, the gateway's CA, or WireGuard keys. K3s upgrades through system-upgrade-controller: the server, then agents one at a time, cordoned, not drained. AMD's device plugin tolerates only `CriticalAddonsOnly`, so it skips hosts still carrying the admission or conformance taints.

## Tests

In CI, a K3s server and two K3s agents in containers, joined with a real token:

- each host pulls only its trust group's images;
- a tag label beyond its owner's clearance is refused;
- the Job reaches the internet on 443, and Lemonade doesn't; only the gateway reaches Lemonade on another host;
- pausing one host keeps a two-host label working, and a one-host label gets the descriptive 503, then recovers;
- a host deletes its own Node, its streams end, and it can't delete another;
- a host restarts after its join token expires;
- `helm upgrade --wait` finishes with a host paused, and a request to it ends within its deadline;
- a third host joins during a replayed trace without errors, and serves within a set time;
- the restore drill passes.

Hardware: two Strix Halos, and a discrete-GPU host for its conformance values.

## The evidence

On a prototype, with K3s v1.37.2 on two Strix Halos over 1 GbE (single runs unless noted):

| Step | Time |
| --- | --- |
| Create a join token | 0.46 s |
| Join to Node Ready | 8.4 s |
| A new host's first answer | 180 s, 158.5 s of it pulling a 17.4 GB model from a peer |
| Pack Qwen3-30B-A3B Q4_0 (17.4 GB) as one layer | 32–40 s each; three packs on two hosts gave the same digest |
| A stopped host restarted, to Node Ready | 4.5 s (two runs) |
| A stopped host restarted, to its first answer | 23.7–23.9 s (two runs) |

A host stopped under load with `k3s-killall.sh` (two runs): the prototype gateway's own check, a TCP connect to the engine's port plus Lemonade's `/live` every 500 ms, ended its 3 streams as truncated 0.9 s after the stop, and every queued and new request ran on the other host. The Node went NotReady 46–48 s after the stop, as kube-controller-manager's 50 s grace period predicts, and a deleted Node's endpoints stayed ready for 1 minute or more.

A restarted host rejoined with its join token expired. On K3s v1.37.2, an agent whose token file was deleted waited for it at start ("Waiting for file ... to be created"). The kubelet admitted the old engine pod before the GPU device plugin registered again, and failed it with `UnexpectedAdmissionError`; the ReplicaSet's replacement served, but a bare pod stays Failed.

Over 1 GbE, a Docker-built 16.6 GB gzip image of the model took 191 s to pull, about 55 s of it decompressing, against 158 s for the 17.4 GB uncompressed pack (one run each).

A second host gave 2.08× and 2.11× the agent throughput (two runs each) under a saturating agent load with no pauses; above 2× suggests the one-engine runs were also slot-bound (16 sessions on 4 slots, against 8), and the hosts ran different kernels.

Spegel didn't advertise images imported before a host joined: a late joiner got 404 from it for more than 11 minutes.

## Open questions

- Keeping a host's trust-group label consistent with its tag labels, perhaps by naming the group after its sorted tag set.
- Nothing refuses `l8s-always-on` on a Node with an owner, which would put agents under that owner's root.
- Conformance is what a host reports about itself; TPM attestation is deferred.
- How the join asks the owner's consent again when an upgrade adds a privileged component.
- Spegel "assumes an equal level of privilege and trust between all cluster members": any host can read an image another pulled and learn which images each holds, against pulling only a trust group's images.
- How to catch a clock corrected after join: WireGuard drops handshakes not newer than the last, so a host whose clock ran ahead stalls for that offset while its kubelet stays Ready.
- Whether zot takes mTLS reads and password writes in one configuration, and whether its images are signed.
- Whether a node's own credential may cordon its Node and evict its pods; NodeRestriction already refuses a node changing its own taints.
- Whether image volumes work on Rancher Desktop's containerd.
- Whether a reboot clears GPU memory on a Strix Halo, so `l8s leave` can reboot to clear it: a test writes a nonce to GPU memory, reboots, and searches for it.

## What brings it in

A host joining without an operator at the server, or a workstation's owner joining.
