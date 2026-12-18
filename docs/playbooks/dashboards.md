# Watch the hosts on a dashboard

The dashboard opens with a row of tiles: whether nodes, engines, control, and Lemonade are up, how many requests wait and for how long, how full the fullest GPU is, and when the gateway's certificate expires. Below them, it shows:

- what the gateway sends its engines: requests running and waiting, time to first token for chat and for agents, and requests by tags and outcome;
- what Lemonade reports of its engines: prompt processing and generation, each engine's speed and first token, its prompt cache hits, and its busy slots;
- each host's GPUs, CPU, memory, temperatures, and power;
- which nodes, engines, and pods aren't ready, and why.

[Prometheus](https://prometheus.io) collects the numbers, and [Perses](https://perses.dev) draws them. Each has its own chart, with values in [deploy/monitoring](../../deploy/monitoring). The dashboard needs the gateway, which the chart runs by default.

## Install Prometheus and Perses

Work in a clone of the repository at the release's tag, such as the one [Run the demo](agents-with-coder.md#run-the-demo) makes.

If your cluster enforces the baseline or restricted Pod Security level by default, as K3s does where `l8s install` or the several-hosts playbook installs it, make the namespace first, at a level that lets node-exporter read the host's `/proc` and `/sys`:

```bash
kubectl create namespace monitoring
kubectl label namespace monitoring pod-security.kubernetes.io/enforce=privileged
```

Download both charts, and check each by its SHA-256:

```bash
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o kube-prometheus-stack-94.4.0.tgz https://github.com/prometheus-community/helm-charts/releases/download/kube-prometheus-stack-94.4.0/kube-prometheus-stack-94.4.0.tgz
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o perses-0.24.1.tgz https://github.com/perses/helm-charts/releases/download/perses-0.24.1/perses-0.24.1.tgz
echo "f8f4ee31db0aa4501dee9464fcf945aadd3ce2f7b8b2cedbf07cfa36eff5f764  kube-prometheus-stack-94.4.0.tgz" | sha256sum -c -
echo "f27e211a620a29e587be7b246a565abe22cb7a24812538be7dd6577453db858b  perses-0.24.1.tgz" | sha256sum -c -
```

Once both print `OK`, install them:

```bash
helm install kube-prometheus-stack kube-prometheus-stack-94.4.0.tgz --namespace monitoring --create-namespace -f deploy/monitoring/kube-prometheus-stack.yaml
helm install perses perses-0.24.1.tgz --namespace monitoring -f deploy/monitoring/perses.yaml
```

In PowerShell:

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o kube-prometheus-stack-94.4.0.tgz https://github.com/prometheus-community/helm-charts/releases/download/kube-prometheus-stack-94.4.0/kube-prometheus-stack-94.4.0.tgz
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o perses-0.24.1.tgz https://github.com/perses/helm-charts/releases/download/perses-0.24.1/perses-0.24.1.tgz
if ((Get-FileHash kube-prometheus-stack-94.4.0.tgz).Hash -ne "f8f4ee31db0aa4501dee9464fcf945aadd3ce2f7b8b2cedbf07cfa36eff5f764") { throw "kube-prometheus-stack-94.4.0.tgz doesn't match its SHA-256" }
if ((Get-FileHash perses-0.24.1.tgz).Hash -ne "f27e211a620a29e587be7b246a565abe22cb7a24812538be7dd6577453db858b") { throw "perses-0.24.1.tgz doesn't match its SHA-256" }
helm install kube-prometheus-stack kube-prometheus-stack-94.4.0.tgz --namespace monitoring --create-namespace -f deploy/monitoring/kube-prometheus-stack.yaml
helm install perses perses-0.24.1.tgz --namespace monitoring -f deploy/monitoring/perses.yaml
```

Then let Prometheus read the gateway's metrics, and add the dashboard. [lemonnetes.yaml](../../deploy/monitoring/lemonnetes.yaml) sets the values, with the `release` label kube-prometheus-stack picks monitors by:

```yaml
metrics:
  namespace: monitoring
  gatewayPodMonitor: true
  dashboard: true
  podMonitor:
    labels:
      release: kube-prometheus-stack
```

```bash
l8s install --no-k3s --values deploy/monitoring/lemonnetes.yaml
```

Perses loads the dashboard within two minutes.

### What it installs

kube-prometheus-stack installs the Prometheus Operator and one Prometheus. Prometheus reads:

- **node-exporter,** on every node, for the host's CPU, memory, AMD GPUs, and sensors;
- **kube-state-metrics,** for the nodes, and the pods, Jobs, Models, and ModelDeployments in the `lemonade`, `lemonade-sandboxes`, and `monitoring` namespaces;
- **each node's kubelet,** whose cAdvisor reports each pod's CPU and memory in `lemonade`, `lemonade-sandboxes`, `monitoring`, `coder`, `agents`, and Open WebUI's namespaces.

[kube-prometheus-stack's values](../../deploy/monitoring/kube-prometheus-stack.yaml) leave out everything else the chart can run, such as Alertmanager and Grafana. Only Perses reaches Prometheus. Only Prometheus reaches node-exporter, kube-state-metrics, and the Prometheus Operator. Prometheus reaches each kubelet on its node's port 10250, with its own service account token. Its NetworkPolicy and kube-state-metrics' leave egress open, for the nodes' and the API server's addresses, which differ by cluster.

[Perses's values](../../deploy/monitoring/perses.yaml) make it read-only, with Prometheus as its data source and the dashboard from Lemonnetes's chart.

Prometheus keeps 7 days of data, at most 2 GB, and drops the oldest first. It keeps them in its pod, on the node's disk, so a pod restart starts the graphs over. At 1 to 2 bytes a sample, 5,000 series scraped every 15 s fill about 0.2 to 0.4 GB in 7 days (derived).

Measured:

- On a two-node kind cluster, without kube-state-metrics or cAdvisor, the stack took 195 MiB, 8 MiB of it per node for node-exporter.
- On a four-node cluster, kube-state-metrics took 33 MiB more.
- The four kubelets' cAdvisor sent 7,799 samples at each scrape. Relabeling kept 20, two for each pod in those namespaces.

### Another namespace

If Lemonnetes runs in another namespace, or its tools' sandboxes run outside `lemonade-sandboxes`, edit [kube-prometheus-stack.yaml](../../deploy/monitoring/kube-prometheus-stack.yaml) to match:

- kube-state-metrics' `namespaces`;
- the namespaces cAdvisor's relabeling keeps, and blanks pod names in;
- the sandboxes' namespace in kube-state-metrics' relabeling.

kube-state-metrics reads its config only when it starts. After an upgrade that changes it, run `kubectl -n monitoring rollout restart deploy/kube-prometheus-stack-kube-state-metrics`.

## Open it

```bash
kubectl -n monitoring port-forward svc/perses 8081:8080
```

Open <http://localhost:8081>, then the `lemonnetes` project and its `Lemonnetes` dashboard.

From another computer, forward the port over SSH, and open the same address:

```bash
ssh -N -L 8081:localhost:8081 <you>@<host>
```

Perses runs any query it's given, so NetworkPolicies keep every pod out. Only someone who may port-forward in `monitoring` reads the graphs, and no one can change them from Perses.

## On Windows

Use the PowerShell block above for the charts, then the same `l8s install`. CI runs both in Windows PowerShell 5.1, on K3s in a WSL2 distro. Lemonnetes runs on the CPU there, so the GPU graphs stay empty. The host graphs show the WSL2 virtual machine, not all of Windows. In PowerShell, list the Prometheus Operator's CRDs for [Remove it](#remove-it) with `kubectl get crd -o name | Select-String monitoring.coreos.com`.

## What each graph shows

The View at the top switches the CPU, memory, and share graphs between five scopes:

| View | What it counts |
| --- | --- |
| Host total | Everything on each host, from node-exporter. |
| Serving (shared) | Lemonade and its engines, unsplit, since one engine serves chat and agents at once. The request mix gives the shares. |
| People's work | Open WebUI, and tool sandboxes a person called. |
| Agents' work | Coder's workspaces, as supervised, and tool sandboxes an agent called, supervised or unattended. |
| Lemonnetes system | The gateway with control, the download Job, Coder's server, and the monitoring stack. |

- **Unattributed,** in People's work and Agents' work, counts sandboxes with an unknown caller's kind, their pod's `l8s.lemonade-server.ai/caller-kind` label. Without Lemonnetes's tools, the sandboxes' series are 0.
- **Each pod counts once.** A pod of Lemonnetes's chart that no recording rule names counts as Lemonnetes system. The recording rules, in `additionalPrometheusRulesMap` in [kube-prometheus-stack.yaml](../../deploy/monitoring/kube-prometheus-stack.yaml), sort every pod in the cluster, whatever Lemonnetes releases it holds.
- **GPU memory isn't split by pod.** The GPU graphs, and `l8s status`, show it per host.
- **Lines and tables:** each host's line is named for its node, and each engine's for its ModelDeployment. Chat is blue and agents amber. A table of the Cluster section lists only what's wrong, with one row reading None when all is well.
- **Percentiles:** p50 over 5 minutes is solid, p95 dashed, and p95 over 24 hours dotted. Through a quiet stretch, the 5-minute lines of a percentile or share leave a gap. The 24-hour line keeps the day's value.
- **Each panel's description,** beside its title, says what it shows and what empty means. The second table below covers the graphs whose titles need more.

Green, yellow, and red mark only the tiles with a limit:

| Tile | Yellow | Red |
| --- | --- | --- |
| Nodes not ready, Engines not ready | | 1 or more |
| Control, Lemonade reachable | | stale, unreachable |
| Longest wait | 150 s | 300 s, the default `gateway.slotWaitSeconds`, after which the gateway refuses the request |
| GPU memory | 85% | 95%, where the next model may not fit |
| Certificate expires in | under 30 days, when `L8sCertificateExpiring` fires | expired |

| Graph | What it shows |
| --- | --- |
| CPU, Memory | Cores and memory in use on each host, in the View's scope. A pod's memory is its working set. |
| Serving's request mix | The last hour's streamed requests through the gateway, agents' against chat's. |
| GPU memory | The fullest AMD GPU's share in use of the pool holding most of its memory: GTT on an APU such as a Strix Halo, VRAM on a discrete GPU or an APU with a large carve-out. GTT is the system memory the GPU maps. |
| GPUs, GPU busy, GPU memory used | Each AMD GPU's busy percentage, and its GTT and VRAM in use, with each pool's size. |
| CPU and GPU temperature, Power | Each host's hottest CPU and AMD GPU sensor, in °C. Power is the watts its sensors report: an AMD GPU's, which is the whole chip's on an APU. Empty where the kernel reports none, as in a virtual machine. The CPU's RAPL counters aren't shown, since only root can read them and node-exporter isn't root. |
| Model download | The download Job's state (succeeded, failed, running, or retrying), host, start, and duration, and how many Models are declared. The Job fetches every declared Model at each install and upgrade, beside a serving Lemonade, unless engine builds that need its devices change. `kubectl -n lemonade logs job/lemonade-download` shows its progress per model. |
| Models declared | Each Model by its served name, with its recipe. On several hosts, also its `Available` condition: `InRegistry` or `NotInRegistry`. |
| Nodes not ready | Nodes not Ready, `false` or `unknown`, and cordoned nodes. `kubectl describe node` gives the reason. |
| Engines not ready | Engines control doesn't find ready, with their node and reason, such as `NodeNotReady` or `EndpointNotReady`. `kubectl -n lemonade describe modeldeployments` explains it. |
| Pods not ready | Running or pending pods in `lemonade` and `monitoring` that aren't Ready, with their phase and a waiting container's reason, such as `CrashLoopBackOff`. An init container's reason comes first. |
| Prompt processing, Generation | Prompt tokens each llama.cpp engine read outside its cache, and tokens it generated, per second, on every route. |
| Time to first token | From a request's arrival at the gateway to its streamed answer's first output, text or a tool call. Agents' requests offer tools, as Claude Code's do. Chat's don't. |
| Requests by tags and outcome | Requests per second by their key's tags and outcome. An outcome is `ok`, `cut` for a stream stopped early, `engine_error` for Lemonade's error, or a refusal's code from [Troubleshooting](troubleshooting.md#errors-from-the-gateway). An unknown key has no tags. |
| Wait for an engine | Requests' wait for a slot, and each engine's longest in 5 minutes, as `l8s status` shows. A request that waits 300 s (`gateway.slotWaitSeconds`) is refused as `engine_busy`, and counts in both. |
| Request bodies held | Bytes the gateway holds, twice each body's length while it's read, then the size it sends on, against its 128 MiB budget. A request that finds no room for 30 s is refused as `gateway_busy`. |
| Generation speed, First token by engine | Each engine's latest answer within a day, held through a restart of Lemonade. Speed is its own tokens per second, whatever else it ran. First token is timed from the request's arrival at Lemonade, without the wait in the gateway. |
| Prompt cache hits | The share of each engine's prompt tokens that its prompt cache served, skipping their prefill, over 5 minutes and 24 hours. |
| Busy slots and deferred requests | For each llama.cpp engine, the average busy slots per decode step, up to `engineParallel`, and the requests it deferred because every slot was busy. |

Prometheus lists the alerts at <http://localhost:9090/alerts> through this port-forward. The stack has no Alertmanager, so point them at your own.

```bash
kubectl -n monitoring port-forward svc/kube-prometheus-stack-prometheus 9090
```

| Alert | Fires when, and what it means |
| --- | --- |
| `L8sUsersDropped` | More than half of the Users are deleted within an hour. Deleting a User revokes it. A delete in the wrong namespace does this. |
| `L8sCertificateExpiring` | The gateway's certificate has been within 30 days of its end for an hour. With cert-manager, which renews 30 days ahead, renewal failed. Without it, a `helm upgrade` makes a new certificate, which apps must trust again. |
| `L8sControlStale` | Control hasn't been current for 2 minutes. The gateway refuses every request. Its log names the failing watch. |
| `L8sInvalidKeys` | More than 1 request a second with an unknown key, for 5 minutes. Keys are 256 random bits, and the OpenAI and Anthropic SDKs don't retry a refused key. So it's a scan, or a script retrying a revoked key. The requests graph's `invalid_api_key` line shows its course. |
| `L8sLemonadeUnreachable` | The gateway hasn't reached an engine Service's Lemonade for 5 minutes, longer than a download's restart. Lemonade is down. |
| `L8sGatewayBusy` | The gateway has refused requests as `gateway_busy` in every 5 minutes for 10 minutes. Its 128 MiB body budget stays full, from bodies that arrive slowly or not at all, or from queues behind full engines at several labels. The **Request bodies held** graph shows the budget, and the requests graph's `gateway_busy` line shows the refusals. |

### What the metrics name

- **The gateway's metrics,** and the Lemonade metrics it relays, name no person, key, Session, or request. Only Prometheus's pods reach them ([design.md](../design.md#metrics-and-the-dashboard)). The relay also drops labels such as `checkpoint`, a repository path that can name a person. It adds `engine_service`, the Service it reached that Lemonade through.
- **kube-state-metrics** names nodes, Models, and ModelDeployments, and pods and Jobs only in `lemonade` and `monitoring`. Elsewhere a pod's name, such as a workspace's, can name a person. It reads no Users or Sessions, since their names do.
- **cAdvisor's relabeling** keeps pod names only in `lemonade`, `monitoring`, and `coder`. In `agents`, `lemonade-sandboxes`, and Open WebUI's namespaces, it keeps only each pod's UID and scope, before Prometheus stores anything. It stores Open WebUI's namespace as `open-webui`. For a sandbox, kube-state-metrics keeps only allowlisted pod labels, by UID. The recording rules join its caller's kind by that UID.

## Use your own Prometheus and Perses

Set `metrics.namespace` to your Prometheus's namespace. If its pods' labels aren't `app.kubernetes.io/name: prometheus`, set `metrics.prometheusLabels` to them. The rest is in [kube-prometheus-stack.yaml](../../deploy/monitoring/kube-prometheus-stack.yaml):

- **The PodMonitor and the alerts' PrometheusRule** need the Prometheus Operator. They carry `metrics.podMonitor.labels` for its selectors. Without the Operator, scrape the gateway pod's port 13310 at `/metrics`, and at `/metrics/lemonade` as its own job.
- **The CPU and memory graphs** need the kubelets' cAdvisor with the relabeling, and the recording rules.
- **The host graphs** need node-exporter with `--collector.drm` and `--collector.hwmon`, and the node's name in the `instance` label, as the relabeling sets it.
- **The cluster graphs** need kube-state-metrics with the `customResourceState` config, and permission to list and watch `models.l8s.lemonade-server.ai` and `modeldeployments.l8s.lemonade-server.ai`.

The dashboard's ConfigMap, `<release>-dashboard`, goes in `metrics.namespace` too, so put your Perses there. Mount the ConfigMap in a provisioning folder, as [perses.yaml](../../deploy/monitoring/perses.yaml) does for a release named `lemonade`. Or let the Perses chart's sidecar find it by its label, `perses.dev/resource: "true"`.

The dashboard doesn't need [Collect its metrics](lemonade-on-kubernetes.md#collect-its-metrics), which hands Prometheus Lemonade's `api-key`. Remove its NetworkPolicy unless something else reads it.

## Remove it

Turn off the monitor, its alerts, and the dashboard before the Prometheus Operator's CRDs go, and close the gateway's metrics to the namespace. Save these values as `metrics-off.yaml`, then remove the stack:

```yaml
metrics:
  namespace: ""
  gatewayPodMonitor: false
  dashboard: false
```

```bash
l8s install --no-k3s --values metrics-off.yaml
helm -n monitoring uninstall perses kube-prometheus-stack
```

Helm leaves the `monitoring` namespace and the Prometheus Operator's CRDs. Remove each only if this playbook made it. Deleting the namespace deletes everything in it, and deleting a CRD deletes every object of its kind in the cluster. So if `monitoring`, or a Prometheus Operator, was there before, such as for a Prometheus of your own, keep it.

If the playbook made `monitoring`, list what's left in it:

```bash
kubectl -n monitoring get deployments,statefulsets,daemonsets,services,configmaps,secrets,persistentvolumeclaims
```

When it lists only `kube-root-ca.crt`, the ConfigMap Kubernetes puts in every namespace, delete the namespace:

```bash
kubectl delete namespace monitoring
```

If no Prometheus Operator ran before the playbook, list its CRDs, and every object left of their kinds, which should be none:

```bash
kubectl get crd -o name | grep monitoring.coreos.com
kubectl get alertmanagerconfigs,alertmanagers,podmonitors,probes,prometheusagents,prometheuses,prometheusrules,scrapeconfigs,servicemonitors,thanosrulers --all-namespaces
```

When no object is left, remove each CRD with `kubectl delete`. An object listed belongs to something else that uses the CRDs, so keep them.
