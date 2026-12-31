# Run Lemonade on Kubernetes

This playbook runs Lemonnetes day to day: its settings, people's keys, backups, metrics, and uninstall. It picks up after the [Quickstart](quickstart.md), and [design.md](../design.md) defines its terms, such as label, engine, Session, and control. Other playbooks:

- **For people:** [Connect apps to the gateway](connect-apps.md), and [Run the demo](run-the-demo.md).
- **For operators:** [Serve models](models.md), [Run it on several hosts](several-hosts.md), [Watch the hosts on a dashboard](dashboards.md), [Upgrade](upgrade.md), and [Troubleshooting and questions](troubleshooting.md).
- **For builders:** [Host agents with Coder](agents-with-coder.md), [Give keys shared tools](shared-tools.md), [Run AMD's solution blueprints](blueprints/README.md), and [Run it on other distributions, Windows, and macOS](other-distributions.md).

## Requirements

- **Linux on x86-64, or on Arm with `--cpu`,** with `curl`, WireGuard in the kernel (Linux 5.6 and later), and an AMD GPU with the kernel's amdgpu driver, or `--cpu`. Lemonade's GPU builds are x86-64 only, so the chart runs Lemonade on x86-64 nodes for models that need one, as every recipe but `llamacpp` does.
- **`kernel.yama.ptrace_scope` of 1 or more,** Ubuntu's default, so an engine can't read another engine's memory through ptrace. `l8s install` stops at 0.
- **Helm:** `l8s` runs its own Helm v4.3.3, which it fetches into its cache, checked by SHA-256. With no internet, put that release's `helm` at `~/.cache/l8s/helm-v4.3.3/helm` (`%LOCALAPPDATA%\l8s\helm-v4.3.3\helm.exe` on Windows) first. Set `L8S_HELM` to use your own Helm 4, for example an approved or offline one. To run Helm yourself, use 3.17.0 or later.
- **Port 13308,** so a Lemonade already on the host keeps its 13305. The two then share the GPU's memory with nothing dividing it.
- **Windows:** Windows 11 or Windows Server 2025 on x64, with WSL (`wsl --install`) and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), set up as the [Quickstart](quickstart.md#on-windows) says. Engines run on the CPU: pods can't use WSL2's `/dev/dxg`.
- **macOS:** a Mac with Apple silicon or an Intel chip, with [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), set up as the [Quickstart](quickstart.md#on-a-mac) says. Engines run on the CPU, and on Apple silicon only `llamacpp` models; Rancher Desktop's virtual machine gives pods no GPU yet.
- **Disk for the audit log:** `l8s install --audit-days` sets how long K3s keeps its audit log, 14 days by default ([disk use](troubleshooting.md#the-hosts-disk-fills-up)).
- **The CLI alone** runs on Linux, macOS, and Windows, on x86-64 or Arm, and manages a cluster elsewhere with `l8s install --no-k3s` and its other commands, as on Windows on Arm, where Rancher Desktop doesn't run. `l8s join` joins only Linux hosts, so a Windows PC or a Mac is the only host of the Lemonnetes it installs.

### What `l8s install` sets on the host

- **K3s,** with WireGuard between hosts and K3s's embedded registry, and AMD's GPU device plugin.
- **Reboot after a kernel panic,** as every kubelet sets; on a shared machine, pass `--no-panic-reboot` to `l8s install` and `l8s join` ([why](../security.md#the-clusters-own-hardening)).
- **GPU isolation,** except with `--cpu`: amdgpu's `enforce_isolation` and its cleaner shader on each GPU that offers them, so GPU processes take turns and local memory is cleared between them. On a GPU without either, Lemonade won't start engines of more than one label ([why, and its cost](../design.md#the-back-end-and-gpu-local-memory-cleared)). `--no-gpu-isolation` turns it off.

## Behind a corporate proxy

Set the proxy in your shell, then run `l8s install` or `l8s join` there. They read `HTTPS_PROXY`, `HTTP_PROXY`, and `NO_PROXY`, in either case. `--dry-run` shows what they pass on, with credentials as `***`:

```bash
export HTTPS_PROXY=http://proxy.example.lan:3128 NO_PROXY=.example.lan
```

What uses it:

- **K3s and its image pulls** get it from `/etc/rancher/k3s/l8s-proxy.env`, which only root reads. Its `NO_PROXY` always holds local, private, and cluster addresses; on a joined host, the server's name; then yours. Add the host's public addresses, if any.
- **The download and ROCm build Jobs** fetch through it, and may reach the internet only through it. `l8s install` sets the chart's `proxy` values for them, with `--no-k3s` too; a `--values` file of yours overrides them. With Helm alone, set `proxy.https`, `proxy.noProxy`, and, for a proxy named by its host name, its addresses in `proxy.cidrs`.
- **On Windows,** set it in Rancher Desktop first, in **Preferences**, **WSL**, **Proxy**, an [experimental setting](https://docs.rancherdesktop.io/ui/preferences/wsl/proxy/).
- **Credentials in the URL,** as in `http://alice:s3cret@proxy.example.lan:3128`, stay out of the chart's values: `l8s install` puts the URL in the Secret `l8s-proxy`, and sets `proxy.existingSecret` to it. With Helm, make that Secret yourself, with the URL under `url`, and set `proxy.existingSecret` to it and `proxy.https` to the URL without credentials. Anyone who may read Secrets in the namespace can read them.

**A network that inspects TLS,** with a proxy or without one, re-signs HTTPS with a CA of its own, which the host trusts but the download and ROCm build Jobs don't, so their downloads fail with curl's code 60. On a Mac, `l8s install` passes the CAs added to the System and login keychains, where a managed Mac's device management puts them; `--dry-run` says how many. Elsewhere, pass the network's root certificate in PEM with `l8s install --trust-ca FILE`; `--trust-ca none` passes none. A `--values` file of yours overrides either. With Helm alone, set `trustedCAs` to the PEM, or `trustedCAsConfigMap` to a ConfigMap with it under `ca.crt`. The Jobs trust it besides the public CAs; Lemonade's pod, which never reaches the internet, doesn't.

## Verify a release

Check that a release's files came from Lemonnetes's own Release workflow before you install them. You need the [GitHub CLI](https://cli.github.com), signed in with `gh auth login`, or cosign without a GitHub account, as below. The commands work in bash and PowerShell.

**The chart:**

```bash
helm pull oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha.1
gh attestation verify lemonnetes-0.1.0-alpha.1.tgz --repo lemonade-sdk/lemonnetes --signer-workflow lemonade-sdk/lemonnetes/.github/workflows/release.yml --source-ref refs/tags/v0.1.0-alpha.1
```

Then install as the [Quickstart](quickstart.md#1-install) does, adding `--chart lemonnetes-0.1.0-alpha.1.tgz` to `l8s install`, so Helm installs the file you verified. Its values pin every image by digest: the gateway's, the docs fetcher's, the slim Lemonade image, and Lemonade's own, which vLLM engines and `slim: false` run.

**The CLI,** with the file for your computer, such as `l8s-linux-amd64`, `l8s-macos-arm64`, or `l8s-windows-amd64.exe`:

```bash
gh release download v0.1.0-alpha.1 --repo lemonade-sdk/lemonnetes --pattern l8s-linux-amd64
gh attestation verify l8s-linux-amd64 --repo lemonade-sdk/lemonnetes --signer-workflow lemonade-sdk/lemonnetes/.github/workflows/release.yml --source-ref refs/tags/v0.1.0-alpha.1
```

Every file on the release verifies the same way, the `.deb` and `.rpm` among them. `SHA256SUMS` lists each file's SHA-256, for `sha256sum -c SHA256SUMS --ignore-missing`.

**On a Mac,** download the CLI with curl in a terminal: macOS blocks a file a browser downloads, since the CLI isn't notarized yet. Check it against `SHA256SUMS` before it goes on your PATH. On an Intel Mac, use `l8s-macos-amd64`:

```bash
curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-macos-arm64
curl -fsSLO --retry 5 --retry-all-errors --connect-timeout 20 https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/SHA256SUMS
shasum -a 256 -c SHA256SUMS --ignore-missing
sudo install -d /usr/local/bin
sudo install -m 0755 l8s-macos-arm64 /usr/local/bin/l8s
l8s --version
```

**The images,** `oci://ghcr.io/lemonade-sdk/l8s-gateway:0.1.0-alpha.1`, `oci://ghcr.io/lemonade-sdk/l8s-docs-fetch:0.1.0-alpha.1`, and `oci://ghcr.io/lemonade-sdk/l8s-lemonade:0.1.0-alpha.1`, verify the same way, each architecture's by its own digest. Each has attested provenance and an attested SPDX SBOM, and [THIRD-PARTY.md](../../THIRD-PARTY.md) lists what the SBOMs leave out. Each CLI file's SBOM is on the release as `<file>.sbom.spdx.json`. `gh attestation verify --bundle-from-oci` checks the attestations' copies on ghcr.io.

**With cosign,** for tools such as Kubernetes admission policies: the Release workflow signs its attestations on ghcr.io keylessly, at the release's tag. With [cosign](https://docs.sigstore.dev/cosign/) 3:

```bash
cosign verify-attestation --type slsaprovenance1 ghcr.io/lemonade-sdk/l8s-gateway:0.1.0-alpha.1 --certificate-oidc-issuer https://token.actions.githubusercontent.com --certificate-identity https://github.com/lemonade-sdk/lemonnetes/.github/workflows/release.yml@refs/tags/v0.1.0-alpha.1
```

The same command checks `ghcr.io/lemonade-sdk/l8s-docs-fetch:0.1.0-alpha.1`, `ghcr.io/lemonade-sdk/l8s-lemonade:0.1.0-alpha.1`, `ghcr.io/lemonade-sdk/charts/lemonnetes:0.1.0-alpha.1`, and `ghcr.io/lemonade-sdk/charts/lemonnetes-crds:0.1.0-alpha.1`, and each architecture's image.

**Without a GitHub account,** [cosign](https://docs.sigstore.dev/cosign/) 3 checks the same attestations, with jq in bash. The chart, by the digest `helm pull` prints, then installed with `--chart` as above:

```bash
digest=$(helm pull oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha.1 2>&1 | sed -n 's/^Digest: //p')
cosign verify-attestation --type slsaprovenance1 "ghcr.io/lemonade-sdk/charts/lemonnetes@$digest" --certificate-oidc-issuer https://token.actions.githubusercontent.com --certificate-identity https://github.com/lemonade-sdk/lemonnetes/.github/workflows/release.yml@refs/tags/v0.1.0-alpha.1
```

```powershell
$digest = (helm pull oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha.1 2>&1 | ForEach-Object { "$_" } | Select-String '^Digest: (.+)$').Matches[0].Groups[1].Value
cosign verify-attestation --type slsaprovenance1 "ghcr.io/lemonade-sdk/charts/lemonnetes@$digest" --certificate-oidc-issuer https://token.actions.githubusercontent.com --certificate-identity https://github.com/lemonade-sdk/lemonnetes/.github/workflows/release.yml@refs/tags/v0.1.0-alpha.1
```

A file from the release, such as the CLI, by its provenance, which GitHub's API gives without a sign-in, 60 requests an hour from one address, or more with a token in `GITHUB_TOKEN`, which the commands send. On a Mac, use `shasum -a 256` in place of `sha256sum`:

```bash
printf 'Authorization: Bearer %s\n' "${GITHUB_TOKEN:-}" | curl -fsSL ${GITHUB_TOKEN:+-H @-} -o l8s.json "https://api.github.com/repos/lemonade-sdk/lemonnetes/attestations/sha256:$(sha256sum l8s-linux-amd64 | cut -d' ' -f1)"
jq '[.attestations[].bundle | select(.dsseEnvelope.payload | @base64d | fromjson | .predicateType == "https://slsa.dev/provenance/v1")][0]' l8s.json > l8s.sigstore.json
cosign verify-blob-attestation --bundle l8s.sigstore.json --type slsaprovenance1 --certificate-oidc-issuer https://token.actions.githubusercontent.com --certificate-identity https://github.com/lemonade-sdk/lemonnetes/.github/workflows/release.yml@refs/tags/v0.1.0-alpha.1 l8s-linux-amd64
```

```powershell
$sha = (Get-FileHash l8s-windows-amd64.exe -Algorithm SHA256).Hash.ToLower()
$headers = if ($env:GITHUB_TOKEN) { @{ Authorization = "Bearer $env:GITHUB_TOKEN" } } else { @{} }
$attestations = (Invoke-RestMethod -Headers $headers "https://api.github.com/repos/lemonade-sdk/lemonnetes/attestations/sha256:$sha").attestations
$bundle = $attestations.bundle | Where-Object { ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($_.dsseEnvelope.payload)) | ConvertFrom-Json).predicateType -eq 'https://slsa.dev/provenance/v1' } | Select-Object -First 1
[IO.File]::WriteAllText((Join-Path $PWD l8s.sigstore.json), (ConvertTo-Json $bundle -Depth 100))
cosign verify-blob-attestation --bundle l8s.sigstore.json --type slsaprovenance1 --certificate-oidc-issuer https://token.actions.githubusercontent.com --certificate-identity https://github.com/lemonade-sdk/lemonnetes/.github/workflows/release.yml@refs/tags/v0.1.0-alpha.1 l8s-windows-amd64.exe
```

Only the Release workflow, run for a `v*` tag, makes these attestations, so a file that verifies came from an admin's release. That rests on the repository's settings in [RELEASING.md](../../.github/RELEASING.md#one-time-settings): only admins can create `v*` tags, a published release can't change, and the `release` environment needs an admin's approval.

## Point kubectl and Helm at the cluster

On Linux, `l8s install` keeps K3s's kubeconfig in l8s's directory. Point kubectl at it, and put the Helm `l8s` fetched on your `PATH`, as these playbooks expect. On [Windows and a Mac](other-distributions.md#windows-and-macos), Rancher Desktop's kubectl and Helm need nothing more.

```bash
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
export PATH=${XDG_CACHE_HOME:-$HOME/.cache}/l8s/helm-v4.3.3:$PATH
```

## Lemonade's pod

Both run the same Lemonade server. Lemonade's Linux package runs it as `lemond`, a systemd service, at `localhost:13305` with no key by default. Lemonnetes runs it on K3s, behind a gateway:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/lemonade-on-kubernetes.dark.svg">
  <img alt="Apps on any computer reach the gateway over HTTPS on port 13308, each with a person's key; the gateway checks the key and routes by its tags to Lemonade's pod, which runs the slim image or Lemonade's own, non-root, with a read-only root filesystem and no capabilities. A NetworkPolicy lets only the gateway in and nothing out. The pod mounts the volume lemonade-models, with models, backends, and config, which the download Job fills from the internet, beside Lemonade or while it's stopped; a Secret holds Lemonade's key, for the gateway, and an admin key; AMD's GPU device plugin gives the pod amd.com/gpu, the GPU." src="../assets/lemonade-on-kubernetes.light.svg" width="720">
</picture>

## Change a setting

Put the setting in a values file, and upgrade with `l8s install --values`. Your other settings stay, and the rest take the chart's new defaults. [values.yaml](../../deploy/chart/lemonnetes/values.yaml) lists every setting. For example, to use ROCm, save as `rocm.yaml`:

```yaml
backend: rocm
```

```bash
l8s install --values rocm.yaml
```

Other common settings:

- **Devices, by resource name:** `backend: cpu` and `devices: {amd.com/gpu: 0}` for the CPU only, or `devices: {amd.com/gpu-pro-w7900: 1}` for a GPU under the device plugin's product naming. Yours replace `amd.com/gpu`, and a count of 0 leaves one out, in later upgrades too. Back to the GPU after `--cpu`: [A model runs on the CPU](troubleshooting.md#a-model-runs-on-the-cpu-though-the-host-has-a-gpu).
- **Another Service port:** `service: {port: 13310}`, then use it in the URL. For a port-forward's local port, see [The port-forward fails](troubleshooting.md#the-port-forward-fails).
- **Lemonade's settings,** by their names in its `config.json`, such as `settings: {ctx_size: 8192}`, never through Lemonade itself ([which, and why](models.md#what-lemonade-features-work-and-how-to-set-them)).
- **The pod's CPU and memory, on a shared host:** `resources: {requests: {cpu: 2, memory: 8Gi}}`. A memory limit needs room for models held in host memory, and `settings.ctx_size`, or Lemonade sizes the context past it.
- **The node, in a cluster with several:** `nodeSelector`, `tolerations`, and `affinity`, which the download Job takes too. On K3s's default storage, set them at install: the volume stays on its first pod's node.
- **Keys from your own Secret:** `apiKey: {existingSecret: <name>}`, with two different, non-empty keys, `api-key` and `admin-api-key`. [GitOps tools](other-distributions.md#gitops-tools) need it.
- **Leaving out models or engines:** a file's `models` and `engines` replace the release's. `l8s install` refuses a file that leaves out one the release has, and names it, unless you add `--allow-removal`.
- **The volume's size and storage class** can't change in an upgrade. Set them at install.

## Give each person a key

A key carries the tags of the data in its conversations, and reaches only engines that serve exactly those tags. The gateway checks it on every request, over HTTPS on port 13308, from any computer that reaches the host. Without `engines`, the chart makes one engine per chat model in `models`, for keys with no tags.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/key-path.dark.svg">
  <img alt="alice's key, labeled finance, and a key with no label both ask for Qwen3-4B-Instruct-2507-GGUF. The gateway sends alice's requests only to the engine qwen-finance, and the other key's only to qwen-public. Both engines serve the same model in one Lemonade pod, each in its own process with its own prompt cache." src="../assets/key-path.light.svg" width="720">
</picture>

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

   They take the default `ctxSize`, so on the CPU, Lemonade's container asks Kubernetes for 10,194 MiB of memory for the two. [Size engines](models.md#size-engines) gives each engine's context and memory.

2. Upgrade with them, and check that each engine is ready. `--allow-removal` lets them replace the default engines:

   ```bash
   l8s install --values engines.yaml --allow-removal
   l8s status
   ```

   `l8s status` lists `lemonade-qwen-finance-…` with the tags `finance`, and `lemonade-qwen-public-…` with `public`.

3. Add a User for each person, with the tags the User is cleared for:

   ```bash
   l8s user add alice --clearance finance
   ```

   Run it again to change alice's clearance. `l8s user list` lists Users, and `l8s user remove alice` removes alice and closes every key alice holds.

4. Issue a key. `l8s key create` saves it for your own `l8s env`, `--print` prints it once to hand on, and `--secret <namespace>/<name>` writes it into a Secret. Lemonnetes keeps only its SHA-256:

   ```bash
   l8s key create --user alice --label finance --expires 30d --print
   ```

   `--label` sets the key's tags, within alice's clearance. A key without one reaches only engines with no tags, such as the default ones. A key lasts at most `sessions.maxLifetimeDays`, 30 days by default. `l8s key list` lists keys by ID, and `l8s key close <ID>` closes one; or pipe the key in, `l8s key close < key.txt`, to keep it out of your shell history.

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

   The answer lists the models alice's key reaches, here `Qwen3-4B-Instruct-2507-GGUF`. Windows's `curl.exe` checks whether a certificate was revoked, which the gateway's CA can't say, so it needs `--ssl-revoke-best-effort`.

   `l8s env` sets `OPENAI_BASE_URL`; `L8S_MCP_URL`, the gateway's `/mcp`; `OPENAI_API_KEY`, from `L8S_KEY`, else the key `l8s key create` saved; and `L8S_CA`, the certificate's path: the CA with cert-manager, or else the gateway's own. On Windows it prints PowerShell, and sets nothing without a key. Apps trust the certificate for this URL only, never system-wide. [Connect apps](connect-apps.md) shows Python's OpenAI SDK, Node.js, `l8s connect` for apps in the cluster, and Open WebUI, Continue, and n8n.

   Apps name a model as `models` does, send the key as `Authorization: Bearer` or `x-api-key`, and use the routes the gateway [serves](models.md#what-lemonade-features-work-and-how-to-set-them), and `/mcp` for [shared tools](shared-tools.md).

A namespace admin without cluster-wide rights follows [Install as a namespace admin](other-distributions.md#install-as-a-namespace-admin) instead.

### Good to know

- **Who issues keys:** members of the `l8s:operators` group, which `l8s key` acts as; `--as` and `--as-group` change that. A cluster admin can act as the group, so can issue keys for any User in any namespace. To let someone else issue keys, add them to the group in your cluster's authentication.
- **One gateway per namespace,** since control, the policy inside it, reads every engine there, so a second release there refuses to install.
- **Address:** the gateway's Service is a [LoadBalancer](other-distributions.md#a-loadbalancer). Its certificate names the gateway's Service names, `localhost`, 127.0.0.1, `tls.ipAddresses`, and `tls.dnsNames`, or with neither set, the node's InternalIP and ExternalIP, where K3s's ServiceLB serves it. A certificate of your own must name `localhost` for `l8s forward`. When they change, apps must trust the new CA or certificate.
- **Certificate:** from cert-manager if it's installed, otherwise from the chart; `tls.source: cert-manager` or `chart` fixes the choice. `tls.existingSecret` takes your own `kubernetes.io/tls` Secret with `ca.crt`.
  - **The chart's own** is signed by a CA the chart makes for it alone, and lasts 825 days. The `lemonade-gateway-tls` Secret keeps it across upgrades and uninstalls. A rollback reapplies the old one.
  - **cert-manager's** is signed by the install's own CA and renewed by cert-manager, so apps notice only a new CA.
  - **Expiry:** `l8s status` shows when it expires, and for the chart's own, when an upgrade starts replacing it.
- **Priority:** the gateway, Lemonade, and the tools share the chart's PriorityClass, which keeps them on a node short of memory and never preempts other pods.
- **What the gateway does with each request** is in [design.md](../design.md#the-gateway). It adds the `L8s-Label` header to every answer to a valid key, as [label.schema.json](../../deploy/chart/lemonnetes/label.schema.json) describes, and shares its prompt cache within the same tags, never across them ([a stated risk](../security.md#threats)). [Errors from the gateway](troubleshooting.md#errors-from-the-gateway) lists each refusal.

### Tune the gateway

Five of the gateway's [bounds](../design.md#bounds-before-and-after-the-key) are settings. Behind a LoadBalancer that rewrites clients' addresses, all clients share `gateway.connectionsPerSource`; `service: {externalTrafficPolicy: Local}` keeps them apart, where your distribution supports it. On the CPU, raise `gateway.headersTimeoutSeconds`, which also bounds a `/v1/messages` stream's silence.

## Run it without the gateway

Without the gateway, every app shares Lemonade's one key, and every conversation shares the engines. Set `gateway: {enabled: false}` in a values file, at install or upgrade, with `engines: []` if you declared engines, since only the gateway routes to them. Apps then reach Lemonade's Service, on port 13308, through a port-forward with Lemonade's `api-key`. Other computers need an SSH forward too, such as `ssh -N -L 13308:localhost:13308 <you>@<host>`. Helm returns before the new pod is ready, so wait for it, then start the port-forward:

```bash
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
kubectl -n lemonade port-forward svc/lemonade 13308 >/dev/null &
export OPENAI_BASE_URL=http://localhost:13308/v1
export OPENAI_API_KEY=$(kubectl -n lemonade get secret lemonade-api-key -o go-template='{{index .data "api-key" | base64decode}}')
```

```powershell
kubectl -n lemonade rollout status deploy/lemonade --timeout=15m
Start-Job { kubectl -n lemonade port-forward svc/lemonade 13308 } | Out-Null
$env:OPENAI_BASE_URL = 'http://localhost:13308/v1'
$env:OPENAI_API_KEY = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String((kubectl -n lemonade get secret lemonade-api-key -o jsonpath='{.data.api-key}')))
```

## Issue new keys

The `lemonade-api-key` Secret holds Lemonade's two keys: `api-key`, which serves apps without the gateway, and only the gateway with it; and `admin-api-key`, which can also change Lemonade's settings, so keep it to yourself. To replace both, delete the Secret, and run `l8s install` again, repeating the host's flags you installed with, such as `--cpu`, `--no-k3s`, or `--no-panic-reboot`, but not `--model` or `--values`:

```bash
kubectl -n lemonade delete secret lemonade-api-key
l8s install
kubectl -n lemonade rollout restart deploy/lemonade
```

The old keys stop working once the pod restarts. With the gateway, also run `kubectl -n lemonade rollout restart deploy/lemonade-gateway`; until then, apps get `engine_misconfigured`. With your own Secret, replace its keys and run only the restarts.

## Back up and restore

What to keep:

- **K3s's datastore and token,** `db` and `token` in `/var/lib/rancher/k3s/server` on the K3s server: Users, keys, engines, Tools, and every Secret. Lose them, and people need new keys, and apps the new certificate.
- **Volumes:** Open WebUI's accounts and chats, Coder's PostgreSQL, workspaces' files, and, with several hosts, zot's images. The models' volume costs only time to lose: the next install downloads them again.

### K3s's datastore

It's SQLite, since `l8s install` sets no `--cluster-init`, so K3s's `etcd-snapshot` doesn't apply. **To back up,** stop K3s on the server, archive its datastore and token with the two files `l8s install` writes beside them, and start it again. Keep the archive encrypted and off the host, since its token decrypts every Secret in it; `install` writes it readable only by you, even over an earlier one:

```bash
sudo systemctl stop k3s
sudo tar -C /var/lib/rancher/k3s/server -czf - db token audit.yaml psa.yaml | install -m 600 /dev/stdin "k3s-server-$(date +%F).tgz"
sudo systemctl start k3s
```

**To restore,** on a K3s server `l8s install` set up the same way, at the same K3s version, put the archive in place of the server's folder:

```bash
sudo systemctl stop k3s
sudo mv /var/lib/rancher/k3s/server /var/lib/rancher/k3s/server.before
sudo install -d -m 700 /var/lib/rancher/k3s/server /var/lib/rancher/k3s/server/logs
sudo tar -C /var/lib/rancher/k3s/server -xzf k3s-server-2026-12-16.tgz
sudo systemctl start k3s
```

K3s remakes its certificates and the Secrets' key from the datastore and token. If it doesn't start, see [K3s stops after a restore](troubleshooting.md#k3s-stops-after-a-restore). A Secret came back readable this way in a K3s container; the steps are untested with systemd.

**Then close every key,** since keys closed after the backup work again:

```bash
kubectl -n lemonade delete sessions.l8s.lemonade-server.ai --all
```

Between K3s's start and that line, the old keys work, so run it before anyone uses the cluster. Then issue new keys as [Give each person a key](#give-each-person-a-key) says. `l8s status` should show every engine ready, and a new key should get its model list.

**Volumes:** on K3s's local-path storage, each volume is a folder under `/var/lib/rancher/k3s/storage` on its host. Copy it while its pods are stopped, such as with Open WebUI's StatefulSet scaled to 0. For Coder, dump its database: `kubectl -n coder exec deploy/postgres -- pg_dump -U coder coder > coder.sql`.

## Collect its metrics

This section is for installs without the gateway. With it, [Watch the hosts on a dashboard](dashboards.md) collects Lemonade's metrics through the gateway, with no key. Lemonade serves `/metrics`: requests, tokens, time to first token, throughput, loaded models, and llama.cpp's metrics per loaded model. `lemonade_cpu_usage_percent` and `lemonade_memory_used_gb` are the host's, not the pod's.

> [!WARNING]
> Reading `/metrics` takes the `api-key`, which can also call the API. The Prometheus Operator copies the key into its generated configuration Secret, so anyone who reads Secrets in Prometheus's namespace can call the API.

**Admit Prometheus.** The pod's NetworkPolicy keeps it out, so add one of your own, which adds to the chart's. This one admits Prometheus pods in `monitoring`, so match its selectors to yours. It opens Lemonade's whole port, since a NetworkPolicy can't tell paths apart:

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

**Scrape with the Prometheus Operator.** The chart can make a PodMonitor that sends the key. By default, kube-prometheus-stack picks up only monitors labeled `release=<its release name>`. For a release named kube-prometheus-stack, save as `podmonitor.yaml`:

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

Prometheus's Targets page then lists `podMonitor/lemonade/lemonade/0` as up, and `lemonade_server_up` returns 1. **Without the Prometheus Operator,** admit your scraper the same way, and scrape `lemonade.lemonade.svc:13308` with the `api-key` as bearer token.

## Uninstall

Uninstall host by host, ending with the server.

1. For each host that joined with `l8s join`, run `l8s node remove <name>` on the server, which stops it serving.
2. Run `l8s uninstall` on each of those hosts, and last on the host that ran `l8s install`:

```bash
l8s uninstall
```

Before it removes K3s, or with `--remove-keys` every User and key, it asks you to type yes; `--yes` skips the question, as in a script. `l8s uninstall --dry-run` prints each step first. A run that stops partway finishes when you run it again.

### What it removes

- **K3s, where `l8s install` installed it,** with everything K3s stored: the release, models, and keys included. With it go the keys `l8s key create` saved, l8s's copy of K3s's kubeconfig, the gateway's CA, config.json, and l8s's cache. `--remove-keys` removes the saved keys on any cluster.
- **On the server,** it refuses to remove K3s while hosts are joined, or while K3s doesn't answer, so it can't tell, and names the hosts. `--force-agents` removes it anyway.
- **On a joined host:** K3s's agent, and the files and ufw rules `l8s join` added. Its Node stays on the server, NotReady, until `kubectl delete node <name>` there. Until then, the host keeps its node password, so it can join again under that name.
- **On a cluster l8s didn't install, or with `--keep-k3s`:** the release, and what Helm leaves, such as the download Jobs, zot's volume, the `lemonade-metrics` policy if you made it, and, once no other Helm release is in the namespace, your `l8s-registry-tls` Secret and the proxy's Secret. With `--keep-k3s`, also the `registries.yaml` l8s wrote for K3s, the load balancer's label on the server's Node, and the gateway's image from `--image-archive`. `sudo systemctl restart k3s` has K3s reread `registries.yaml` now.
- **The host's own settings:** the `--no-panic-reboot` unit; the GPU isolation rule l8s wrote, with each GPU back at 0; and the kernel settings the kubelet changed, back to their values before l8s. It keeps the kernel settings, and says so, while a kubelet, K3s, or RKE2 runs, or where `/etc/sysctl.d/90-kubelet.conf` was there before l8s. With `--keep-k3s` on the server, it removes the GPU rule only once no Lemonade pod, of any release, runs on its Node.

### What it keeps

On a cluster l8s didn't install, and with `--keep-k3s` on one it did:

- **The models' volume,** so a reinstall downloads nothing. `--remove-models` deletes it.
- **Users, keys, and the gateway's certificate,** so open keys work again after a reinstall, and apps keep trusting the gateway. Close keys with `l8s key close`. `--remove-keys` deletes the certificate and the custom resource definitions, with every User and key of every install on the cluster; it asks first, unless you pass `--yes`.
- **K3s,** with `--keep-k3s`, and AMD's GPU device plugin, which other workloads may use. `helm -n kube-system uninstall amd-gpu` removes the plugin.
- **Each host's image copies, with several hosts and `--keep-k3s`:** on each host, `sudo k3s crictl rmi` each image that `sudo k3s crictl images` lists under the registry's address.
- **Rancher Desktop, on Windows and a Mac:** Reset Kubernetes, on its Troubleshooting page, removes the rest.
- **agent-sandbox, with tools:** `kubectl delete -f agent-sandbox.yaml` removes it and its namespace, `agent-sandbox-system`.
- **The `lemonade` namespace,** as `helm uninstall` does. `kubectl delete namespace lemonade` deletes it.
