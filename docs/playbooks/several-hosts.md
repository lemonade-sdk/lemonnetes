# Run it on several hosts

Several hosts form one K3s cluster behind one gateway. Each runs its own Lemonade, pulling models and a llama.cpp build as images from other hosts or from [zot](https://zotregistry.dev), a registry on the K3s server ([how it works](../design.md#several-hosts)). Hosts reach each other over the LAN, through K3s's WireGuard; [Lemonade Nexus](https://github.com/lemonade-sdk/lemonade-nexus), a self-hosted mesh VPN also from lemonade-sdk, is a separate project that Lemonnetes doesn't use.

**Join only hosts whose owners you'd trust with every label.** Every host's Lemonade takes the same two keys, so root on any joined host holds the keys to every host's Lemonade, kept from the others' only by NetworkPolicy: treat it as reaching every label served anywhere. A key per trust group is on the [roadmap](../../ROADMAP.md#several-hosts).

- **Requirements:** K3s v1.37.2, which CI tests, on IPv4. Every host needs `curl`, the CLI, as in the README's [Try it](../../README.md#try-it), and WireGuard in its kernel, as in Linux 5.6 and later, and the K3s server also Helm. Between the hosts, open TCP ports 6443 (the API server, and on every host the embedded registry), 10250 (the kubelet), 5001 (the embedded registry), and 30500 (zot), and UDP port 51820 (WireGuard, which encrypts what crosses the LAN, prompts included). With ufw on, also let in the pods' and Services' networks, 198.18.0.0/16 and 198.19.0.0/17, as [K3s's requirements](https://docs.k3s.io/installation/requirements) say. `l8s join` lets in those networks, and the ports but 30500 from the LAN it shares with the K3s server, on each host it joins.
- **Clocks that agree:** sync every host's clock through NTP, or a time server on one host, such as chrony with `local stratum 10`, which `l8s join --time-server` points the others' timesyncd at. Logs and the dashboard compare times across hosts, and the join token lasts 30 minutes.
- **Models and backends:** hosts serve only `llamacpp` models from Hugging Face, for chat, embeddings, and reranking, with the `vulkan`, `cpu`, or `rocm` backend, on x86-64 hosts, the one architecture Lemonade's image has. The download Job installs Vulkan and CPU builds on the K3s server. `settings.llamacpp.<backend>_bin` names the build's image: a llama.cpp release, such as `b6500`, or `builtin`, not `latest` or a path.
- **ROCm builds:** a ROCm build carries ROCm's runtime for one GPU family, so each `rocm` host names its family, such as `gfx1100` for a Radeon Pro W7900. When no host of a family runs the build for this Lemonade version, about once per upgrade, a Job builds it from Lemonade's stable ROCm channel (`rocm_channel`) on the family's first host, stopping its Lemonade and taking about 26 GB of its disk. If values name the wrong family, the Job stops and names the right one. The 13.1 GB `gfx1100` image's first pull to each ROCm host took 129 s over 1 GbE ([findings](../findings.md#9-what-does-serving-from-several-hosts-take)).
- **zot's disk:** zot keeps, per model repository and build, the images the current release uses and the last two pushed, for a rollback. It deletes the rest within about two hours. Its volume, `zot.pvc.storage`, 200 Gi, holds at most three builds per GPU family and three revisions of each model. A rollback past those downloads and builds again.
- **One GPU family per ROCm host:** AMD's device plugin offers every GPU as `amd.com/gpu`. On a host with two families, Lemonade's pod may get the wrong one, and stops before Lemonade starts, naming the family. Turn the other GPU off in firmware, or [name GPUs by product](#name-gpus-by-product).
- **Windows:** `l8s join` joins only Linux hosts; Windows nodes are [issue 82](https://github.com/lemonade-sdk/lemonnetes/issues/82).
- **Keys stay on the K3s server:** the chart runs pods that hold people's keys there, in namespaces `l8s connect` labels and those labeled `l8s.lemonade-server.ai/on-server`, as the agents demo labels Coder's and its workspaces'. Label any other namespace whose pods hold keys, such as with `kubectl label namespace my-app l8s.lemonade-server.ai/on-server=true`, before its pods start. A pod whose volume is already on another host, such as a workspace's home folder or the agents demo's PostgreSQL, stays `Pending` at its next start, until its volume is on the server; [the agents playbook](agents-with-coder.md#troubleshooting) gives a workspace a new one.

## Set up the hosts

1. On a computer of your own, make the registry's CA, and a certificate for the K3s server's address or a name every host resolves. Keep `ca.key` there, off the cluster, to sign the next certificate before this one expires in 825 days.

   ```bash
   server=server.example.lan
   name=DNS:$server  # for an IP address: name=IP:$server
   openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 -subj "/CN=Lemonnetes registry CA" -keyout ca.key -out ca.crt
   openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$server" -keyout tls.key -out tls.csr
   printf 'subjectAltName=%s,DNS:l8s-registry.lemonade.svc\nextendedKeyUsage=serverAuth\n' "$name" > tls.ext
   openssl x509 -req -in tls.csr -CA ca.crt -CAkey ca.key -days 825 -extfile tls.ext -out tls.crt
   ```

2. On the K3s server, before installing K3s, copy `ca.crt` and name the registry; `l8s join` writes the same on each other host. The `mirrors` entries let each host pull from the others before zot:

   ```bash
   server=server.example.lan
   sudo install -D -m 644 ca.crt /etc/rancher/k3s/l8s-registry-ca.crt
   sudo tee /etc/rancher/k3s/registries.yaml >/dev/null <<EOF
   mirrors:
     "*":
     "$server:30500":
   configs:
     "$server:30500":
       tls:
         ca_file: /etc/rancher/k3s/l8s-registry-ca.crt
   EOF
   ```

3. On the K3s server, install K3s and AMD's GPU device plugin for every host. Choose each node's name now, here and in step 4: K3s ties an agent's certificates to it, so changing it later means reinstalling K3s on that host.

   Write its config file, with the server's name in K3s's certificate, so clients reach it by name, and the hardening `l8s install` gives K3s ([what](../security.md#the-clusters-own-hardening)): the kernel settings the kubelet checks, the API server's audit policy, and its admission configuration. Then download and check the installer and the chart. The other hosts take its networks, in 198.18.0.0/15 ([why](../design.md#distributions-networkpolicy-and-windows)). K3s can't move a cluster's networks, so a K3s server already running on others needs `sudo k3s-uninstall.sh` first, which removes K3s and all it runs:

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
     - audit-log-maxage=30
     - audit-log-maxbackup=10
     - audit-log-maxsize=100
     - service-account-extend-token-expiration=false
   kube-controller-manager-arg: [terminated-pod-gc-threshold=100]
   cluster-cidr: 198.18.0.0/16
   service-cidr: 198.19.0.0/17
   cluster-dns: 198.19.0.10
   EOF
   curl -fsSL -o k3s-install.sh https://raw.githubusercontent.com/k3s-io/k3s/v1.37.2+k3s1/install.sh
   curl -fsSLO https://github.com/ROCm/k8s-device-plugin/releases/download/amd-gpu-helm-0.22.0/amd-gpu-0.22.0.tgz
   echo "ed01f89fd977bf20ac1516bbebf8370bf3ddbaa55dac8aba610956a4c78cc00b  k3s-install.sh" | sha256sum -c
   echo "791ada88f09b5159ad89f2c006b61079d075d020f924cafd5fe3e31712232695  amd-gpu-0.22.0.tgz" | sha256sum -c
   ```

   If both checks print `OK`, install K3s and the device plugin. The label keeps K3s's load balancer from publishing the gateway's address on every host:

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

4. On the K3s server, make a join token. It holds K3s's token, which joins any host for 30 minutes, so only you may read it:

   ```bash
   (umask 077; l8s node token > join-token)
   ```

   Copy `join-token` to each other host, such as with `scp`, and join it with its node name. `--dry-run` prints each step first:

   ```bash
   l8s join --name host-2 --token-file join-token
   ```

   It writes step 2's files and K3s's token, lets K3s's networks and ports through ufw if it's on, installs K3s at the server's version, and waits up to 10 minutes for its Node to register. With a GPU, it then prints the host's `deviceGroups` and `gpuMemoryMiB` for step 5. On the K3s server, `kubectl get nodes` then lists the host. Once the hosts have joined, delete `join-token` from each.

5. Write the hosts into values, such as `hosts.yaml`. Each engine names its host, and a label on two hosts takes an engine on each:

   ```yaml
   node: host-1  # the K3s server's node, where the gateway, zot, and the download Job run
   registry:
     address: server.example.lan:30500
     clients: [192.168.1.0/24]  # the hosts' addresses
   zot:
     enabled: true
     nodeSelector:
       kubernetes.io/hostname: host-1
   hosts:
     - node: host-2
       backend: vulkan  # by default, the top-level backend
       devices: {amd.com/gpu: 1}
       deviceGroups: [992]  # the host's render group: getent group render | cut -d: -f3
       gpuMemoryMiB: 64042  # as l8s join printed it: models.md, Size engines
     - node: host-3
       backend: rocm
       family: gfx1100
       devices: {amd.com/gpu: 1}
       deviceGroups: [993]
       gpuMemoryMiB: 49136
   models: [Qwen3-4B-Instruct-2507-GGUF]
   engines:
     - {name: qwen-1, model: Qwen3-4B-Instruct-2507-GGUF, tags: [], ctxSize: 8192, host: host-2}
     - {name: qwen-2, model: Qwen3-4B-Instruct-2507-GGUF, tags: [], ctxSize: 8192, host: host-3}
   ```

6. Copy `tls.crt`, `tls.key`, and `ca.crt` to the K3s server. On your computer, delete `tls.key` and `tls.csr`. On the K3s server, give zot its key and certificate in a Secret, delete `tls.key` there too, and install the chart:

   ```bash
   kubectl create namespace lemonade
   kubectl label namespace lemonade pod-security.kubernetes.io/enforce=restricted
   kubectl -n lemonade create secret generic l8s-registry-tls --from-file=tls.crt --from-file=tls.key --from-file=ca.crt
   rm tls.key
   helm install lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --namespace lemonade -f hosts.yaml --timeout 30m
   ```

   Anyone in `registry.clients` can pull from zot.

   To issue keys, a cluster admin acts as a member of `l8s:operators` ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 4):

   ```bash
   export L8S_AS=$USER L8S_AS_GROUPS=l8s:operators
   ```

   `l8s status` shows each host's engines, and `l8s logs lemonade --host <node>` prints that host's Lemonade log. Keys and apps work as in the README's [Try it](../../README.md#try-it), at the K3s server's address.

   After each install and upgrade, check zot holds each served model's images:

   ```bash
   kubectl -n lemonade get l8smodel
   ```

   `Available` is `True` with reason `InRegistry`, or `False` with reason `NotInRegistry` and a message naming the missing images.

## On a shared machine, hang rather than reboot on a kernel panic

Every kubelet sets `kernel.panic=10` and `kernel.panic_on_oops=1` as it starts, so a kernel panic or oops reboots the host ([why](../security.md#the-clusters-own-hardening)). Where a reboot would cut off the machine's other users, keep a panic hanging the host instead:

1. On the K3s server, in [Set up the hosts](#set-up-the-hosts) step 3, leave out the `printf` and `sysctl` lines and `protect-kernel-defaults: true`, and before installing K3s, add a unit that sets the two to 0 once K3s's kubelet has set them, at each start of K3s:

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

2. Join each other host with `l8s join --no-panic-reboot`, which writes the same unit for `k3s-agent`.

`l8s install --no-panic-reboot` does the same on one host, and `l8s install` without it removes the unit again. On the playbook's server, remove it with `sudo systemctl disable --now l8s-no-panic-reboot.service` and `sudo rm /etc/systemd/system/l8s-no-panic-reboot.service`, and put step 3's lines back before K3s next starts.

## Keep Docker's networks off clients' addresses

Docker gives a network made without a subnet, such as a test's, a /16 of 172.17.0.0/12 or a /20 of 192.168.0.0/16. A VPN or Wi-Fi can hand a laptop an address there, and the host then sends that laptop's replies, SSH's included, into the Docker network. On a host with Docker, move its networks to 198.19.128.0/17 in `/etc/docker/daemon.json`:

```json
{
  "bip": "198.19.255.1/24",
  "default-address-pools": [{"base": "198.19.128.0/17", "size": 24}]
}
```

`sudo systemctl restart docker` applies it, stopping running containers. Networks made before keep their subnets until removed.

## Name GPUs by product

From its image 1.31.0.12, AMD's device plugin names each GPU by product in place of `amd.com/gpu`, with `-resource_naming_strategy=product`. On a host with both, it named a Radeon Pro W7900 `amd.com/gpu-pro-w7900`, and a Radeon 780M `amd.com/gpu-780m`. A host's `devices` can then name one.

The amd-gpu chart 0.22.0 from step 3 can't pass the flag ([ROCm/k8s-device-plugin issue 122](https://github.com/ROCm/k8s-device-plugin/issues/122)). So run the newer image, pinned by digest, and patch the flag into its DaemonSet from `product-names.yaml`:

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

Every later `helm upgrade` of amd-gpu drops the patch: every host offers `amd.com/gpu` again, and a Lemonade whose `devices` name a product can't schedule until patched again.

## Upgrade, or move from one host

Install and upgrade several hosts with the Helm CLI or `l8s`, which let the chart read the registry's push password, made once, and which ROCm families are built, from the cluster. GitOps tools, such as Argo CD, render without the cluster, so they don't run several hosts.

The chart refuses an upgrade that adds hosts to a one-host install, since the download Job runs before the registry exists. To move from one host:

1. Uninstall with `helm -n lemonade uninstall lemonade`, which keeps the custom resource definitions and the models' volume, `lemonade-models`.
2. Apply this chart's definitions, which a Model's `Available` condition needs; Helm installs them only on a first install:

   ```bash
   helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl apply --server-side --force-conflicts --field-manager=helm -f -
   ```

3. Install as above.

The chart's policy refuses a host's static pod in its namespaces only as its kubelet creates the pod's mirror, so a mirror from before the policy stays, with the labels NetworkPolicy trusts. Helm then lists each to delete; once the policy is installed, the kubelet can't create it again, and the chart refuses an upgrade until it's gone.

A host's Lemonade starts from values at every pod start, so a setting changed through Lemonade lasts until its pod restarts. Set settings in values ([Change a setting](lemonade-on-kubernetes.md#change-a-setting)).

## Repair a host's copy of a model

If a host's engines stay unready with the reason `NotRegistered`, and `kubectl -n lemonade logs deploy/lemonade-<node> -c register` says "differs from its pins", its copy is damaged:

1. Scale the Deployment `lemonade-<node>` to 0.
2. On the host, run `sudo k3s crictl rmi <image>`, with the image `kubectl -n lemonade describe pod` names.
3. A few seconds later, once containerd has removed it, scale back to 1. The host pulls it again.
