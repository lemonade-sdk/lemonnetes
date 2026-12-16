# Run it on several hosts

Several hosts form one K3s cluster behind one gateway. Each runs its own Lemonade, pulling models and engine builds as images from other hosts or from [zot](https://zotregistry.dev), a registry on the K3s server ([how it works](../design.md#several-hosts)). A cluster admin makes a Node a host with labels: its kind of host, and each tag it may serve.

- **Requirements:** K3s v1.37.2, which CI tests, on IPv4. Every host needs `curl`, the CLI, as in the README's [Try it](../../README.md#try-it), and WireGuard in its kernel, as in Linux 5.6 and later, and the K3s server also Helm. Between the hosts, open TCP ports 6443 (the API server, and on every host the embedded registry), 10250 (the kubelet), 5001 (the embedded registry), and 30500 (zot), and UDP port 51820 (WireGuard, which encrypts what crosses the LAN, prompts included). With ufw on, also let in the pods' and Services' networks, 198.18.0.0/16 and 198.19.0.0/17, as [K3s's requirements](https://docs.k3s.io/installation/requirements) say. `l8s join` lets in those networks, and the ports but 30500 from the LAN it shares with the K3s server, on each host it joins.
- **Clocks that agree:** sync every host's clock through NTP, or a time server on one host, such as chrony with `local stratum 10`, which `l8s join --time-server` points the others' timesyncd at. Logs and the dashboard compare times across hosts, and the join token lasts 30 minutes.
- **Models and backends:** hosts serve models from Hugging Face on the K3s server's CPU architecture: `llamacpp` ones, for chat, embeddings, and reranking, and `whispercpp`, `kokoro`, and `sd-cpp` ones, for transcription, speech, and images. Each host runs them on its kind's backend, `vulkan`, `cpu`, or `rocm`, so a model can't set its own in `recipeOptions`; `whispercpp`, `kokoro`, and `sd-cpp` run on x86-64 hosts only, as Lemonade builds them for Linux. The download Job installs Vulkan and CPU builds on the K3s server. A `<backend>_bin` in `settings.llamacpp`, `settings.whispercpp`, `settings.sdcpp`, or `settings.kokoro` names its build's image: a release, such as llama.cpp's `b6500`, or `builtin`, not `latest` or a path. CI serves every recipe but `sd-cpp` across hosts, on the CPU.
- **ROCm builds:** a ROCm build carries ROCm's runtime for one GPU family, so each `rocm` kind names its family, such as `gfx1100` for a Radeon Pro W7900. When no host of a family runs every build its engines need for this Lemonade version, about once per upgrade, a Job builds them from Lemonade's stable ROCm channel (`rocm_channel`) on the family's first host by Node name, stopping its Lemonade and taking about 26 GB of its disk for llama.cpp's build and runtime. If values name the wrong family, the Job stops and names the right one. The Job holds a password that writes every family's ROCm builds, which every ROCm host runs, so trust the first host of each family, by Node name, with every tag a ROCm host serves. As one image, `gfx1100`'s 13.1 GB llama.cpp build and runtime took 129 s to first reach each ROCm host over 1 GbE ([findings](../findings.md#9-what-does-serving-from-several-hosts-take)); whisper.cpp's and stable-diffusion.cpp's ROCm builds aren't tested on hosts.
- **zot's disk:** zot keeps, per model repository and build, the images the current release uses and the last two pushed, for a rollback. It deletes the rest within about two hours. Its volume, `zot.pvc.storage`, 200 Gi, holds at most three of each GPU family's llama.cpp build and runtime and three revisions of each model; give it more for other recipes' ROCm builds. A rollback past those downloads and builds again.
- **One GPU family per ROCm host:** AMD's device plugin offers every GPU as `amd.com/gpu`. On a host with two families, Lemonade's pod may get the wrong one, and stops before Lemonade starts, naming the family. Turn the other GPU off in firmware, or [name GPUs by product](#name-gpus-by-product).
- **Keys stay on the K3s server:** the chart runs pods that hold people's keys there, in namespaces `l8s connect` labels and those labeled `l8s.lemonade-server.ai/on-server`, as the agents demo labels Coder's and its workspaces', and [Give keys shared tools](shared-tools.md#turn-tools-on) labels agent-sandbox's, whose controller's token creates pods in every namespace. It pins them by the server's Node name, since a host's kubelet may set its own `kubernetes.io/hostname` label to the server's. Label any other namespace whose pods hold keys, such as with `kubectl label namespace my-app l8s.lemonade-server.ai/on-server=true`. The chart places each pod as it's created, so pods that started before the label, or before your install had several hosts, stay where they are until replaced, such as with `kubectl -n my-app rollout restart deployment`. That host's root could read their keys, so once they're replaced, replace each key, such as with `l8s key rotate --secret my-app/my-key`, and restart them again with the new one. The agents demo's script does both for Coder's and its workspaces'. The chart also keeps K3s's local-path provisioner on the server, since its token creates pods in every namespace; one that started on a host before the install moves with `kubectl -n kube-system rollout restart deploy/local-path-provisioner`, and its helper pods still run where their volumes are. A pod whose volume is bound to another host, as local-path binds one, can't move until its data does.
- **Windows:** `l8s join` joins only Linux hosts; Windows nodes are [issue 82](https://github.com/lemonade-sdk/lemonnetes/issues/82).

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

   Write its config file, and download and check the installer and the chart. The other hosts take its networks, in 198.18.0.0/15 ([why](../design.md#distributions-networkpolicy-and-windows)). K3s can't move a cluster's networks, so a K3s server already running on others needs `sudo k3s-uninstall.sh` first, which removes K3s and all it runs:

   ```bash
   node=host-1
   sudo tee /etc/rancher/k3s/config.yaml >/dev/null <<EOF
   node-name: $node
   disable: [traefik]
   embedded-registry: true
   flannel-backend: wireguard-native
   secrets-encryption: true
   kubelet-arg: [pod-max-pids=4096]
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
       gpuMemoryMiB: 64042  # as l8s join printed it: models.md, Size engines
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

## Add a host, or stop trusting one

Helm reads the hosts' labels at each install and upgrade, so after a change to them, apply the chart's custom resource definitions, which Helm installs only on a first install, and upgrade with the values you installed with:

```bash
helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl apply --server-side --force-conflicts --field-manager=helm -f -
helm upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --namespace lemonade -f hosts.yaml --timeout 30m
```

- **Add a host:** join it with step 4, and label it as in step 5. The upgrade starts its Lemonade, which pulls its models and builds.
- **Stop trusting a host for a tag:** remove its label, such as with `kubectl label node host-3 node-restriction.kubernetes.io/l8s-tag-finance-`. The gateway stops sending that tag's requests to the host at once, and withholds the answers it hasn't yet streamed from there, since control checks the labels at each decision; the upgrade then removes those engines.
- **Remove a host:** remove its `l8s-host-kind` label, upgrade, then drain and delete its Node.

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

## Upgrade, or grow from one host

Install and upgrade several hosts with the Helm CLI, which lets the chart read the hosts' labels, the registry's push passwords, made once, and which ROCm families are built, from the cluster. GitOps tools such as Argo CD render without the cluster, as `helm template` does, so the chart refuses to render for them, since it would find no host; `renderWithoutCluster=true` renders without hosts, for checks only.

Apply each new version's custom resource definitions before its upgrade. An older ModelDeployment definition would drop the field control reads to check each engine's host labels, so the chart refuses to upgrade until it's applied:

```bash
helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl apply --server-side --force-conflicts --field-manager=helm -f -
```

### Grow from one host, and back

A host `l8s install` set up serves alone and is ready for others to join: before K3s started, it made the registry's CA, whose key it keeps in `~/.config/l8s`, off the cluster, and wrote K3s's `registries.yaml` naming the registry at the host's own address, or at `--registry-host`. A K3s server it installed before it did so restarts once when you run `l8s install` again: Kubernetes's API pauses while it restarts, and running pods keep serving. To add a host:

1. Join it, with `l8s node token` on the server and `l8s join` on the host, as step 4 says, and label it, as step 5 does.
2. On the server, write the kinds of host into values, as step 5's `hosts.yaml` does. Leave out `node`, `registry`, and `zot`, which l8s sets, unless you set them yourself. Then upgrade, naming the server's own kind with `--server-kind` if there's more than one:

   ```bash
   l8s install --values hosts.yaml
   ```

l8s then upgrades twice: first running zot on the server, with Secret `l8s-registry-tls` signed by its CA, then with your values, the server labeled a host of its kind. The second upgrade's download Job packs the models already on the server into zot while its Lemonade serves; Helm then replaces that Lemonade with the server's own host's, which mounts them from zot. Models, keys, and Users stay. Requests pause twice: while the first upgrade restarts the server's Lemonade, as every one-host upgrade does, and while its host's Lemonade loads its models. On a ROCm server, the first pause lasts through its build, which takes the GPU.

To go back to one host, remove the host's `l8s-host-kind` label and run the same `l8s install --values hosts.yaml`. The server serves throughout.

To grow later with no pause at all, install with `l8s install --several-hosts`: the host serves as the first of several from the start, so hosts that join later, and leave, pause nothing. It costs a second copy of the models, in the registry; the registry's memory; its port, 30500, open to the LAN; and a certificate that lasts 825 days, after which you sign a new one with the CA in `~/.config/l8s`, as step 1 does. On a host that already serves alone, `l8s install --several-hosts` switches it now, at a time you choose, with the two pauses above: it says so and asks first, or with `--yes`, doesn't.

The chart refuses an upgrade that builds for ROCm from a release before the ROCm build Jobs' own registry password, since those Jobs run before the upgrade creates it. Uninstall that release with `helm -n lemonade uninstall lemonade`, which keeps the custom resource definitions, the models' volume, `lemonade-models`, and zot's, then install as above.

The chart's policy refuses a host's static pod in its namespaces only as its kubelet creates the pod's mirror, so a mirror from before the policy stays, with the labels NetworkPolicy trusts. Helm then lists each to delete; once the policy is installed, the kubelet can't create it again, and the chart refuses an upgrade until it's gone.

A host's Lemonade starts from values at every pod start, so a setting changed through Lemonade lasts until its pod restarts. Set settings in values ([Change a setting](lemonade-on-kubernetes.md#change-a-setting)).

## Repair a host's copy of a model

If a host's Lemonade stops with "differs from its pins", its copy is damaged:

1. Scale the Deployment `lemonade-<node>` to 0.
2. On the host, run `sudo k3s crictl rmi <image>`, with the image `kubectl -n lemonade describe pod` names.
3. A few seconds later, once containerd has removed it, scale back to 1. The host pulls it again.
