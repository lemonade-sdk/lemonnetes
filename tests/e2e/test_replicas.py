"""A release of replica engines: tests/e2e/replicas.yaml's llama-server, in a pod of its own, with no Lemonade."""

import concurrent.futures
import json
import os
import subprocess
import time
import urllib.error
import urllib.request
from collections.abc import Iterator

import pytest
from cluster import Lemonade, gateway_metrics, kubectl, pinned

MODEL = "Qwen3-0.6B-Replica"
# Long enough that an answer is still streaming while a test acts on its engine.
LONG = {
    "model": MODEL,
    "messages": [
        {"role": "user", "content": "Count from 1 to 400, one number per line."}
    ],
    "max_tokens": 600,
    # Qwen3 thinks first by default, into reasoning_content.
    "chat_template_kwargs": {"enable_thinking": False},
}

pytestmark = pytest.mark.engines("replica")


@pytest.fixture(scope="module")
def key() -> str:
    key = os.environ.get("KEY_REPLICA")
    if not key:
        raise pytest.UsageError("set KEY_REPLICA to a key with no tags")
    return key


def deployment() -> str:
    """The replica engine's ModelDeployment, the gateway's name for it.

    Returns:
        Its name.
    """
    return kubectl(
        "get",
        "modeldeployments",
        "-l",
        "l8s.lemonade-server.ai/engine=replica",
        "-o",
        "jsonpath={.items[0].metadata.name}",
    )


def engine_requests(state: str) -> int:
    """The requests the gateway counts for the replica engine in `state`.

    Args:
        state: `running` or `waiting`.

    Returns:
        Their count.
    """
    name = deployment()
    for line in gateway_metrics().splitlines():
        if (
            line.startswith("l8s_gateway_engine_requests{")
            and f'engine="{name}"' in line
            and f'state="{state}"' in line
        ):
            return int(float(line.rsplit(" ", 1)[1]))
    return 0


def streamed(gateway: Lemonade, key: str, body: dict) -> list[dict]:
    """Streams one chat answer to its end.

    Args:
        gateway: The gateway.
        key: The key to send.
        body: The request, without `stream`.

    Returns:
        Each event but the last, `[DONE]`, which it checks is there.
    """
    request = gateway.request("/v1/chat/completions", {**body, "stream": True}, key=key)
    events = []
    with urllib.request.urlopen(
        request, timeout=600, context=gateway.context
    ) as answer:
        for line in answer:
            if line.startswith(b"data: "):
                events.append(line.removeprefix(b"data: ").strip())
    assert events and events[-1] == b"[DONE]", events[-3:]
    return [json.loads(event) for event in events[:-1]]


@pytest.mark.smoke
def test_a_replica_answers_through_the_gateway_with_the_client_s_model_name(
    gateway, key
):
    status, body, headers = gateway.call(
        "/v1/chat/completions",
        {
            "model": MODEL,
            "messages": [{"role": "user", "content": "Say hi."}],
            "max_tokens": 16,
            "chat_template_kwargs": {"enable_thinking": False},
        },
        key=key,
    )
    assert status == 200, body
    assert body["model"] == MODEL
    assert body["choices"][0]["message"]["content"], body
    assert {k.lower(): v for k, v in headers.items()}["l8s-cold-start"] == "false"


def test_a_replica_takes_as_many_requests_at_once_as_its_slots_and_the_rest_wait(
    gateway, key
):
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        first = pool.submit(streamed, gateway, key, LONG)
        while engine_requests("running") < 1:
            assert not first.done(), first.result()
            time.sleep(0.2)
        second = pool.submit(streamed, gateway, key, LONG)
        deadline = time.monotonic() + 30
        while engine_requests("waiting") < 1:
            assert time.monotonic() < deadline, (
                "the second request never waited for the slot"
            )
            time.sleep(0.2)
        assert engine_requests("running") == 1
        assert first.result()
        assert second.result()


def test_a_replica_s_stream_frees_its_slot_when_its_client_leaves(gateway, key):
    request = gateway.request("/v1/chat/completions", {**LONG, "stream": True}, key=key)
    # The client reads one event and leaves; the gateway closes the replica's connection, which cancels it.
    with urllib.request.urlopen(
        request, timeout=600, context=gateway.context
    ) as answer:
        answer.readline()
    deadline = time.monotonic() + 5
    while engine_requests("running") > 0:
        assert time.monotonic() < deadline, (
            "the stream's slot stayed taken after its client left"
        )
        time.sleep(0.2)
    assert streamed(gateway, key, LONG)


