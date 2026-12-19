# Run Lemonade on Kubernetes

This playbook picks up after the README's [Try it](../../README.md#try-it), or [Your first hour](first-hour.md). [design.md](../design.md) defines the terms the playbooks use, such as label, engine, Session, and control, at its start. Other tasks:

- [Serve models](models.md): declare models, the Lemonade features that work, and engine sizes.
- [Run it on several hosts](several-hosts.md).
- [Give keys shared tools](shared-tools.md): the code runner and the docs fetcher.
- [Run it on other distributions and Windows](other-distributions.md).
- [Connect apps to the gateway](connect-apps.md), [Host agents with Coder](agents-with-coder.md), and [Watch the hosts on a dashboard](dashboards.md).
- [Troubleshooting and questions](troubleshooting.md).
- [Upgrade from v0.1.0](upgrade.md).

## Requirements

- **Linux on x86-64, or on Arm with `--cpu`.** The slim image, the chart's default, is built for both, but Lemonade's GPU builds are x86-64 only, so `l8s install` installs K3s on Arm only with `--cpu`. The chart runs Lemonade only on x86-64 nodes when a model needs a build Arm lacks, which every recipe but `llamacpp` does, as does `backend: rocm`, or with `slim: false`. The CLI itself runs on Linux, macOS, and Windows, on x86-64 or Arm, to manage a cluster elsewhere with `l8s install --no-k3s` and its other commands. The host needs `curl`, Helm, WireGuard in the kernel, as in Linux 5.6 and later, and an AMD GPU with the kernel's amdgpu driver, which makes `/dev/kfd` and `/dev/dri`, or `--cpu`. `l8s install` installs K3s, with WireGuard between hosts and K3s's embedded registry, as the [several-hosts playbook](several-hosts.md) sets them, and AMD's GPU device plugin. The host's `kernel.yama.ptrace_scope` must be 1 or more, Ubuntu's default, so an engine can't read another engine's memory through ptrace. `l8s install` stops at 0. On a kernel without Yama, Lemonade starts with a warning in its log. Like any Kubernetes kubelet, K3s's sets `kernel.panic=10` and `kernel.panic_on_oops=1` as it starts ([source](https://github.com/kubernetes/kubernetes/blob/v1.37.2/pkg/kubelet/cm/container_manager_linux.go#L478-L537)), so the host reboots about 10 s after a kernel panic, and a kernel oops, such as amdgpu has had, panics. `l8s install` and `l8s join` also keep them from boot, and the kubelet refuses to start if they're changed ([why](../security.md#the-clusters-own-hardening)). On a shared machine, pass `--no-panic-reboot` to both, and a panicked kernel hangs the host instead, until someone resets it. `l8s install` and `l8s join` set amdgpu's `enforce_isolation` to 1 on each partition of each GPU that offers it with the cleaner shader, which clears local memory between processes, now and, through `/etc/udev/rules.d/90-l8s-gpu-isolation.rules`, at each boot, whatever its engines' backends or labels, so a GPU runs one process at a time and a ROCm engine's local memory never reaches another running beside it ([why](../security.md#threats)). They name any GPU that can't, by kernel and firmware (gfx1151 with MEC firmware 34 and MES firmware 134 measured). An engine alone runs no slower; two at once decoded 13.6% less in total on ROCm, and 8.1% less on Vulkan. A Lemonade given a GPU won't start engines of more than one label on a host unless every amdgpu GPU there reads 1 with the cleaner shader. `--no-gpu-isolation` leaves it off, setting each GPU back to 0 and removing the rule if l8s wrote it, never one an admin wrote.
- **Windows:** an x64 computer with 16 GB of memory, and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), which comes with Helm. Rancher Desktop needs Windows 11 or Windows Server 2025, with WSL installed first. WSL gives its VM half the computer's memory unless `%UserProfile%\.wslconfig` sets `memory` under `[wsl2]`. The README's install asks Kubernetes for 6,672 MiB: 6,544 for Lemonade, as [Size engines](models.md#size-engines) counts it, and 128 for the gateway. With 16 GB, the README gives WSL 10 GB for it.
  - Install WSL with `wsl --install` in a PowerShell opened as administrator, and restart. Then install Rancher Desktop, and open a new PowerShell to find its `rdctl`, `kubectl`, and `helm`.
  - Rancher Desktop runs on x64 only. On Arm, the Windows CLI, `l8s-windows-arm64.exe`, manages a cluster elsewhere: install with `--no-k3s` on the cluster its kubeconfig reaches.
  - Engines run on the CPU. WSL2 offers the GPU only as `/dev/dxg`, which doesn't work in pods, and doesn't offer the NPU. Windows has no amdgpu, so `l8s install` sets no GPU isolation there, and refuses `--no-gpu-isolation`.
- **macOS:** Lemonade ships for macOS, but a Lemonnetes host runs Linux on x86-64, or Windows through Rancher Desktop, and `l8s join` joins only Linux hosts.
- **Helm:** 3.14.0 or later, the first with `helm upgrade --reset-then-reuse-values`, or Helm 4. `l8s` stops at an older one. We recommend 3.22.2 or 4.3.3 and later, since older ones have [advisories](https://github.com/helm/helm/security/advisories) that matter only for charts, repositories, and plugins you don't trust. Helm 4's `--wait` also waits for each ModelDeployment to be Ready, and Helm 4 names Helm 3's `--atomic` `--rollback-on-failure`.
- **Disk for the audit log:** K3s's API server logs each request's metadata, about 0.076 GB a day on an idle install, and keeps 14 days of it, in at most 2.2 GB. To keep more, run `l8s install --audit-days 30`, or any number of days, each of which may take up to 0.15 GB; reruns keep the number.
- **Port 13308:** Lemonnetes uses it, so a Lemonade already on the host keeps its 13305. The two then share the GPU's memory with nothing dividing it, and either can take memory the other needs.
- **Other distributions:** see [Run it on other distributions and Windows](other-distributions.md).

## Behind a corporate proxy

Set the proxy in your shell first, as curl and Helm read it, and run `l8s install` or `l8s join` there. Every `l8s` command then reaches the Kubernetes API through the proxy, honoring `NO_PROXY`, but a cluster on this host directly. `l8s install` and `l8s join` read `HTTPS_PROXY`, `HTTP_PROXY`, and `NO_PROXY`, or their lowercase names; `--dry-run` shows what they pass on, with any user, password, or token in the proxy's URL replaced by `***`:

```bash
export HTTPS_PROXY=http://proxy.example.lan:3128 NO_PROXY=.example.lan
```

- **K3s and its image pulls:** `l8s install` and `l8s join` write the proxy to `/etc/rancher/k3s/l8s-proxy.env`, which only root may read, for K3s's install script to [pass to K3s](https://docs.k3s.io/advanced#configuring-an-http-proxy) and its containerd. Its `NO_PROXY` always holds `localhost`, `127.0.0.0/8`, `::1`, the private ranges `10.0.0.0/8`, `172.16.0.0/12`, and `192.168.0.0/16`, Lemonnetes's networks in `198.18.0.0/15`, `.svc`, and `.cluster.local`, then on a joined host the K3s server's name, then yours. Add a host's public addresses, if it has any, to `NO_PROXY`. Pods get none of this.
- **Downloads:** `l8s install` sets the chart's `proxy` values from the same variables, with the addresses the proxy's name resolves to, with `--no-k3s` too, where a `--values` file of yours overrides them if the cluster's proxy differs. The download and ROCm build Jobs then fetch models and builds through the proxy, and their NetworkPolicy lets them reach the internet only through it. Installing the chart with Helm, set `proxy.https`, `proxy.noProxy`, and, for a proxy named by its host name, `proxy.cidrs`, its addresses. Lemonade and its engines never reach the internet, so they get none of this. The docs fetcher doesn't use the proxy.
- **Windows:** `l8s install` doesn't pass the proxy to Rancher Desktop. Set it there, in **Preferences**, **WSL**, **Proxy**, an [experimental setting](https://docs.rancherdesktop.io/ui/preferences/wsl/proxy/) that forwards its VM's traffic to the proxy, before running `l8s install`.

A user, password, or token in the proxy's URL, as in `http://alice:s3cret@proxy.example.lan:3128` or `http://TOKEN@proxy.example.lan:3128`, stays out of the chart's values, which refuse any in `proxy.https`. `l8s install` puts the URL in the Secret `l8s-proxy` in the release's namespace, under the key `url`, and sets `proxy.existingSecret` to it and `proxy.https` to the URL without them. With Helm, make such a Secret and set the two yourself. They're then in that Secret, which anyone who may read Secrets in the namespace reads, and on each host in K3s's root-only proxy file.

## Verify a release

Verify a release's chart before you install it. You need the [GitHub CLI](https://cli.github.com), signed in with `gh auth login`. These commands work in bash and PowerShell:

```bash
helm pull oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha
gh attestation verify lemonnetes-0.1.0-alpha.tgz --repo lemonade-sdk/lemonnetes --signer-workflow lemonade-sdk/lemonnetes/.github/workflows/release.yml --source-ref refs/tags/v0.1.0-alpha
```

Then follow the README's [Try it](../../README.md#try-it), and add `--chart lemonnetes-0.1.0-alpha.tgz` to `l8s install`. Helm then installs the file you verified. The chart's values pin the gateway's and the docs fetcher's images by digest, so it runs only the images the release built.

Verify the CLI the same way. Use the file for your computer, such as `l8s-linux-amd64`, `l8s-macos-arm64`, or `l8s-windows-amd64.exe`:

```bash
gh release download v0.1.0-alpha --repo lemonade-sdk/lemonnetes --pattern l8s-linux-amd64
gh attestation verify l8s-linux-amd64 --repo lemonade-sdk/lemonnetes --signer-workflow lemonade-sdk/lemonnetes/.github/workflows/release.yml --source-ref refs/tags/v0.1.0-alpha
```

Every file attached to the release, the `.deb` and `.rpm` among them, verifies the same way. `SHA256SUMS` lists every file's SHA-256, for `sha256sum -c SHA256SUMS --ignore-missing`.

On a Mac, download the CLI in a terminal, with curl. macOS blocks a file a browser downloads, since the CLI isn't notarized yet. Check it against `SHA256SUMS` before it goes on your PATH. On an Intel Mac, use `l8s-macos-amd64`:

```bash
curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/l8s-macos-arm64
curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha/SHA256SUMS
shasum -a 256 -c SHA256SUMS --ignore-missing
sudo install -d /usr/local/bin
sudo install -m 0755 l8s-macos-arm64 /usr/local/bin/l8s
l8s --version
```

Verify the images, `oci://ghcr.io/lemonade-sdk/l8s-gateway:0.1.0-alpha` and `oci://ghcr.io/lemonade-sdk/l8s-docs-fetch:0.1.0-alpha`, the same way. Each architecture's image has its own digest, with attested provenance and an attested SPDX SBOM. The SBOM lists the gateway's Rust crates or the docs fetcher's Python packages. [THIRD-PARTY.md](../../THIRD-PARTY.md) lists the rest of each image. Each CLI file has an attested SPDX SBOM of its Rust crates too, attached to the release as `<file>.sbom.spdx.json`. The images' and the chart's attestations are also on ghcr.io, beside what they attest, for tools that read them there. `gh attestation verify --bundle-from-oci` checks those copies.

The images and the charts are also signed with [cosign](https://docs.sigstore.dev/cosign/), keylessly, by the Release workflow at the release's tag, for tools that check signatures, such as Kubernetes admission policies. With cosign 3:

```bash
cosign verify ghcr.io/lemonade-sdk/l8s-gateway:0.1.0-alpha --certificate-oidc-issuer https://token.actions.githubusercontent.com --certificate-identity https://github.com/lemonade-sdk/lemonnetes/.github/workflows/release.yml@refs/tags/v0.1.0-alpha
```

The same command checks `ghcr.io/lemonade-sdk/l8s-docs-fetch:0.1.0-alpha`, `ghcr.io/lemonade-sdk/l8s-lemonade:0.1.0-alpha`, `ghcr.io/lemonade-sdk/charts/lemonnetes:0.1.0-alpha`, and `ghcr.io/lemonade-sdk/charts/lemonnetes-crds:0.1.0-alpha`. Each architecture's image is signed too.

Only the Release workflow, run for a `v*` tag, makes these attestations and signatures. So a file that verifies came from an admin's release. That rests on the repository's settings in [RELEASING.md](../../.github/RELEASING.md#one-time-settings): only admins can create `v*` tags, a published release can't change, and the `release` environment needs an admin's approval.

## Point kubectl and Helm at the cluster

On Linux, `l8s install` keeps K3s's kubeconfig in l8s's directory. Point kubectl and Helm at it, as these playbooks expect. On [Windows](other-distributions.md#windows), they need nothing more.

```bash
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
```

## How it compares with Lemonade on its own

Both run the same Lemonade server. Lemonade's Linux package runs it as `lemond`, a systemd service, at `localhost:13305`, with no key by default. Its files are in `/var/lib/lemonade` and `/var/cache/lemonade`. Lemonnetes, on K3s:

```mermaid
flowchart TB
  apps["Apps on any computer"] -->|"HTTPS on port 13308, a key per person"| gateway["Gateway: checks the key, routes by its tags"]
  gateway --> pod["Lemonade's own image: non-root, read-only root filesystem, no capabilities"]
  policy["NetworkPolicy: only the gateway gets in, nothing gets out"] -.- pod
  volume[("Volume lemonade-models: models, backends, and config")] --- pod
  job["Download Job: declared models and engine builds, from the internet"] -->|"beside Lemonade, or while it's stopped"| volume
  secret["Secret: Lemonade's key, for the gateway, and an admin key"] --- pod
  plugin["AMD's GPU device plugin"] -->|"amd.com/gpu"| pod
  pod --- gpu["GPU"]
```

## Change a setting

[values.yaml](../../deploy/chart/lemonnetes/values.yaml) lists the settings. To change one, put it in a values file, and upgrade with `l8s install --values`. That keeps your other settings and takes the chart's new defaults for the rest. A file's `models` and `engines` replace the release's, so `l8s install` refuses a file that leaves out one the release has, naming it, unless you add `--allow-removal`. In Helm, `--reset-then-reuse-values` keeps your other settings and takes the new defaults too, but Helm removes a left-out model or engine without asking. Plain `--reuse-values` keeps the old chart's every value, so a newer chart refuses one it renamed, and changes nothing.

For example, save as `rocm.yaml`:

```yaml
backend: rocm
```

```bash
l8s install --values rocm.yaml
```

On ROCm, an engine leaves its GPU local memory for the next process on the GPU to read. On Vulkan, the chart's `radv_clear_lds=true` clears it ([security.md](../security.md#threats)).

Other settings, in the same kind of file:

- **Devices,** by resource name. A count of 0 leaves one out, and later upgrades keep it out. CPU only: `backend: cpu` and `devices: {amd.com/gpu: 0}`. Back on the GPU after a `--cpu` install: run `l8s install` without `--cpu`, which installs the device plugin and sets the render group, then set `backend: auto` and `devices: {amd.com/gpu: 1}`. Devices you set replace the default, `amd.com/gpu`. For a GPU under the device plugin's product naming: `devices: {amd.com/gpu-pro-w7900: 1}`.
- **Another Service port:** `service: {port: 13310}`. Use it in the URL. For a port-forward's local port, see [The port-forward fails](troubleshooting.md#problems-and-fixes).
- **Lemonade's settings,** by their names in its `config.json`: `settings: {ctx_size: 8192}`. The llama.cpp backend is `backend`. A setting changed through Lemonade wins in its pod, but not in the download Job, so set what the Job needs, such as `backend`, in values. [What the chart sets](models.md#what-lemonade-features-work-and-how-to-set-them) lists the settings it refuses or drops.
- **The pod's CPU and memory,** on a shared host: `resources: {requests: {cpu: 2, memory: 8Gi}}`. A memory limit must leave room for models in the host's memory, as on the CPU. It also needs `settings.ctx_size`, or Lemonade sizes the context from the host's memory, past the limit.
- **The node,** in a cluster with more than one: `nodeSelector`, `tolerations`, and `affinity`. The download Job takes them too. On K3s's default storage, set them at install, since the volume stays on the node where a pod first used it.
- **Keys from your own Secret,** with two different, non-empty keys, `api-key` and `admin-api-key`: `apiKey: {existingSecret: <name>}`. [GitOps tools](other-distributions.md#gitops-tools) need it.

An upgrade can't change the volume's size or storage class. Set them at install.

## Give each person a key

The gateway serves HTTPS on port 13308 to any computer that reaches the host. Each key carries the tags of the data in its conversations, and reaches only engines that serve exactly those tags. With no `engines` set, the chart makes one engine per chat model in `models`, for keys with no tags, at a `ctxSize` of 16,384, or 4,096 on the CPU, as for any engine that sets none.

1. Declare engines in a values file. Each serves one [declared model](models.md#declare-models) to one set of tags, in place of the default engines. Save as `engines.yaml`:

   ```yaml
   engines:
     - name: qwen-finance
       model: Qwen3-4B-Instruct-2507-GGUF
       tags: [finance]
     - name: qwen-public
       model: Qwen3-4B-Instruct-2507-GGUF
       tags: []
   ```

   They take the default `ctxSize`, so on the CPU, Lemonade's pod asks Kubernetes for 10,194 MiB of memory for the two. [Size engines](models.md#size-engines) gives each engine's memory, and how `approvedFor` sets its label.

2. Upgrade with them, and check that each engine is ready. `--allow-removal` lets them replace the default engines, which l8s otherwise refuses to remove:

   ```bash
   l8s install --values engines.yaml --allow-removal
   l8s status
   ```

   - **Placement:** Lemonade and its engines run on the cluster's only Node, or on `node` when there are more. One gateway runs per namespace, since control, the policy inside the gateway, reads every engine there. A second release refuses to install.
   - **Priority:** the gateway and Lemonade share the chart's PriorityClass, of value `priority`. It keeps them on a node short of memory, and never preempts other pods. The gateway requests 100m of CPU and 128 MiB, within limits of 1 CPU and 1 GiB. To make it Guaranteed, set `gateway.resources.requests` to its limits. Lemonade requests [memory per engine](../design.md#lemonades-share-of-the-host), unless `resources` sets a memory request or limit. To make Lemonade Guaranteed, set `resources.requests` and `resources.limits` to the same CPU and memory, and set `settings.ctx_size`.
   - **Address:** the gateway's Service is a [LoadBalancer](other-distributions.md#a-loadbalancer). The certificate names `localhost`, plus `tls.ipAddresses` and `tls.dnsNames`. With neither of those set, it names the node's InternalIP and ExternalIP instead, where K3s's ServiceLB serves it.

   The certificate comes from cert-manager if it's installed, otherwise from the chart. Set `tls.source` to `cert-manager` or `chart` to fix the choice. `tls.existingSecret` takes your own `kubernetes.io/tls` Secret with `ca.crt`. When the certificate's names or addresses change, apps must trust the new CA or certificate.

   - **The chart's own certificate** is self-signed, with no CA, and lasts 825 days. The `lemonade-gateway-tls` Secret keeps it across upgrades and uninstalls. Only an install or upgrade from its day 795 on replaces it, so upgrade between days 795 and 825. A rollback reapplies the old one.
   - **With cert-manager,** the install's own CA signs it. cert-manager renews it, and the gateway rereads it every 30 seconds, so apps notice only a new CA.

   `l8s status` shows when the gateway's certificate expires, and for the chart's own, when an upgrade starts replacing it. With cert-manager, this prints the CA's expiry: `kubectl -n lemonade get secret lemonade-gateway-ca -o jsonpath='{.data.tls\.crt}' | base64 -d | openssl x509 -noout -enddate`.

3. Add a User for each person, with the tags the User is cleared for:

   ```bash
   l8s user add alice --clearance finance
   ```

   Run it again to change alice's clearance. `l8s user list` lists Users, and `l8s user remove alice` removes alice and closes every key alice holds.

4. Issue a key. `l8s key create` prints it once, or with `--secret <namespace>/<name>` writes it into a Secret, and Lemonnetes keeps only its SHA-256:

   ```bash
   l8s key create --user alice --label finance --expires 30d
   ```

   `--label` sets the key's tags, within alice's clearance. A key without one reaches only engines with no tags, such as the chart's default ones. A key lasts at most `sessions.maxLifetimeDays`, 30 days by default.

   `l8s key list` lists keys by ID. To close one, pass its ID to `l8s key close`, or pipe the key in to keep it out of your shell history: `l8s key close < key.txt`.

   Only members of the `l8s:operators` group issue keys. `l8s key` acts as that group, as the user who ran `l8s install`; `--as` and `--as-group` change that. A cluster admin can act as the group, and so can issue keys for any User in any namespace. To let someone else issue keys, add that person to the group in your cluster's authentication.

5. Give alice the key, the gateway's URL, and the certificate to trust. Check the key first:

   ```bash
   export L8S_KEY=<the key>
   eval "$(l8s env)"
   printf 'Authorization: Bearer %s\n' "$OPENAI_API_KEY" | curl --cacert "$L8S_CA" -H @- "$OPENAI_BASE_URL/models"
   ```

   ```powershell
   $env:L8S_KEY = '<the key>'
   l8s env | Invoke-Expression
   curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA --variable '%OPENAI_API_KEY' --expand-header 'Authorization: Bearer {{OPENAI_API_KEY}}' "$env:OPENAI_BASE_URL/models"
   ```

   `l8s env` sets `OPENAI_BASE_URL`, `L8S_MCP_URL`, the gateway's `/mcp`, `OPENAI_API_KEY` from `L8S_KEY`, and `L8S_CA`, the certificate's path: the CA with cert-manager, or else the gateway's own. On Windows it prints PowerShell, and sets nothing without a key. Apps trust the certificate for this URL only, never system-wide.

   - **Python's OpenAI SDK** reads the URL and key from the same variables. Outside a namespace `l8s connect` set up, give it a client that trusts only `L8S_CA`, and leave Python's certificate bundle and `SSL_CERT_FILE` alone:

     ```python
     import os
     import ssl

     import httpx
     from openai import OpenAI

     trust = ssl.create_default_context(cafile=os.environ["L8S_CA"])
     client = OpenAI(http_client=httpx.Client(verify=trust))
     ```

   - **Node.js:** `l8s env` sets `NODE_EXTRA_CA_CERTS`, which Node adds to its own CAs.
   - **Other apps:** enter the URL, the key, and the CA file in the app's settings. [Connect apps](connect-apps.md) shows `l8s connect` for apps in the cluster, and Open WebUI, Continue, and n8n.

   Apps name a model as `models` does. They can use the routes the [features table](models.md#what-lemonade-features-work-and-how-to-set-them) marks Yes. `/v1/models` lists the models the key's tags reach, and `/mcp` serves [shared tools](shared-tools.md). Every route takes the key as `Authorization: Bearer` or `x-api-key`, which Anthropic's SDKs send. Every answer names the model as the app asked.

[design.md](../design.md#the-gateway) says what the gateway does with each request. It adds the `L8s-Label` header to every answer to a valid key, as [label.schema.json](../../deploy/chart/lemonnetes/label.schema.json) describes. Its prompt cache is shared within the same tags, never across them ([a stated risk](../security.md#threats)). design.md also covers the [fields](../design.md#field-rules-per-route) it refuses, its [bounds](../design.md#bounds-before-and-after-the-key), and [revocation](../design.md#revocation). [Size engines](models.md#size-engines) says how many conversations the cache holds, and [Errors from the gateway](troubleshooting.md#errors-from-the-gateway) lists each refusal. Five bounds are settings:

- `gateway.connectionsPerSource`, 64 by default, caps one address's share of the gateway's 512 connections. Behind a LoadBalancer that rewrites clients' addresses, all clients share it. Where your distribution supports it, `service: {externalTrafficPolicy: Local}` keeps them apart.
- `gateway.idleTimeoutSeconds`, 60 by default, ends a silent stream without its final event, so clients see it cut off, and closes the connection of a client that reads none of its answer for as long.
- `gateway.slotWaitSeconds`, 300 by default, is how long a request waits for a slot behind others before 429 `engine_busy`. An agent's side request waits behind its own turn, for example.
- `gateway.holdSeconds`, 120 by default, is how long a request waits for its engine to be ready, as while Lemonade restarts, before 503 `not_ready`.
- `gateway.headersTimeoutSeconds`, 600 by default, is how long an answer that isn't streamed gets to load, prefill, and generate. It's also how long `/v1/messages` may be silent. Raise it on the CPU, where a long answer takes longer.

A namespace admin without cluster-wide rights follows [Install as a namespace admin](other-distributions.md#install-as-a-namespace-admin).

## Run it without the gateway

Set `gateway: {enabled: false}` in a values file, at install or upgrade, with `engines: []` if you declared engines, which only the gateway routes to. Lemonade's own Service then takes port 13308. Apps reach it through a port-forward, with Lemonade's `api-key`. Other computers need an SSH forward too, such as `ssh -N -L 13308:localhost:13308 <you>@<host>`. Every app shares the one key, and every conversation shares the engines. Jobs stop and start Lemonade's pod around an upgrade's download, so Helm returns before the new pod is ready; wait for it before the port-forward:

```bash
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
kubectl -n lemonade port-forward svc/lemonade 13308 >/dev/null &
export OPENAI_BASE_URL=http://localhost:13308/v1
export OPENAI_API_KEY=$(kubectl -n lemonade get secret lemonade-api-key -o go-template='{{index .data "api-key" | base64decode}}')
```

On Windows, in PowerShell:

```powershell
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
Start-Job { kubectl -n lemonade port-forward svc/lemonade 13308 } | Out-Null
$env:OPENAI_BASE_URL = 'http://localhost:13308/v1'
$env:OPENAI_API_KEY = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String((kubectl -n lemonade get secret lemonade-api-key -o jsonpath='{.data.api-key}')))
```

The port-forward follows one pod, so start it again after an upgrade or restart.

## Issue new keys

The `lemonade-api-key` Secret holds two keys. The `api-key` serves apps without the gateway, and only the gateway with it. The `admin-api-key` can also change Lemonade's settings, so keep it to yourself. `kubectl -n lemonade exec deploy/lemonade -- lemonade ...` uses it inside the pod. To replace both, run `l8s install` with the flags you installed with, such as `--cpu` or `--no-k3s`:

```bash
kubectl -n lemonade delete secret lemonade-api-key
l8s install
kubectl -n lemonade rollout restart deploy/lemonade
```

The old keys stop working once the pod restarts. With the gateway, also run `kubectl -n lemonade rollout restart deploy/lemonade-gateway`. Until then, apps get `engine_misconfigured`. With your own Secret, replace its keys and run only the restarts. Helm's `sh.helm.release.v1.lemonade.*` Secrets keep the old keys for up to `--history-max` revisions, readable by anyone who reads the namespace's Secrets.

## Back up and restore

What to keep, by what losing it costs. On K3s's local-path storage, each volume is a directory under `/var/lib/rancher/k3s/storage` on its host.

| What | Where | Lost without a backup |
| --- | --- | --- |
| K3s's datastore and token: Users, keys, engines, Tools, and every Secret, the gateway's certificate, Lemonade's keys, and workspaces' keys among them | `db` and `token` in `/var/lib/rancher/k3s/server` on the K3s server | Every key, User, and setting: people need new keys, and apps the new certificate |
| Open WebUI's accounts and chats | Its volume | Every chat |
| Coder's accounts and templates | Its PostgreSQL | Coder's users and templates |
| Workspaces' files | Each workspace's volume | Work not pushed elsewhere |
| zot's images, with several hosts | Its volume | The images it holds |
| The models | Their volume | Only time: the next install downloads them again, checked against their pins |

**K3s's datastore** is SQLite, since `l8s install` sets no `--cluster-init`, so K3s's `etcd-snapshot` doesn't apply. On the K3s server, stop K3s, keep its datastore and token with the two files `l8s install` writes beside them, and start it again. Keep the archive off the host and encrypted, since its token decrypts every Secret in it; `install` writes it readable only by you, even over an earlier one:

```bash
sudo systemctl stop k3s
sudo tar -C /var/lib/rancher/k3s/server -czf - db token audit.yaml psa.yaml | install -m 600 /dev/stdin "k3s-server-$(date +%F).tgz"
sudo systemctl start k3s
```

To restore, on a K3s server `l8s install` set up the same way, at the same K3s version, put the archive in place of the server's folder:

```bash
sudo systemctl stop k3s
sudo mv /var/lib/rancher/k3s/server /var/lib/rancher/k3s/server.before
sudo install -d -m 700 /var/lib/rancher/k3s/server /var/lib/rancher/k3s/server/logs
sudo tar -C /var/lib/rancher/k3s/server -xzf k3s-server-2026-12-16.tgz
sudo systemctl start k3s
```

K3s makes its certificates and the Secrets' key again from the datastore, with the token. Without the token, it stops with `bootstrap data already found and encrypted with different token`; over a folder a server already ran from, it stops, naming files "newer than datastore". In a K3s v1.37.2 container with `--secrets-encryption`, a Secret came back readable this way; the steps above, with systemd, are untested.

Keys closed since the backup work again once it's restored. Before anyone uses the cluster, close them all, and issue new ones as [Give each person a key](#give-each-person-a-key) says. Then check that `l8s status` shows every engine ready, and that a new key gets its model list:

```bash
kubectl -n lemonade delete sessions.l8s.lemonade-server.ai --all
```

Between K3s's start and that line, the old keys work.

**Volumes:** copy each volume's folder while its pods are stopped, such as with Open WebUI's StatefulSet scaled to 0, or dump Coder's database: `kubectl -n coder exec deploy/postgres -- pg_dump -U coder coder > coder.sql`. [Velero](https://velero.io/docs/main/file-system-backup/), with `velero install --use-node-agent` and `velero backup create l8s --default-volumes-to-fs-backup`, takes the cluster's objects and volumes, but its file-system backup skips `hostPath` volumes, which local-path makes unless its StorageClass's volume type is `local`. Velero is untested with Lemonnetes.

## Collect its metrics

With the gateway, skip this section: [Watch the hosts on a dashboard](dashboards.md) collects Lemonade's metrics through the gateway, with no key.

Lemonade serves `/metrics`: requests, tokens, time to first token, throughput, loaded models, and llama.cpp's metrics per loaded model. Reading them takes the `api-key`, which can also call the API. The Prometheus Operator copies the key into its generated configuration Secret, so anyone who reads Secrets in Prometheus's namespace can call the API. `lemonade_cpu_usage_percent` and `lemonade_memory_used_gb` are the host's, not the pod's.

The pod's NetworkPolicy keeps Prometheus out. Admit Prometheus with a NetworkPolicy of your own, which adds to the chart's. This one admits Prometheus pods in `monitoring`, so match its selectors to yours. It opens Lemonade's whole port, since a NetworkPolicy can't tell paths apart:

```bash
kubectl -n lemonade apply -f - <<'EOF'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: lemonade-metrics
spec:
  podSelector:
    matchLabels:
      app.kubernetes.io/name: l8s
      app.kubernetes.io/instance: lemonade
      app.kubernetes.io/component: lemonade
  policyTypes:
    - Ingress
  ingress:
    - from:
        - namespaceSelector:
            matchLabels:
              kubernetes.io/metadata.name: monitoring
          podSelector:
            matchLabels:
              app.kubernetes.io/name: prometheus
      ports:
        - port: 13305
          protocol: TCP
EOF
```

In PowerShell, pipe the YAML as a here-string to `kubectl -n lemonade apply -f -`.

With the Prometheus Operator, the chart can then make a PodMonitor that sends the key. By default, kube-prometheus-stack picks up only monitors labeled `release=<its release name>`. For a release named kube-prometheus-stack, save as `podmonitor.yaml`:

```yaml
metrics:
  podMonitor:
    enabled: true
    labels:
      release: kube-prometheus-stack
```

```bash
l8s install --values podmonitor.yaml
```

Prometheus's Targets page then lists `podMonitor/lemonade/lemonade/0` as up, and `lemonade_server_up` returns 1.

Before you remove the Prometheus Operator's CRDs, turn the monitor off with `metrics: {podMonitor: {enabled: false}}` in an upgrade. Otherwise every later upgrade and rollback fails. If the CRDs are already gone, apply the PodMonitor CRD again, then upgrade with the monitor off.

Without the Prometheus Operator, admit your scraper the same way. Scrape `lemonade.lemonade.svc:13308` with the `api-key` as bearer token.

## Uninstall

For each host that joined with `l8s join`, run `l8s node remove <name>` on the server, which stops it serving, then on that host, and last on the host that ran `l8s install`:

```bash
l8s uninstall
```

On a joined host, it removes K3s's agent and the files and ufw rules `l8s join` added, and sets the kernel's settings back, as below. Its Node stays on the server, NotReady, until `kubectl delete node <name>` there, so it keeps K3s's node password, `/etc/rancher/node/password`, which the host needs to join again under that name until then. While hosts are joined, or while K3s doesn't answer, so it can't tell, the server's `l8s uninstall` refuses to remove K3s, and names the hosts; `--force-agents` removes it anyway.

Where `l8s install` installed K3s, it runs K3s's [uninstall script](https://docs.k3s.io/installation/uninstall), which deletes all K3s stored, the release, models, and keys included, then deletes K3s's node password, which the script keeps, and the registry's CA from l8s's config directory. `l8s install` records in `config.json` whether it installed K3s or found it running, and the uninstall that removes K3s clears that record. Where it found K3s running, as on a host set up before l8s kept that record, `l8s uninstall` keeps K3s, as `--keep-k3s` does, and says so, and `--remove-k3s` removes it with all it stored. On a cluster l8s didn't install, and with `--keep-k3s`, it uninstalls the release, then deletes what Helm leaves: the download, stop, and start Jobs, and the objects they use; with hosts, zot's volume and the registry-status Job; the `lemonade-metrics` policy, if you made it; the copy of the policy on Lemonade's pods, and its binding, that the chart's hook makes; and once no other Helm release is in the namespace, your `l8s-registry-tls` Secret and the proxy's Secret.

On each host, it then removes the `l8s-no-panic-reboot` unit, if `--no-panic-reboot` added it, and the GPU isolation rule, if `l8s install` or `l8s join` wrote it, setting each GPU's `enforce_isolation` back to 0; with `--keep-k3s` on the server, only once no Lemonade pod, of any release, runs on its Node, and sets the kernel settings the kubelet changed back to what they were before `l8s install` or `l8s join` first changed them, as each recorded in `/etc/sysctl.d/90-kubelet.conf.before`, removing `/etc/sysctl.d/90-kubelet.conf`. Where K3s or a kubelet ran before l8s, or its settings stayed until a reboot, the record holds the kernel's defaults. Where `90-kubelet.conf` was there before l8s, there's no record, and it keeps that file and the settings. While a kubelet, K3s, or RKE2 runs on the host, it keeps them too, and says so. Where an `l8s install` or `l8s join` stopped before K3s started, it removes the files it left. `l8s uninstall --dry-run` prints each step. A run that stops partway finishes when you run it again.

On a cluster l8s didn't install, and with `--keep-k3s` on one it did, it keeps:

- **The models' volume,** so a reinstall downloads nothing again. `--remove-models` deletes it.
- **The Users and keys, and the gateway's certificate,** with cert-manager its CA's Certificate and Secret, which Helm keeps too. A reinstall serves them again, so every key that's still open keeps working, and apps keep trusting the gateway. Close keys with `l8s key close`. `--remove-keys` deletes the certificate and the custom resource definitions, with every User and key on the cluster, every install's; it asks first, unless you pass `--yes`.
- **K3s,** with `--keep-k3s`, the files l8s wrote for it, and AMD's GPU device plugin, which other releases and GPU workloads on the cluster may use; `helm -n kube-system uninstall amd-gpu` removes the plugin. It removes the load balancer's label on the server's Node, which [several hosts](several-hosts.md) adds; and the gateway's image that `l8s install --image-archive` put in K3s's images directory. It takes l8s's entries out of K3s's `registries.yaml`, with the registry's CA they name, putting back the file as l8s found it if nothing else changed since. K3s reads that file as it starts: `--restart-k3s` restarts it now.
- **With several hosts and `--keep-k3s`, each host's image copies:** on each host, `sudo k3s crictl rmi` each image that `sudo k3s crictl images` lists under the registry's address.
- **On Windows, Rancher Desktop.** Reset Kubernetes, on its Troubleshooting page, removes the rest.
- **With tools, agent-sandbox,** and its namespace, `agent-sandbox-system`: `kubectl delete -f agent-sandbox.yaml`.

It keeps the `lemonade` namespace, as `helm uninstall` does, and says how to delete it: `kubectl delete namespace lemonade`.
