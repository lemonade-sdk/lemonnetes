# Proposal: a DNS allowlist

**Problem:** Whatever its NetworkPolicy, any pod may ask cluster DNS for a name, and cluster DNS forwards names it doesn't serve to the host's resolvers (K3s: `forward . /etc/resolv.conf`). So a compromised workspace, gateway, or engine can send data out in lookups to its attacker's DNS server ([security.md](../security.md)).

**Proposal:** Lemonnetes's own resolver answers its pods' external lookups only for an allowlist, such as providers' API domains, `huggingface.co`, and `hf.co`, and NXDOMAIN for the rest.

**Status:** on the [roadmap](../../ROADMAP.md#operations), referenced by [RFC #35](https://github.com/lemonade-sdk/lemonnetes/issues/35); not built. Untested: drawn from documentation and source read on 2026-12-01.

## Two ways to build it

### Narrow each distribution's CoreDNS

A `view` block matches the asking pod's namespace, and `template ANY ANY { rcode NXDOMAIN }` answers the rest. Denials must be NXDOMAIN or empty, never REFUSED, at which glibc stops walking its search list. Two problems:

- **A view by namespace fails open.** CoreDNS learns a pod's namespace from its IP only with `pods verified`, which watches every pod; a pod it hasn't seen, or traffic through NodeLocal DNSCache, gets the default answers.
- **Scoping to Lemonnetes's namespaces isn't possible everywhere.** By distribution:
  - **K3s and Rancher Desktop:** cluster-wide only, through `coredns-custom`, whose `.server` blocks the default block shadows.
  - **k0s 1.35:** not at all, short of disabling its CoreDNS.
  - **RKE2:** scoped, failing open, through a `HelmChartConfig` for `rke2-coredns`, which clashes with an admin's own; not with NodeLocal DNSCache.
  - **kubeadm, kind, and minikube:** scoped, failing open, by editing the `coredns` ConfigMap, which fails kubeadm's upgrade preflight on `view`, `acl`, `template`, and `metadata` unless ignored.
  - **k0s 1.36 and later:** scoped, failing open, through `spec.network.coreDNS.patches`.
  - **kubeadm with Cilium:** scoped, through a CiliumNetworkPolicy with `rules.dns` on the gateway's pods, but its default reject is REFUSED, and changing that is agent-wide.

### A resolver of Lemonnetes's own (recommended)

It behaves the same everywhere, fails closed, needs no `pods verified`, and leaves `kube-system` alone. A CoreDNS Deployment in the release's namespace, from the upstream chart (coredns/helm 1.50.8, CoreDNS 1.14.7) with `isClusterService: false`:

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

- **`health` and `ready`** answer the probes, and **`reload`** applies a changed ConfigMap, such as a new provider's, without a restart.
- **The most specific zone wins,** and a zone covers its subdomains, as Hugging Face's allowlist advice expects. An allowed zone is safe unless an attacker runs its authoritative servers.

The gateway, the workspaces, and the download Job set `dnsPolicy: None`, with the resolver as their only nameserver and cluster-only search domains, so no host search domain leaks. Their NetworkPolicies allow port 53 to the resolver alone; only the resolver reaches cluster DNS. Every lookup passes through it, so it runs two replicas.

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
