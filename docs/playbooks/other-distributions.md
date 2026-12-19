# Run it on other distributions and Windows

The chart supports Kubernetes 1.36 to 1.37, on any distribution with a default storage class. CI tests [these](../../.github/CONTRIBUTING.md#the-end-to-end-tests-on-the-cpu) on the CPU. A GPU needs its vendor's device plugin: without `--cpu`, `l8s install --no-k3s` installs AMD's, unless a DaemonSet already runs it or a node already offers `amd.com/gpu`. Keeping other pods out needs a network plugin that enforces NetworkPolicy. With Cilium, set `policyCIDRMatchMode` to `nodes`, so the gateway's NetworkPolicy can let it reach the API server.

## A LoadBalancer

The gateway's Service is a LoadBalancer, and stays Pending unless the cluster provides one. Otherwise, set `service.type` to `NodePort`, and give apps the node's address and port. Add the address apps use to `tls.ipAddresses` or `tls.dnsNames`.

| Distribution | LoadBalancer |
| --- | --- |
| K3s, Rancher Desktop | built in (ServiceLB), unless K3s was installed with `--disable=servicelb` |
| RKE2 | `--enable-servicelb`, or MetalLB |
| kubeadm | Cilium's LB IPAM, or MetalLB |
| k0s | MetalLB |
| kind | cloud-provider-kind |
| minikube | `minikube tunnel` |

## Windows

Lemonnetes runs on Windows on the CPU, in Rancher Desktop. The README's [Try it](../../README.md#try-it) installs it, and sets up kubectl's and Helm's kubeconfig.

l8s keeps its settings in `%APPDATA%\l8s\config.json`, such as the namespace and release, `lemonade` by default. Flags and `L8S_` variables override them. It keeps a chart only when you name one with `--chart` or `L8S_CHART`, and a version only when you give one with `--version` or `L8S_CHART_VERSION`. Otherwise `l8s install` and `l8s models` use the chart of the CLI's own release, so a newer CLI installs its newer chart.

## Install as a namespace admin

**Without the gateway,** a namespace admin installs with `--skip-crds --set gateway.enabled=false`. The chart then makes nothing cluster-scoped. An upgrade needs no `--skip-crds`, since Helm installs `crds/` only on a first install. With models, also set `gateway.apiServer` for the Jobs that stop and start Lemonade.

**With the gateway,** a cluster admin first applies the custom resource definitions and the chart's cluster-scoped objects:

- the gateway's read of Nodes, the admission policy on Sessions, and the PriorityClass;
- the gateway's writes to Lemonade's pods, in the release's namespace, beside the admission policy that keeps them to Lemonade's pods, the annotations control sets, and its memory request;
- a ClusterRole that makes every namespace admin a full Lemonnetes operator in that namespace, Users and Sessions included;
- with tools, the sandboxes' namespace, `lemonade-sandboxes`.

Apart from the pod writes, which come only with their policy, that grants nothing new, since a namespace admin can already read Lemonade's key from its Secret. The cluster admin runs these, with the namespace admin's `values.yaml`, and runs the first two again with each new chart version before the namespace admin upgrades:

```bash
helm show crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha | kubectl apply --server-side -f -
helm template lemonade oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version 0.1.0-alpha -n lemonade -f values.yaml --dry-run=server --show-only templates/cluster.yaml | kubectl apply -f -
kubectl get endpointslice -n default kubernetes -o jsonpath='{.endpoints[*].addresses[*]} {.ports[*].port}'
kubectl -n kube-system get service -l k8s-app=kube-dns -o jsonpath='{.items[0].spec.clusterIP}'
```

The namespace admin then installs with `--skip-crds --set clusterResources=false`, setting what Helm can't read:

- `gateway.apiServer.cidrs` and `gateway.apiServer.ports`: the addresses, each with `/32` or `/128` for IPv6, and the ports the third command printed.
- With tools on, `clusterDNS.serviceIP`: cluster DNS's address, which the last command printed.
- `node`, from `kubectl get nodes`, and the addresses apps use, in `tls.ipAddresses` or `tls.dnsNames`.

To remove the cluster-scoped objects after an uninstall, the cluster admin pipes the same `helm template` command into `kubectl delete -f -`.

## The custom resource definitions as a chart

Helm never upgrades a chart's `crds/`, so `l8s install` applies the custom resource definitions itself. With Helm alone, or a GitOps tool, install them from their own chart, at the main chart's version, before the main chart. Then `helm upgrade` updates them, and `helm uninstall` keeps them, since removing one removes every object of its kind, each User and Session among them:

```bash
helm upgrade --install lemonnetes-crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes-crds --version 0.1.0-alpha -n lemonade --create-namespace
```

Install the main chart with `--skip-crds`, since its own install of `crds/` would take the definitions back from the CRD chart. Before each upgrade of the main chart, upgrade the CRD chart to the same version with the command above. `l8s install` leaves the definitions to the CRD chart, and stops before Helm runs, printing that command, while the CRD chart's version differs from its chart's. On a cluster that already has them, from `l8s install` or the main chart, a cluster admin first marks them as the release's, so Helm takes them over, then runs the command above:

```bash
for crd in $(kubectl get crd -o name | grep '\.l8s\.lemonade-server\.ai$'); do
  kubectl label "$crd" app.kubernetes.io/managed-by=Helm --overwrite
  kubectl annotate "$crd" meta.helm.sh/release-name=lemonnetes-crds meta.helm.sh/release-namespace=lemonade --overwrite
done
```

## GitOps tools

GitOps tools such as Argo CD render the chart without reading the cluster, so set:

- `tls.source` to `cert-manager` or `existing`. They'd make the chart's own certificate again at each render.
- `apiKey.existingSecret`.
- `node`, the addresses apps use, and `gateway.apiServer`, from `kubectl get endpointslice -n default kubernetes`.
- On the CPU, `devices: {}`. A null, as `--set devices=null` gives, doesn't survive in values a custom resource holds, such as Argo CD's `valuesObject`: the API server drops it, and the chart then asks for a GPU.
- With tools, `tools.agentgateway.existingSecret`, and `clusterDNS.serviceIP`, from `kubectl -n kube-system get service -l k8s-app=kube-dns`.

Argo CD 3.6.6, checked on kind on the CPU with `backend: cpu` by every pull request's CI, makes the first install, and takes over a release Helm installed with the same values. Each later sync runs the download Job once; with no change, and with an engine's context changed, Lemonade's pod stays, and stays ready, and nothing stops it. Deleting the Application, even with its resources, leaves the models' volume and the models on it, as `helm uninstall` does. With a `backend` of `auto`, `rocm`, or `cuda`, each sync stops Lemonade while the download Job holds its devices ([engine builds, by backend](models.md#engine-builds-by-backend)); measured once on kind, a sync with no change and `auto` left Lemonade unready for 19 s of 50 s, and automated sync with self-heal started no sync in 3 minutes with nothing changed.

Argo CD runs one host only. [Several hosts](several-hosts.md) need the Helm CLI or `l8s`: the chart reads the hosts from the cluster, and refuses to render them without it, as [Upgrade](several-hosts.md#upgrade) says.

Enable prune, with `prune: true` under the Application's `syncPolicy.automated`, or `--prune` on `argocd app sync`. The chart names each ModelDeployment after its engine and a hash of its settings, so without prune, a changed or removed engine leaves its old ModelDeployment, and a removed model its Model, in the cluster, and the Application stays OutOfSync.
