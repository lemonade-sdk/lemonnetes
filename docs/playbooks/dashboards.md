# Watch the hosts on a dashboard

A dashboard shows:

- each host's GPU, CPU, memory, temperatures, and power;
- which nodes, engines, and pods are ready, and why not;
- what the gateway sends its engines: tokens per second, requests running and waiting, requests by tags and outcome, and time to first token, for agents and for chat;
- what Lemonade reports of its engines: the models loaded, each engine's speed and first token, its prompt cache hits, and its busy slots.

[Prometheus](https://prometheus.io) collects the numbers and [Perses](https://perses.dev) draws them, each from its own chart, with the values in [deploy/monitoring](../../deploy/monitoring). It needs the gateway, which the chart runs by default.

## Install Prometheus and Perses

- **What it installs:** kube-prometheus-stack installs the Prometheus Operator, one Prometheus, node-exporter on every node, which reads the host's CPU, memory, AMD GPUs, and sensors, kube-state-metrics, which reads the nodes, and the pods, Jobs, Models, and ModelDeployments in the `lemonade`, `lemonade-sandboxes`, and `monitoring` namespaces, and each node's kubelet, whose cAdvisor reports the CPU and memory of each pod in `lemonade`, `lemonade-sandboxes`, `monitoring`, `coder`, `agents`, and Open WebUI's namespaces.
- **What reaches what:** [kube-prometheus-stack's values](../../deploy/monitoring/kube-prometheus-stack.yaml) leave out everything else the chart can run, such as Alertmanager and Grafana, and let only Perses reach Prometheus, and only Prometheus reach node-exporter, kube-state-metrics, and the Prometheus Operator. Prometheus reaches each kubelet on port 10250 of its node, with its own service account token; its NetworkPolicy leaves its egress open, as it needs for the nodes' addresses, which differ by cluster. kube-state-metrics' NetworkPolicy leaves its egress open too, for the API server, whose address also differs by cluster.
- **Perses:** Perses gets [values](../../deploy/monitoring/perses.yaml) that make it read-only, with Prometheus as its data source and the dashboard from Lemonnetes's chart.
- **Another namespace:** If Lemonnetes runs in another namespace, or its tools' sandboxes in one other than `lemonade-sandboxes`, change kube-state-metrics' `namespaces`, the namespaces cAdvisor's relabeling keeps and blanks pod names in, and the sandboxes' namespace in kube-state-metrics' relabeling, all in that file, to match. kube-state-metrics reads its config only when it starts, so after an upgrade that changes the config, run `kubectl -n monitoring rollout restart deploy/kube-prometheus-stack-kube-state-metrics`.
- **Pod Security:** node-exporter reads the host's `/proc` and `/sys`, which the baseline and restricted Pod Security levels forbid, so on a cluster that enforces either by default, first run `kubectl create namespace monitoring` and `kubectl label namespace monitoring pod-security.kubernetes.io/enforce=privileged`.

From a clone of the repository at the release's tag, as the agents playbook's [Run the demo](agents-with-coder.md#run-the-demo) makes, install both charts, each checked by its SHA-256:

```bash
curl -fsSL -o kube-prometheus-stack-94.4.0.tgz https://github.com/prometheus-community/helm-charts/releases/download/kube-prometheus-stack-94.4.0/kube-prometheus-stack-94.4.0.tgz
curl -fsSL -o perses-0.24.1.tgz https://github.com/perses/helm-charts/releases/download/perses-0.24.1/perses-0.24.1.tgz
echo "f8f4ee31db0aa4501dee9464fcf945aadd3ce2f7b8b2cedbf07cfa36eff5f764  kube-prometheus-stack-94.4.0.tgz" | sha256sum -c -
echo "f27e211a620a29e587be7b246a565abe22cb7a24812538be7dd6577453db858b  perses-0.24.1.tgz" | sha256sum -c -
helm install kube-prometheus-stack kube-prometheus-stack-94.4.0.tgz --namespace monitoring --create-namespace -f deploy/monitoring/kube-prometheus-stack.yaml
helm install perses perses-0.24.1.tgz --namespace monitoring -f deploy/monitoring/perses.yaml
```

```powershell
curl.exe -fsSL -o kube-prometheus-stack-94.4.0.tgz https://github.com/prometheus-community/helm-charts/releases/download/kube-prometheus-stack-94.4.0/kube-prometheus-stack-94.4.0.tgz
curl.exe -fsSL -o perses-0.24.1.tgz https://github.com/perses/helm-charts/releases/download/perses-0.24.1/perses-0.24.1.tgz
if ((Get-FileHash kube-prometheus-stack-94.4.0.tgz).Hash -ne "f8f4ee31db0aa4501dee9464fcf945aadd3ce2f7b8b2cedbf07cfa36eff5f764") { throw "kube-prometheus-stack-94.4.0.tgz doesn't match its SHA-256" }
if ((Get-FileHash perses-0.24.1.tgz).Hash -ne "f27e211a620a29e587be7b246a565abe22cb7a24812538be7dd6577453db858b") { throw "perses-0.24.1.tgz doesn't match its SHA-256" }
helm install kube-prometheus-stack kube-prometheus-stack-94.4.0.tgz --namespace monitoring --create-namespace -f deploy/monitoring/kube-prometheus-stack.yaml
helm install perses perses-0.24.1.tgz --namespace monitoring -f deploy/monitoring/perses.yaml
```

Then let the namespace's Prometheus read the gateway's metrics, and add the dashboard, with the `release` label kube-prometheus-stack picks monitors by:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values --set metrics.namespace=monitoring --set metrics.gatewayPodMonitor=true --set metrics.dashboard=true --set metrics.podMonitor.labels.release=kube-prometheus-stack
```

Perses loads the dashboard within two minutes. Prometheus keeps 7 days of data, and at most 2 GB of it, dropping the oldest first, on its pod's own disk, which is the node's, so a restart of its pod starts the graphs over. A few hosts' metrics take far less: at 1 to 2 bytes a sample, 5,000 series scraped every 15 s fill about 0.2 to 0.4 GB in 7 days (derived). On a two-node kind cluster, the stack took 195 MiB of memory without kube-state-metrics or cAdvisor, 8 MiB of it per node for node-exporter; on a four-node cluster, kube-state-metrics took 33 MiB more. Of the 7,799 samples the four kubelets' cAdvisor sent at each scrape, relabeling kept 20, two for each pod in those namespaces.

## Open it

```bash
kubectl -n monitoring port-forward svc/perses 8081:8080
```

Open <http://localhost:8081>, then the `lemonnetes` project and its `Lemonnetes` dashboard. Perses runs any query it's given, so NetworkPolicies keep every pod out: only someone who may port-forward in `monitoring` reads the graphs, and no one can change them from Perses. From another computer, forward the port over SSH with `ssh -N -L 8081:localhost:8081 <you>@<host>`, then open <http://localhost:8081> there.

## On Windows

In Rancher Desktop, as the README's [Try it](../../README.md#try-it) installs it, the same commands work in Git Bash or PowerShell, with the PowerShell block above for the charts. Lemonnetes runs on the CPU there, so the GPU graphs stay empty, and the host graphs show Rancher Desktop's WSL2 virtual machine, not all of Windows. In PowerShell, list the Prometheus Operator's CRDs for [Remove it](#remove-it) with `kubectl get crd -o name | Select-String monitoring.coreos.com`.

## What each graph shows

The View at the top switches the CPU, memory, and share graphs between five scopes:

| View | What it counts |
| --- | --- |
| Host total | Everything on each host, from node-exporter. |
| Serving (shared) | Lemonade and its engines, unsplit, since one engine serves chat and agents at once; the request mix gives their shares. |
| People's work | Open WebUI, and tool sandboxes a person called. |
| Agents' work | Coder's workspaces, as supervised, and tool sandboxes an agent called, supervised or unattended. |
| Lemonnetes system | The gateway with control, the download Job, Coder's server, and the monitoring stack. |

- **Unattributed,** in People's work and Agents' work, counts sandboxes whose caller's kind, their pod's `l8s.lemonade-server.ai/caller-kind` label, is unknown. Without Lemonnetes's tools, the sandboxes' series are 0.
- **Each pod counts once:** a pod of Lemonnetes's chart that no recording rule names counts as Lemonnetes system. The recording rules, in `additionalPrometheusRulesMap` in [kube-prometheus-stack.yaml](../../deploy/monitoring/kube-prometheus-stack.yaml), sort the pods of the whole cluster, whatever Lemonnetes releases it holds.
- **GPU memory isn't split by pod;** the GPU graphs show it per host.
- **Lines and tables:** each host's line is named for its node, and each engine's for its ModelDeployment. A table lists only what's wrong: one row reading None when all is well.
- **Percentiles:** p50 and p95 over 5 minutes, and p95 over 24 hours. Through a quiet stretch, a percentile's or a share's 5-minute lines leave a gap, and its 24-hour line keeps the day's value.
- **Each panel's description,** beside its title, says what it shows and what empty means. The table below covers the graphs whose titles need more.

| Graph | What it shows |
| --- | --- |
| CPU, Memory | Cores and memory in use on each host, in the View's scope; a pod's memory is its working set. |
| Serving's request mix | The last hour's streamed requests through the gateway, agents' against chat's. |
| GPU busy, GPU memory used | Each AMD GPU's busy percentage, its VRAM, and its GTT, the system memory it maps, which holds the models on an APU such as a Strix Halo. |
| CPU and GPU temperature, Power | Each host's hottest CPU and AMD GPU sensor, in °C, and the watts its sensors report: an AMD GPU's, the whole chip's on an APU. Empty where the kernel reports none, as in a virtual machine. The CPU's RAPL counters aren't shown: only root can read them, and node-exporter isn't root. |
| Model download | The download Job, which fetches every declared Model at each install and upgrade, while Lemonade is stopped: its state (succeeded, failed, running, or retrying), host, start, and duration, and how many Models are declared. `kubectl -n lemonade logs job/lemonade-download` shows its progress per model. |
| Models declared | Each Model by its served name, with its recipe and, on several hosts, its `Available` condition: `InRegistry` or `NotInRegistry`. |
| Nodes not ready | Nodes not Ready, `false` or `unknown`, and cordoned nodes. `kubectl describe node` gives the reason. |
| Engines not ready | Engines control doesn't find ready, with their node and reason, such as `NodeNotReady` or `EndpointNotReady`, which `kubectl -n lemonade describe modeldeployments` explains. |
| Pods not ready | Running or pending pods in `lemonade` and `monitoring` that aren't Ready, with their phase and a waiting container's reason, an init container's first, such as `CrashLoopBackOff`. |
| Tokens per second | Tokens each engine generated and prompt tokens it read, as its answers report them. A streamed chat completion reports none unless its client sets `stream_options.include_usage`, and Lemonade's streamed `/v1/messages`, which Claude Code uses, reports 0 on llama.cpp, so agents' tokens don't show here. |
| Time to first token | From a request's arrival at the gateway to its streamed answer's first output, text or a tool call. Agents' requests offer tools, as Claude Code's do; chat's don't. |
| Requests by tags and outcome | Requests per second by their key's tags and outcome: `ok`, `cut` when a stream stopped early, `engine_error` when Lemonade answered with an error, or a refusal's code, as [Troubleshooting](troubleshooting.md#errors-from-the-gateway) lists. An unknown key has no tags. |
| Wait for an engine | Requests' wait for a slot. One that waits 300 s (`gateway.slotWaitSeconds`) is refused as `engine_busy`, and counts there. |
| Request bodies held | Bytes the gateway holds, twice each body's length, against its 128 MiB budget. A request that finds no room for 30 s is refused as `gateway_busy`. |
| Generation speed, First token by engine | Each engine's latest answer within a day: its own tokens per second, whatever else it ran, holding through a restart of Lemonade; and its time to first token from the request's arrival at Lemonade, without the wait in the gateway. |
| Prompt cache hits | The share of each engine's prompt tokens that its prompt cache served, skipping their prefill, over 5 minutes and 24 hours. |
| Busy slots and deferred requests | For each llama.cpp engine, the average busy slots per decode step, up to `engineParallel`, and the requests it deferred because every slot was busy. |

Prometheus shows these alerts at <http://localhost:9090/alerts> through `kubectl -n monitoring port-forward svc/kube-prometheus-stack-prometheus 9090`. The stack has no Alertmanager; point them at your own to be told.

| Alert | Fires when, and what it means |
| --- | --- |
| `L8sUsersDropped` | More than half of the Users are deleted within an hour. Deleting a User revokes it; a delete in the wrong namespace does this. |
| `L8sCertificateExpiring` | The gateway's certificate has been within 30 days of its end for an hour. With cert-manager, which renews 30 days ahead, renewal failed; without it, a `helm upgrade` makes a new certificate, which apps must trust again. |
| `L8sControlStale` | Control hasn't been current for 2 minutes. The gateway refuses every request; its log names the failing watch. |
| `L8sInvalidKeys` | More than 1 request a second with an unknown key, for 5 minutes. Keys are 256 random bits, and the OpenAI and Anthropic SDKs don't retry a refused key, so it's a scan or a script retrying a revoked key; the requests graph's `invalid_api_key` line shows its course. |
| `L8sLemonadeUnreachable` | The gateway hasn't reached an engine Service's Lemonade for 5 minutes, longer than a download's restart: Lemonade is down. |

What the metrics name:

- **The gateway's metrics,** and Lemonade's it relays, name no person, key, Session, or request, and reach only Prometheus's pods ([design.md](../design.md#metrics-and-the-dashboard)). The relay also drops labels such as `checkpoint`, a repository path that can name a person, and adds `engine_service`, the Service it reached that Lemonade through.
- **kube-state-metrics** names nodes, Models, ModelDeployments, and only `lemonade`'s and `monitoring`'s pods and Jobs, since elsewhere a pod's name, such as a workspace's, can name a person. It reads no Users or Sessions, whose names do.
- **cAdvisor's relabeling** keeps pod names only in `lemonade`, `monitoring`, and `coder`. In `agents`, `lemonade-sandboxes`, and Open WebUI's namespaces, it keeps only each pod's UID and scope, and Open WebUI's namespace as `open-webui`, before Prometheus stores anything. For a sandbox, kube-state-metrics keeps only allowlisted pod labels, by UID, and the recording rules join its caller's kind by that UID.

## Use your own Prometheus and Perses

Set `metrics.namespace` to your Prometheus's namespace, and `metrics.prometheusLabels` to its pods' labels if they aren't `app.kubernetes.io/name: prometheus`. The rest is in [kube-prometheus-stack.yaml](../../deploy/monitoring/kube-prometheus-stack.yaml):

- **The PodMonitor and the alerts' PrometheusRule** need the Prometheus Operator, and carry `metrics.podMonitor.labels` for its selectors. Without it, scrape the gateway's pod's port 13310 at `/metrics`, and at `/metrics/lemonade` as its own job.
- **The CPU and memory graphs** need the kubelets' cAdvisor with the relabeling, and the recording rules.
- **The host graphs** need node-exporter with `--collector.drm` and `--collector.hwmon`, with the node's name in the `instance` label, as the relabeling sets it.
- **The cluster graphs** need kube-state-metrics with the `customResourceState` config, and permission to list and watch `models.l8s.lemonade-server.ai` and `modeldeployments.l8s.lemonade-server.ai`.

The dashboard's ConfigMap, `<release>-dashboard`, goes in `metrics.namespace` too, so put your Perses there. Mount it in a provisioning folder, as [perses.yaml](../../deploy/monitoring/perses.yaml) does for a release named `lemonade`, or let the Perses chart's sidecar find it by its label, `perses.dev/resource: "true"`.

The dashboard doesn't need the PodMonitor that [Collect its metrics](lemonade-on-kubernetes.md#collect-its-metrics) makes, which hands Prometheus Lemonade's `api-key`; turn it off, with its NetworkPolicy, unless something else reads it.

## Remove it

Before you remove the Prometheus Operator, whose CRDs they need, turn off the monitor, its alerts, and the dashboard, and close the gateway's metrics to the namespace:

```bash
helm -n lemonade upgrade lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha --reset-then-reuse-values --set metrics.gatewayPodMonitor=false --set metrics.dashboard=false --set metrics.namespace=
helm -n monitoring uninstall perses kube-prometheus-stack
kubectl delete namespace monitoring
```

Helm leaves the Prometheus Operator's CRDs; `kubectl get crd -o name | grep monitoring.coreos.com` lists them for `kubectl delete`.
