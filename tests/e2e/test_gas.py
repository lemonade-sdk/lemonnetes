"""GAS governing alice's agent as the chart deploys it, on a node with /dev/kvm: its session pod, its microVM, its
ledger, and its model calls through the gateway. CI's gas job installs it with tests/e2e/gas/values.yaml; no other
job runs this file."""

import json
import os
import subprocess
import time

import pytest
from cluster import kubectl

# alice's agent's session: its StatefulSet's, or with GAS_SESSION, the warm pod a claim holds, and its pods' label.
SESSION = os.environ.get("GAS_SESSION", "statefulset/lemonade-gas-alice")
PODS = os.environ.get("GAS_PODS", "l8s.lemonade-server.ai/gas-agent=alice")
# A model call on GAS's channel, as the harness in the microVM makes one, with the session's token.
MESSAGE = """
import http from "node:http";
const body = JSON.stringify({ model: process.argv[1], max_tokens: 16, messages: [{ role: "user", content: "Say hi." }] });
const req = http.request({ socketPath: "/run/gas/channel/http.sock", path: "/v1/messages", method: "POST", headers: {
  "content-type": "application/json", authorization: `Bearer ${process.env.GAS_SESSION_TOKEN}`, "content-length": Buffer.byteLength(body) } },
  (res) => { let text = ""; res.on("data", (c) => (text += c)); res.on("end", () => console.log(JSON.stringify({ status: res.statusCode, body: text }))); });
req.end(body);
"""


@pytest.fixture(scope="module")
def token() -> str:
    """alice's GAS session's token, from starting it at GAS's session door as the console's account, as gas claude
    starts it: the session the pod has, or one with new work beside a ledger's earlier work."""
    kubectl(
        *(["wait", "--for=condition=Ready"] if SESSION.startswith("pod/") else ["rollout", "status"]),
        SESSION,
        "--timeout=10m",
    )
    door = [
        "/opt/gas/bin/node",
        "/opt/gas/stack/scripts/session_door.mjs",
        "start",
        "--door",
        "/run/gas/session/door.sock",
    ]
    start = ["exec", SESSION, "-c", "console", "--", *door, "--token-file", "/tmp/gas-session-token"]
    try:
        kubectl(*start)
    except subprocess.CalledProcessError as unbound:
        if "resume_unresolved" not in unbound.stderr:
            raise
        kubectl(*start, "--new-work")
    return kubectl("exec", SESSION, "-c", "console", "--", "cat", "/tmp/gas-session-token").strip()


def run(token: str, command: str) -> str:
    """The output of GAS's run tool for `command`, called on its gateway's /mcp over its channel, as the harness in the
    microVM calls it, by GAS's own probe."""
    probe = "/opt/gas/stack/scripts/mcp_unix_probe.mjs"
    env = ["env", "AXIS_CHANNEL_DIR=/run/gas/channel", f"GATEWAY_MCP_TOKEN={token}"]
    return kubectl("exec", SESSION, "-c", "gateway", "--", *env, "/opt/gas/bin/node", probe, "--", command)


def ledger(event: str) -> list[dict]:
    """GAS's ledger's `event` rows, as its broker, the ledger's one writer, reads them."""
    reader = ["/opt/gas/bin/node", "/opt/gas/stack/scripts/audit_read.mjs", "--store", "sqlite"]
    rows = kubectl(
        "exec",
        SESSION,
        "-c",
        "broker",
        "--",
        *reader,
        "--db",
        "/var/lib/gas-broker/audit.db",
        "--event",
        event,
        "--format",
        "jsonl",
    )
    return [json.loads(line) for line in rows.splitlines() if line.startswith("{")]


def test_gas_s_pods_start_their_services_in_order_with_no_restart() -> None:
    kubectl(
        *(["wait", "--for=condition=Ready"] if SESSION.startswith("pod/") else ["rollout", "status"]),
        SESSION,
        "--timeout=10m",
    )
    pods = json.loads(kubectl("get", "pod", "-l", PODS, "-o", "json"))["items"]
    restarts = {
        (pod["metadata"]["name"], c["name"]): c["restartCount"]
        for pod in pods
        for c in pod["status"]["containerStatuses"] + pod["status"]["initContainerStatuses"]
    }
    assert restarts and not any(restarts.values()), restarts


def test_a_run_call_runs_in_the_session_microvm_whose_vmm_is_its_pod_s(token: str) -> None:
    node = kubectl("get", "nodes", "-o", "jsonpath={.items[0].status.nodeInfo.kernelVersion}")
    guest = run(token, "uname -r").splitlines()[0]
    assert guest and guest != node
    # The helper's pod: the session pod, or under gas.shape perAgent, the agent's sandbox pod.
    pods = json.loads(kubectl("get", "pod", "-l", PODS, "-o", "json"))["items"]
    [helper] = [
        "pod/" + pod["metadata"]["name"]
        for pod in pods
        if any(c["name"] == "sandbox" for c in pod["spec"]["initContainers"])
    ]
    vmms = kubectl("exec", helper, "-c", "sandbox", "--", "sh", "-c", "cat /proc/[0-9]*/comm").split()
    assert "firecracker" in vmms


def test_gas_s_ledger_records_the_call_as_the_console_s_session(token: str) -> None:
    run(token, "echo recorded-by-gas")
    calls = [row for row in ledger("axis.toolcall") if row["attributes"].get("tool.name") == "run"]
    assert calls and all(row["identity"]["user"] == "gas-console" and row["axis_enforced"] for row in calls)


def test_a_model_call_reaches_the_engine_through_the_gateway_under_the_agent_s_key(token: str) -> None:
    model = kubectl("exec", SESSION, "-c", "gateway", "--", "printenv", "LEMON_MODEL").strip()
    script = ["/opt/gas/bin/node", "--input-type=module", "-e", MESSAGE, model]
    answer = json.loads(kubectl("exec", SESSION, "-c", "gateway", "--", "env", f"GAS_SESSION_TOKEN={token}", *script))
    assert answer["status"] == 200, answer
    assert json.loads(answer["body"])["content"][0]["text"]
    # Envoy writes its access log a second or so after the answer.
    sent = logged(SESSION, "-c", "l8s-key", has=" POST /v1/messages 200 ")
    trace = sent[-1].rsplit("request-id=", 1)[1].strip()
    granted = logged("deploy/lemonade-gateway", has=trace)
    alice = kubectl("get", "user", "alice", "-o", "jsonpath={.metadata.uid}")
    assert [json.loads(line)["fields"]["user.id"] for line in granted if '"granted"' in line] == [alice]


def logged(*target: str, has: str) -> list[str]:
    """The lines of `target`'s log that hold `has`, once there is one, within 30 s."""
    deadline = time.monotonic() + 30
    while not (lines := [line for line in kubectl("logs", *target).splitlines() if has in line]):
        assert time.monotonic() < deadline, f"no line with {has} in {target}'s log"
        time.sleep(1)
    return lines


def test_gas_trusts_mcp_as_the_gateway_says_for_the_key() -> None:
    # The CI install serves no tools, so no tool reaching the internet may serve the key.
    servers = json.loads(kubectl("exec", SESSION, "-c", "gateway", "--", "cat", "/var/lib/gas/mcp-servers.json"))
    assert servers == [{"name": "l8s", "url": "http://127.0.0.1:13305/mcp", "trusted": True}]
