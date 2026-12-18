"""Several hosts: a host serves the tags a cluster admin's node labels trust it for, a label on two
hosts takes the idler one and keeps each session on its own, each host gets its models and builds
from the registry or another host, checked against their pins, and an upgrade restarts only a host
that gains a model, dropping no request."""

import base64
import datetime
import json
import os
import pathlib
import subprocess
import time
import urllib.request

import pytest
from conftest import Lemonade, Load, endings, engine_cache, kubectl, pinned

CHART = pathlib.Path(__file__).parents[2] / "deploy/chart/lemonnetes"
SERVER = "k3d-l8s-server-0"
TRUSTED = "k3d-l8s-agent-0"
UNTRUSTED = "k3d-l8s-agent-1"
TAG_LABEL = "node-restriction.kubernetes.io/l8s-tag-"
REGISTRY = f"{SERVER}:30500"
MODEL_IMAGE = "l8s/models/unsloth/qwen3-0.6b-gguf"
GGUF = "Qwen3-0.6B-Q4_0.gguf"
SNAPSHOTS = "*/models--unsloth--Qwen3-0.6B-GGUF/snapshots/*"
# Seconds a test with one upgrade may take: Helm's 15 minutes, then 10 for every host's Lemonade.
UPGRADE_TIMEOUT = 25 * 60 + 60


@pytest.fixture(scope="module")
def gateway(pytestconfig: pytest.Config) -> Lemonade:
    if not pytestconfig.getoption("--hosts"):
        pytest.skip("run with --hosts against the k3d install of tests/e2e/hosts.yaml")
    url = pytestconfig.getoption("--gateway")
    ca = os.environ.get("GATEWAY_CA")
    if not url or not ca:
        raise pytest.UsageError("--hosts needs --gateway and GATEWAY_CA")
    return Lemonade(url, "", ca)


@pytest.fixture(scope="module")
def keys() -> tuple[str, str]:
    """Two keys of the same person, each a session of its own, with no tags."""
    names = ["KEY_PUBLIC", "KEY_PUBLIC_OTHER"]
    missing = [n for n in names if not os.environ.get(n)]
    if missing:
        raise pytest.UsageError(f"set {', '.join(missing)}")
    return os.environ["KEY_PUBLIC"], os.environ["KEY_PUBLIC_OTHER"]


def grants(since: datetime.datetime, label: str = "") -> list[dict]:
    """The gateway's grants for `label`, by default the public one, from `since` on, oldest first,
    from control's audit. kubectl logs --since-time takes whole seconds, so each line's own
    timestamp, to the microsecond, drops the grants earlier in `since`'s second."""
    found = []
    for line in kubectl(
        "logs", "deploy/lemonade-gateway", f"--since-time={since.isoformat()}"
    ).splitlines():
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue
        fields = entry.get("fields", {})
        if (
            fields.get("l8s.action") == "granted"
            and fields.get("l8s.label") == label
            and datetime.datetime.fromisoformat(entry["timestamp"]) >= since
        ):
            found.append(fields)
    return found


def ask(gateway: Lemonade, key: str, content: str) -> tuple[dict, str]:
    """Asks the public label's model once, and returns the answer and the node granted."""
    since = datetime.datetime.now(datetime.UTC)
    status, answer, _ = gateway.call(
        "/v1/chat/completions",
        {
            "model": "Qwen3-0.6B",
            "messages": [{"role": "user", "content": content}],
            "max_tokens": 4,
            "enable_thinking": False,
        },
        key=key,
        timeout=300,
    )
    assert status == 200, answer
    granted = grants(since)
    assert len(granted) == 1, granted
    return answer, granted[0]["k8s.node.name"]


def placed() -> dict[str, set[str]]:
    """The nodes each engine's ModelDeployments place it on, by the engine's name."""
    found: dict[str, set[str]] = {}
    for item in json.loads(kubectl("get", "modeldeployments", "-o", "json"))["items"]:
        engine = item["metadata"]["name"].removeprefix("lemonade-").rsplit("-", 1)[0]
        found.setdefault(engine, set()).add(item["spec"]["node"])
    return found


