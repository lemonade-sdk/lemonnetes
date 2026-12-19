# Run it on several hosts

Several hosts form one K3s cluster behind one gateway. Each runs its own Lemonade, pulling models and engine builds as images from other hosts or from [zot](https://zotregistry.dev), a registry on the K3s server ([how it works](../design.md#several-hosts)). `l8s node add` on the K3s server adds a host: it prints the `l8s join` to run there, then labels the host's kind, from the hardware it reports, and each tag a cluster admin trusts it for. Hosts reach each other over the LAN, through K3s's WireGuard; [Lemonade Nexus](https://github.com/lemonade-sdk/lemonade-nexus), a self-hosted mesh VPN also from lemonade-sdk, is a separate project that Lemonnetes doesn't use.

**Join only hosts whose owners you'd trust with every label.** Every host's Lemonade takes the same two keys, so root on any joined host holds the keys to every host's Lemonade, kept from the others' only by NetworkPolicy: treat it as reaching every label served anywhere. A key per trust group is on the [roadmap](../../ROADMAP.md#several-hosts).

- **Requirements:** K3s v1.37.2, which CI tests, on IPv4. Every host needs `curl`, the CLI, as in the README's [Try it](../../README.md#try-it), and WireGuard in its kernel, as in Linux 5.6 and later, and the K3s server also Helm. Between the hosts, open TCP ports 6443 (the API server, and on every host the embedded registry), 10250 (the kubelet), 5001 (the embedded registry), and 30500 (zot), and UDP port 51820 (WireGuard, which encrypts what crosses the LAN, prompts included). With ufw on, also let in the pods' and Services' networks, 198.18.0.0/16 and 198.19.0.0/17, as [K3s's requirements](https://docs.k3s.io/installation/requirements) say. `l8s join` lets in those networks, and the ports but 30500 from the LAN it shares with the K3s server, on each host it joins.
- **Clocks that agree:** sync every host's clock through NTP, or a time server on one host, such as chrony with `local stratum 10`, which `l8s join --time-server` points the others' timesyncd at. Logs and the dashboard compare times across hosts, and the join token lasts 30 minutes.
- **Models and backends:** hosts serve models from Hugging Face on x86-64 hosts, as CI runs them; every host shares the server's architecture, and Arm hosts are untested: `llamacpp` ones, for chat, embeddings, and reranking, and `whispercpp`, `kokoro`, and `sd-cpp` ones, for transcription, speech, and images. Each host runs them on its kind's backend, `vulkan`, `cpu`, or `rocm`, so a model can't set its own in `recipeOptions`. The download Job installs Vulkan and CPU builds on the K3s server. A `<backend>_bin` in `settings.llamacpp`, `settings.whispercpp`, `settings.sdcpp`, or `settings.kokoro` names its build's image: a release, such as llama.cpp's `b6500`, or `builtin`, not `latest` or a path. CI serves every recipe but `sd-cpp` across hosts, on the CPU.
- **ROCm builds:** a ROCm build carries ROCm's runtime for one GPU family, so each `rocm` kind names its family, such as `gfx1100` for a Radeon Pro W7900. When no host of a family runs every build its engines need for this Lemonade version, about once per upgrade, a Job builds them from Lemonade's stable ROCm channel (`rocm_channel`) on the family's first host by Node name, stopping its Lemonade and taking about 26 GB of its disk for llama.cpp's build and runtime. If values name the wrong family, the Job stops and names the right one. The Job holds a password that writes every family's ROCm builds, which every ROCm host runs, so trust the first host of each family, by Node name, with every tag a ROCm host serves. As one image, `gfx1100`'s 13.1 GB llama.cpp build and runtime took 129 s to first reach each ROCm host over 1 GbE ([findings](../findings.md#9-what-does-serving-from-several-hosts-take)); whisper.cpp's and stable-diffusion.cpp's ROCm builds aren't tested on hosts.
- **zot's disk:** zot keeps, per model repository and build, the images the current release uses and the last two pushed, for a rollback. It deletes the rest within about two hours. Its volume, `zot.pvc.storage`, 200 Gi, holds at most three of each GPU family's llama.cpp build and runtime and three revisions of each model; give it more for other recipes' ROCm builds. A rollback past those downloads and builds again.
- **GPU isolation:** `l8s install` and `l8s join` run each host's GPU processes one at a time ([why](lemonade-on-kubernetes.md#requirements)). On a host set up otherwise, write `ACTION=="add|bind", SUBSYSTEM=="pci", DRIVER=="amdgpu", TEST=="enforce_isolation", TEST=="run_cleaner_shader", PROGRAM=="/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation", ATTR{enforce_isolation}="%c"` to `/etc/udev/rules.d/90-gpu-isolation.rules`, and run `for d in /sys/class/drm/card*/device; do [ -e "$d/run_cleaner_shader" ] && [ -e "$d/enforce_isolation" ] || continue; v=$(sed s/[0-3]/1/g "$d/enforce_isolation"); echo "$v" | sudo tee "$d/enforce_isolation"; done`. Until then, its Lemonade, if given a GPU, won't start engines of more than one label, and its log names these commands. A GPU without the cleaner shader, `run_cleaner_shader` beside `enforce_isolation`, needs a newer kernel or GPU firmware, or engines of one label on its host.
- **One GPU family per ROCm host:** AMD's device plugin offers every GPU as `amd.com/gpu`. On a host with two families, Lemonade's pod may get the wrong one, and stops before Lemonade starts, naming the family. Turn the other GPU off in firmware, or [name GPUs by product](#name-gpus-by-product).
- **Keys stay on the K3s server:** the chart runs pods that hold people's keys there, in namespaces `l8s connect` labels and those labeled `l8s.lemonade-server.ai/on-server`, as the agents demo labels Coder's and its workspaces', and [Give keys shared tools](shared-tools.md#turn-tools-on) labels agent-sandbox's, whose controller's token creates pods in every namespace. It pins them by the server's Node name, since a host's kubelet may set its own `kubernetes.io/hostname` label to the server's. Label any other namespace whose pods hold keys, such as with `kubectl label namespace my-app l8s.lemonade-server.ai/on-server=true`. The chart places each pod as it's created, so pods that started before the label, or before your install had several hosts, stay where they are until replaced, such as with `kubectl -n my-app rollout restart deployment`. That host's root could read their keys, so once they're replaced, replace each key, such as with `l8s key rotate --secret my-app/my-key`, and restart them again with the new one. The agents demo's script does both for Coder's and its workspaces'. The chart also keeps K3s's local-path provisioner on the server, since its token creates pods in every namespace; one that started on a host before the install moves with `kubectl -n kube-system rollout restart deploy/local-path-provisioner`, and its helper pods still run where their volumes are. A pod whose volume is bound to another host, as local-path binds one, can't move until its data does.
- **Windows:** `l8s join` joins only Linux hosts; Windows nodes are [issue 82](https://github.com/lemonade-sdk/lemonnetes/issues/82).
- **Keys stay on the K3s server:** the chart runs pods that hold people's keys there, in namespaces `l8s connect` labels and those labeled `l8s.lemonade-server.ai/on-server`, as the agents demo labels Coder's and its workspaces'. Label any other namespace whose pods hold keys, such as with `kubectl label namespace my-app l8s.lemonade-server.ai/on-server=true`, before its pods start. A pod whose volume is already on another host, such as a workspace's home folder or the agents demo's PostgreSQL, stays `Pending` at its next start, until its volume is on the server; [the agents playbook](agents-with-coder.md#troubleshooting) gives a workspace a new one.

## Set up the hosts

1. On the K3s server, install as the README's [Try it](../../README.md#try-it) does, with `l8s install`. It serves on that host alone, and sets it up for hosts that join later: before K3s starts, it makes the registry's CA, whose key it keeps in `~/.config/l8s`, off the cluster, and adds its entries to K3s's `registries.yaml`, naming the registry at the host's address on its default route, or at `--registry-host`, a name or address every host reaches. Entries already in the file stay; l8s keeps a copy of the file as it was in `registries.yaml.before-l8s`, and records the entries it wrote in `registries.l8s.json`, beside it. Since others' entries may hold a registry's password, only root may read a file with them, or its copy, and l8s reads them through sudo. `l8s join` does the same on each host.

2. Add each host on the K3s server, naming it, and each tag whose data its owner may see:

   ```bash
   l8s node add host-2 --trust finance
   ```

   It prints a command for `host-2`: run it there, as a user who may sudo. It joins `host-2` as `l8s join` does, with a token that works for 30 minutes and for that name alone: K3s's agent at the server's version, the registry's files, K3s's networks and ports through ufw if it's on, and a report of the host's hardware on its own Node. `l8s node add` waits for `host-2` to register, through that token, then trusts it for `finance`, labels its kind, made from its report, and serves on it. For a host with a GPU, it first installs AMD's device plugin if the cluster runs none, as after `l8s install --cpu`, and waits up to 3 minutes for the plugin to offer the GPU. Hosts of the same hardware share a kind, named for its GPU's product or family.

   A host's report, which its root can write, decides only its kind, and so which untagged engines it serves, and how big. Only `l8s node add` and `l8s node trust` trust a host for a tag, by labels under `node-restriction.kubernetes.io/`, which K3s's NodeRestriction keeps a host from setting on its own Node. A host that joins any other way, such as under another name with someone's token, isn't admitted, so it serves nothing, and `l8s install` and `l8s status` name it. Whoever holds a token can still claim its name before its host does, so keep the token as secret as a password.

   On a server that serves alone, `l8s node add` first switches it to several hosts, before it prints the command, so the guards that keep keys on the server are on before any host joins. It takes two upgrades: the first runs the registry, zot, on the server; the second labels the server a host too, and its download Job packs the server's models into zot while its Lemonade serves, before Helm replaces that Lemonade with its host's own, which mounts them from zot. Models, keys, and Users stay, and the server stays trusted for the tags of the engines it served alone, so it serves them still. Requests pause twice: while the first upgrade restarts the server's Lemonade, as every one-host upgrade does, and while its host's Lemonade loads its models; on a ROCm server, the first pause lasts through its build. In one test on a CPU, requests failed for 21 s, and then one got no answer for 120 s ([findings](../findings.md#on-the-strix-halos-cpu-switching-a-host-that-served-alone-to-several-took-124-s-requests-failed-for-21-s-and-one-got-no-answer-for-120-s)). Hosts added later, and removed, pause nothing.

   To have no pause at all, install with `l8s install --several-hosts`, which serves as the first of several hosts from the start. It costs a second copy of the models, in the registry; the registry's memory; its port, 30500, open to the LAN; and a certificate that lasts 825 days, after which you sign a new one with the CA in `~/.config/l8s`. On a server that already serves alone, `l8s install --several-hosts` switches it now, with the two pauses: it says so and asks first, or with `--yes`, doesn't.

3. To issue keys, a cluster admin acts as a member of `l8s:operators` ([Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) step 4):

   ```bash
   export L8S_AS=$USER L8S_AS_GROUPS=l8s:operators
   ```

   `l8s status` shows each host's engines, and `l8s logs lemonade --host <node>` prints that host's Lemonade log. Keys and apps work as in the README's [Try it](../../README.md#try-it), at the K3s server's address.

   After each install and upgrade, check zot holds each served model's images:

   ```bash
   kubectl -n lemonade get l8smodel
   ```

   `Available` is `True` with reason `InRegistry`, or `False` with reason `NotInRegistry` and a message naming the missing images.

## Add a host, or stop trusting one

- **Add a host:** `l8s node add`, as step 2 says.
- **Trust a host for another tag:** `l8s node trust host-2 legal`, which upgrades to place that tag's engines there.
- **Stop trusting a host for a tag:** `l8s node untrust host-2 finance`. The gateway stops sending that tag's requests to the host at once, and withholds the answers it hasn't yet streamed from there, since control checks the labels at each decision; the upgrade then removes those engines.
- **Remove a host:** `l8s node remove host-2`, which stops sending it requests at once, then upgrades, removing its Lemonade. Then take it out of the cluster with `sudo /usr/local/bin/k3s-agent-uninstall.sh` on it, and `kubectl delete node host-2` on the server. Removing the last host leaves the server serving as several hosts, with one.
- **A host that joined with `l8s node token`:** `l8s node admit host-2` admits it, gives it a kind of its hardware, and serves untagged engines on it; trust it with `l8s node trust`. On a server that serves alone, `l8s node token`, like `l8s node add`, first switches it to several hosts.

## Override with values

`l8s install --values` takes Helm values over what l8s makes: `hostKinds`, such as a `rocm` kind, which names its GPU family, or hardware a host's report doesn't fit; `registry.address` and `registry.clients`; `zot`; and `node`. l8s gives a host a kind of yours when its hardware matches one, and names its own kinds apart from yours. Each engine runs on every host trusted for all its tags, and with `hostKind`, only on that kind's hosts:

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

Label a host of a kind of your own with `kubectl label node host-3 node-restriction.kubernetes.io/l8s-host-kind=w7900` before it serves; l8s makes no kind for a host already labeled one.

### Without l8s install

To set up K3s and the chart yourself, as with Helm alone:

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

   Set the server's GPU isolation as the requirements' **GPU isolation** says.

4. On the K3s server, make a join token. It holds K3s's token, which joins any host for 30 minutes, so only you may read it:

   ```bash
   (umask 077; l8s node token > join-token)
   ```

   Copy `join-token` to each other host, such as with `scp`, and join it with its node name. `--dry-run` prints each step first:

   ```bash
   l8s join --name host-2 --token-file join-token
   ```

   It writes step 2's files and K3s's token, lets K3s's networks and ports through ufw if it's on, installs K3s at the server's version, waits up to 10 minutes for its Node to register, and reports the host's hardware on it, which a plain `l8s install` makes kinds of; for step 5, `kubectl get node host-2 -o jsonpath='{.metadata.annotations.l8s\.lemonade-server\.ai/hardware}'` shows its render group and GPU memory. Once the hosts have joined, delete `join-token` from each.

5. Write the kinds of host into values, such as `hosts.yaml`. A kind names a backend, a `rocm` kind its GPU family, and the devices and groups of its hosts' Lemonade, so its hosts share a render group. Each engine runs on every host trusted for all its tags, and with `hostKind`, only on that kind's hosts:

   ```yaml
   node: host-1  # the K3s server's node, where the gateway, zot, and the download Job run
   registry:
     address: server.example.lan:30500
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
       backend: vulkan  # by default, the top-level backend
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

   Then label each host with its kind, and with each tag whose data its owner may see. Here, `qwen` runs on both hosts, and `qwen-finance` on `host-3` alone:

   ```bash
   kubectl label node host-2 node-restriction.kubernetes.io/l8s-host-kind=radeon-780m
   kubectl label node host-3 node-restriction.kubernetes.io/l8s-host-kind=w7900 node-restriction.kubernetes.io/l8s-tag-finance=true
   ```

   A host can't set or change labels under `node-restriction.kubernetes.io/` on its own Node, since K3s's NodeRestriction refuses them. A label not set to `true` trusts the host for nothing.

6. Copy `tls.crt`, `tls.key`, and `ca.crt` to the K3s server. On your computer, delete `tls.key` and `tls.csr`. On the K3s server, give zot its key and certificate in a Secret, delete `tls.key` there too, and install the chart:

   ```bash
   kubectl create namespace lemonade
   kubectl label namespace lemonade pod-security.kubernetes.io/enforce=restricted
   kubectl -n lemonade create secret generic l8s-registry-tls --from-file=tls.crt --from-file=tls.key --from-file=ca.crt
   rm tls.key
   helm install lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --namespace lemonade -f hosts.yaml --timeout 30m
   ```

   Anyone in `registry.clients` can pull from zot.

## On a shared machine, hang rather than reboot on a kernel panic

Every kubelet sets `kernel.panic=10` and `kernel.panic_on_oops=1` as it starts, so a kernel panic or oops reboots the host ([why](../security.md#the-clusters-own-hardening)). Where a reboot would cut off the machine's other users, keep a panic hanging the host instead:

1. On the K3s server, install with `l8s install --no-panic-reboot`, which adds a unit that sets the two to 0 once K3s's kubelet has set them, at each start of K3s. [Without l8s install](#without-l8s-install), in its step 3, leave out the `printf` and `sysctl` lines and `protect-kernel-defaults: true`, and before installing K3s, add the unit yourself:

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

2. Add each other host with `l8s node add`, and add `--no-panic-reboot` to the `l8s join` it prints, which writes the same unit for `k3s-agent`.

`l8s install --no-panic-reboot` does the same on one host. `l8s install` on one host, or `l8s join`, without it removes the unit again; on a server with several hosts, `l8s install` alone leaves K3s as it is. There, and on a server set up without `l8s install`, remove it with `sudo systemctl disable --now l8s-no-panic-reboot.service` and `sudo rm /etc/systemd/system/l8s-no-panic-reboot.service`, and without `l8s install`, put step 3's lines back before K3s next starts.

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

From its image 1.31.0.12, AMD's device plugin names each GPU by product in place of `amd.com/gpu`, with `-resource_naming_strategy=product`. On a host with both, it named a Radeon Pro W7900 `amd.com/gpu-pro-w7900`, and a Radeon 780M `amd.com/gpu-780m`. A kind's `devices` can then name one.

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

## Upgrade

Install and upgrade several hosts with the Helm CLI or `l8s`, which let the chart read the hosts' labels, the registry's push passwords, made once, and which ROCm families are built, from the cluster. GitOps tools such as Argo CD render without the cluster, as `helm template` does, so the chart refuses to render for them, since it would find no host; `renderWithoutCluster=true` renders without hosts, for checks only.

Apply each new version's custom resource definitions before its upgrade. An older ModelDeployment definition would drop the field control reads to check each engine's host labels, so the chart refuses to upgrade until it's applied:

```bash
helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl apply --server-side --force-conflicts --field-manager=helm -f -
```

The chart refuses an upgrade that builds for ROCm from a release before the ROCm build Jobs' own registry password, and an upgrade with hosts from a release that gave `registry.existingSecret`, before the download Job's own, since those Jobs run before the upgrade creates their passwords. Uninstall that release with `helm -n lemonade uninstall lemonade`, which keeps the custom resource definitions, the models' volume, `lemonade-models`, and zot's, then install as above.

The chart's policy refuses a host's static pod in its namespaces only as its kubelet creates the pod's mirror, so a mirror from before the policy stays, with the labels NetworkPolicy trusts. Helm then lists each to delete; once the policy is installed, the kubelet can't create it again, and the chart refuses an upgrade until it's gone.

A host's Lemonade starts from values at every pod start, so a setting changed through Lemonade lasts until its pod restarts. Set settings in values ([Change a setting](lemonade-on-kubernetes.md#change-a-setting)).

## Repair a host's copy of a model

If a host's engines stay unready with the reason `NotRegistered`, and `kubectl -n lemonade logs deploy/lemonade-<node> -c register` says "differs from its pins", its copy is damaged:

1. Scale the Deployment `lemonade-<node>` to 0.
2. On the host, run `sudo k3s crictl rmi <image>`, with the image `kubectl -n lemonade describe pod` names.
3. A few seconds later, once containerd has removed it, scale back to 1. The host pulls it again.