def test_a_replica_s_slot_stays_taken_until_an_answer_not_streamed_ends_though_its_client_left(
    gateway, key
):
    request = gateway.request("/v1/chat/completions", LONG, key=key)
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        # The client gives up after 3 s and leaves; a replica can't cancel an answer it isn't streaming.
        first = pool.submit(
            urllib.request.urlopen, request, timeout=3, context=gateway.context
        )
        while engine_requests("running") < 1:
            assert not first.done(), first.result()
            time.sleep(0.2)
        with pytest.raises((TimeoutError, urllib.error.URLError)):
            first.result()
        second = pool.submit(streamed, gateway, key, LONG)
        deadline = time.monotonic() + 30
        while engine_requests("waiting") < 1:
            assert not second.done(), (
                "the second request ran before the first's answer ended"
            )
            assert time.monotonic() < deadline, (
                "the second request never waited for the slot"
            )
            time.sleep(0.2)
        assert second.result()


@pytest.mark.smoke
def test_a_route_the_replica_doesn_t_serve_is_refused_at_once(gateway, key):
    started = time.monotonic()
    status, body, _ = gateway.call(
        "/v1/responses", {"model": MODEL, "input": "Say hi."}, key=key
    )
    assert time.monotonic() - started < 5
    assert status == 400, body
    assert body["error"]["code"] == "route_not_served", body
    assert "/v1/chat/completions" in body["error"]["message"], body


@pytest.mark.alone
def test_an_answer_streaming_from_a_replica_ends_whole_across_its_rollout(gateway, key):
    with concurrent.futures.ThreadPoolExecutor(1) as pool:
        answer = pool.submit(streamed, gateway, key, LONG)
        while engine_requests("running") < 1:
            assert not answer.done(), answer.result()
            time.sleep(0.2)
        kubectl("rollout", "restart", "deploy/lemonade-replica-replica")
        events = answer.result()
    finished = [
        c["finish_reason"]
        for e in events
        for c in e["choices"]
        if c.get("finish_reason")
    ]
    assert finished in (["stop"], ["length"]), events[-3:]
    kubectl("rollout", "status", "deploy/lemonade-replica-replica", "--timeout=10m")
    deadline = time.monotonic() + 180
    while True:
        status, body, _ = gateway.call(
            "/v1/chat/completions",
            {
                "model": MODEL,
                "messages": [{"role": "user", "content": "Say hi."}],
                "max_tokens": 8,
                "chat_template_kwargs": {"enable_thinking": False},
            },
            key=key,
        )
        if status == 200:
            break
        assert time.monotonic() < deadline, body
        time.sleep(2)


def test_a_replica_reaches_nothing_outside_the_cluster():
    reached = subprocess.run(
        [
            "kubectl",
            "-n",
            "lemonade",
            "exec",
            "deploy/lemonade-replica-replica",
            "-c",
            "server",
            "--",
            "curl",
            "-sS",
            "-m",
            "10",
            "-o",
            "/dev/null",
            "https://huggingface.co",
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    # curl's codes for a name it couldn't resolve, a refused connection, and a timeout.
    assert reached.returncode in (6, 7, 28), reached


def test_no_pod_but_the_gateway_reaches_a_replica(pinned_busybox):
    address = kubectl(
        "get",
        "pod",
        "-l",
        "app.kubernetes.io/component=replica",
        "-o",
        "jsonpath={.items[0].status.podIP}",
    )
    probe = subprocess.run(
        [
            "kubectl",
            "-n",
            "l8s-replica-probe",
            "exec",
            "probe",
            "--",
            "wget",
            "-q",
            "-T",
            "5",
            "-O",
            "/dev/null",
            f"http://{address}:8080/health",
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    assert probe.returncode != 0, probe


@pytest.fixture
def pinned_busybox() -> Iterator[None]:
    """A busybox pod in a namespace of its own, which no NetworkPolicy of the release admits.

    Yields:
        Once the pod is ready.
    """
    namespace = ["kubectl", "-n", "l8s-replica-probe"]
    subprocess.run(["kubectl", "create", "namespace", "l8s-replica-probe"], check=True)
    # Where the cluster enforces restricted Pod Security by default, as K3s in CI does.
    subprocess.run(
        [
            "kubectl",
            "label",
            "namespace",
            "l8s-replica-probe",
            "pod-security.kubernetes.io/enforce=privileged",
        ],
        check=True,
    )
    try:
        subprocess.run(
            [
                *namespace,
                "run",
                "probe",
                "--restart=Never",
                f"--image={pinned('docker.io/library/busybox')}",
                "--",
                "sleep",
                "600",
            ],
            check=True,
        )
        subprocess.run(
            [*namespace, "wait", "pod/probe", "--for=condition=Ready", "--timeout=2m"],
            check=True,
        )
        yield
    finally:
        subprocess.run(
            ["kubectl", "delete", "namespace", "l8s-replica-probe", "--wait=false"],
            check=False,
        )
