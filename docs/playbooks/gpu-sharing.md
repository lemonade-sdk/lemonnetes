# Share a GPU between pods, by memory

Let Lemonade's pod and another team's pod share one AMD GPU, each claiming part of its memory through DRA (Dynamic Resource Allocation), in place of AMD's device plugin, which gives one pod the whole GPU. It's for a cluster admin, on one Linux host.

> [!WARNING]
> A prototype, in no released chart yet: `gpuSharing` ships in the first Lemonnetes release after it merges. AMD's DRA driver shares a GPU by memory only from a commit on its main branch, which no release carries yet, so you build its image yourself. CI runs the chart's side on kind with a mock driver. The steps on an AMD GPU haven't been run yet.

## How it works

- **AMD's DRA driver** publishes each GPU for several claims at once, with its memory as a capacity: 65579952Ki on a Strix Halo, its GTT. It counts memory; it doesn't cap it. A pod that uses more than it claimed can run another out of memory.
- **The chart** claims the GPU from the driver's DeviceClass, `gpu.amd.com`, when you set `gpuSharing.deviceClassName`. Lemonade's pod claims its engines' weights, KV caches, and `engineOverheadMiB`, the same total the chart checks against `gpuMemoryMiB`, rounded up to the driver's 256Mi step. A claim that doesn't fit what's left stays Pending.
- **Isolation:** pods of different labels may share a GPU only where amdgpu runs one process at a time and clears its local memory between them. So with `gpuSharing`, Lemonade's pod and the download Job check for amdgpu's `enforce_isolation` and its cleaner shader on every GPU, as Lemonade's pod does for several labels ([why](../design.md#the-back-end-and-gpu-local-memory-cleared)), and refuse to start without them. `l8s install` sets them.

## Requirements

- Lemonnetes on one host, from `l8s install`, on K3s with Kubernetes 1.36 or later, where consumable capacity is on by default.
- Docker, to build the driver's image, and a checkout of this repository.
- The gateway on, since the claim's size comes from its engines; not with `hostKinds`, nor on Windows: the chart claims a GPU this way on one host for now.

## Build the driver's image

The image builds AMD's driver at the commit [deploy/amd-dra/Dockerfile](../../deploy/amd-dra/Dockerfile) pins. Load it into K3s, as nothing pulls it:

```bash
docker build -t l8s-amd-dra:f24346e deploy/amd-dra
docker save l8s-amd-dra:f24346e | sudo k3s ctr images import -
```

## Swap the device plugin for the driver

1. Remove AMD's device plugin, which `l8s install` installed, so the GPU isn't handed out twice.
2. Install the driver's chart from the same commit, with [deploy/amd-dra/values.yaml](../../deploy/amd-dra/values.yaml). It maps no `amd.com/gpu` request to the driver, and turns on `WholeGPUSharing`. kube-system is exempt from K3s's restricted pod security, which the driver's privileged pods need.
3. Check that the host's GPU is published for sharing.

```bash
helm uninstall amd-gpu -n kube-system
commit=$(sed -n 's/^ARG DRA_COMMIT=//p' deploy/amd-dra/Dockerfile)
mkdir -p /tmp/amd-dra && curl -fsSL "https://codeload.github.com/ROCm/k8s-gpu-dra-driver/tar.gz/$commit" | tar -xz -C /tmp/amd-dra --strip-components=1
helm install amd-dra /tmp/amd-dra/helm-charts-k8s -n kube-system -f deploy/amd-dra/values.yaml --wait
kubectl get resourceslices -o jsonpath='{.items[*].spec.devices[*].allowMultipleAllocations}'
```

The last line prints `true` for each GPU.

## Claim the GPU

Not yet: this upgrade needs a released chart that carries `gpuSharing`, with that release's version; until then, it shows the form: Lemonnetes, upgraded with its values kept, so its pod and the download Job claim the GPU from the driver in place of `devices`:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha.1 --reset-then-reuse-values --set devices=null --set gpuSharing.deviceClassName=gpu.amd.com
kubectl -n lemonade get resourceclaims
```

Another team's pod claims its own share the same way, with a ResourceClaim from `gpu.amd.com` that requests `capacity.requests.memory`. With no memory request, a claim takes all of it.

## Good to know

- **The driver's pods run privileged,** as its chart sets, and every claim gets `/dev/kfd`, as with the device plugin.
- **Upgrade with Helm:** `l8s install` installs AMD's device plugin again, as no node offers `amd.com/gpu` any more.
- **A change of engines** that changes the claim restarts Lemonade's pod, since a claim's request can't change.
- **After a reboot,** a pod that the kubelet starts again on the claim it held before can fail with "unresolvable CDI devices", as the driver's CDI file for it is gone ([ROCm/k8s-gpu-dra-driver#75](https://github.com/ROCm/k8s-gpu-dra-driver/issues/75), with a fix in [#149](https://github.com/ROCm/k8s-gpu-dra-driver/pull/149)). Delete the pod: its Deployment starts a new one, with a new claim.
- **Undo it,** in this order, so the upgrade's download Job finds `amd.com/gpu`: stop the other pods that claim the GPU; run `l8s install`, which installs AMD's device plugin again and keeps your values; upgrade with `--set gpuSharing.deviceClassName= --set-json 'devices={"amd.com/gpu": 1}'`; then run `helm uninstall amd-dra -n kube-system`.
