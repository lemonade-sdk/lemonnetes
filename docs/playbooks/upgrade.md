# Upgrade from v0.1.0

Bring a v0.1.0-alpha install up to this release. Here's what changed, and what to do:

- **Model names:** the catalog takes Lemonade's own names, and the chart refuses the old ones, so [rename them](#rename-the-models) first.
- **vLLM models:** the chart refuses a `vllm` model without its checkpoint's `revision` and the SHA-256 of every file in its snapshot. Add them, as [Declare models](models.md#declare-models) says.
- **Networks:** a new K3s cluster puts pods in 198.18.0.0/16 and Services in 198.19.0.0/17 ([why](../design.md#distributions-networkpolicy-and-windows)). A v0.1.0-alpha cluster keeps 10.42.0.0/16 and 10.43.0.0/16, which K3s can't move, so `l8s install` without `--values` refuses it.
- **Several hosts:** zot's default port moved from 30500 to 30050, and the chart refuses a release whose `registry.address` names 30500, since every host's `registries.yaml` pulls from it. Keep it in `upgrade.yaml`, as [Upgrade](several-hosts.md#upgrade) shows.
- **GPU isolation:** where engines of more than one set of tags share a host with an amdgpu GPU, Lemonade's pod now starts only once amdgpu's `enforce_isolation` is 1 ([why](../security.md#threats)). Before upgrading, write `ACTION=="add|bind", SUBSYSTEM=="pci", DRIVER=="amdgpu", TEST=="enforce_isolation", TEST=="run_cleaner_shader", PROGRAM=="/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation", ATTR{enforce_isolation}="%c"` to `/etc/udev/rules.d/90-gpu-isolation.rules` on the host, and set it now with `for d in /sys/class/drm/card*/device; do [ -e "$d/run_cleaner_shader" ] && [ -e "$d/enforce_isolation" ] || continue; v=$(sed s/[0-3]/1/g "$d/enforce_isolation"); echo "$v" | sudo tee "$d/enforce_isolation"; done`.
- **Slim image:** Lemonade's pods run Lemonnetes's slim image, except with a vLLM engine ([why](../design.md#lemonades-image)). To keep Lemonade's own, add `slim: false` to your upgrade's values.
- **The `public` tag:** the chart refuses a tag named `public` in an engine's `tags` or an `approvedFor`, and `l8s` refuses it in `--label` and `--clearance`, since public is the empty label. Before upgrading, drop it from `upgrade.yaml`, where an engine for everyone takes `tags: []`, from each User's clearance, and from your key commands, which leave `--label` out.
- **The gateway's certificate:** a CA the chart makes now signs it, so Python apps on Windows trust it ([why](../design.md#https-and-what-trusting-its-certificate-means)). The upgrade replaces the old one once: afterwards, run `l8s connect` again for each app namespace and restart its pods, and `l8s env` again where apps outside the cluster read `L8S_CA`.
- **Restarts:** the upgrade restarts every pod once, Lemonade's included, for the `app.kubernetes.io/part-of` and `managed-by` labels Kubernetes recommends on every object.
- **Kubernetes:** the chart takes 1.36 or later, where v0.1.0-alpha took 1.35. On 1.35, upgrade Kubernetes before anything below, since `l8s install` stops there only after you've deleted the Sessions and Tools.
- **Helm:** running Helm yourself takes 3.17.0 or later; `l8s` fetches its own.
- **Saved keys:** `l8s key create` saves the key for `l8s env` and prints its path. A script that reads the key from its output adds `--print`.
- **K3s:** `l8s install` sets up again only a K3s it installed. Over another, install with `--no-k3s`.
- **registries.yaml:** `l8s install` refuses a host whose `/etc/rancher/k3s/registries.yaml` it didn't write. Add l8s's entries to it by hand, as the refusal says.
- **CLI flags:** `l8s install --device-group` (put `deviceGroups` in `upgrade.yaml`), `--helm` (set `L8S_HELM`), `l8s env --key-file` (set `L8S_KEY`), and `l8s models load` and `unload` go: the gateway loads each engine.
- **Helm upgrades:** a plain `helm upgrade --reuse-values` from v0.1.0-alpha is refused, naming a missing value. Upgrade with `--reset-then-reuse-values`, as `l8s install` does, and run the gateway image only with its own release's chart.
- **Gateway answers:** a full engine is 503 `engine_busy` (was 429), and an engine or tool timeout 504 (was 502), so retry on both; `L8s-Cold-Start` goes; `/mcp` refuses a request with an `Origin` header; and `chat_template_kwargs` takes only `enable_thinking`.
- **Coder workspaces:** rerunning `demo.sh` gives each workspace its own user namespace, which needs nodes on Linux 6.3 or later with containerd 2.0 or later ([Host agents with Coder](agents-with-coder.md)); short of that, workspaces don't start.
- **Dashboards and alerts:** the gateway's `l8s_gateway_tokens_total` goes, for Lemonade's own token counters, which the gateway relays. A ModelDeployment that isn't accepted reads `Ready=False` with reason `NotAccepted`, not `NotAdmitted`.
- **Keys:** a Session's `spec.expiresAt` is `spec.expirationTime`, so keys issued before this release stop working. Before upgrading, delete the Sessions with `kubectl delete sessions.l8s.lemonade-server.ai -A --all`, and afterwards issue new keys with `l8s key create --user <name>`. `l8s install` refuses while old Sessions exist. A namespace admin's install skips that check, so the cluster admin deletes the Sessions before applying the new definitions.
- **Tools:** `spec.isolation` is `PerCall` or `PerLabel`, and `spec.server.service.name` is `spec.server.serviceName`. Before upgrading, delete every Tool with `kubectl delete tools.l8s.lemonade-server.ai -A --all`; the chart creates its own again, and you apply yours in the new shape: `spec.descriptions` is `spec.tools`, a list naming each tool with its `description` and `inputSchema`, as [Add a tool of your own](shared-tools.md#add-a-tool-of-your-own) shows. `l8s install` refuses until they're gone.
- **Models:** A Model's `spec.checkpoints` is a list, each entry with its `role`; values keep their map. A ModelDeployment's `spec.node`, `spec.model`, and `spec.engineService.name` are `spec.nodeName`, `spec.modelName`, and `spec.engineServiceName`. The chart creates every Model and ModelDeployment again.
- **Monitoring:** from a clone at this release's tag, run `helm -n monitoring upgrade kube-prometheus-stack kube-prometheus-stack-94.4.0.tgz -f deploy/monitoring/kube-prometheus-stack.yaml`, then `kubectl -n monitoring rollout restart deploy/kube-prometheus-stack-kube-state-metrics`, whose config now reads `spec.nodeName`.
- **The chart's Tools:** a Tool's server, capabilities, `approvedFor`, and isolation never change in place, so where `tools` values change one, `l8s install` deletes that Tool and the upgrade creates it again. With Helm alone, the chart refuses and names the `kubectl delete tool` to run first. Rolling such an upgrade back meets the same rule: l8s does it itself when Helm's rollback fails, and with Helm alone, run `kubectl delete tool <name> -n lemonade` before `helm rollback`.
- **With Helm alone or GitOps,** run the two deletes above before upgrading the CRD chart.

Then [upgrade in place](#upgrade-in-place), on Linux or Windows. Everything stays but keys and the gateway's certificate: Users, Open WebUI, Coder, and the models, and the cluster keeps its old networks. Issue each person a new key with `l8s key create --user <name>`.

To move to the new networks instead, as when a computer on a VPN or Wi-Fi gets an address in 10.42.0.0/16 or 10.43.0.0/16 and loses its replies from the host, reinstall: `l8s uninstall` removes K3s with everything it stored, keys, models, and Open WebUI's chats included, then install as the [Quickstart](quickstart.md) does. People need new keys, and their apps the new certificate.

## Rename the models

With `KUBECONFIG` [pointed at the cluster](lemonade-on-kubernetes.md#point-kubectl-and-helm-at-the-cluster), print the install's values, in either shell:

```bash
helm -n lemonade get values lemonade
```

Write the renamed `models`, and each engine's renamed `model`, in a new file, `upgrade.yaml`. For the Quickstart's install:

```yaml
models: [Qwen3-4B-Instruct-2507-GGUF]
```

| v0.1.0-alpha | This release |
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

In the folder with v0.1.0-alpha's `l8s`, download the new one over it, delete the Sessions and Tools it can't read, and upgrade with `upgrade.yaml`, keeping the install's other settings. Then issue each person a new key, as for alice here, and drop an `L8S_KEY` that holds the old one, since `l8s env` prefers it to a saved key:

```bash
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-amd64 && chmod +x l8s
kubectl delete sessions.l8s.lemonade-server.ai,tools.l8s.lemonade-server.ai -A --all
./l8s install --values upgrade.yaml --allow-removal
./l8s key create --user alice
unset L8S_KEY
```

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o l8s.exe https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-windows-amd64.exe
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\l8s" | Out-Null
Move-Item "$env:APPDATA\l8s\*" "$env:LOCALAPPDATA\l8s" -Force
kubectl delete sessions.l8s.lemonade-server.ai,tools.l8s.lemonade-server.ai -A --all
.\l8s.exe install --values upgrade.yaml --allow-removal
.\l8s.exe key create --user alice
Remove-Item Env:L8S_KEY -ErrorAction SilentlyContinue
```

On Windows, l8s now keeps its settings in `%LOCALAPPDATA%\l8s`, not `%APPDATA%\l8s`, so the `New-Item` and `Move-Item` lines move v0.1.0-alpha's there first.

`--allow-removal` lets it remove the old names, and their engines, which its first step lists. It ends with `l8s: upgraded lemonade with the values given.` With a `backend` of `auto`, `rocm`, or `cuda`, Lemonade stops while the download Job installs the new engine builds; with `cpu` or `vulkan`, it serves until it restarts onto them.

Afterwards, on Linux, `l8s install` without `--values` stops at the networks check: add `--no-k3s`, or move to the new networks. `l8s join` on a host with ufw on refuses too, since it opens only the new networks.
