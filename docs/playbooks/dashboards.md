# Watch the hosts on a dashboard

Give whoever runs the cluster one dashboard for its hosts, engines, and requests: what's up, what waits, how full the GPUs are, and what's wrong. [Prometheus](https://prometheus.io) collects the numbers, and [Perses](https://perses.dev) draws them, each from its own chart, with values in [deploy/monitoring](../../deploy/monitoring). The dashboard needs the gateway, which the chart runs by default.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/metrics.dark.svg">
  <img alt="node-exporter on every node, kube-state-metrics, each node's kubelet through cAdvisor, and the gateway's /metrics and /metrics/lemonade on port 13310, through its PodMonitor, feed one Prometheus, with no Alertmanager. Perses, read-only, draws the dashboard from Prometheus, and you open it through kubectl port-forward on localhost:8081. Only Prometheus reaches node-exporter, kube-state-metrics, and port 13310; only Perses reaches Prometheus; and no pod reaches Perses." src="../assets/metrics.light.svg" width="720">
</picture>

## Install Prometheus and Perses

You'll install two charts, then turn on the monitor and dashboard. Work in a clone of the repository at the release's tag, such as the one [Run the demo](agents-with-coder.md#run-the-demo) makes.

1. If your cluster enforces baseline or restricted Pod Security by default, as K3s does from `l8s install` or the several-hosts playbook, make the namespace first, at a level that lets node-exporter read the host's `/proc` and `/sys`:

   ```bash
   kubectl create namespace monitoring
   kubectl label namespace monitoring pod-security.kubernetes.io/enforce=privileged
   ```

2. Download both charts, and check each by its SHA-256:

   ```bash
   curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o kube-prometheus-stack-96.14.0.tgz https://github.com/prometheus-community/helm-charts/releases/download/kube-prometheus-stack-96.14.0/kube-prometheus-stack-96.14.0.tgz
   curl -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o perses-0.24.2.tgz https://github.com/perses/helm-charts/releases/download/perses-0.24.2/perses-0.24.2.tgz
   echo "a4258567bac8d942393e5db257e5d48b30e8d966514e8fc330de3ccc546d2f03  kube-prometheus-stack-96.14.0.tgz" | sha256sum -c -
   echo "d0176f562a5c1427f208f52dcbef0301befe02d391914376b1efb16facd87301  perses-0.24.2.tgz" | sha256sum -c -
   ```

3. Once both print `OK`, install them:

   ```bash
   helm install kube-prometheus-stack kube-prometheus-stack-96.14.0.tgz --namespace monitoring --create-namespace -f deploy/monitoring/kube-prometheus-stack.yaml
   helm install perses perses-0.24.2.tgz --namespace monitoring -f deploy/monitoring/perses.yaml
   ```

In PowerShell, this block does steps 2 and 3:

```powershell
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o kube-prometheus-stack-96.14.0.tgz https://github.com/prometheus-community/helm-charts/releases/download/kube-prometheus-stack-96.14.0/kube-prometheus-stack-96.14.0.tgz
curl.exe -fsSL --retry 5 --retry-all-errors --connect-timeout 20 -o perses-0.24.2.tgz https://github.com/perses/helm-charts/releases/download/perses-0.24.2/perses-0.24.2.tgz
if ((Get-FileHash kube-prometheus-stack-96.14.0.tgz).Hash -ne "a4258567bac8d942393e5db257e5d48b30e8d966514e8fc330de3ccc546d2f03") { throw "kube-prometheus-stack-96.14.0.tgz doesn't match its SHA-256" }
if ((Get-FileHash perses-0.24.2.tgz).Hash -ne "d0176f562a5c1427f208f52dcbef0301befe02d391914376b1efb16facd87301") { throw "perses-0.24.2.tgz doesn't match its SHA-256" }
helm install kube-prometheus-stack kube-prometheus-stack-96.14.0.tgz --namespace monitoring --create-namespace -f deploy/monitoring/kube-prometheus-stack.yaml
helm install perses perses-0.24.2.tgz --namespace monitoring -f deploy/monitoring/perses.yaml
```

Then let Prometheus read the gateway's metrics, and add the dashboard, with these values from [lemonnetes.yaml](../../deploy/monitoring/lemonnetes.yaml). The same line runs in either shell:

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

Perses loads the dashboards within two minutes.

### What it installs

kube-prometheus-stack runs the Prometheus Operator and one Prometheus, which reads:

- **node-exporter,** on every node, for the host's CPU, memory, AMD GPUs, and sensors.
- **kube-state-metrics,** for the nodes, and the pods, Jobs, Models, and ModelDeployments in `lemonade`, `lemonade-sandboxes`, and `monitoring`.
- **Each node's kubelet,** whose cAdvisor reports each pod's CPU and memory in `lemonade`, `lemonade-sandboxes`, `monitoring`, `coder`, `agents`, and Open WebUI's namespaces.

Good to know:

- **Storage:** 7 days, at most 2 GB, on the node's disk in Prometheus's pod, so a pod restart starts the graphs over.
- **Another namespace:** if Lemonnetes, or its tools' sandboxes, run outside `lemonade` and `lemonade-sandboxes`, edit [kube-prometheus-stack.yaml](../../deploy/monitoring/kube-prometheus-stack.yaml) to match: kube-state-metrics' `namespaces` and relabeling, and the namespaces cAdvisor's relabeling keeps and blanks pod names in. kube-state-metrics reads its config only as it starts, so after the upgrade, run `kubectl -n monitoring rollout restart deploy/kube-prometheus-stack-kube-state-metrics`.

## Open it

Forward Perses's port:

```bash
kubectl -n monitoring port-forward svc/perses 8081:8080
```

Open <http://localhost:8081>, then the `lemonnetes` project and its `Lemonnetes` dashboard. From another computer, forward it over SSH first:

```bash
ssh -N -L 8081:localhost:8081 <you>@<host>
```

Perses runs any query it's given, so NetworkPolicies keep every pod out. Only someone who may port-forward in `monitoring` reads the graphs, and no one can edit them.

Don't open Lemonade's own UI with its `api-key`: the key bypasses the gateway, and Lemonade's Telemetry streams every user's prompts and answers, of every label, to whoever holds it. The `demo` dashboard shows the engines' load instead.

## On Windows

CI runs this playbook in Windows PowerShell 5.1, on K3s in WSL2. There the GPU graphs stay empty, since Lemonnetes runs on the CPU, and the host graphs show the WSL2 virtual machine, not all of Windows. To list the Prometheus Operator's CRDs for [Remove it](#remove-it), use `kubectl get crd -o name | Select-String monitoring.coreos.com`.

## What each graph shows

Each panel's description, beside its title, says what it shows and what empty means. The View at the top switches the CPU, memory, and share graphs between five scopes:

- **Host total:** everything on each host, from node-exporter.
- **Serving (shared):** Lemonade and its engines, unsplit, since one engine serves chat and agents at once.
- **People's work:** Open WebUI, and tool sandboxes, whose caller isn't known.
- **Agents' work:** Coder's workspaces, as supervised, and the same tool sandboxes.
- **Lemonnetes system:** the gateway with control, the download Job, Coder's server, and the monitoring stack.

How to read them:

- **Each pod counts once.** The recording rules sort every pod in the cluster. A pod of Lemonnetes's chart that no rule names counts as Lemonnetes system.
- **GPU memory is per host,** as in `l8s status`, not per pod.
- **Lines** are named for their node or ModelDeployment. Chat is blue, and agents amber. p50 over 5 minutes is solid, p95 dashed, and p95 over 24 hours dotted.
- **Tables** in the Cluster section list only what's wrong, with one row reading None when all is well.

Only the tiles with a limit turn yellow or red, such as **Longest wait** at 150 s and 300 s, where `engine_busy` starts, and **GPU memory** at 85% and 95%.

The graphs whose titles need more:

- **GPU memory:** the fullest AMD GPU's share in use of its larger pool: GTT, the system memory the GPU maps, on an APU such as a Strix Halo; VRAM on a discrete GPU, or an APU with a large carve-out.
- **Power:** the watts an AMD GPU's sensors report, the whole chip's on an APU. It's empty where the kernel reports none, as in a virtual machine. The CPU's RAPL counters aren't shown, since only root can read them, and node-exporter isn't root.
- **Model download:** the download Job's state, host, start, and duration. `kubectl -n lemonade logs job/lemonade-download` shows its progress per model.
- **Nodes not ready, Engines not ready:** nodes not Ready or cordoned, and engines control doesn't find ready, with a reason such as `EndpointNotReady`. `kubectl describe node` and `kubectl -n lemonade describe modeldeployments` explain them; the latter lists a Warning Event each time an engine turned to a reason that needs your action, such as `DuplicateModelName` or `ResizeRefused`.
- **Time to first token:** from a request's arrival at the gateway to its streamed answer's first text or tool call.
- **Requests by outcome:** served, `ok` or `cut` for a stream stopped early, in blue; refused, with a code from [Troubleshooting](troubleshooting.md#errors-from-the-gateway), in red; and failed, such as `engine_error` for Lemonade's error, in dashed amber. **Refused, by reason** lists each refusal.
- **Request bodies held:** bytes the gateway holds, against its 128 MiB budget. A request that finds no room for 30 s is refused as `gateway_busy`.

To see the alerts, forward Prometheus's port and open <http://localhost:9090/alerts>. The stack has no Alertmanager, so point them at your own.

```bash
kubectl -n monitoring port-forward svc/kube-prometheus-stack-prometheus 9090
```

Each alert fires when:

- **`L8sUsersDropped`:** more than half of the Users are deleted within an hour, which revokes them, as a delete in the wrong namespace does.
- **`L8sCertificateExpiring`:** the gateway's certificate has been within 30 days of its end for an hour. With cert-manager, renewal failed. With your own Secret, from `tls.existingSecret`, renew the certificate in it. With the chart's own, a `helm upgrade` makes a new certificate, which apps must trust again.
- **`L8sControlStale`:** control hasn't been current for 2 minutes, so the gateway refuses every request. Its log names the failing watch.
- **`L8sInvalidKeys`:** more than 1 request a second with an unknown key, for 5 minutes: a scan, or a script retrying a revoked key, since the OpenAI and Anthropic SDKs don't retry a refused key.
- **`L8sLemonadeUnreachable`:** the gateway hasn't reached an engine Service's Lemonade for 5 minutes, longer than a download's restart.
- **`L8sGatewayBusy`:** the gateway has refused requests as `gateway_busy` in every 5 minutes for 10 minutes: its 128 MiB body budget stays full, from slow bodies or queues behind full engines. See **Request bodies held**.
- **`L8sGatewayDown`:** the release's gateway hasn't answered Prometheus for 5 minutes, so no request reaches an engine, and the other alerts, which read the gateway's metrics, can't fire.
- **`L8sRequestsFailing`:** more than 5% of requests, at more than one every 20 seconds, have been answered with a 5xx for 10 minutes, a 503 refusal such as `not_ready` included. **Requests by outcome** and [Troubleshooting](troubleshooting.md#errors-from-the-gateway) name the codes.

### What the metrics name

The metrics keep people's names out:

- **The gateway's metrics,** and the Lemonade metrics it relays, name no person, key, or Session, and a request only by its random ID, in the exemplars of the latency histograms ([design.md](../design.md#metrics-and-the-dashboard)). The relay drops labels such as `checkpoint`, a path that can name a person.
- **kube-state-metrics** names pods and Jobs only in `lemonade` and `monitoring`, since elsewhere a pod's name, such as a workspace's, can name a person. It reads no Users or Sessions.
- **cAdvisor's relabeling** keeps pod names only in `lemonade`, `monitoring`, and `coder`. In the other namespaces it reads, it keeps only each pod's UID and scope, before Prometheus stores anything. The recording rules find a claimed sandbox by that UID.

## Use your own Prometheus and Perses

Already run Prometheus? Set `metrics.namespace` to its namespace, and `metrics.prometheusLabels` to its pods' labels if they aren't `app.kubernetes.io/name: prometheus`. Then match what [kube-prometheus-stack.yaml](../../deploy/monitoring/kube-prometheus-stack.yaml) sets up:

- **The PodMonitor and the alerts' PrometheusRule** need the Prometheus Operator, and carry `metrics.podMonitor.labels` for its selectors. Without the Operator, scrape the gateway pod's port 13310 at `/metrics`, and at `/metrics/lemonade` as its own job.
- **The CPU and memory graphs** need cAdvisor with the relabeling, and the recording rules.
- **The host graphs** need node-exporter with `--collector.drm` and `--collector.hwmon`, and the node's name in the `instance` label.
- **The cluster graphs** need kube-state-metrics with the `customResourceState` config, and permission to list and watch `models.l8s.lemonade-server.ai` and `modeldeployments.l8s.lemonade-server.ai`.

The dashboard's ConfigMap, `<release>-dashboard`, goes in `metrics.namespace` too, so put your Perses there. Mount it in a provisioning folder, as [perses.yaml](../../deploy/monitoring/perses.yaml) does for a release named `lemonade`, or let the Perses chart's sidecar find it by its label, `perses.dev/resource: "true"`.

[Collect its metrics](lemonade-on-kubernetes.md#collect-its-metrics) is for installs without the gateway: if you followed it, remove its NetworkPolicy unless something else reads it.

## Remove it

First turn off the monitor, alerts, and dashboard, and close the gateway's metrics to the namespace. Save these values as `metrics-off.yaml`, then remove the stack. Delete the stack's Prometheus while its operator still runs, since only the operator removes the Prometheus's finalizer, and without it Prometheus's StatefulSet and Secrets stay:

```yaml
metrics:
  namespace: ""
  gatewayPodMonitor: false
  dashboard: false
```

```bash
l8s install --no-k3s --values metrics-off.yaml
kubectl -n monitoring delete prometheus kube-prometheus-stack-prometheus --wait
helm -n monitoring uninstall perses kube-prometheus-stack
```

Helm leaves the `monitoring` namespace and the Prometheus Operator's CRDs. Remove each only if this playbook made it: deleting the namespace deletes everything in it, and deleting a CRD deletes every object of its kind in the cluster. If the playbook made `monitoring`, list what's left in it:

```bash
kubectl -n monitoring get deployments,statefulsets,daemonsets,services,configmaps,secrets,persistentvolumeclaims
```

When it lists only `kube-root-ca.crt`, which every namespace has, delete the namespace:

```bash
kubectl delete namespace monitoring
```

If no Prometheus Operator ran before the playbook, list its CRDs, and every object left of their kinds, which should be none:

```bash
kubectl get crd -o name | grep monitoring.coreos.com
kubectl get alertmanagerconfigs,alertmanagers,podmonitors,probes,prometheusagents,prometheuses,prometheusrules,scrapeconfigs,servicemonitors,thanosrulers --all-namespaces
```

If none is left, remove each CRD with `kubectl delete`. If any is, something else uses the CRDs, so keep them.
