"""Several hosts: a label on two hosts takes the idler one and keeps each session on its own, each
host gets its models from the registry or another host, checked against their pins, and an upgrade
restarts only a host that gains a model, dropping no request."""

import json
import os
import pathlib
import subprocess
import time
import urllib.request

import pytest
from conftest import Lemonade, Load, endings, kubectl, pinned

CHART = pathlib.Path(__file__).parents[2] / "deploy/chart/lemonnetes"
SERVER = "k3d-l8s-server-0"
REGISTRY = f"{SERVER}:30500"
MODEL_IMAGE = "l8s/models/unsloth/qwen3-0.6b-gguf"
GGUF = "Qwen3-0.6B-Q4_0.gguf"
SNAPSHOTS = "*/models--unsloth--Qwen3-0.6B-GGUF/snapshots/*"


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


def grants() -> list[dict]:
    """The gateway's grants, oldest first, from control's audit."""
    found = []
    for line in kubectl("logs", "deploy/lemonade-gateway", "--tail=5000").splitlines():
        try:
            fields = json.loads(line).get("fields", {})
        except json.JSONDecodeError:
            continue
        if fields.get("l8s.action") == "granted" and fields.get("l8s.label") == "":
            found.append(fields)
    return found


def ask(gateway: Lemonade, key: str, content: str) -> tuple[dict, str]:
    """Asks the public label's model once, and returns the answer and the node granted."""
    before = len(grants())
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
    granted = grants()[before:]
    assert len(granted) == 1, granted
    return answer, granted[0]["k8s.node.name"]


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
    before = len(grants())
    with urllib.request.urlopen(holding, timeout=300, context=gateway.context) as held:
        held.readline()
        held_on = grants()[before]["k8s.node.name"]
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
    first_answer, on = ask(gateway, second, prompt)
    again, again_on = ask(gateway, second, prompt)
    assert again_on == on
    usage = again["usage"]
    # llama.cpp evaluates a repeated prompt's last token again, to sample from it.
    assert (
        usage["prompt_tokens_details"]["cached_tokens"] == usage["prompt_tokens"] - 1
    ), (
        first_answer["usage"],
        usage,
    )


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


def test_the_registry_lets_anyone_it_admits_pull_and_only_the_job_push(gateway):
    status, body = registry(f"/v2/{MODEL_IMAGE}/tags/list")
    assert status == 200, body
    for credentials in [[], ["-u", "l8s-push:wrong"]]:
        status, body = registry(
            f"/v2/{MODEL_IMAGE}/blobs/uploads/", "-X", "POST", *credentials
        )
        assert status == 401, body
    # A pod in another namespace doesn't reach zot at all.
    reach = subprocess.run(
        [
            "kubectl",
            "-n",
            "default",
            "run",
            f"reach-{os.urandom(3).hex()}",
            "--rm",
            "-i",
            "--restart=Never",
            f"--image={pinned('docker.io/library/busybox')}",
            "--",
            "sh",
            "-c",
            "nc -z -w 5 l8s-registry.lemonade.svc 5000 && echo reached || echo blocked",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert "blocked" in reach.stdout, reach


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
        {
            "name": "embed",
            "model": "Qwen3-Embedding-0.6B-GGUF",
            "tags": [],
            "ctxSize": 2048,
            "host": "k3d-l8s-agent-1",
        },
    ]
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
            "20m",
            "--set-json",
            f"models={json.dumps(models)}",
            "--set-json",
            f"engines={json.dumps(engines)}",
        ],
        check=True,
    )
    kubectl("rollout", "status", "deploy/lemonade-k3d-l8s-agent-1", "--timeout=10m")
    added = [
        name
        for name in available()
        if name.startswith("lemonade-qwen3-embedding-0.6b-")
    ]
    assert len(added) == 1, available()
    assert (available()[added[0]]["status"], available()[added[0]]["reason"]) == (
        "True",
        "InRegistry",
    )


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
                "ctxSize": 2048,
                "host": "k3d-l8s-agent-0",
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
                "tags": ["finance"],
                "ctxSize": 2048,
                "host": "k3d-l8s-agent-1",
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
