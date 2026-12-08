# Proposal: a DNS allowlist

Status: on the [roadmap](../../ROADMAP.md#operations), referenced by [RFC #35](https://github.com/lemonade-sdk/lemonnetes/issues/35); not built. Untested: drawn from documentation and source read on 2026-12-01.

## The problem

Any pod may ask cluster DNS to resolve a name, whatever its NetworkPolicy, and cluster DNS forwards names it doesn't serve to the host's resolvers (K3s: `forward . /etc/resolv.conf`). A compromised workspace, gateway, or engine can send data out in its lookups, to a DNS server its attacker runs ([security.md](../security.md)).

The fix: Lemonnetes's pods get external answers only for an allowlist, such as providers' API domains and `huggingface.co` and `hf.co`, and NXDOMAIN for everything else.

## Two ways to build it

### Narrow each distribution's CoreDNS

A `view` block matches the asking pod's namespace, and `template ANY ANY { rcode NXDOMAIN }` answers the rest. Denials must be NXDOMAIN or empty, never REFUSED, since glibc stops walking its search list at REFUSED. Its problems:

- **A view by namespace fails open.** CoreDNS learns a pod's namespace from its IP only with `pods verified`, which watches every pod. A pod it hasn't seen, or traffic through NodeLocal DNSCache, gets the default answers.
- **Scoping isn't possible everywhere:**

| Distribution | Hook | Scoped to Lemonnetes's namespaces |
| --- | --- | --- |
| K3s and Rancher Desktop | `coredns-custom`, whose `.server` blocks the default block shadows | No: cluster-wide only |
| RKE2 | A `HelmChartConfig` for `rke2-coredns`, which clashes with an admin's own | Yes, failing open; not with NodeLocal DNSCache |
| kubeadm, kind, and minikube | Editing the `coredns` ConfigMap, which fails kubeadm's upgrade preflight on `view`, `acl`, `template`, and `metadata` unless ignored | Yes, failing open |
| k0s 1.36 and later | `spec.network.coreDNS.patches` | Yes, failing open |
| k0s 1.35 | None, short of disabling its CoreDNS | No |
| kubeadm with Cilium | A CiliumNetworkPolicy with `rules.dns` on the gateway's pods | Yes; its default reject is REFUSED, and changing that is agent-wide |

### A resolver of Lemonnetes's own (recommended)

A CoreDNS Deployment in the release's namespace, from the upstream chart (coredns/helm 1.50.8, CoreDNS 1.14.7) with `isClusterService: false`:

```text
cluster.local:53 {
    forward . /etc/resolv.conf
}
huggingface.co:53 hf.co:53 api.anthropic.com:53 {
    cache 30
    forward . /etc/resolv.conf
}
.:53 {
    health
    ready
    reload
    template ANY ANY {
        rcode NXDOMAIN
    }
}
```

`health` and `ready` answer the probes; `reload` applies a changed ConfigMap without a restart. The most specific zone wins, and a zone covers its subdomains, as Hugging Face's allowlist advice expects. An allowed zone is safe unless an attacker runs its authoritative servers.

The gateway, the workspaces, and the download Job set `dnsPolicy: None`, with the resolver as their only nameserver and cluster-only search domains, so no host search domain leaks. Their NetworkPolicies allow port 53 to the resolver alone, and only the resolver reaches cluster DNS. Adding a provider rewrites the resolver's ConfigMap.

It behaves the same everywhere, fails closed, needs no `pods verified`, and leaves `kube-system` alone. Every lookup passes through it, so it runs two replicas.

## Tests

On every distribution in CI:

- a Lemonnetes pod resolves an allowed name and `kubernetes.default.svc.cluster.local`, and gets NXDOMAIN for `example.com`;
- its direct query to cluster DNS times out;
- a pod in another namespace resolves `example.com`;
- a provider added by `l8s provider add` resolves with no restart.

## Open questions

- How long `reload` takes to apply a changed allowlist.
- Whether NetworkPolicy and Cilium's DNS rules combine as expected on kubeadm.
- Which external names Coder's control plane needs.

## What brings it in

[Remote providers](remote-providers-and-engines.md), which give the gateway egress to named hosts, or a review that forbids sending data out through DNS.