def upgrade(*args: str) -> None:
    """Upgrades the release with its values, and `args`, and waits for every host's Lemonade, within
    `UPGRADE_TIMEOUT`; one that doesn't roll out prints its pods' state and the namespace's events."""
    subprocess.run(
        [
            "helm",
            "-n",
            "lemonade",
            "upgrade",
            "lemonade",
            str(CHART),
            "--reset-then-reuse-values",
            "--timeout",
            "15m",
            *args,
        ],
        check=True,
    )
    selector = "app.kubernetes.io/component=lemonade"
    for lemonade in kubectl("get", "deploy", "-l", selector, "-o", "name").split():
        rolled = subprocess.run(
            [
                "kubectl",
                "-n",
                "lemonade",
                "rollout",
                "status",
                lemonade,
                "--timeout=10m",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if rolled.returncode != 0:
            for what in [
                ["get", "pods", "-l", selector, "-o", "wide"],
                ["describe", "pods", "-l", selector],
                ["get", "events", "--sort-by=.lastTimestamp"],
            ]:
                print(
                    subprocess.run(
                        ["kubectl", "-n", "lemonade", *what],
                        capture_output=True,
                        text=True,
                        check=False,
                    ).stdout
                )
            raise AssertionError(f"{lemonade} didn't roll out: {rolled.stderr}")


def scale(node: str, replicas: int) -> None:
    """Scales `node`'s Lemonade, and waits until it serves or its pod is gone."""
    kubectl("scale", f"deploy/lemonade-{node}", f"--replicas={replicas}")
    if replicas:
        kubectl("rollout", "status", f"deploy/lemonade-{node}", "--timeout=10m")
    else:
        kubectl(
            "wait",
            "--for=delete",
            "pod",
            "-l",
            f"l8s.lemonade-server.ai/host={node}",
            "--timeout=5m",
        )


def registry(path: str, *args: str) -> tuple[int, str]:
    """Calls the registry from this computer at the server's name, trusting the registry's CA.

    Args:
        path: The path, such as `/v2/`.
        args: More of curl's arguments.

    Returns:
        The HTTP status, and the body, or with `-I`, the headers.
    """
    address = kubectl(
        "get",
        "node",
        SERVER,
        "-o",
        'jsonpath={.status.addresses[?(@.type=="InternalIP")].address}',
    )
    called = subprocess.run(
        [
            "curl",
            "-sS",
            "--cacert",
            os.environ["REGISTRY_CA"],
            "--resolve",
            f"{REGISTRY}:{address}",
            "-w",
            "\n%{http_code}",
            *args,
            f"https://{REGISTRY}{path}",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    body, status = called.stdout.rsplit("\n", 1)
    return int(status), body


def zot_gets(digest: str, client: str) -> int:
    """How many times `client`, a node's address, has fetched blob `digest` from zot."""
    count = 0
    for line in kubectl("logs", "l8s-registry-0").splitlines():
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue
        if (
            entry.get("method") == "GET"
            and entry.get("path", "").endswith(f"/blobs/{digest}")
            and entry.get("clientIP", "").startswith(f"{client}:")
        ):
            count += 1
    return count


@pytest.mark.smoke
def test_each_host_serves_only_the_tags_a_cluster_admin_trusts_it_for(gateway):
    assert placed() == {
        "public": {TRUSTED, UNTRUSTED},
        **{
            engine: {TRUSTED}
            for engine in [
                "finance",
                "finance-legal",
                "embeddings",
                "rerank",
                "transcriptions",
                "speech",
            ]
        },
    }


@pytest.mark.parametrize(
    ("namespace", "app"),
    [
        ("agent-sandbox-system", "agent-sandbox-controller"),
        ("kube-system", "local-path-provisioner"),
    ],
)
def test_a_controller_whose_token_creates_pods_anywhere_runs_on_the_server_pinned_by_its_node_name(
    gateway, namespace, app
):
    """Its token creates pods in every namespace, so pods that mount any Secret, and a host's root
    could read it there."""
    pods = json.loads(
        subprocess.run(
            [
                "kubectl",
                "-n",
                namespace,
                "get",
                "pods",
                "-l",
                f"app={app}",
                "-o",
                "json",
            ],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
    )["items"]
    assert pods
    pin = {"key": "metadata.name", "operator": "In", "values": [SERVER]}
    for pod in pods:
        terms = pod["spec"]["affinity"]["nodeAffinity"][
            "requiredDuringSchedulingIgnoredDuringExecution"
        ]["nodeSelectorTerms"]
        assert all(pin in term.get("matchFields", []) for term in terms), terms
        assert pod["spec"]["nodeName"] == SERVER, pod["spec"]["nodeName"]


@pytest.mark.smoke
def test_a_hosts_static_pod_with_the_gateways_labels_reaches_no_other_hosts_lemonade(
    gateway,
):
    """A host's root can run a static pod, but its mirror Pod is refused, so no NetworkPolicy
    takes it for the gateway. The probe meets restricted Pod Security, which the namespace enforces,
    so only the chart's policy refuses it."""
    lemonade = json.loads(
        kubectl(
            "get",
            "pods",
            "-l",
            f"l8s.lemonade-server.ai/host={TRUSTED}",
            "-o",
            "json",
        )
    )["items"][0]["status"]["podIP"]
    manifest = "/var/lib/rancher/k3s/agent/pod-manifests/l8s-probe.yaml"
    probe = f"""apiVersion: v1
kind: Pod
metadata:
  name: l8s-probe
  namespace: lemonade
  labels:
    app.kubernetes.io/name: l8s
    app.kubernetes.io/instance: lemonade
    app.kubernetes.io/component: gateway
spec:
  securityContext:
    runAsNonRoot: true
    runAsUser: 65534
    seccompProfile: {{type: RuntimeDefault}}
  containers:
    - name: probe
      image: {pinned("docker.io/library/busybox")}
      command: [sh, -c, "while true; do wget -q -T 5 -O /dev/null http://{lemonade}:13305/live && echo REACHED || echo BLOCKED; sleep 2; done"]
      securityContext:
        allowPrivilegeEscalation: false
        capabilities: {{drop: [ALL]}}
"""
    since = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    subprocess.run(
        ["docker", "exec", "-i", UNTRUSTED, "sh", "-c", f"cat > {manifest}"],
        input=probe,
        text=True,
        check=True,
    )
    try:
        deadline = time.monotonic() + 180
        lines: list[str] = []
        while len(lines) < 3:
            assert time.monotonic() < deadline, "the static pod never ran"
            time.sleep(2)
            lines = subprocess.run(
                [
                    "docker",
                    "exec",
                    UNTRUSTED,
                    "sh",
                    "-c",
                    'id=$(crictl ps --name probe -q | head -n 1); [ -z "$id" ] || crictl logs $id',
                ],
                capture_output=True,
                text=True,
                check=False,
            ).stdout.split()
        assert set(lines) == {"BLOCKED"}, lines
        assert not kubectl("get", "pods", "-o", "name").count("l8s-probe")
        # The kubelet, in K3s's agent, logs why the API server refused the mirror Pod.
        refusal = "a node's static pods may not run in Lemonnetes's namespaces"
        while True:
            log = subprocess.run(
                ["docker", "logs", "--since", since, UNTRUSTED],
                capture_output=True,
                text=True,
                check=True,
            )
            if refusal in log.stdout + log.stderr:
                break
            assert time.monotonic() < deadline, (
                "the kubelet logged no refusal by no-node-pods"
            )
            time.sleep(2)
        assert not [
            line
            for line in (log.stdout + log.stderr).splitlines()
            if "l8s-probe" in line and "violates PodSecurity" in line
        ]
    finally:
        subprocess.run(["docker", "exec", UNTRUSTED, "rm", "-f", manifest], check=True)


@pytest.mark.smoke
def test_a_host_mounts_each_recipes_build_from_the_registry_and_lemonade_finds_it_installed(
    gateway,
):
    """Each host's Lemonade finds the builds of its engines' recipes installed, from the registry's
    images, and no others."""
    for node, mounted in [
        (TRUSTED, {"kokoro", "llamacpp", "whispercpp"}),
        (UNTRUSTED, {"llamacpp"}),
    ]:
        deployment = json.loads(
            kubectl("get", "deploy", f"lemonade-{node}", "-o", "json")
        )
        builds = {
            volume["name"]: volume["image"]["reference"].rsplit(":", 1)[0]
            for volume in deployment["spec"]["template"]["spec"]["volumes"]
            if volume["name"].startswith("build-")
        }
        assert builds == {
            f"build-{recipe}": f"{REGISTRY}/l8s/builds/{recipe}/cpu"
            for recipe in mounted
        }
        recipes = json.loads(
            kubectl(
                "exec",
                f"deploy/lemonade-{node}",
                "-c",
                "lemonade",
                "--",
                "sh",
                "-c",
                'printf "Authorization: Bearer %s\\n" "$LEMONADE_API_KEY" | curl -sf -H @- '
                "http://127.0.0.1:13305/api/v1/system-info",
            )
        )["recipes"]
        installed = {
            recipe
            for recipe in ["kokoro", "llamacpp", "whispercpp"]
            if recipes[recipe]["backends"]["cpu"]["state"] == "installed"
        }
        assert installed == mounted, (node, recipes)


@pytest.mark.smoke
def test_a_label_on_two_hosts_takes_the_idler_host_and_each_session_keeps_its_own(
    gateway, keys
):
    first, second = keys
    # The first session's answer streams on, holding a slot of the engine on the first host.
    holding = gateway.request(
        "/v1/chat/completions",
        {
            "model": "Qwen3-0.6B",
            "messages": [{"role": "user", "content": "Count from 1 to 200."}],
            "max_tokens": 400,
            "enable_thinking": False,
            "stream": True,
        },
        key=first,
    )
    since = datetime.datetime.now(datetime.UTC)
    with urllib.request.urlopen(holding, timeout=300, context=gateway.context) as held:
        held.readline()
        held_on = grants(since)[0]["k8s.node.name"]
        _, other_on = ask(gateway, second, "Say yes.")
        assert other_on != held_on, "the other session takes the idle host"
    # Both hosts idle again: each session goes back to its own engine.
    for _ in range(2):
        assert ask(gateway, second, "Say yes.")[1] == other_on
        assert ask(gateway, first, "Say yes.")[1] == held_on


def test_a_session_reads_its_prompt_cache_on_its_own_host(gateway, keys):
    _, second = keys
    filler = "The quick brown fox jumps over the lazy dog. " * 20
    prompt = f"{os.urandom(8).hex()} {filler}Say yes."
    _, on = ask(gateway, second, prompt)
    since = datetime.datetime.now(datetime.UTC)
    _, again_on = ask(gateway, second, prompt)
    assert again_on == on
    prompt_tokens, cached = engine_cache(grants(since)[0]["l8s.deployment"])
    # llama.cpp evaluates a repeated prompt's last token again, to sample from it.
    assert cached == prompt_tokens - 1, (prompt_tokens, cached)


def test_a_label_answers_while_one_of_its_hosts_is_stopped(gateway, keys):
    first, second = keys
    _, second_on = ask(gateway, second, "Say yes.")
    scale(second_on, 0)
    try:
        deadline = time.monotonic() + 30
        while True:
            status, answer, _ = gateway.call(
                "/v1/chat/completions",
                {
                    "model": "Qwen3-0.6B",
                    "messages": [{"role": "user", "content": "Say yes."}],
                    "max_tokens": 4,
                },
                key=second,
                timeout=300,
            )
            if status == 200 or time.monotonic() > deadline:
                break
            time.sleep(1)
        assert status == 200, answer
        for key in [first, second]:
            assert ask(gateway, key, "Say yes.")[1] != second_on
    finally:
        scale(second_on, 1)


@pytest.mark.smoke
def test_a_host_whose_model_differs_from_its_pins_registers_none_of_its_engines_and_a_copy_comes_from_the_other_host(
    gateway,
):
    node = "k3d-l8s-agent-1"
    status, tags = registry(f"/v2/{MODEL_IMAGE}/tags/list")
    assert status == 200, tags
    tag = json.loads(tags)["tags"][0]
    status, manifest = registry(
        f"/v2/{MODEL_IMAGE}/manifests/{tag}",
        "-H",
        "Accept: application/vnd.oci.image.manifest.v1+json",
    )
    assert status == 200, manifest
    layers = [layer["digest"] for layer in json.loads(manifest)["layers"]]
    address = kubectl(
        "get",
        "node",
        node,
        "-o",
        'jsonpath={.status.addresses[?(@.type=="InternalIP")].address}',
    )

    scale(node, 0)
    corrupt = (
        f"f=$(find /var/lib/rancher/k3s/agent/containerd -path '*snapshots*' -name {GGUF} | head -n 1); "
        '[ -n "$f" ] && printf x >> "$f"'
    )
    subprocess.run(["docker", "exec", node, "sh", "-c", corrupt], check=True)
    # A failure here still removes the damaged copy and starts the host, so later tests find it whole.
    try:
        kubectl("scale", f"deploy/lemonade-{node}", "--replicas=1")
        deadline = time.monotonic() + 300
        log = ""
        while "differs from its pins" not in log and time.monotonic() < deadline:
            time.sleep(2)
            log = subprocess.run(
                ["kubectl", "-n", "lemonade", "logs", f"deploy/lemonade-{node}"]
                + ["-c", "register"],
                check=False,
                capture_output=True,
                text=True,
            ).stdout
        assert "differs from its pins" in log, log
        deadline = time.monotonic() + 60
        while True:
            reasons = [
                [
                    c["reason"]
                    for c in item.get("status", {}).get("conditions", [])
                    if c["type"] == "Ready"
                ]
                for item in json.loads(
                    kubectl("get", "modeldeployments", "-o", "json")
                )["items"]
                if item["spec"]["node"] == node
            ]
            if reasons and all(r == ["NotRegistered"] for r in reasons):
                break
            assert time.monotonic() < deadline, reasons
            time.sleep(2)
    finally:
        scale(node, 0)
        subprocess.run(
            [
                "docker",
                "exec",
                node,
                "crictl",
                "rmi",
                f"{REGISTRY}/{MODEL_IMAGE}:{tag}",
            ],
            check=True,
        )
        # A pull before containerd collects the unpacked copy would use it again.
        deadline = time.monotonic() + 120
        while (
            subprocess.run(
                [
                    "docker",
                    "exec",
                    node,
                    "sh",
                    "-c",
                    f"find /var/lib/rancher/k3s/agent/containerd -path '*snapshots*' -name {GGUF} | grep -q .",
                ],
                check=False,
            ).returncode
            == 0
        ):
            assert time.monotonic() < deadline, "containerd kept the corrupted copy"
            time.sleep(2)
        fetched = {layer: zot_gets(layer, address) for layer in layers}
        scale(node, 1)
    assert {layer: zot_gets(layer, address) for layer in layers} == fetched, (
        "the host fetched the model from the other host, not from zot"
    )


def restricted(name: str, spec: dict) -> str:
    """kubectl run's override for a pod `name` that restricted Pod Security, which K3s enforces in a
    namespace with no level of its own, admits, with `spec`'s fields too."""
    return json.dumps(
        {
            "spec": {
                **spec,
                "securityContext": {
                    "runAsNonRoot": True,
                    "runAsUser": 65534,
                    "seccompProfile": {"type": "RuntimeDefault"},
                },
                "containers": [
                    {
                        "name": name,
                        "securityContext": {
                            "allowPrivilegeEscalation": False,
                            "capabilities": {"drop": ["ALL"]},
                        },
                    }
                ],
            }
        }
    )


# Pods that would land on the untrusted host but for a pin, such as one a spoofed label satisfies.
PREFER_UNTRUSTED = {
    "affinity": {
        "nodeAffinity": {
            "preferredDuringSchedulingIgnoredDuringExecution": [
                {
                    "weight": 100,
                    "preference": {
                        "matchFields": [
                            {
                                "key": "metadata.name",
                                "operator": "In",
                                "values": [UNTRUSTED],
                            }
                        ]
                    },
                }
            ]
        }
    }
}


@pytest.mark.smoke
def test_pods_holding_keys_stay_on_the_server_when_a_host_takes_its_hostname_label_or_a_pod_names_a_host(
    gateway,
):
    """A host's kubelet may set its own kubernetes.io/hostname label to the server's, so the chart
    pins key-holding pods by the server's Node name."""
    spoof = subprocess.run(
        [
            "docker",
            "exec",
            UNTRUSTED,
            "kubectl",
            "--kubeconfig",
            "/var/lib/rancher/k3s/agent/kubelet.kubeconfig",
            "label",
            "node",
            UNTRUSTED,
            f"kubernetes.io/hostname={SERVER}",
            "--overwrite",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    namespace = f"l8s-pin-{os.urandom(3).hex()}"

    try:
        assert spoof.returncode == 0, spoof.stderr
        subprocess.run(["kubectl", "create", "namespace", namespace], check=True)
        subprocess.run(
            [
                "kubectl",
                "label",
                "namespace",
                namespace,
                "l8s.lemonade-server.ai/on-server=true",
            ],
            check=True,
        )
        for n in range(6):
            subprocess.run(
                [
                    "kubectl",
                    "-n",
                    namespace,
                    "run",
                    f"holder-{n}",
                    "--restart=Never",
                    f"--image={pinned('docker.io/library/busybox')}",
                    "--override-type=strategic",
                    f"--overrides={restricted(f'holder-{n}', PREFER_UNTRUSTED)}",
                    "--",
                    "sleep",
                    "600",
                ],
                check=True,
                capture_output=True,
            )
        deadline = time.monotonic() + 120
        while True:
            placed_on = subprocess.run(
                [
                    "kubectl",
                    "-n",
                    namespace,
                    "get",
                    "pods",
                    "-o",
                    "jsonpath={.items[*].spec.nodeName}",
                ],
                capture_output=True,
                text=True,
                check=True,
            ).stdout.split()
            if len(placed_on) == 6 or time.monotonic() > deadline:
                break
            time.sleep(2)
        assert placed_on == [SERVER] * 6, placed_on
        # A pod that names its Node skips the scheduler, and the kubelet there reads its Secrets.
        named = subprocess.run(
            [
                "kubectl",
                "-n",
                namespace,
                "run",
                "named",
                "--restart=Never",
                f"--image={pinned('docker.io/library/busybox')}",
                "--override-type=strategic",
                f"--overrides={restricted('named', {'nodeName': UNTRUSTED})}",
                "--",
                "sleep",
                "600",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        assert named.returncode != 0, named.stdout
        assert "names or is bound to no other Node" in named.stderr, named.stderr
        # Nor may anyone bind one to another Node, as a scheduler does; to the server, they may.
        subprocess.run(
            [
                "kubectl",
                "-n",
                namespace,
                "run",
                "unscheduled",
                "--restart=Never",
                f"--image={pinned('docker.io/library/busybox')}",
                "--override-type=strategic",
                f"--overrides={restricted('unscheduled', {'schedulerName': 'l8s-none'})}",
                "--",
                "sleep",
                "600",
            ],
            check=True,
            capture_output=True,
        )
        for node, refused in [(UNTRUSTED, True), (SERVER, False)]:
            bound = subprocess.run(
                [
                    "kubectl",
                    "create",
                    "--raw",
                    f"/api/v1/namespaces/{namespace}/pods/unscheduled/binding",
                    "-f",
                    "-",
                ],
                input=json.dumps(
                    {
                        "apiVersion": "v1",
                        "kind": "Binding",
                        "metadata": {"name": "unscheduled"},
                        "target": {"apiVersion": "v1", "kind": "Node", "name": node},
                    }
                ),
                capture_output=True,
                text=True,
                check=False,
            )
            if refused:
                assert bound.returncode != 0, bound.stdout
                assert "names or is bound to no other Node" in bound.stderr, (
                    bound.stderr
                )
            else:
                assert bound.returncode == 0, bound.stderr
        # An empty term of a pod's own matches no Node, and the pin mustn't make it match the server.
        windows_or_nothing = {
            "affinity": {
                "nodeAffinity": {
                    "requiredDuringSchedulingIgnoredDuringExecution": {
                        "nodeSelectorTerms": [
                            {
                                "matchExpressions": [
                                    {
                                        "key": "kubernetes.io/os",
                                        "operator": "In",
                                        "values": ["windows"],
                                    }
                                ]
                            },
                            {},
                        ]
                    }
                }
            }
        }
        subprocess.run(
            [
                "kubectl",
                "-n",
                namespace,
                "run",
                "unmatched",
                "--restart=Never",
                f"--image={pinned('docker.io/library/busybox')}",
                "--override-type=strategic",
                f"--overrides={restricted('unmatched', windows_or_nothing)}",
                "--",
                "sleep",
                "600",
            ],
            check=True,
            capture_output=True,
        )
        terms = json.loads(
            subprocess.run(
                ["kubectl", "-n", namespace, "get", "pod", "unmatched", "-o", "json"],
                capture_output=True,
                text=True,
                check=True,
            ).stdout
        )["spec"]["affinity"]["nodeAffinity"][
            "requiredDuringSchedulingIgnoredDuringExecution"
        ]["nodeSelectorTerms"]
        pin = {"key": "metadata.name", "operator": "In", "values": [SERVER]}
        assert terms[0]["matchFields"] == [pin], terms
        assert not terms[1].get("matchFields"), terms
        assert not terms[1].get("matchExpressions"), terms
    finally:
        subprocess.run(
            [
                "kubectl",
                "label",
                "node",
                UNTRUSTED,
                f"kubernetes.io/hostname={UNTRUSTED}",
                "--overwrite",
            ],
            check=True,
        )
        subprocess.run(
            ["kubectl", "delete", "namespace", namespace, "--wait=false"],
            check=False,
        )


def test_a_pod_where_l8s_connect_put_a_key_runs_on_the_server_and_trusts_the_gateway(
    gateway,
):
    namespace = f"l8s-app-{os.urandom(3).hex()}"
    try:
        subprocess.run(
            ["l8s", "connect", namespace, "--user", "alice", "--expires", "1h"],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [
                "kubectl",
                "-n",
                namespace,
                "run",
                "app",
                "--restart=Never",
                f"--image={pinned('docker.io/library/busybox')}",
                "--override-type=strategic",
                f"--overrides={restricted('app', PREFER_UNTRUSTED)}",
                "--",
                "sleep",
                "600",
            ],
            check=True,
            capture_output=True,
        )
        app = ["kubectl", "-n", namespace]
        subprocess.run(
            [*app, "wait", "--for=condition=Ready", "pod/app", "--timeout=2m"],
            check=True,
            capture_output=True,
        )
        pod = json.loads(
            subprocess.run(
                [*app, "get", "pod", "app", "-o", "json"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout
        )
        assert pod["spec"]["nodeName"] == SERVER, pod["spec"]["nodeName"]
        env = {e["name"]: e["value"] for e in pod["spec"]["containers"][0]["env"]}
        assert env["SSL_CERT_FILE"] == "/etc/l8s-ca-bundle/ca-certificates.crt", env
        mounted = subprocess.run(
            [*app, "exec", "app", "--", "cat", "/etc/l8s-ca-bundle/ca.crt"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        assert (
            mounted.strip()
            == pathlib.Path(os.environ["GATEWAY_CA"]).read_text().strip()
        )
    finally:
        key = subprocess.run(
            [
                "kubectl",
                "-n",
                namespace,
                "get",
                "secret",
                "l8s-key",
                "-o",
                "go-template={{.data.key | base64decode}}",
            ],
            capture_output=True,
            text=True,
            check=False,
        ).stdout
        if key:
            subprocess.run(["l8s", "key", "close"], input=key, text=True, check=True)
        subprocess.run(
            ["kubectl", "delete", "namespace", namespace, "--wait=false"],
            check=False,
        )


def test_a_provisioner_pod_no_scheduler_takes_is_on_the_server_and_binds_to_no_host(
    gateway,
):
    """A binding's admission sees the Binding, which carries none of its pod's labels, so a binding
    could take an unscheduled provisioner pod, and the provisioner's token, to a host."""
    name = f"provisioner-{os.urandom(3).hex()}"
    pod = ["kubectl", "-n", "kube-system"]
    try:
        subprocess.run(
            [
                *pod,
                "run",
                name,
                "--restart=Never",
                "--labels=app=local-path-provisioner",
                f"--image={pinned('docker.io/library/busybox')}",
                "--override-type=strategic",
                '--overrides={"spec": {"schedulerName": "l8s-none"}}',
                "--",
                "sleep",
                "600",
            ],
            check=True,
            capture_output=True,
        )
        bound = subprocess.run(
            [
                "kubectl",
                "create",
                "--raw",
                f"/api/v1/namespaces/kube-system/pods/{name}/binding",
                "-f",
                "-",
            ],
            input=json.dumps(
                {
                    "apiVersion": "v1",
                    "kind": "Binding",
                    "metadata": {"name": name},
                    "target": {"apiVersion": "v1", "kind": "Node", "name": UNTRUSTED},
                }
            ),
            capture_output=True,
            text=True,
            check=False,
        )
        node = subprocess.run(
            [*pod, "get", "pod", name, "-o", "jsonpath={.spec.nodeName}"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        assert bound.returncode != 0, bound.stdout
        assert node == SERVER, node
    finally:
        subprocess.run([*pod, "delete", "pod", name, "--wait=false"], check=False)


def test_the_registry_lets_anyone_it_admits_pull_the_jobs_push_and_a_rocm_builder_push_only_rocm_builds(
    gateway,
):
    status, body = registry(f"/v2/{MODEL_IMAGE}/tags/list")
    assert status == 200, body
    for credentials in [[], ["-u", "l8s-push:wrong"]]:
        status, body = registry(
            f"/v2/{MODEL_IMAGE}/blobs/uploads/", "-X", "POST", *credentials
        )
        assert status == 401, body
    # A ROCm build Job's own credential, which a builder host's root can read, writes ROCm builds alone.
    data = json.loads(kubectl("get", "secret", "l8s-registry-rocm-push", "-o", "json"))[
        "data"
    ]
    rocm = [
        "-u",
        ":".join(base64.b64decode(data[k]).decode() for k in ["username", "password"]),
    ]
    for repository, expected in [
        (MODEL_IMAGE, 403),
        ("l8s/builds/llamacpp/cpu", 403),
        ("l8s/builds/llamacpp/rocm-gfx1100/x", 403),
        ("l8s/builds/llamacpp/rocm-gfx1100", 202),
        ("l8s/builds/therock/rocm-gfx1151", 202),
    ]:
        status, body = registry(f"/v2/{repository}/blobs/uploads/", "-X", "POST", *rocm)
        assert status == expected, (repository, status, body)
    # A pod in another namespace doesn't reach zot at all. Its output is read from its log once it ends, since
    # kubectl run -i loses what the pod prints before its attach connects.
    name = f"reach-{os.urandom(3).hex()}"
    pod = ["kubectl", "-n", "default"]
    try:
        subprocess.run(
            [
                *pod,
                "run",
                name,
                "--restart=Never",
                f"--image={pinned('docker.io/library/busybox')}",
                # The restricted Pod Security K3s enforces in default.
                "--overrides="
                + json.dumps(
                    {
                        "spec": {
                            "securityContext": {
                                "runAsNonRoot": True,
                                "runAsUser": 65534,
                                "seccompProfile": {"type": "RuntimeDefault"},
                            },
                            "containers": [
                                {
                                    "name": name,
                                    "image": pinned("docker.io/library/busybox"),
                                    "args": [
                                        "sh",
                                        "-c",
                                        "nc -z -w 5 l8s-registry.lemonade.svc 5000 && echo reached || echo blocked",
                                    ],
                                    "securityContext": {
                                        "allowPrivilegeEscalation": False,
                                        "capabilities": {"drop": ["ALL"]},
                                    },
                                }
                            ],
                        }
                    }
                ),
            ],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [
                *pod,
                "wait",
                f"pod/{name}",
                "--for=jsonpath={.status.phase}=Succeeded",
                "--timeout=2m",
            ],
            check=True,
            capture_output=True,
        )
        reach = subprocess.run(
            [*pod, "logs", name], capture_output=True, text=True, check=True
        )
    finally:
        subprocess.run([*pod, "delete", "pod", name, "--wait=false"], check=False)
    assert reach.stdout.strip() == "blocked", reach


def available() -> dict[str, dict]:
    """Each Model's Available condition, by the Model's name."""
    return {
        item["metadata"]["name"]: next(
            c
            for c in item.get("status", {}).get("conditions", [])
            if c["type"] == "Available"
        )
        for item in json.loads(kubectl("get", "l8smodel", "-o", "json"))["items"]
    }


def test_each_model_says_the_registry_holds_every_image_of_it(gateway):
    conditions = available()
    assert conditions, "no Model has an Available condition"
    for name, condition in conditions.items():
        assert (condition["status"], condition["reason"]) == ("True", "InRegistry"), (
            name,
            condition,
        )


def test_a_second_pack_of_the_same_files_makes_the_same_images_wherever_lemonade_found_them(
    gateway,
):
    def digests() -> dict[str, str]:
        found = {}
        for image in [MODEL_IMAGE, "l8s/builds/llamacpp/cpu"]:
            _, tags = registry(f"/v2/{image}/tags/list")
            for tag in json.loads(tags)["tags"]:
                _, headers = registry(
                    f"/v2/{image}/manifests/{tag}",
                    "-I",
                    "-H",
                    "Accept: application/vnd.oci.image.manifest.v1+json",
                )
                found[f"{image}:{tag}"] = next(
                    line.split(":", 1)[1].strip()
                    for line in headers.splitlines()
                    if line.lower().startswith("docker-content-digest:")
                )
        return found

    def snapshots() -> list[str]:
        found = subprocess.run(
            [
                "docker",
                "exec",
                SERVER,
                "find",
                "/var/lib/rancher/k3s/storage",
                "-path",
                SNAPSHOTS,
                "-name",
                GGUF,
            ],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.split()
        return [path.split("/")[-2] for path in found]

    packed = digests()
    assert len(packed) == 2, packed
    before = available()
    # As when Lemonade finds a pinned file in an earlier snapshot than refs/main's.
    earlier = "0" * 40
    move = (
        f"f=$(find /var/lib/rancher/k3s/storage -path '{SNAPSHOTS}' -name {GGUF}) && "
        f'mkdir "${{f%/*/*}}/{earlier}" && mv "$f" "${{f%/*/*}}/{earlier}/"'
    )
    subprocess.run(["docker", "exec", SERVER, "sh", "-c", move], check=True)
    # An empty registry, which the next upgrade's download Job fills again from its volume.
    kubectl("scale", "statefulset/l8s-registry", "--replicas=0")
    kubectl("wait", "--for=delete", "pod/l8s-registry-0", "--timeout=2m")
    kubectl("delete", "pvc", "lemonade-pvc-l8s-registry-0")
    kubectl("scale", "statefulset/l8s-registry", "--replicas=1")
    kubectl("rollout", "status", "statefulset/l8s-registry", "--timeout=5m")
    subprocess.run(
        [
            "helm",
            "-n",
            "lemonade",
            "upgrade",
            "lemonade",
            str(CHART),
            "--reset-then-reuse-values",
            "--timeout",
            "15m",
        ],
        check=True,
    )
    assert snapshots() == [earlier], "Lemonade used the earlier snapshot's file"
    assert digests() == packed
    # Available stayed True throughout, so its transition time didn't move.
    assert available() == before


@pytest.mark.upgrades
def test_a_rollback_starts_a_host_that_a_failed_upgrade_left_stopped(gateway):
    node = "k3d-l8s-agent-0"
    upgrade = ["helm", "-n", "lemonade", "upgrade", "lemonade", str(CHART)]
    subprocess.run(
        [*upgrade, "--reset-then-reuse-values", "--timeout", "15m"], check=True
    )
    history = subprocess.run(
        ["helm", "-n", "lemonade", "history", "lemonade", "-o", "json"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    revision = json.loads(history)[-1]["revision"]
    # As a ROCm build's stop leaves its host when the build, and so the upgrade, fails.
    scale(node, 0)
    try:
        subprocess.run(
            [
                "helm",
                "-n",
                "lemonade",
                "rollback",
                "lemonade",
                str(revision),
                "--timeout",
                "15m",
            ],
            check=True,
        )
        replicas = kubectl(
            "get", "deploy", f"lemonade-{node}", "-o", "jsonpath={.spec.replicas}"
        )
        assert replicas == "1", "the revision's start Job started the host"
        kubectl("rollout", "status", f"deploy/lemonade-{node}", "--timeout=10m")
    finally:
        scale(node, 1)


@pytest.mark.upgrades
@pytest.mark.timeout(2 * UPGRADE_TIMEOUT, method="thread")
def test_an_upgrade_that_adds_a_model_records_it_once_helm_has_made_it(gateway):
    values = json.loads(
        subprocess.run(
            ["helm", "-n", "lemonade", "get", "values", "lemonade", "-o", "json"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    models = [*values["models"], "Qwen3-Embedding-0.6B-GGUF"]
    engines = [
        *values["engines"],
        # On agent-1 alone, by a tag only it is trusted for: agent-0's engines leave a 16 GB
        # runner too little memory for another.
        {
            "name": "embed",
            "model": "Qwen3-Embedding-0.6B-GGUF",
            "tags": ["embed"],
            "ctxSize": 2048,
        },
    ]
    kubectl("label", "node", UNTRUSTED, f"{TAG_LABEL}embed=true")
    try:
        upgrade(
            "--set-json",
            f"models={json.dumps(models)}",
            "--set-json",
            f"engines={json.dumps(engines)}",
        )
        try:
            assert placed()["embed"] == {UNTRUSTED}
            added = [
                name
                for name in available()
                if name.startswith("lemonade-qwen3-embedding-0.6b-")
            ]
            assert len(added) == 1, available()
            assert (
                available()[added[0]]["status"],
                available()[added[0]]["reason"],
            ) == ("True", "InRegistry")
        finally:
            upgrade(
                "--set-json",
                f"models={json.dumps(values['models'])}",
                "--set-json",
                f"engines={json.dumps(values['engines'])}",
            )
    finally:
        subprocess.run(
            ["kubectl", "label", "node", UNTRUSTED, f"{TAG_LABEL}embed-"], check=False
        )


@pytest.mark.upgrades
@pytest.mark.timeout(3 * UPGRADE_TIMEOUT, method="thread")
def test_a_label_a_cluster_admin_adds_places_its_engines_at_the_next_upgrade_and_one_removed_takes_them_off(
    gateway,
):
    values = json.loads(
        subprocess.run(
            ["helm", "-n", "lemonade", "get", "values", "lemonade", "-o", "json"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    legal = {"name": "legal", "model": "Qwen3-0.6B", "tags": ["legal"], "ctxSize": 512}
    kubectl("label", "node", UNTRUSTED, f"{TAG_LABEL}legal=true")
    try:
        upgrade("--set-json", f"engines={json.dumps([*values['engines'], legal])}")
        assert placed()["legal"] == {TRUSTED, UNTRUSTED}
        # Control may not yet see the new engines ready just after the rollout.
        deadline = time.monotonic() + 30
        while True:
            status, answer, _ = gateway.call(
                "/v1/chat/completions",
                {
                    "model": "Qwen3-0.6B",
                    "messages": [{"role": "user", "content": "Say yes."}],
                    "max_tokens": 4,
                },
                key=os.environ["KEY_LEGAL"],
                timeout=300,
            )
            if status == 200 or time.monotonic() > deadline:
                break
            time.sleep(1)
        assert status == 200, answer
        # Removing the label stops requests to the host at once, before the upgrade that removes its engine.
        kubectl("label", "node", UNTRUSTED, f"{TAG_LABEL}legal-")
        deadline = time.monotonic() + 30
        while True:
            ready = [
                condition
                for item in json.loads(
                    kubectl("get", "modeldeployments", "-o", "json")
                )["items"]
                if item["spec"]["node"] == UNTRUSTED
                and item["metadata"]["name"].startswith("lemonade-legal-")
                for condition in item.get("status", {}).get("conditions", [])
                if condition["type"] == "Ready"
            ]
            if [(c["status"], c["reason"]) for c in ready] == [
                ("False", "NodeNotTrusted")
            ]:
                break
            assert time.monotonic() < deadline, ready
            time.sleep(1)
        since = datetime.datetime.now(datetime.UTC)
        for _ in range(4):
            status, answer, _ = gateway.call(
                "/v1/chat/completions",
                {
                    "model": "Qwen3-0.6B",
                    "messages": [{"role": "user", "content": "Say yes."}],
                    "max_tokens": 4,
                },
                key=os.environ["KEY_LEGAL"],
                timeout=300,
            )
            assert status == 200, answer
        granted = grants(since, "legal")
        assert len(granted) == 4, granted
        assert {g["k8s.node.name"] for g in granted} == {TRUSTED}, granted
    finally:
        subprocess.run(
            ["kubectl", "label", "node", UNTRUSTED, f"{TAG_LABEL}legal-"], check=False
        )
    upgrade("--set-json", f"engines={json.dumps([*values['engines'], legal])}")
    assert placed()["legal"] == {TRUSTED}
    upgrade("--set-json", f"engines={json.dumps(values['engines'])}")
    assert "legal" not in placed()


def lemonades() -> dict[str, str]:
    """Each host's Lemonade pod UID, by its node."""
    pods = json.loads(
        kubectl("get", "pods", "-l", "l8s.lemonade-server.ai/host", "-o", "json")
    )["items"]
    return {
        p["spec"]["nodeName"]: p["metadata"]["uid"]
        for p in pods
        if not p["metadata"].get("deletionTimestamp")
    }


def upgraded_with(added: dict) -> int:
    """Upgrades the install with one more engine, and returns the revision before.

    Args:
        added: The engine, of a model the install declares.

    Returns:
        The revision to roll back to.
    """
    values = json.loads(
        subprocess.run(
            ["helm", "-n", "lemonade", "get", "values", "lemonade", "-o", "json"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    history = subprocess.run(
        ["helm", "-n", "lemonade", "history", "lemonade", "-o", "json"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    subprocess.run(
        [
            "helm",
            "-n",
            "lemonade",
            "upgrade",
            "lemonade",
            str(CHART),
            "--reset-then-reuse-values",
            "--wait",
            "--timeout",
            "20m",
            "--set-json",
            f"engines={json.dumps([*values['engines'], added])}",
        ],
        check=True,
    )
    return json.loads(history)[-1]["revision"]


def rolled_back(revision: int) -> None:
    """Rolls the install back to `revision`, and waits for every host's Lemonade."""
    subprocess.run(
        ["helm", "-n", "lemonade", "rollback", "lemonade", str(revision), "--wait"]
        + ["--timeout", "20m"],
        check=True,
    )
    for node in ("k3d-l8s-agent-0", "k3d-l8s-agent-1"):
        kubectl("rollout", "status", f"deploy/lemonade-{node}", "--timeout=10m")


@pytest.mark.upgrades
@pytest.mark.timeout(2400, method="thread")
def test_an_engine_of_a_model_a_host_has_restarts_nothing(gateway, keys):
    legal = os.environ.get("KEY_LEGAL")
    if not legal:
        raise pytest.UsageError("set KEY_LEGAL to a key of label legal")
    before = lemonades()
    with Load(gateway, keys[0], "Qwen3-0.6B", threads=4, name="hosts-engine") as load:
        time.sleep(5)
        started = time.monotonic()
        revision = upgraded_with(
            {
                "name": "legal-0",
                "model": "Qwen3-0.6B",
                "tags": ["legal"],
                "ctxSize": 512,
            }
        )
        try:
            status, answer, _ = gateway.call(
                "/v1/chat/completions",
                {
                    "model": "Qwen3-0.6B",
                    "messages": [{"role": "user", "content": "Say yes."}],
                    "max_tokens": 4,
                    "enable_thinking": False,
                },
                key=legal,
                timeout=300,
            )
            assert status == 200, answer
            ended = time.monotonic()
        finally:
            after = lemonades()
            rolled_back(revision)
    assert after == before, "an engine of a model its host has restarted a Lemonade"
    answered = load.between(started, ended)
    counted = endings(answered)
    assert answered and counted == {"whole": len(answered)}, (
        counted,
        [a for a in answered if a.ending != "whole"][:5],
    )


@pytest.mark.upgrades
@pytest.mark.timeout(2400, method="thread")
def test_a_model_new_to_a_host_restarts_only_that_host_and_drops_no_request(
    gateway, keys
):
    before = lemonades()
    with Load(gateway, keys[0], "Qwen3-0.6B", threads=4, name="hosts-model") as load:
        time.sleep(5)
        started = time.monotonic()
        revision = upgraded_with(
            {
                "name": "embeddings-1",
                "model": "nomic-embed-text-v1-GGUF",
                "tags": [],
                "ctxSize": 2048,
            }
        )
        try:
            kubectl(
                "rollout",
                "status",
                "deploy/lemonade-k3d-l8s-agent-1",
                "--timeout=10m",
            )
            ended = time.monotonic()
        finally:
            after = lemonades()
            rolled_back(revision)
    assert after["k3d-l8s-agent-0"] == before["k3d-l8s-agent-0"], (
        "another host's Lemonade restarted"
    )
    assert after["k3d-l8s-agent-1"] != before["k3d-l8s-agent-1"], (
        "a model new to its host left its Lemonade running, so its volumes lack the model"
    )
    answered = load.between(started, ended)
    counted = endings(answered)
    assert answered and counted == {"whole": len(answered)}, (
        counted,
        [a for a in answered if a.ending != "whole"][:5],
    )
    print(
        "the longest wait to a first event was "
        f"{max(a.first_event - a.started for a in answered):.1f} s"
    )
