# Upgrade from v0.1.0

Bring a v0.1.0 install up to this release. Here's what changed, and what to do:

- **Model names:** the catalog takes Lemonade's own names, and the chart refuses the old ones, so [rename them](#rename-the-models) first.
- **vLLM models:** the chart refuses a `vllm` model without its checkpoint's `revision` and the SHA-256 of every file in its snapshot. Add them, as [Declare models](models.md#declare-models) says.
- **Networks:** a new K3s cluster puts pods in 198.18.0.0/16 and Services in 198.19.0.0/17 ([why](../design.md#distributions-networkpolicy-and-windows)). A v0.1.0 cluster keeps 10.42.0.0/16 and 10.43.0.0/16, which K3s can't move, so `l8s install` without `--values` refuses it.
- **GPU isolation:** where engines of more than one set of tags share a host with an amdgpu GPU, Lemonade's pod now starts only once amdgpu's `enforce_isolation` is 1 ([why](../security.md#threats)). Before upgrading, write `ACTION=="add|bind", SUBSYSTEM=="pci", DRIVER=="amdgpu", TEST=="enforce_isolation", TEST=="run_cleaner_shader", PROGRAM=="/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation", ATTR{enforce_isolation}="%c"` to `/etc/udev/rules.d/90-gpu-isolation.rules` on the host, and set it now with `for d in /sys/class/drm/card*/device; do [ -e "$d/run_cleaner_shader" ] && [ -e "$d/enforce_isolation" ] || continue; v=$(sed s/[0-3]/1/g "$d/enforce_isolation"); echo "$v" | sudo tee "$d/enforce_isolation"; done`.
- **Slim image:** Lemonade's pods run Lemonnetes's slim image, except with a vLLM engine ([why](../design.md#lemonades-image)). To keep Lemonade's own, add `slim: false` to your upgrade's values.

Then choose one:

- **[Upgrade in place](#upgrade-in-place),** on Linux or Windows. Everything stays: Users, keys, the certificate apps trust, Open WebUI, Coder, and the models, and the cluster keeps its old networks.
- **[Move to the new networks](#move-to-the-new-networks),** on one Linux host, when a computer on a VPN or Wi-Fi gets an address in 10.42.0.0/16 or 10.43.0.0/16 and loses its replies from the host. It reinstalls K3s, keeping Users, keys, the certificate apps trust, and Open WebUI's accounts and chats. Models download again, and Coder's workspaces are lost, so upgrade in place where Coder runs. Windows never needs this.

## Rename the models

With `KUBECONFIG` [pointed at the cluster](lemonade-on-kubernetes.md#point-kubectl-and-helm-at-the-cluster), print the install's values, in either shell:

```bash
helm -n lemonade get values lemonade
```

Write the renamed `models`, and each engine's renamed `model`, in a new file, `upgrade.yaml`. For the Quickstart's install:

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

Rename them in each app's settings too. A model you declared with its own pins keeps its name.

**Good to know:**

- Lemonade keeps each renamed model's file, so it doesn't download again, except `Qwen3-30B-A3B-Instruct-2507-GGUF`, now Lemonade's Q4_0 file, 16,575 MiB.
- On the CPU, the chart now requests each engine's measured memory, and refuses a model the catalog hasn't measured. A model you declared needs its sizes ([Size engines](models.md#size-engines)).

## Upgrade in place

In the folder with v0.1.0's `l8s`, download the new one over it, and upgrade with `upgrade.yaml`, keeping the install's other settings:

```bash
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64 && chmod +x l8s
./l8s install --values upgrade.yaml --allow-removal
```

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s.exe https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-windows-amd64.exe
.\l8s.exe install --values upgrade.yaml --allow-removal
```

`--allow-removal` lets it remove the old names, and their engines, which its first step lists. It ends with `l8s: upgraded lemonade with the values given.` With a `backend` of `auto`, `rocm`, or `cuda`, Lemonade stops while the download Job installs the new engine builds; with `cpu` or `vulkan`, it serves until it restarts onto them.

Afterwards, on Linux, `l8s install` without `--values` stops at the networks check: add `--no-k3s`, or move to the new networks. `l8s join` on a host with ufw on refuses too, since it opens only the new networks.

## Move to the new networks

Reinstall K3s on its new networks. Run these on the host, as the user who ran `l8s install`, with v0.1.0's `l8s` at `~/l8s`, kubectl and Helm pointed at the cluster, and K3s's default storage.

**First, check you can.** Your own key or certificate Secret, as `apiKey.existingSecret` or `tls.existingSecret` names, and cert-manager don't survive the move, so Lemonade's pods or the gateway wouldn't start. If either command prints anything, upgrade in place instead:

```bash
helm -n lemonade get values lemonade -o json | jq -r '.apiKey.existingSecret // empty, .tls.existingSecret // empty'
kubectl get crd certificates.cert-manager.io --ignore-not-found
```

1. **Close keys now,** with `~/l8s key close`: a key closed after step 3 saves the Sessions comes back with the restore. Then make a folder only you can read, for the gateway's private key:

   ```bash
   mkdir -m 700 ~/l8s-upgrade && cd ~/l8s-upgrade
   ```

   With Open WebUI, close its key, since step 6 issues a new one, and note where its volume is:

   ```bash
   kubectl -n open-webui get secret l8s-key -o go-template='{{.data.key | base64decode}}' | ~/l8s key close
   kubectl get pv "$(kubectl -n open-webui get pvc open-webui -o jsonpath='{.spec.volumeName}')" -o jsonpath='{.spec.hostPath.path}{.spec.local.path}{"\n"}' > open-webui-volume.txt
   ```

2. **Save the values and the gateway's certificate,** then rename the models in `values.yaml`, in `models` and each engine's `model`, as [above](#rename-the-models):

   ```bash
   helm -n lemonade get values lemonade -o yaml > values.yaml
   kubectl -n lemonade get secret lemonade-gateway-tls -o json > gateway-tls.json
   ```

3. **Save the Users and Sessions, and remove K3s.** Save them just before stopping the cluster, so no key closes unnoticed. Then stop everything, move Open WebUI's volume out of K3s's folder, and remove K3s with all it runs. Without Open WebUI, leave out the `mkdir` and `mv` lines:

   ```bash
   kubectl -n lemonade get users,sessions -o json > people.json
   sudo k3s-killall.sh
   sudo mkdir -m 700 /var/lib/l8s-upgrade
   sudo mv "$(cat open-webui-volume.txt)" /var/lib/l8s-upgrade/open-webui
   sudo k3s-uninstall.sh
   ```

4. **Install this release** with the saved values, adding `--cpu` if you installed with it, and put back the certificate, Users, and keys. On a GPU, the install refuses engines that don't fit, naming each one's size: lower `engineParallel` or an engine's `ctxSize` ([Size engines](models.md#size-engines)).

   Restoring Sessions, each pointed at its User's new UID, takes `l8s:operators`:

   ```bash
   curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o ~/l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-linux-amd64 && chmod +x ~/l8s
   ~/l8s install --values values.yaml
   jq 'del(.metadata.uid, .metadata.resourceVersion, .metadata.creationTimestamp, .metadata.managedFields)' gateway-tls.json | kubectl -n lemonade replace -f -
   kubectl -n lemonade rollout restart deploy/lemonade-gateway
   jq '.items |= map(select(.kind == "User") | {apiVersion, kind, metadata: {name: .metadata.name}, spec})' people.json | kubectl -n lemonade create -f -
   kubectl -n lemonade get users -o json > users.json
   jq --slurpfile users users.json '($users[0].items | map({key: .metadata.name, value: .metadata.uid}) | from_entries) as $uid | .items |= map(select(.kind == "Session") | {apiVersion, kind, metadata: {name: .metadata.name, ownerReferences: [.metadata.ownerReferences[0] | .uid = $uid[.name]]}, spec})' people.json | kubectl -n lemonade create --as "$USER" --as-group l8s:operators -f -
   ```

   `~/l8s key list` lists the keys again, and each works with the CA file its person already has.

5. **Close keys again** that you closed after step 3: `~/l8s key list` lists them by ID, and `~/l8s key close <ID>` closes one.

6. **Restore Open WebUI,** if you had it. Install it again with [Connect apps](connect-apps.md#open-webui)' steps 1 and 2, then stop it, put back its volume, and start it:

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

7. **Check and clean up:** run `~/l8s status`, then remove the saved files with `rm -r ~/l8s-upgrade` and `sudo rmdir /var/lib/l8s-upgrade`.
