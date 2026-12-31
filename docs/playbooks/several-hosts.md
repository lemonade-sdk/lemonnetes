# Run it on several hosts

Add more computers to one Lemonnetes, behind the same gateway and URL. You need Linux hosts on one LAN; one of them, the **K3s server**, runs the gateway and [zot](https://zotregistry.dev), a registry hosts pull models and builds from ([how it works](../design.md#several-hosts)).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/several-hosts.dark.svg">
  <img alt="Clients reach only the gateway, on the K3s server, which also runs zot, a registry on TCP port 30050, and the download Job, which fetches from the internet and pushes to zot. Each host, the server included, runs its own Lemonade, which the gateway sends requests to. Hosts pull images from each other through K3s's embedded registry, on TCP ports 5001 and 6443, then from zot. Everything between hosts rides WireGuard, on UDP port 51820." src="../assets/several-hosts.light.svg" width="720">
</picture>

> [!WARNING]
> **Join only hosts whose owners you'd trust with every label.** Every host's Lemonade takes the same two keys, kept from the others only by NetworkPolicy, so root on any joined host can reach every label. A key per trust group is on the [roadmap](../../ROADMAP.md#several-hosts).

## Before you start

- **Hosts:** Linux with IPv4, on the server's architecture, each with `curl`, the CLI, from the [Quickstart's](quickstart.md#on-linux) first three lines, without `l8s install`, and WireGuard in its kernel (Linux 5.6 and later). The K3s server also needs Helm. CI runs x86-64 hosts on K3s v1.37.2; Arm hosts are untested.
- **Ports:** open TCP 6443 (the API server, and the embedded registry on every host), 5001 (the embedded registry), 10250 (the kubelet), and 30050 (zot), and UDP 51820 (WireGuard, which encrypts what crosses the LAN, prompts included). With ufw on, also let in the pods' and Services' networks, 198.18.0.0/16 and 198.19.0.0/17 ([K3s's requirements](https://docs.k3s.io/installation/requirements)). `l8s join` lets in those networks, and every port but 30050, from the LAN it shares with the server.

- **Clocks that agree,** through NTP or a time server on one host, such as chrony with `local stratum 10`. Point the others' timesyncd at it with `printf '[Time]\nNTP=server\n' | sudo install -D -m 0644 /dev/stdin /etc/systemd/timesyncd.conf.d/ntp.conf` and `sudo systemctl restart systemd-timesyncd`. The join token lasts 30 minutes, and logs compare times across hosts.
- **GPU isolation:** `l8s install` and `l8s join` set it on each host ([why](lemonade-on-kubernetes.md#requirements)). On a host set up otherwise, write `ACTION=="add|bind", SUBSYSTEM=="pci", DRIVER=="amdgpu", TEST=="enforce_isolation", TEST=="run_cleaner_shader", PROGRAM=="/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation", ATTR{enforce_isolation}="%c"` to `/etc/udev/rules.d/90-gpu-isolation.rules`, and run `for d in /sys/class/drm/card*/device; do [ -e "$d/run_cleaner_shader" ] && [ -e "$d/enforce_isolation" ] || continue; v=$(sed s/[0-3]/1/g "$d/enforce_isolation"); echo "$v" | sudo tee "$d/enforce_isolation"; done`. Until then, its Lemonade, if given a GPU, serves only one label, and its log names these commands. A GPU without the cleaner shader, `run_cleaner_shader` beside `enforce_isolation`, needs a newer kernel or GPU firmware, or engines of one label on its host.
- **Windows and macOS:** `l8s join` joins only Linux hosts. Windows nodes are [issue 82](https://github.com/lemonade-sdk/lemonnetes/issues/82).

### What hosts serve

- **Recipes:** `llamacpp` (chat, embeddings, and reranking), `whispercpp`, `kokoro`, and `sd-cpp` (transcription, speech, and images) models from Hugging Face. Each runs on its host kind's backend, `vulkan`, `cpu`, or `rocm`, so a model can't set its own in `recipeOptions`. A `<backend>_bin` in `settings` takes a release, such as `b6500`, or `builtin`, not `latest` or a path.
- **ROCm builds:** each `rocm` kind names its GPU family, such as `gfx1100` for a Radeon Pro W7900. A missing build is built by a Job on the family's first host by Node name, which stops that host's Lemonade and takes about 26 GB of its disk. The Job holds a password that writes every family's builds, so trust each family's first host with every tag a ROCm host serves. whisper.cpp's and stable-diffusion.cpp's ROCm builds are untested on hosts.
- **One GPU family per ROCm host:** with two, Lemonade's pod may get the wrong GPU, and stops, naming it. Turn the other off in firmware, or [name GPUs by product](#name-gpus-by-product).
- **zot's disk:** its 200 Gi volume, `zot.pvc.storage`, holds three of each GPU family's llama.cpp builds and three revisions of each model, and deletes a model or build you remove at the upgrade after; give it more for other recipes' ROCm builds.

### Keys stay on the K3s server

Pods that hold people's keys run on the K3s server ([which ones](../design.md#several-hosts)). Label any other namespace whose pods hold keys before they start: `kubectl label namespace my-app l8s.lemonade-server.ai/on-server=true`. Pods that started elsewhere stay there until replaced:

1. Restart them, such as with `kubectl -n my-app rollout restart deployment`, or for K3s's local-path provisioner, `kubectl -n kube-system rollout restart deploy/local-path-provisioner`.
2. Their old host's root could read their keys, so replace each key, such as with `l8s key rotate --secret my-app/my-key`, and restart them again.

A pod whose volume local-path bound to another host stays `Pending` until its data moves ([a workspace's fix](agents-with-coder.md#troubleshooting)).

## Set up the hosts

Install on the K3s server, then add each host from there.

1. **Install on the K3s server** with `l8s install`, as in the [Quickstart](quickstart.md#on-linux). It serves there alone, ready for more: it makes the registry's CA, keeping its key in `~/.config/l8s`, off the cluster, and writes K3s's `registries.yaml` naming the registry, at the host's address on its default route, or `--registry-host`, a name or address every host reaches.

   Where `registries.yaml` is already there, as for a mirror of your own, `l8s install` and `l8s join` stop and print l8s's entries for you to add to it; with them added, they leave it as it is.

2. **Add each host** on the K3s server, naming it, and each tag whose data its owner may see:

   ```bash
   l8s node add host-2 --trust finance
   ```

   It prints an `l8s join` command, with a token for `host-2` alone that works for 30 minutes. Run it on `host-2`, as a user who may sudo. It installs K3s's agent at the server's version, writes the registry's files, opens ufw if it's on, and reports the host's hardware on its Node.

   `l8s node add` then trusts `host-2` for `finance`, gives it a kind of host from its hardware, named for its GPU's product or family, and serves on it. For a GPU host, it first installs AMD's device plugin if none runs.

   <picture>
     <source media="(prefers-color-scheme: dark)" srcset="../assets/host-join.dark.svg">
     <img alt="1: on the K3s server, l8s node add host-2 --trust finance prints an l8s join for host-2, with a token that works for 30 minutes and for that name alone. 2: on host-2, l8s join installs K3s's agent at the server's version, writes the registry's files, lets K3s's networks and ports through ufw if it's on, and reports the host's hardware on its own Node. 3: once host-2 registers, the server labels its Node under node-restriction.kubernetes.io/, with l8s-tag-finance and l8s-host-kind, and for a GPU host installs AMD's device plugin if the cluster runs none. 4: an upgrade places host-2's Lemonade, which pulls its models and serves." src="../assets/host-join.light.svg" width="720">
   </picture>

   **What a host can't claim:** only `l8s node add` and `kubectl label` on the server trust a host for a tag, with labels K3s keeps a host from setting on itself. Its own hardware report decides only its kind. A host that joins any other way serves nothing, and `l8s status` names it. Keep tokens as secret as passwords: a holder can claim the name first.

   **The first host you add pauses requests twice.** On a server that serves alone, `l8s node add` first switches it to several hosts, in two upgrades: one runs zot on the server, the next makes the server a host too, serving from zot. Models, keys, Users, and trust stay. Requests pause while Lemonade restarts, and on ROCm through its build: in [one test](../findings.md#on-the-strix-halos-cpu-switching-a-host-that-served-alone-to-several-took-124-s-requests-failed-for-21-s-and-one-got-no-answer-for-120-s) on a CPU, they failed for 21 s, then one got no answer for 120 s. Later hosts pause nothing.

   **To skip the pauses,** start with `l8s install --several-hosts`. It costs a second copy of the models in zot, zot's memory, port 30050 open to the LAN, and a registry certificate to renew every 825 days. On a server that already serves alone, it switches now, with the pauses, asking first unless you add `--yes`.

3. **Issue keys** as a member of `l8s:operators` ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 4):

   ```bash
   export L8S_AS=$USER L8S_AS_GROUPS=l8s:operators
   ```

   Keys work as in the [Quickstart](quickstart.md#2-say-hello), at the K3s server's address.

4. **Check** each host's engines with `l8s status`, and its Lemonade log with `l8s logs lemonade --host <node>`. After each install and upgrade, check that zot holds each served model's images:

   ```bash
   kubectl -n lemonade get l8smodel
   ```

   Each model shows `Available` `True`, reason `InRegistry`; with `NotInRegistry`, its message names the missing images.

## Add a host, or stop trusting one

Run these on the K3s server:

- **Add a host:** `l8s node add`, as step 2 says.
- **Trust a host for another tag:** `kubectl label node host-2 node-restriction.kubernetes.io/l8s-tag-legal=true`, then `l8s install`, which places that tag's engines there.
- **Stop trusting a host for a tag:** `kubectl label node host-2 node-restriction.kubernetes.io/l8s-tag-finance-`, then `l8s install`. The gateway stops sending it that tag's requests at once, and the upgrade removes those engines.
- **Remove a host:** `l8s node remove host-2` stops its requests at once, and removes its Lemonade. Then run `sudo /usr/local/bin/k3s-agent-uninstall.sh` on the host, and `kubectl delete node host-2` on the server.
- **Admit a host that joined with `l8s node token`:** `l8s node admit host-2` gives it a kind and serves untagged engines on it; trust it for a tag as above.

## Override with values

`l8s install --values` overrides what l8s makes: `hostKinds` (such as a `rocm` kind, or hardware a host's report doesn't fit), `registry.address`, `registry.clients`, `zot`, and `node`. A host gets your kind when its hardware matches. Or label a host with your kind before it serves, and l8s makes none for it: `kubectl label node host-3 node-restriction.kubernetes.io/l8s-host-kind=w7900`. Each engine runs on every host trusted for all its tags; with `hostKind`, only on that kind's hosts:

```yaml
hostKinds:
  w7900:
    backend: rocm
    family: gfx1100
    devices: {amd.com/gpu: 1}
    deviceGroups: [993]  # its hosts' render group: getent group render | cut -d: -f3
    gpuMemoryMiB: 49136  # as l8s join reports it: models.md, Size engines
models: [Qwen3-4B-Instruct-2507-GGUF]
engines:
  - {name: qwen, model: Qwen3-4B-Instruct-2507-GGUF, tags: [], ctxSize: 8192}
  - {name: qwen-finance, model: Qwen3-4B-Instruct-2507-GGUF, tags: [finance], ctxSize: 8192, hostKind: w7900}
```

### Without l8s install

1. **Make the registry's CA** and a certificate for the K3s server's address or name, on a computer of your own. Keep `ca.key` there, off the cluster, to sign the next certificate within 825 days.

   ```bash
   server=server.example.lan
   name=DNS:$server  # for an IP address: name=IP:$server
   openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 -subj "/CN=Lemonnetes registry CA" -keyout ca.key -out ca.crt
   openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$server" -keyout tls.key -out tls.csr
   printf 'subjectAltName=%s,DNS:l8s-registry.lemonade.svc\nextendedKeyUsage=serverAuth\n' "$name" > tls.ext
   openssl x509 -req -in tls.csr -CA ca.crt -CAkey ca.key -days 825 -extfile tls.ext -out tls.crt
   ```

2. **Name the registry** on the K3s server, before installing K3s, and copy `ca.crt` there. With `mirrors`, hosts pull from each other before zot:

   ```bash
   server=server.example.lan
   sudo install -D -m 644 ca.crt /etc/rancher/k3s/l8s-registry-ca.crt
   sudo tee /etc/rancher/k3s/registries.yaml >/dev/null <<EOF
   mirrors:
     "*":
     "$server:30050":
   configs:
     "$server:30050":
       tls:
         ca_file: /etc/rancher/k3s/l8s-registry-ca.crt
   EOF
   ```

3. **Install K3s and AMD's GPU device plugin** on the K3s server. Pick each node's name now, here and in step 4: renaming means reinstalling K3s on that host. The block writes K3s's config with `l8s install`'s [hardening](../security.md#the-clusters-own-hardening), then downloads and checks the installer and the chart. The cluster's networks are in 198.18.0.0/15 ([why](../design.md#distributions-networkpolicy-and-windows)), and K3s can't move a running cluster's, so first remove a K3s server on other networks with `sudo k3s-uninstall.sh`, which removes all it runs:

   ```bash
   server=server.example.lan
   node=host-1
   printf '%s\n' vm.panic_on_oom=0 vm.overcommit_memory=1 kernel.panic=10 kernel.panic_on_oops=1 kernel.keys.root_maxkeys=1000000 kernel.keys.root_maxbytes=25000000 | sudo install -D -m 644 /dev/stdin /etc/sysctl.d/90-kubelet.conf
   sudo sysctl -p /etc/sysctl.d/90-kubelet.conf
   sudo install -d -m 700 /var/lib/rancher/k3s/server /var/lib/rancher/k3s/server/logs
   sudo install -m 600 /dev/stdin /var/lib/rancher/k3s/server/audit.yaml <<EOF
   apiVersion: audit.k8s.io/v1
   kind: Policy
   omitStages: [RequestReceived]
   rules:
     - level: None
       resources:
         - group: coordination.k8s.io
           resources: [leases]
     # The gateway's watches, and their lists every 10 s, of what its RBAC grants it, would fill the log in days; its other reads stay. l8s install names its release's.
     - level: None
       users: ["system:serviceaccount:lemonade:lemonade-gateway"]
       verbs: [list, watch]
       namespaces: ["lemonade", ""]
       resources:
         - group: l8s.lemonade-server.ai
           resources: [users, sessions, models, modeldeployments, tools]
         - group: discovery.k8s.io
           resources: [endpointslices]
         - group: ""
           resources: [nodes]
     - level: Metadata
   EOF
   sudo install -m 600 /dev/stdin /var/lib/rancher/k3s/server/psa.yaml <<EOF
   apiVersion: apiserver.config.k8s.io/v1
   kind: AdmissionConfiguration
   plugins:
     - name: PodSecurity
       configuration:
         apiVersion: pod-security.admission.config.k8s.io/v1
         kind: PodSecurityConfiguration
         defaults:
           enforce: restricted
           enforce-version: latest
           audit: restricted
           audit-version: latest
           warn: restricted
           warn-version: latest
         exemptions:
           namespaces: [kube-system]
     - name: EventRateLimit
       configuration:
         apiVersion: eventratelimit.admission.k8s.io/v1alpha1
         kind: Configuration
         limits:
           - type: Server
             qps: 5000
             burst: 20000
   EOF
   sudo tee /etc/rancher/k3s/config.yaml >/dev/null <<EOF
   node-name: $node
   tls-san: [$server]
   disable: [traefik]
   embedded-registry: true
   flannel-backend: wireguard-native
   secrets-encryption: true
   protect-kernel-defaults: true
   kubelet-arg:
     - pod-max-pids=4096
     - seccomp-default=true
     - tls-cipher-suites=TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305,TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305
   kube-apiserver-arg:
     - enable-admission-plugins=NodeRestriction,EventRateLimit,DenyServiceExternalIPs
     - admission-control-config-file=/var/lib/rancher/k3s/server/psa.yaml
     - audit-policy-file=/var/lib/rancher/k3s/server/audit.yaml
     - audit-log-path=/var/lib/rancher/k3s/server/logs/audit.log
     - audit-log-maxage=14
     - audit-log-maxbackup=22
     - audit-log-maxsize=100
     - service-account-extend-token-expiration=false
   kube-controller-manager-arg: [terminated-pod-gc-threshold=100]
   cluster-cidr: 198.18.0.0/16
   service-cidr: 198.19.0.0/17
   cluster-dns: 198.19.0.10
   EOF
   curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o k3s-install.sh https://raw.githubusercontent.com/k3s-io/k3s/v1.37.2+k3s1/install.sh
   curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/ROCm/k8s-device-plugin/releases/download/amd-gpu-helm-0.22.0/amd-gpu-0.22.0.tgz
   echo "ed01f89fd977bf20ac1516bbebf8370bf3ddbaa55dac8aba610956a4c78cc00b  k3s-install.sh" | sha256sum -c
   echo "791ada88f09b5159ad89f2c006b61079d075d020f924cafd5fe3e31712232695  amd-gpu-0.22.0.tgz" | sha256sum -c
   ```

   If both checks print `OK`, install. The label keeps K3s's load balancer from publishing the gateway on every host:

   ```bash
   INSTALL_K3S_VERSION=v1.37.2+k3s1 sh k3s-install.sh
   mkdir -p -m 700 ~/.config/l8s
   sudo cat /etc/rancher/k3s/k3s.yaml | install -m 600 /dev/stdin ~/.config/l8s/kubeconfig
   export KUBECONFIG=~/.config/l8s/kubeconfig
   kubectl wait --for=create node/"$node" --timeout=2m
   kubectl label node "$node" svccontroller.k3s.cattle.io/enablelb=true
   tag=1.31.0.9@sha256:26212c665aab415019cfca7a7f1a5c495a306c1e1e03c88f67dfcfda8e81b6e5
   helm upgrade --install amd-gpu amd-gpu-0.22.0.tgz --namespace kube-system --set dp.image.tag=$tag
   ```

   Set the server's GPU isolation, as [Before you start](#before-you-start) says.

4. **Join the other hosts.** On the K3s server, make a join token, readable only by you, since it joins any host for 30 minutes:

   ```bash
   (umask 077; l8s node token > join-token)
   ```

   Copy `join-token` to each host, and join it by its node name (`--dry-run` prints each step first):

   ```bash
   l8s join --name host-2 --token-file join-token
   ```

   It writes step 2's files, opens ufw if it's on, installs K3s at the server's version, and reports the host's hardware for step 5: `kubectl get node host-2 -o jsonpath='{.metadata.annotations.l8s\.lemonade-server\.ai/hardware}'`. Then delete `join-token` from each host.

5. **Write the kinds of host** into values, such as `hosts.yaml`. A kind names a backend, a `rocm` kind its GPU family, and its hosts' devices and render group, which they must share:

   ```yaml
   node: host-1  # the K3s server's node, where the gateway, zot, and the download Job run
   registry:
     address: server.example.lan:30050
     clients: [192.168.1.0/24]  # the hosts' addresses
   zot:
     enabled: true
     affinity:  # by the Node's name, since a host's kubelet may set its own kubernetes.io/hostname label
       nodeAffinity:
         requiredDuringSchedulingIgnoredDuringExecution:
           nodeSelectorTerms:
             - matchFields: [{key: metadata.name, operator: In, values: [host-1]}]
   hostKinds:
     radeon-780m:
       backend: vulkan
       devices: {amd.com/gpu: 1}
       deviceGroups: [992]  # its hosts' render group: getent group render | cut -d: -f3
       gpuMemoryMiB: 64042  # as l8s join reports it: models.md, Size engines
     w7900:
       backend: rocm
       family: gfx1100
       devices: {amd.com/gpu: 1}
       deviceGroups: [993]
       gpuMemoryMiB: 49136
   models: [Qwen3-4B-Instruct-2507-GGUF]
   engines:
     - {name: qwen, model: Qwen3-4B-Instruct-2507-GGUF, tags: [], ctxSize: 8192}
     - {name: qwen-finance, model: Qwen3-4B-Instruct-2507-GGUF, tags: [finance], ctxSize: 8192, hostKind: w7900}
   ```

   **Label each host** with its kind, and each tag whose data its owner may see. A host can't set these labels on its own Node, and a tag label not set to `true` trusts it for nothing. Here, `qwen` runs on both hosts, and `qwen-finance` on `host-3` alone:

   ```bash
   kubectl label node host-2 node-restriction.kubernetes.io/l8s-host-kind=radeon-780m
   kubectl label node host-3 node-restriction.kubernetes.io/l8s-host-kind=w7900 node-restriction.kubernetes.io/l8s-tag-finance=true
   ```

6. **Install the chart.** Copy `tls.crt`, `tls.key`, and `ca.crt` to the K3s server, and delete `tls.key` and `tls.csr` from your computer. On the server, put them in a Secret, delete `tls.key` there too, and install. Anyone in `registry.clients` can then pull from zot:

   ```bash
   kubectl create namespace lemonade
   kubectl label namespace lemonade pod-security.kubernetes.io/enforce=restricted
   kubectl -n lemonade create secret generic l8s-registry-tls --from-file=tls.crt --from-file=tls.key --from-file=ca.crt
   rm tls.key
   helm install lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha.1 --namespace lemonade -f hosts.yaml --timeout 30m
   ```

## On a shared machine, hang rather than reboot on a kernel panic

Every kubelet makes a kernel panic or oops reboot the host ([why](../security.md#the-clusters-own-hardening)). Where that would cut off the machine's other users, make a panic hang the host instead:

1. On the K3s server, install with `l8s install --no-panic-reboot`, which adds a unit that sets both settings back to 0 once K3s's kubelet has set them. [Without l8s install](#without-l8s-install), leave out step 3's `printf` and `sysctl` lines and `protect-kernel-defaults: true`, and add the unit yourself before installing K3s:

   ```bash
   sudo tee /etc/systemd/system/l8s-no-panic-reboot.service >/dev/null <<'EOF'
   [Unit]
   Description=Hang rather than reboot on a kernel panic, after k3s's kubelet sets it to reboot
   After=k3s.service
   PartOf=k3s.service

   [Service]
   Type=oneshot
   TimeoutStartSec=11min
   SuccessExitStatus=SIGTERM
   ExecStart=/bin/sh -c 'z() { sysctl -qw kernel.panic=0 kernel.panic_on_oops=0; }; z; for i in $$(seq 600); do if [ "$$(cat /proc/sys/kernel/panic)$$(cat /proc/sys/kernel/panic_on_oops)" != 00 ]; then sleep 2; z; exit; fi; sleep 1; done'

   [Install]
   WantedBy=k3s.service
   EOF
   sudo systemctl enable l8s-no-panic-reboot.service
   ```

2. Add each other host with `l8s node add`, and add `--no-panic-reboot` to the `l8s join` it prints.

**To undo,** rerun `l8s install` on one host, or `l8s join`, without the flag. On a server with several hosts, or set up without `l8s install`, run `sudo systemctl disable --now l8s-no-panic-reboot.service` and `sudo rm /etc/systemd/system/l8s-no-panic-reboot.service`, and without `l8s install`, put step 3's lines back before K3s next starts.

## Keep Docker's networks off clients' addresses

If a VPN or Wi-Fi hands a laptop an address in Docker's default networks, 172.17.0.0/12 or 192.168.0.0/16, the host sends the laptop's replies, SSH's included, into Docker. Move Docker's networks to 198.19.128.0/17 in `/etc/docker/daemon.json`:

```json
{
  "bip": "198.19.255.1/24",
  "default-address-pools": [{"base": "198.19.128.0/17", "size": 24}]
}
```

`sudo systemctl restart docker` applies it, stopping running containers. Networks made before keep their subnets until removed.

## Name GPUs by product

AMD's device plugin offers every GPU as `amd.com/gpu`. From image 1.31.0.12, it can name each by product, such as `amd.com/gpu-pro-w7900`, for a kind's `devices` to name. The amd-gpu chart 0.22.0 can't pass the flag ([ROCm/k8s-device-plugin issue 122](https://github.com/ROCm/k8s-device-plugin/issues/122)), so run the newer image and patch the flag into its DaemonSet. Save this as `product-names.yaml`:

```yaml
- op: add
  path: /spec/template/spec/containers/0/command
  value: ["./k8s-device-plugin"]
- op: add
  path: /spec/template/spec/containers/0/args
  value: ["-logtostderr=true", "-stderrthreshold=INFO", "-resource_naming_strategy=product"]
```

```bash
tag=1.31.0.12@sha256:6437c74f6566e5d11c20c42369fca7194315943aea91f7bd6c98de1b19caf117
helm upgrade amd-gpu amd-gpu-0.22.0.tgz --namespace kube-system --reuse-values --set dp.image.tag=$tag
kubectl -n kube-system patch daemonset amd-gpu-device-plugin-daemonset --type=json --patch-file product-names.yaml
```

Every later `helm upgrade` of amd-gpu drops the patch; patch it again, or a Lemonade whose `devices` name a product can't schedule.

## Upgrade

Upgrade with `l8s` or the Helm CLI, since the chart reads hosts, passwords, and builds from the cluster. It refuses to render for GitOps tools such as Argo CD; `renderWithoutCluster=true` renders without hosts, for checks only.

**First, apply the new version's custom resource definitions.** The chart refuses to upgrade until you do:

```bash
helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha.1 | kubectl apply --server-side --force-conflicts --field-manager=helm -f -
```

**Then upgrade.** The chart refuses two upgrades whose Jobs would run before their passwords exist: one that builds for ROCm from a release before the ROCm build Jobs' own registry password, and one with hosts from a release before the download Job's own registry password. Uninstall such a release with `helm -n lemonade uninstall lemonade`, which keeps the custom resource definitions and both volumes, then install as above.

It also refuses a release whose registry is on port 30500, the chart's default before 30050, until its values keep the hosts' port. Add this to the values file you upgrade with, through `l8s install --values` or Helm's `-f`:

```yaml
zot:
  service:
    nodePort: 30500
```

Every kind in `hostKinds` now names its own `backend`, rather than take the top-level one. Until each does, the chart refuses with `at '/hostKinds/w7900': missing property 'backend'` (Helm 3: `hostKinds.w7900: backend is required`), so add `backend` to each kind in that values file.

**Good to know:**

- **Static pods:** the chart refuses an upgrade while a host's static pod mirrored before its policy remains; Helm lists each to delete.
- **Settings:** a host's Lemonade starts from values at every pod start, so set settings in values ([Change a setting](lemonade-on-kubernetes.md#change-a-setting)).

## Repair a host's copy of a model

If a host's engines stay `NotRegistered`, and `kubectl -n lemonade logs deploy/lemonade-<node> -c register` says "differs from its pins", pull its copy again:

1. Scale the Deployment `lemonade-<node>` to 0.
2. On the host, run `sudo k3s crictl rmi <image>`, with the image `kubectl -n lemonade describe pod` names.
3. A few seconds later, once containerd has removed it, scale back to 1.
