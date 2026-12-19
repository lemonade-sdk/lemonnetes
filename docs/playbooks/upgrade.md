# Upgrade from v0.1.0

This release changes four things a v0.1.0 install must act on:

- **Model names:** the catalog takes Lemonade's own names, and the chart refuses the old ones, so every upgrade renames them first.
- **vLLM models:** the chart refuses a `vllm` model without its checkpoint's `revision` and the SHA-256 of every file in its snapshot. Add them to each one in the values you upgrade with, as [Declare models](models.md#declare-models) says.
- **Networks:** a new K3s cluster gets pods in 198.18.0.0/16 and Services in 198.19.0.0/17 ([why](../design.md#distributions-networkpolicy-and-windows)). A v0.1.0 cluster keeps 10.42.0.0/16 and 10.43.0.0/16, which K3s can't move, so `l8s install` without `--values` refuses it.
- **GPU isolation:** where engines of more than one set of tags share a host with an amdgpu GPU, Lemonade's pod now starts only once amdgpu's `enforce_isolation` is 1 ([why](../security.md#threats)). Before upgrading, write `ACTION=="add|bind", SUBSYSTEM=="pci", DRIVER=="amdgpu", TEST=="enforce_isolation", PROGRAM=="/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation", ATTR{enforce_isolation}="%c"` to `/etc/udev/rules.d/90-gpu-isolation.rules` on the host, and set it now, on each partition of each GPU, with `for f in /sys/class/drm/card*/device/enforce_isolation; do v=$(sed s/[0-3]/1/g "$f"); echo "$v" | sudo tee "$f"; done`.

Lemonade's pods also run Lemonnetes's slim image now, except a pod with a vLLM engine ([why](../design.md#lemonades-image)). To keep Lemonade's own image, add `slim: false` to the values you upgrade with.

Then choose one:

- **[Upgrade in place](#upgrade-in-place),** on Linux or Windows. Everything stays: Users, keys, the certificate apps trust, Open WebUI, Coder, and the models. The cluster keeps its networks.
- **[Move to the new networks](#move-to-the-new-networks),** on one Linux host, when a computer on a VPN or Wi-Fi gets an address in 10.42.0.0/16 or 10.43.0.0/16 and loses its replies from the host. It reinstalls K3s. The steps keep Users, keys, the certificate apps trust, and Open WebUI's accounts and chats; models download again. Coder's workspaces are lost, so upgrade in place where Coder runs. Rancher Desktop on Windows never needs this.

## Rename the models

With `KUBECONFIG` [pointed at the cluster](lemonade-on-kubernetes.md#point-kubectl-and-helm-at-the-cluster), print the settings the install was given, in either shell:

```bash
helm -n lemonade get values lemonade
```

Write the renamed `models`, and `engines` with each engine's `model` renamed if it lists any, in a new file, `upgrade.yaml`. For Your first hour's install:

```yaml
models: [Qwen3-4B-Instruct-2507-GGUF]
```

| v0.1.0 | This release |
| --- | --- |
| `Qwen3-0.6B` | `Qwen3-0.6B-GGUF` |
| `Qwen3-4B-Instruct-2507` | `Qwen3-4B-Instruct-2507-GGUF` |
| `Qwen3-30B-A3B-Instruct-2507` | `Qwen3-30B-A3B-Instruct-2507-GGUF` |
| `Qwen3-Coder-30B-A3B-Instruct` | `Qwen3-Coder-30B-A3B-Instruct-GGUF` |
| `Qwen3.6-35B-A3B` | `Qwen3.6-35B-A3B-GGUF` |
| `gpt-oss-20b` | `gpt-oss-20b-mxfp4-GGUF` |
| `gpt-oss-120b` | `gpt-oss-120b-mxfp-GGUF` |
| `Gemma-3-4b-it` | `Gemma-3-4b-it-GGUF` |
| `Llama-3.2-3B-Instruct` | `Llama-3.2-3B-Instruct-GGUF` |
| `Phi-4-mini-instruct` | `Phi-4-mini-instruct-GGUF` |
| `Qwen3-Embedding-0.6B` | `Qwen3-Embedding-0.6B-GGUF` |
| `bge-reranker-v2-m3` | `bge-reranker-v2-m3-GGUF` |

A model you declared with its own pins keeps its name. Apps name models by these names too, so change them in each app's settings. Lemonade keeps each renamed model's file, so it doesn't download again, except `Qwen3-30B-A3B-Instruct-2507-GGUF`: it's Lemonade's Q4_0 file, 16,575 MiB, where v0.1.0 had Q4_K_M.

On the CPU, the chart now requests each engine's measured memory, and refuses a model the catalog hasn't measured there. The catalog measures every model in the table. A model you declared needs its sizes, as [Size engines](models.md#size-engines) says.

## Upgrade in place

In the folder that holds v0.1.0's `l8s`, download the new one over it, and upgrade with `upgrade.yaml`, which keeps the install's other settings:

```bash
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64 && chmod +x l8s
./l8s install --values upgrade.yaml --allow-removal
```

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s.exe https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-windows-amd64.exe
.\l8s.exe install --values upgrade.yaml --allow-removal
```

`--allow-removal` lets the upgrade remove the old names, and the engines named after them, which its first step lists. It ends with `l8s: upgraded lemonade with the values given.` With a `backend` of `auto`, `rocm`, or `cuda`, Lemonade stops while the download Job installs the new engine builds; with `cpu` or `vulkan`, it serves until it restarts onto them.

On Linux, a later `l8s install` without `--values` stops at the networks check. Add `--no-k3s` to it, or move to the new networks. `l8s join` on a host with ufw on refuses too, since it lets through ufw only the new networks; with ufw off, it changes no rules.

## Move to the new networks

Run these on the host, as the user who ran `l8s install`, with v0.1.0's `l8s` at `~/l8s`, kubectl and Helm pointed at the cluster, and K3s's default storage. Restoring the Sessions keeps every key working, and also brings back any key closed after they were saved, so steps 1 and 5 close keys before the save and after the restore.

A key or certificate Secret of your own, as `apiKey.existingSecret` or `tls.existingSecret` names, and cert-manager don't survive the move: `k3s-uninstall.sh` deletes them, and the reinstall makes none of them, so Lemonade's pods or the gateway can't start, or the chart refuses `tls.source: cert-manager`. If either command prints anything, upgrade in place instead:

```bash
helm -n lemonade get values lemonade -o json | jq -r '.apiKey.existingSecret // empty, .tls.existingSecret // empty'
kubectl get crd certificates.cert-manager.io --ignore-not-found
```

1. Close every key you mean to close, with `~/l8s key close`, as [Give each person a key](lemonade-on-kubernetes.md#give-each-person-a-key) says: step 3 saves the Sessions, and a key closed after that comes back. Then make a folder that only you can read, since it will hold the gateway's private key:

   ```bash
   mkdir -m 700 ~/l8s-upgrade && cd ~/l8s-upgrade
   ```

   With Open WebUI, close its key, since step 6 issues a new one, and note where its volume is:

   ```bash
   kubectl -n open-webui get secret l8s-key -o go-template='{{.data.key | base64decode}}' | ~/l8s key close
   kubectl get pv "$(kubectl -n open-webui get pvc open-webui -o jsonpath='{.spec.volumeName}')" -o jsonpath='{.spec.hostPath.path}{.spec.local.path}{"\n"}' > open-webui-volume.txt
   ```

2. Save the install's values and the gateway's certificate, then rename the models in `values.yaml` as [above](#rename-the-models), in `models` and in each engine's `model`:

   ```bash
   helm -n lemonade get values lemonade -o yaml > values.yaml
   kubectl -n lemonade get secret lemonade-gateway-tls -o json > gateway-tls.json
   ```

3. Save the Users and their keys' Sessions just before stopping the cluster, so a key can't close in between unnoticed. Then stop everything, move Open WebUI's volume out of K3s's folder, and remove K3s with all it runs. Without Open WebUI, leave out the `mkdir` and `mv` lines:

   ```bash
   kubectl -n lemonade get users,sessions -o json > people.json
   sudo k3s-killall.sh
   sudo mkdir -m 700 /var/lib/l8s-upgrade
   sudo mv "$(cat open-webui-volume.txt)" /var/lib/l8s-upgrade/open-webui
   sudo k3s-uninstall.sh
   ```

4. Download this release's `l8s`, install with the saved values, and put back the certificate, Users, and keys. Add `--cpu` if you installed with it. On a GPU, the install now refuses engines that don't fit the GPU's memory, and names each one's size: lower `engineParallel` or an engine's `ctxSize` in `values.yaml`, as [Size engines](models.md#size-engines) says.

   Each Session goes back pointed at its User's new UID. Restoring Sessions takes `l8s:operators`, as issuing a key does:

   ```bash
   curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o ~/l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64 && chmod +x ~/l8s
   ~/l8s install --values values.yaml
   jq 'del(.metadata.uid, .metadata.resourceVersion, .metadata.creationTimestamp, .metadata.managedFields)' gateway-tls.json | kubectl -n lemonade replace -f -
   kubectl -n lemonade rollout restart deploy/lemonade-gateway
   jq '.items |= map(select(.kind == "User") | {apiVersion, kind, metadata: {name: .metadata.name}, spec})' people.json | kubectl -n lemonade create -f -
   kubectl -n lemonade get users -o json > users.json
   jq --slurpfile users users.json '($users[0].items | map({key: .metadata.name, value: .metadata.uid}) | from_entries) as $uid | .items |= map(select(.kind == "Session") | {apiVersion, kind, metadata: {name: .metadata.name, ownerReferences: [.metadata.ownerReferences[0] | .uid = $uid[.name]]}, spec})' people.json | kubectl -n lemonade create --as "$USER" --as-group l8s:operators -f -
   ```

   `~/l8s key list` lists the keys again, and each key works with the CA file its person already has. On the CPU with Qwen3-0.6B-GGUF, the gateway answered the old keys 82 seconds after `k3s-killall.sh`.

5. Close again any key closed after step 3 saved the Sessions, since the restore brought it back. `~/l8s key list` lists the restored keys by ID, and `~/l8s key close <ID>` closes one.

6. With Open WebUI, install it again, as [Connect apps](connect-apps.md#open-webui) does in its steps 1 and 2. Then stop it, put back its volume, and start it:

   ```bash
   kubectl -n open-webui scale statefulset/open-webui --replicas 0
   kubectl -n open-webui wait --for=delete pod/open-webui-0 --timeout=2m
   new=$(kubectl get pv "$(kubectl -n open-webui get pvc open-webui -o jsonpath='{.spec.volumeName}')" -o jsonpath='{.spec.hostPath.path}{.spec.local.path}')
   sudo rm -r "$new"
   sudo mv /var/lib/l8s-upgrade/open-webui "$new"
   kubectl -n open-webui scale statefulset/open-webui --replicas 1
   kubectl -n open-webui rollout status statefulset/open-webui --timeout=5m
   ```

   Its accounts and chats are back, and it answers with its new key.

7. Check, then remove the saved files: `~/l8s status`, then `rm -r ~/l8s-upgrade` and `sudo rmdir /var/lib/l8s-upgrade`.
