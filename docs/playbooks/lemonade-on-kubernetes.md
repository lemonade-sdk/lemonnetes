# Run Lemonade on Kubernetes

After the README's [Try it](../../README.md#try-it) steps, this playbook covers verifying a release, settings, keys, running without the gateway, metrics, and uninstalling. [design.md](../design.md) defines, at its start, the terms these playbooks use, such as label, engine, Session, and control. Other tasks:

- [Serve models](models.md): declare models, the Lemonade features that work, and engine sizes.
- [Run it on several hosts](several-hosts.md).
- [Give keys shared tools](shared-tools.md): the code runner and the docs fetcher.
- [Run it on other distributions and Windows](other-distributions.md).
- [Connect apps to the gateway](connect-apps.md), [Host agents with Coder](agents-with-coder.md), and [Watch the hosts on a dashboard](dashboards.md).
- [Troubleshooting and questions](troubleshooting.md).

## Requirements

- **Linux:** an AMD GPU, `curl`, and Helm; `l8s install` installs K3s and AMD's GPU device plugin. The host's `kernel.yama.ptrace_scope` must be 1 or more, as on Ubuntu by default, so an engine can't read another engine's memory through ptrace: `l8s install` stops at 0, and on a kernel without Yama, Lemonade starts with a warning in its log.
- **Windows:** an x64 computer with 16 GB of memory, and [Rancher Desktop](https://docs.rancherdesktop.io/getting-started/installation/), which needs Windows 11 or Windows Server 2025, with WSL installed first, and comes with Helm. WSL gives its VM half the computer's memory, and the README's install needs an estimated 7 GB of it: the model's 2.5 GB, 2.25 GiB of KV cache for four requests of 4,096 tokens at once, the gateway's 1 GiB, and K3s. Install WSL with `wsl --install` in a PowerShell opened as administrator, and restart; then install Rancher Desktop, and open a new PowerShell, which finds its `rdctl`, `kubectl`, and `helm`. Rancher Desktop runs on x64 only, so the Windows CLI for Arm, `l8s-windows-arm64.exe`, manages a cluster elsewhere, installing with `--no-k3s` on the cluster its kubeconfig reaches. WSL2 offers the GPU only as `/dev/dxg`, which doesn't work in pods yet, and doesn't offer the NPU, so engines run on the CPU.
- **Port 13308:** Lemonnetes uses it, so a Lemonade already running on the host can keep its 13305. The two then share the GPU's memory, with nothing dividing it, so either can take memory the other needs.
- **Other distributions:** see [Run it on other distributions and Windows](other-distributions.md).

## Verify a release

Verify a release's chart before installing it, with the [GitHub CLI](https://cli.github.com) signed in by `gh auth login`. Each command runs as written in bash or PowerShell:

```bash
helm pull oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha
gh attestation verify lemonnetes-0.1.0-alpha.tgz --repo lemonade-sdk/lemonnetes --signer-workflow lemonade-sdk/lemonnetes/.github/workflows/release.yml --source-ref refs/tags/v0.1.0-alpha
```

Then install it with the README's [Try it](../../README.md#try-it) steps, adding `--chart lemonnetes-0.1.0-alpha.tgz` to `l8s install`, so Helm installs the file you verified, not the release's chart on ghcr.io, which `l8s install` installs by default. Its values pin the gateway's and the docs fetcher's images by digest, so it runs only the images the release built.

Verify the CLI the same way, with the file for your computer, such as `l8s-linux-amd64`, `l8s-macos-arm64`, or `l8s-windows-amd64.exe`, in place of the chart's archive:

```bash
gh release download v0.1.0-alpha --repo lemonade-sdk/lemonnetes --pattern l8s-linux-amd64
gh attestation verify l8s-linux-amd64 --repo lemonade-sdk/lemonnetes --signer-workflow lemonade-sdk/lemonnetes/.github/workflows/release.yml --source-ref refs/tags/v0.1.0-alpha
```

`SHA256SUMS` lists every file's SHA-256, for `sha256sum -c SHA256SUMS --ignore-missing`. The images are attested too: verify `oci://ghcr.io/lemonade-sdk/l8s-gateway:0.1.0-alpha` and `oci://ghcr.io/lemonade-sdk/l8s-docs-fetch:0.1.0-alpha` the same way. Each architecture's image, under its own digest, has its provenance attested too, and an attested SPDX SBOM, which lists the Rust crates in the gateway or the Python packages in the docs fetcher; [THIRD-PARTY.md](../../THIRD-PARTY.md) lists the rest of each image. Each CLI file has an attested SPDX SBOM of its Rust crates too. The images' and the chart's attestations are also pushed to ghcr.io, beside what they attest, for tools that read them there; `gh attestation verify --bundle-from-oci` checks those copies.

Verifying protects you from a file that didn't come from an admin's release: only the Release workflow, run for a `v*` tag, makes these attestations. That rests on the repository's settings, which [RELEASING.md](../../.github/RELEASING.md#one-time-settings) lists: only admins can create `v*` tags, a published release can't change, and the `release` environment needs an admin's approval.

## Point kubectl and Helm at the cluster

On Linux, `l8s install` keeps K3s's kubeconfig in l8s's directory; point kubectl and Helm at it, as these playbooks expect. On [Windows](other-distributions.md#windows), they need nothing more.

```bash
export KUBECONFIG=${XDG_CONFIG_HOME:-$HOME/.config}/l8s/kubeconfig
```

## How it compares with Lemonade on its own

Both run the same Lemonade server. Lemonade's Linux package runs it as `lemond`, a systemd service, at `localhost:13305` with no key by default, with its files in `/var/lib/lemonade` and `/var/cache/lemonade`. Lemonnetes, on K3s:

```mermaid
flowchart TB
  apps["Apps on any computer"] -->|"HTTPS on port 13308, a key per person"| gateway["Gateway: checks the key, routes by its tags"]
  gateway --> pod["Lemonade's own image: non-root, read-only root filesystem, no capabilities"]
  policy["NetworkPolicy: only the gateway gets in, nothing gets out"] -.- pod
  volume[("Volume lemonade-models: models, backends, and config")] --- pod
  job["Download Job: declared models and engine builds, from the internet"] -->|"while Lemonade is stopped"| volume
  secret["Secret: Lemonade's key, for the gateway, and an admin key"] --- pod
  plugin["AMD's GPU device plugin"] -->|"amd.com/gpu"| pod
  pod --- gpu["GPU"]
```

## Change a setting

[values.yaml](../../deploy/chart/lemonnetes/values.yaml) lists the settings. An upgrade with `--reset-then-reuse-values`, as here and in `l8s`'s own upgrades, changes one, keeps your other settings, and takes the chart's new defaults for the rest. Plain `--reuse-values` keeps the old chart's every value instead, so a newer chart refuses one it renamed, such as `registry.orasImage`, and stops before changing anything:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values --set backend=rocm
```

On ROCm, an engine leaves its GPU local memory for the next process on the GPU to read; on Vulkan, the chart's `radv_clear_lds=true` clears it ([security.md](../security.md#threats)).

Other settings, in the same kind of upgrade:

- **Devices,** by resource name, with their dots escaped. A count of 0 leaves one out, and later upgrades keep that. CPU only: `--set "devices.amd\.com/gpu=0" --set backend=cpu`; back on the GPU: `--set "devices.amd\.com/gpu=1" --set backend=auto`. Devices you set replace the default `amd.com/gpu`, such as a GPU under the device plugin's product naming: `--set "devices.amd\.com/gpu-pro-w7900=1"`.
- **Another Service port:** `--set service.port=13310`, then use it in the URL. For a port-forward's local port, see [The port-forward fails](troubleshooting.md#problems-and-fixes).
- **Lemonade's settings,** by their names in its `config.json`: `--set settings.ctx_size=8192`; the llama.cpp backend is `backend`. A setting changed through Lemonade wins in its pod but not in the download Job, so set what the Job needs, such as `backend`, in values. [What the chart sets](models.md#what-lemonade-features-work-and-how-to-set-them) lists the settings it refuses or drops.
- **The pod's CPU and memory,** on a shared host: `--set resources.requests.cpu=2 --set resources.requests.memory=8Gi`. A memory limit must leave room for models in the host's memory, as on the CPU, and needs `settings.ctx_size`, or Lemonade sizes the context from the host's memory, past the limit.
- **The node,** in a cluster with more than one: `nodeSelector`, `tolerations`, and `affinity`, which the download Job takes too. On K3s's default storage, set them at install: the volume stays on the node where a pod first used it.
- **Keys from your own Secret,** with two different, non-empty keys, `api-key` and `admin-api-key`: `--set apiKey.existingSecret=<name>`. [GitOps tools](other-distributions.md#gitops-tools) need it.

An upgrade can't change the volume's size or storage class, set at install.

## Give each person a key

The gateway serves HTTPS on port 13308 to any computer that reaches the host. Each person's key carries the tags of data their conversations hold, and reaches only engines that serve exactly those tags. With no `engines` set, the chart makes one engine per chat model in `models`, for keys with no tags, at a `ctxSize` of 4,096.

1. Declare engines in a values file, each serving one [declared model](models.md#declare-models) to one set of tags, in place of the default ones:

   ```yaml
   engines:
     - name: qwen-finance
       model: Qwen3-4B-Instruct-2507
       tags: [finance]
       ctxSize: 8192
     - name: qwen-public
       model: Qwen3-4B-Instruct-2507
       tags: []
       ctxSize: 8192
   ```

   [Size engines](models.md#size-engines) gives each engine's memory, and how `approvedFor` sets its label.

2. Upgrade with them. Helm installs custom resource definitions only on a first install, so when you upgrade to a newer chart, first apply its definitions, as the first line does:

   ```bash
   helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl apply --server-side --force-conflicts --field-manager=helm -f -
   helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values -f engines.yaml
   l8s status
   ```

   - **Placement:** Lemonade and its engines run on the cluster's only Node, or on `node` when there are more. One gateway runs per namespace, since control, the policy inside it, reads every engine there; a second release refuses to install.
   - **Priority:** the gateway and Lemonade share the chart's PriorityClass, `priority`, which keeps them on a node short of memory and never preempts other pods. The gateway requests 100m of CPU and 128 MiB, within limits of 1 CPU and 1 GiB; to make it Guaranteed, set `gateway.resources.requests` to its limits. Lemonade requests [memory per engine](../design.md#lemonades-share-of-the-host), unless `resources` sets a memory request or limit. To make it Guaranteed, set `resources.requests` and `resources.limits` to the same CPU and memory, and set `settings.ctx_size`.
   - **Address:** the gateway's Service is a [LoadBalancer](other-distributions.md#a-loadbalancer). The certificate names `localhost`, and `tls.ipAddresses` and `tls.dnsNames`, or with neither, the node's InternalIP and ExternalIP, where K3s's ServiceLB serves it.

   The certificate comes from cert-manager if it's installed, otherwise from the chart. `tls.source`, `cert-manager` or `chart`, fixes the choice; `tls.existingSecret` takes your own `kubernetes.io/tls` Secret with `ca.crt`. When its names or addresses change, apps must trust the new CA or certificate.

   - **The chart's own certificate** is self-signed, with no CA, kept across upgrades and uninstalls in the `lemonade-gateway-tls` Secret, and lasts 825 days. Only an install or upgrade from its day 795 on replaces it, so upgrade between days 795 and 825; a rollback reapplies the old one. These print its expiry and when an upgrade starts replacing it (on macOS, `date -r` in place of `date -d @`):

     ```bash
     kubectl -n lemonade get secret lemonade-gateway-tls -o jsonpath='{.data.tls\.crt}' | base64 -d | openssl x509 -noout -enddate
     date -d @"$(kubectl -n lemonade get secret lemonade-gateway-tls -o jsonpath='{.metadata.annotations.l8s\.lemonade-server\.ai/renew-after}')"
     ```

   - **With cert-manager,** the install's own CA signs it. cert-manager renews it, and the gateway rereads it every 30 seconds, so apps notice only a new CA. This prints the CA's expiry:

     ```bash
     kubectl -n lemonade get secret lemonade-gateway-ca -o jsonpath='{.data.tls\.crt}' | base64 -d | openssl x509 -noout -enddate
     ```

3. Give each person a User with the tags they're cleared for: `l8s user add alice --clearance finance`, which also changes an existing User's clearance. `l8s user list` lists Users; `l8s user remove alice` deletes one and closes all their keys.

4. Issue keys with `l8s key create`, which prints the key once; Lemonnetes keeps only its SHA-256. A key's label, its set of tags, is `--label`; a key without one reaches the engines for no tags, such as the chart's default ones:

   ```bash
   l8s key create --user alice --label finance --expires 30d
   ```

   Only members of the `l8s:operators` group create keys. `l8s key` impersonates that group, as the user `l8s install` ran as, unless `--as` and `--as-group` say otherwise. A cluster admin may impersonate it, and that right issues keys for any User in any namespace. To let someone issue keys without it, add them to the group in your cluster's authentication.

   The CLI refuses tags outside the User's clearance, and a lifetime past `sessions.maxLifetimeDays`, 30 days by default. `l8s key list` lists keys by ID. `l8s key close` takes an ID, or the key on standard input, which keeps it out of your shell's history: `l8s key close < key.txt`.

5. Give the person their key, the gateway's URL, and the certificate to trust: the CA with cert-manager, otherwise the gateway's own. `l8s env` prints them, in sh's syntax or PowerShell's on Windows, as `OPENAI_API_KEY`, from `L8S_KEY`, `OPENAI_BASE_URL`, and `L8S_CA`, the certificate's saved path; in PowerShell's syntax, it sets nothing without a key, since PowerShell goes on to your next line after a failed one. Apps trust it for this URL only, never system-wide. Check the key first:

   ```bash
   eval "$(L8S_KEY=<their key> l8s env)"
   curl --cacert "$L8S_CA" -H "Authorization: Bearer $OPENAI_API_KEY" "$OPENAI_BASE_URL/models"
   ```

   - **Python's OpenAI SDK:** leave Python's certificate bundle and `SSL_CERT_FILE` alone; give the SDK its own client: `OpenAI(base_url="https://<address>:13308/v1", api_key=key, http_client=httpx.Client(verify=ca))`, with `ca` the certificate's path.
   - **Node.js:** `NODE_EXTRA_CA_CERTS`, which `l8s env` sets, adds it to Node's own.
   - **Other apps** take the URL, the key, and a CA file in their settings, as [Connect apps](connect-apps.md) shows for Open WebUI, Continue, and n8n.

   Apps name a model as `models` does, on the routes the [features table](models.md#what-lemonade-features-work-and-how-to-set-them) marks Yes; `/v1/models` lists those an engine serves for the key's tags, and `/mcp` serves [shared tools](shared-tools.md). Every route takes the key as `Authorization: Bearer` or `x-api-key`, as Anthropic's SDKs send it. Every answer names the model as asked.

[design.md](../design.md#the-gateway) says what the gateway does with each request: the `L8s-Label` header on every answer to a valid key, as [label.schema.json](../../deploy/chart/lemonnetes/label.schema.json) describes; the prompt cache, shared within the same tags, never across them ([a stated risk](../security.md#threats)); the [fields](../design.md#field-rules-per-route) it refuses; its [bounds](../design.md#bounds-before-and-after-the-key); and [revocation](../design.md#revocation). [Size engines](models.md#size-engines) says how many conversations the cache holds, and [Errors from the gateway](troubleshooting.md#errors-from-the-gateway) lists each refusal. Two bounds are settings:

- `gateway.connectionsPerSource`, 64 by default, caps one address's share of the gateway's 512 connections. Behind a LoadBalancer that rewrites clients' addresses, all clients share it, unless `--set service.externalTrafficPolicy=Local` keeps them apart where your distribution supports it.
- `gateway.idleTimeoutSeconds`, 60 by default, ends a silent stream as cut off.
- `gateway.slotWaitSeconds`, 300 by default, is how long a request waits for a slot behind others, such as an agent's side request behind its own turn, before 429 `engine_busy`.
- `gateway.headersTimeoutSeconds`, 600 by default, is how long an answer that isn't streamed gets to load, prefill, and generate, and how long `/v1/messages` may be silent. Raise it on the CPU, where a long answer takes longer.

A namespace admin without cluster-wide rights follows [Install as a namespace admin](other-distributions.md#install-as-a-namespace-admin).

## Run it without the gateway

With `--set gateway.enabled=false`, at install or in an upgrade, Lemonade's own Service takes port 13308. Apps reach it through a port-forward with Lemonade's `api-key`; other computers need an SSH forward too, such as `ssh -N -L 13308:localhost:13308 <you>@<host>`. Every app shares the one key, and every conversation the engines:

```bash
kubectl -n lemonade port-forward svc/lemonade 13308 >/dev/null &
export OPENAI_BASE_URL=http://localhost:13308/v1
export OPENAI_API_KEY=$(kubectl -n lemonade get secret lemonade-api-key -o jsonpath='{.data.api-key}' | base64 -d)
```

The port-forward follows one pod, so start it again after an upgrade or restart.

## Issue new keys

The `lemonade-api-key` Secret holds two keys. The `api-key` serves apps without the gateway, and only the gateway with it. The `admin-api-key` can also change Lemonade's settings, so keep it to yourself; `kubectl -n lemonade exec deploy/lemonade -- lemonade ...` uses it inside the pod. To replace both:

```bash
kubectl -n lemonade delete secret lemonade-api-key
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values
kubectl -n lemonade rollout restart deploy/lemonade
```

The old keys stop working once the pod restarts. With the gateway, also run `kubectl -n lemonade rollout restart deploy/lemonade-gateway`; until then, apps get `engine_misconfigured`. With your own Secret, replace its keys and run only the restarts. Helm's `sh.helm.release.v1.lemonade.*` Secrets keep the old keys for up to `--history-max` revisions, readable by anyone who reads the namespace's Secrets.

## Collect its metrics

With the gateway, collect Lemonade's metrics through it, with no key, as [Watch the hosts on a dashboard](dashboards.md) does; the rest of this section doesn't apply.

Lemonade serves `/metrics`: requests, tokens, time to first token, throughput, loaded models, and llama.cpp's metrics per loaded model. They take the `api-key`, which also calls the API. The Prometheus Operator copies it into its generated configuration Secret, so anyone who reads Secrets in Prometheus's namespace can call the API. `lemonade_cpu_usage_percent` and `lemonade_memory_used_gb` are the host's, not the pod's.

The pod's NetworkPolicy keeps Prometheus out; admit it with one of your own, which combines with it. This one admits Prometheus pods in `monitoring`; match the selectors to yours. It opens Lemonade's whole port, since a NetworkPolicy can't tell paths apart:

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

With the Prometheus Operator, the chart can then make a PodMonitor that sends the key. kube-prometheus-stack picks up only monitors labeled `release=<its release name>` by default; for a release named kube-prometheus-stack:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values --set metrics.podMonitor.enabled=true --set metrics.podMonitor.labels.release=kube-prometheus-stack
```

Prometheus's Targets page then lists `podMonitor/lemonade/lemonade/0` as up, and `lemonade_server_up` returns 1.

Turn the monitor off, `--set metrics.podMonitor.enabled=false` in an upgrade, before you remove the Prometheus Operator's CRDs, or every later upgrade and rollback fails. If they're already gone, apply the PodMonitor CRD again, then upgrade with the monitor off.

Without the Prometheus Operator, admit your scraper the same way, and scrape `lemonade.lemonade.svc:13308` with the `api-key` as bearer token; with the gateway, which takes that Service, scrape `lemonade-lemonade.lemonade.svc:13305`.

## Uninstall

`helm -n lemonade uninstall lemonade` removes Lemonnetes and its keys. It leaves these:

- **The models' volume,** kept so a reinstall doesn't download them again: `kubectl -n lemonade delete pvc lemonade-models`.
- **The policy that admits Prometheus,** if you made it: `kubectl -n lemonade delete networkpolicy lemonade-metrics`.
- **Helm's hook objects:** the download, stop, start, and, with hosts, ROCm build Jobs, and their ConfigMap, NetworkPolicies, ServiceAccount, Role, and RoleBinding: `kubectl -n lemonade delete job,configmap,networkpolicy,serviceaccount,role,rolebinding -l 'app.kubernetes.io/component in (download,scale)'`.
- **With hosts, zot's volume:** `kubectl -n lemonade delete pvc lemonade-pvc-l8s-registry-0`.
- **With hosts, the registry-status Job,** its ServiceAccount, Role, RoleBinding, and NetworkPolicy: `kubectl -n lemonade delete job,networkpolicy,serviceaccount,role,rolebinding -l app.kubernetes.io/component=registry-status`.
- **With hosts, your `l8s-registry-tls` Secret:** `kubectl -n lemonade delete secret l8s-registry-tls`.
- **With hosts, each host's image copies:** on each host, `sudo k3s crictl rmi` each image `sudo k3s crictl images` lists under the registry's address.
- **With tools, agent-sandbox** and its namespace, `agent-sandbox-system`: `kubectl delete -f agent-sandbox.yaml`. The uninstall removes the sandboxes' own namespace.
- **With the gateway, the custom resource definitions,** and the Users and keys made from them: `helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl delete -f -`.
- **The certificate apps trust,** kept so they keep working after a reinstall: with cert-manager, the install's CA, `kubectl -n lemonade delete secret lemonade-gateway-ca`; without it, the chart's own certificate, `kubectl -n lemonade delete secret lemonade-gateway-tls`.

K3s's [uninstall script](https://docs.k3s.io/installation/uninstall) also deletes every volume on K3s's default storage, the models' included.
