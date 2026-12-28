# Run it on other distributions and Windows

Run the chart on another Kubernetes, on Windows, as a namespace admin, or from a GitOps tool. You need Kubernetes 1.36 to 1.37 with a default storage class; CI tests [these](../../.github/CONTRIBUTING.md#the-end-to-end-tests-on-the-cpu) on the CPU.

- **A GPU** needs its vendor's device plugin. Without `--cpu`, `l8s install --no-k3s` installs AMD's, unless a DaemonSet already runs it or a node already offers `amd.com/gpu`.
- **Keeping other pods out** needs a network plugin that enforces NetworkPolicy. With Cilium, set `policyCIDRMatchMode` to `nodes`, so the gateway may reach the API server.

## A LoadBalancer

The gateway's Service is a LoadBalancer, which stays Pending unless the cluster provides one. Without one, set `service.type` to `NodePort`, and give apps the node's address and port. Either way, add the address apps use to `tls.ipAddresses` or `tls.dnsNames`.

| Distribution | LoadBalancer |
| --- | --- |
| K3s, Rancher Desktop | built in (ServiceLB), unless K3s was installed with `--disable=servicelb` |
| RKE2 | `--enable-servicelb`, or MetalLB |
| kubeadm | Cilium's LB IPAM, or MetalLB |
| k0s | MetalLB |
| kind | cloud-provider-kind |
| minikube | `minikube tunnel` |

## Windows

On Windows, Lemonnetes runs on the CPU in Rancher Desktop, as the [Quickstart](quickstart.md#on-windows) installs it, with kubectl's and Helm's kubeconfig.

l8s keeps its settings, such as the namespace and release, `lemonade` by default, in `%APPDATA%\l8s\config.json`; flags and `L8S_` variables override them. It keeps a chart or version only when you give one, with `--chart` or `L8S_CHART`, and `--version` or `L8S_CHART_VERSION`; otherwise `l8s install` and `l8s models` use the chart of the CLI's own release.

## Install as a namespace admin

**Without the gateway,** a namespace admin installs with `--skip-crds --set gateway.enabled=false`, and the chart makes nothing cluster-scoped. Upgrades need no `--skip-crds`. With models, also set `gateway.apiServer`, for the Jobs that stop and start Lemonade.

**With the gateway,** a cluster admin first applies the custom resource definitions and the chart's cluster-scoped objects:

- the gateway's read of Nodes, the admission policy on Sessions, and the PriorityClass;
- the gateway's writes to Lemonade's pods in the release's namespace, with the admission policy that keeps them to those pods, control's annotations, and its memory request;
- a ClusterRole that makes every namespace admin a full Lemonnetes operator in that namespace, Users and Sessions included;
- with tools, the sandboxes' namespace, `lemonade-sandboxes`.

Apart from the pod writes, which come only with their policy, that grants nothing new: a namespace admin can already read Lemonade's key. The cluster admin runs these with the namespace admin's `values.yaml`, and the first two again before each upgrade to a new chart version:

```bash
helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl apply --server-side -f -
helm template lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha -n lemonade -f values.yaml --dry-run=server --show-only templates/cluster.yaml | kubectl apply -f -
kubectl get endpointslice -n default kubernetes -o jsonpath='{.endpoints[*].addresses[*]} {.ports[*].port}'
kubectl -n kube-system get service -l k8s-app=kube-dns -o jsonpath='{.items[0].spec.clusterIP}'
```

The namespace admin then installs with `--skip-crds --set clusterResources=false`, setting what Helm can't read:

- `gateway.apiServer.cidrs` and `gateway.apiServer.ports`: the addresses the third command printed, each with `/32`, or `/128` for IPv6, and its ports.
- With tools on, `clusterDNS.serviceIP`: cluster DNS's address, which the last command printed.
- `node`, from `kubectl get nodes`, and the addresses apps use, in `tls.ipAddresses` or `tls.dnsNames`.

To remove the cluster-scoped objects after an uninstall, the cluster admin pipes the same `helm template` command into `kubectl delete -f -`.

`helm uninstall` leaves the objects the chart's hooks made, as Helm always does. `kubectl delete namespace lemonade` removes those in the namespace, and `kubectl delete validatingadmissionpolicy,validatingadmissionpolicybinding l8s-lemonade-lemonade-lemonade-pods-first` the one cluster-scoped pair, named `l8s-<namespace>-<release>-lemonade-pods-first`. The download Job's finished pod keeps the models' volume in use, so to delete only the volume, first run `kubectl -n lemonade delete job lemonade-download`.

## The custom resource definitions as a chart

Helm never upgrades a chart's `crds/`, so `l8s install` applies the custom resource definitions itself. With Helm alone, or a GitOps tool, install them from their own chart, at the main chart's version, first. `helm upgrade` updates them, and `helm uninstall` keeps them, since removing one removes every object of its kind, Users and Sessions among them:

```bash
helm upgrade --install lemonnetes-crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes-crds --version 0.1.0-alpha -n lemonade --create-namespace
```

Install the main chart with `--skip-crds`, and upgrade the CRD chart to the same version before each upgrade of it. `l8s install` leaves the definitions to the CRD chart, and while the two versions differ, stops before Helm runs, printing the command above.

To upgrade with Helm, `--reset-then-reuse-values` keeps your settings and takes the new defaults, but removes a left-out model or engine without asking. Plain `--reuse-values` keeps every old value, so a newer chart refuses one it renamed, and changes nothing.

On a cluster that already has the definitions, a cluster admin first marks them as the CRD release's, so Helm takes them over, then runs the command above:

```bash
for crd in $(kubectl get crd -o name | grep '\.l8s\.lemonade-server\.ai$'); do
  kubectl label "$crd" app.kubernetes.io/managed-by=Helm --overwrite
  kubectl annotate "$crd" meta.helm.sh/release-name=lemonnetes-crds meta.helm.sh/release-namespace=lemonade --overwrite
done
```

## GitOps tools

GitOps tools such as Argo CD render the chart without reading the cluster, so set:

- `tls.source` to `cert-manager` or `existing`, or the tool makes the chart's own certificate again at each render.
- `apiKey.existingSecret`.
- `node`, the addresses apps use, and `gateway.apiServer`, from `kubectl get endpointslice -n default kubernetes`.
- On the CPU, `devices: {}`. A null, as `--set devices=null` gives, doesn't survive in a custom resource's values, such as Argo CD's `valuesObject`, so the chart would ask for a GPU.
- With tools, `tools.agentgateway.existingSecret`, and `clusterDNS.serviceIP`, from `kubectl -n kube-system get service -l k8s-app=kube-dns`.

Every pull request's CI checks Argo CD 3.6.6 on kind, on the CPU with `backend: cpu`:

- It makes the first install, and takes over a release Helm installed with the same values.
- Each later sync runs the download Job once. With no change, or an engine's context changed, Lemonade's pod stays, and stays ready.
- Deleting the Application, even with its resources, leaves the models' volume and the models on it, as `helm uninstall` does.

With a `backend` of `auto`, `rocm`, or `cuda`, each sync stops Lemonade while the download Job holds its devices ([engine builds, by backend](models.md#engine-builds-by-backend)): once on kind, for 19 s of a 50 s sync with no change.

**Enable prune,** with `prune: true` under `syncPolicy.automated`, or `argocd app sync --prune`. Without it, a changed or removed engine leaves its old ModelDeployment, a removed model its Model, and the Application OutOfSync.

Argo CD runs one host only: [several hosts](several-hosts.md#upgrade) need the Helm CLI or `l8s`.
