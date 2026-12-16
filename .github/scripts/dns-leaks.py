"""Cluster-internal DNS names that leave the cluster.

log turns on CoreDNS's query log: through K3s's coredns-custom ConfigMap where the Corefile imports it, or else in the
Corefile itself. check reads that log and fails if any query for a cluster-internal name went to the upstream
resolver: a Service's name, bare, with its namespace, or under .svc, asked under one of the node's search domains or
as an absolute name, as a resolver that walks a pod's whole search list asks it. The search list comes from a pod's
own /etc/resolv.conf, so the check assumes no cluster domain. The node's search domains are masked in what it prints.
"""

import argparse
import collections
import json
import re
import subprocess
import sys

QUERY = re.compile(
    r'\] (?P<client>[0-9a-f.:\[\]]+):\d+ - \d+ "(?P<type>\S+) IN (?P<name>\S+) '
)
NAMESPACE = "kube-system"
PROBE = "dns-leaks-probe"


def kubectl(*args, stdin=None):
    """Runs kubectl.

    Args:
        args: kubectl's arguments.
        stdin: Text for kubectl's standard input.

    Returns:
        kubectl's standard output.
    """
    return subprocess.run(
        ["kubectl", *args], input=stdin, capture_output=True, text=True, check=True
    ).stdout


def log():
    """Turns on CoreDNS's query log and waits for CoreDNS to restart with it."""
    corefile = json.loads(
        kubectl("-n", NAMESPACE, "get", "configmap", "coredns", "-o", "json")
    )["data"]["Corefile"]
    if "import /etc/coredns/custom/*.override" in corefile:
        manifest = kubectl(
            "-n",
            NAMESPACE,
            "create",
            "configmap",
            "coredns-custom",
            "--from-literal=log.override=log",
            "--dry-run=client",
            "-o",
            "yaml",
        )
        kubectl("apply", "-f", "-", stdin=manifest)
    elif not re.search(r"^\s*log\s*$", corefile, re.MULTILINE):
        logged = re.sub(
            r"^(\.:53 \{)$", r"\1\n    log", corefile, count=1, flags=re.MULTILINE
        )
        if logged == corefile:
            sys.exit(
                "CoreDNS's Corefile has no .:53 server block to turn the query log on in"
            )
        patch = json.dumps({"data": {"Corefile": logged}})
        kubectl(
            "-n",
            NAMESPACE,
            "patch",
            "configmap",
            "coredns",
            "--type=merge",
            "-p",
            patch,
        )
    kubectl("-n", NAMESPACE, "rollout", "restart", "deploy/coredns")
    kubectl("-n", NAMESPACE, "rollout", "status", "deploy/coredns", "--timeout=2m")


def search_list(image):
    """Reads a pod's DNS search list.

    Args:
        image: An image with cat, for a pod that prints its /etc/resolv.conf.

    Returns:
        The search domains in a new pod's /etc/resolv.conf, in order.
    """
    overrides = {
        "spec": {
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": 65534,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [
                {
                    "name": PROBE,
                    "image": image,
                    "command": ["cat", "/etc/resolv.conf"],
                    "securityContext": {
                        "allowPrivilegeEscalation": False,
                        "capabilities": {"drop": ["ALL"]},
                    },
                }
            ],
        }
    }
    # Read from the finished pod's log: kubectl run --rm -i can lose a short pod's output.
    kubectl(
        "-n",
        "default",
        "run",
        PROBE,
        "--restart=Never",
        f"--image={image}",
        f"--overrides={json.dumps(overrides)}",
    )
    try:
        kubectl(
            "-n",
            "default",
            "wait",
            f"pod/{PROBE}",
            "--for=jsonpath={.status.phase}=Succeeded",
            "--timeout=2m",
        )
        resolv = kubectl("-n", "default", "logs", f"pod/{PROBE}")
    finally:
        kubectl("-n", "default", "delete", f"pod/{PROBE}")
    for line in resolv.splitlines():
        if line.startswith("search "):
            return line.split()[1:]
    sys.exit(f"A pod's /etc/resolv.conf has no search line: {resolv}")


def check(image):
    """Fails if a query for a cluster-internal name left the cluster, printing each such name and its pod.

    Args:
        image: An image with cat, for a pod that prints its /etc/resolv.conf.
    """
    search = search_list(image)
    zone = search[2]
    if search[:2] != [f"default.svc.{zone}", f"svc.{zone}"]:
        sys.exit(
            f"A pod's search list doesn't start with its namespace's, .svc's, and the cluster's domains: {search}"
        )
    hosts = search[3:]
    services = json.loads(kubectl("get", "services", "-A", "-o", "json"))["items"]
    names = {service["metadata"]["name"] for service in services}
    namespaces = {service["metadata"]["namespace"] for service in services}
    pods = {
        pod["status"][
            "podIP"
        ]: f"{pod['metadata']['namespace']}/{pod['metadata']['name']}"
        for pod in json.loads(kubectl("get", "pods", "-A", "-o", "json"))["items"]
        if pod["status"].get("podIP") and not pod["spec"].get("hostNetwork")
    }
    coredns = kubectl(
        "-n", NAMESPACE, "get", "pods", "-l", "k8s-app=kube-dns", "-o", "name"
    ).split()
    queries = "".join(
        kubectl("-n", NAMESPACE, "logs", pod, "--tail=-1") for pod in coredns
    )
    leaks = collections.Counter()
    for line in queries.splitlines():
        query = QUERY.search(line)
        if not query:
            continue
        name = query["name"].rstrip(".").lower()
        if name == zone or name.endswith((f".{zone}", ".in-addr.arpa", ".ip6.arpa")):
            continue
        asked, under = name, "."
        for number, host in sorted(enumerate(hosts, 1), key=lambda item: -len(item[1])):
            if name.endswith(f".{host}"):
                asked, under = (
                    name.removesuffix(f".{host}"),
                    f".<the node's search domain {number}>.",
                )
                break
        labels = asked.split(".")
        internal = (
            "svc" in labels
            or (len(labels) == 1 and labels[0] in names)
            or (len(labels) == 2 and labels[0] in names and labels[1] in namespaces)
        )
        if internal:
            leaks[
                (
                    pods.get(query["client"], query["client"]),
                    query["type"],
                    asked + under,
                )
            ] += 1
    for (pod, kind, name), count in sorted(leaks.items()):
        print(f"{pod}: {count} {kind} {name}")
    if leaks:
        print(
            f"::error title=DNS leaks::{sum(leaks.values())} queries for cluster-internal names went to the upstream resolver"
        )
        sys.exit(1)
    print(
        f"No query for a cluster-internal name left the cluster, in {len(queries.splitlines())} lines of CoreDNS's log."
    )


def main():
    """Runs the command given."""
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("log", help="Turn on CoreDNS's query log")
    checked = commands.add_parser(
        "check", help="Fail if a cluster-internal name left the cluster"
    )
    checked.add_argument(
        "--image",
        required=True,
        help="An image with cat, for a pod that prints its search list",
    )
    arguments = parser.parse_args()
    if arguments.command == "log":
        log()
    else:
        check(arguments.image)


if __name__ == "__main__":
    main()
