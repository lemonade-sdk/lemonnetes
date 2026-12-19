"""Tools through the gateway's /mcp: the code runner, for keys of the tags it's approved for, and the
docs fetcher, for public keys, which reaches only the hosts it lists."""

import concurrent.futures
import http.client
import json
import secrets
import subprocess
import threading
import time
import urllib.parse
from typing import Self

import pytest
from conftest import Lemonade, forwarded, gateway_metrics, kubectl, pinned
from test_gateway import masked

# The code runner's tool, as agentgateway names it: the Tool's name, then the server's own.
RUN = "code-runner_run"
FETCH = "docs-fetch_fetch"
PROXY = "http://lemonade-docs-fetch-proxy.lemonade.svc:3128"
CURL = pinned("docker.io/curlimages/curl")

SANDBOXES = "lemonade-sandboxes"


class Mcp:
    """One MCP session through the gateway, in JSON-RPC over MCP's streamable HTTP."""

    def __init__(
        self, gateway: Lemonade, key: str, headers: dict[str, str] | None = None
    ) -> None:
        self.gateway = gateway
        self.key = key
        self.headers = headers or {}
        self.session: str | None = None
        self.next_id = 1

    def post(
        self, message: dict | list, timeout: float = 180
    ) -> tuple[int, dict, list[dict]]:
        """Sends one message, or a batch, and reads every JSON-RPC message of the answer.

        Args:
            message: The JSON-RPC message.
            timeout: Seconds to wait for the answer.

        Returns:
            The HTTP status, the response headers, and the messages, from JSON or from each
            event of a stream.
        """
        request = self.gateway.request("/mcp", message, key=self.key)
        request.add_header("Accept", "application/json, text/event-stream")
        if self.session:
            request.add_header("Mcp-Session-Id", self.session)
        for name, value in self.headers.items():
            request.add_header(name, value)
        status, headers, body = self.gateway.send(request, timeout=timeout)
        self.session = headers.get("Mcp-Session-Id", self.session)
        text = body.decode()
        if headers.get("Content-Type", "").startswith("text/event-stream"):
            messages = [
                json.loads(line[5:])
                for line in text.splitlines()
                if line.startswith("data:") and line[5:].strip()
            ]
        elif headers.get("Content-Type", "").startswith("application/json"):
            messages = [json.loads(text)] if text.strip() else []
        else:
            messages = []
        return status, dict(headers), messages

    def call(self, method: str, params: dict | None = None) -> dict:
        """Sends one request and returns its response.

        Args:
            method: The JSON-RPC method.
            params: Its parameters.

        Returns:
            The response with the request's id.
        """
        id_ = self.next_id
        self.next_id += 1
        status, _, messages = self.post(
            {"jsonrpc": "2.0", "id": id_, "method": method, "params": params or {}}
        )
        answers = [m for m in messages if m.get("id") == id_]
        assert answers, f"{method}: HTTP {status}, {messages}"
        return answers[0]

    def start(self) -> "Mcp":
        """Initializes the session, as a client does before anything else.

        Returns:
            This session.
        """
        initialized = self.call(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "l8s-e2e", "version": "0"},
            },
        )
        assert "result" in initialized, initialized
        status, _, _ = self.post(
            {"jsonrpc": "2.0", "method": "notifications/initialized"}
        )
        assert status == 202, status
        return self

    def tools(self) -> list[str]:
        listed = self.call("tools/list")
        assert "result" in listed, listed
        return sorted(t["name"] for t in listed["result"]["tools"])

    def run(self, language: str, code: str) -> dict:
        """Runs a program with the code runner.

        Args:
            language: python or shell.
            code: The program.

        Returns:
            The JSON-RPC response.
        """
        return self.call(
            "tools/call",
            {"name": RUN, "arguments": {"language": language, "code": code}},
        )


def ran(response: dict) -> dict:
    """What a program the code runner ran did."""
    assert "result" in response, response
    return response["result"]["structuredContent"]


@pytest.mark.smoke
def test_a_key_runs_python_and_shell_through_mcp_with_its_label(gateway, keys):
    mcp = Mcp(gateway, keys["finance"]).start()
    assert RUN in mcp.tools()

    python = ran(mcp.run("python", "print(6 * 7)"))
    assert (python["exitCode"], python["stdout"]) == (0, "42\n"), python
    shell = ran(mcp.run("shell", "echo out; echo err >&2; exit 3"))
    assert (shell["exitCode"], shell["stdout"], shell["stderr"]) == (
        3,
        "out\n",
        "err\n",
    ), shell
    _, headers, _ = mcp.post({"jsonrpc": "2.0", "id": 99, "method": "ping"})
    assert json.loads(headers["l8s-label"])["confidentiality"] == ["finance"]


def test_a_sandbox_runs_in_its_own_user_namespace(gateway, keys):
    mcp = Mcp(gateway, keys["finance"]).start()
    mapped = ran(mcp.run("python", "print(open('/proc/self/uid_map').read())"))
    assert mapped["exitCode"] == 0, mapped
    # The host's own user namespace maps every ID to itself.
    assert mapped["stdout"].split() != ["0", "0", "4294967295"], mapped


@pytest.mark.parametrize("which", ["legal", "finance_legal"])
def test_a_key_with_a_tag_the_tool_isnt_approved_for_neither_lists_nor_calls_it(
    gateway, keys, which
):
    mcp = Mcp(gateway, keys[which]).start()
    assert RUN not in mcp.tools()

    refused = mcp.run("python", "print(1)")
    assert refused["error"]["message"].startswith("tool_serves_other_label"), refused


def test_the_tools_logs_and_the_gateways_metrics_hold_no_code_output_or_key(
    gateway, keys
):
    nonce = secrets.token_hex(16)
    code = f"print('{nonce}')"
    result = ran(Mcp(gateway, keys["finance"]).start().run("python", code))
    assert result["stdout"] == f"{nonce}\n", result
    refused = Mcp(gateway, keys["legal"]).start().run("python", code)
    assert refused["error"]["message"].startswith("tool_serves_other_label"), refused

    hidden = {"nonce": nonce} | {f"KEY_{n.upper()}": key for n, key in keys.items()}
    for deployment in ["gateway", "agentgateway", "code-runner"]:
        logs = kubectl("logs", f"deploy/lemonade-{deployment}", "--all-containers")
        leaked = masked(logs, hidden)
        assert not leaked, (deployment, leaked)
    leaked = masked(gateway_metrics(), hidden)
    assert not leaked, leaked


def every_log(namespace: str, pods: list[str] | None = None) -> dict[str, str]:
    """Each pod's log in a namespace, every container's, init containers' too, current and previous.

    Args:
        namespace: The namespace.
        pods: The pods, as `pod/<name>`; by default, every pod there now.

    Returns:
        Each pod's logs, by pod. A `kubectl logs` that fails fails the test, but for a previous
        log a container that never restarted doesn't have.
    """
    if pods is None:
        pods = subprocess.run(
            ["kubectl", "-n", namespace, "get", "pods", "-o", "name"],
            check=True,
            capture_output=True,
            encoding="utf-8",
        ).stdout.split()
    logs = {}
    for pod in pods:
        read = []
        for previous in ["false", "true"]:
            got = subprocess.run(
                ["kubectl", "-n", namespace, "logs", pod, "--all-containers"]
                + [f"--previous={previous}"],
                check=False,
                capture_output=True,
                encoding="utf-8",
            )
            never_restarted = previous == "true" and "not found" in got.stderr
            assert got.returncode == 0 or never_restarted, (pod, previous, got.stderr)
            read.append(got.stdout)
        logs[pod] = "\n".join(read)
    return logs


# Its inference would change the grants and cache metrics the gateway's and hosts' tests read as they run.
@pytest.mark.alone
def test_no_pods_log_holds_a_prompt_an_answer_a_tool_call_or_a_key(
    gateway, keys, pytestconfig
):
    model = pytestconfig.getoption("--model")
    canary = secrets.token_hex(16)
    prompt = f"Repeat this code exactly, and nothing else: {canary} /no_think"
    messages = [{"role": "user", "content": prompt}]
    for path, body in [
        (
            "/v1/chat/completions",
            {
                "model": model,
                "messages": messages,
                "max_tokens": 64,
                "enable_thinking": False,
            },
        ),
        (
            "/v1/responses",
            {
                "model": model,
                "input": prompt,
                "max_output_tokens": 64,
                "reasoning": {"effort": "none"},
            },
        ),
        ("/v1/messages", {"model": model, "max_tokens": 64, "messages": messages}),
    ]:
        for stream in [False, True]:
            status, _, answer = gateway.send(
                gateway.request(path, {**body, "stream": stream}, key=keys["finance"]),
                timeout=600,
            )
            assert status == 200, (path, stream, answer[:300])
    # A message llama-server would log whole as it refused it never reaches it.
    status, refused, _ = gateway.call(
        "/v1/chat/completions",
        {"model": model, "messages": [{"content": prompt}]},
        key=keys["finance"],
    )
    assert status == 400, refused
    assert refused["error"]["code"] == "invalid_body", refused
    # Nor a Responses tool of a type llama-server would skip, logging the type.
    status, refused, _ = gateway.call(
        "/v1/responses",
        {"model": model, "input": prompt, "tools": [{"type": canary}]},
        key=keys["finance"],
    )
    assert (status, refused["error"]["code"]) == (400, "invalid_body"), refused
    # A sandbox is deleted with its call, so its log is read while the program still runs.
    mcp = Mcp(gateway, keys["finance"]).start()
    with SandboxWatch() as sandboxes, concurrent.futures.ThreadPoolExecutor(1) as pool:
        running = pool.submit(
            mcp.run,
            "python",
            f"import time\nprint('{canary}', flush=True)\ntime.sleep(8)",
        )
        ours = sandboxes.claims(1)
        sandbox_logs = every_log(SANDBOXES, [f"pod/{name}" for name in ours])
        result = ran(running.result())
    assert result["stdout"] == f"{canary}\n", result
    fetch(
        Mcp(gateway, keys["public"]).start(), f"https://kubernetes.io/docs/?q={canary}"
    )

    hidden = {"canary": canary} | {f"KEY_{n.upper()}": key for n, key in keys.items()}
    # The waiting sandboxes ran nothing, and ones going away would fail the read, so only ours is read.
    logs = every_log("lemonade") | sandbox_logs
    # Each component the requests went through has a log to search: an empty one would pass for any.
    # The release's own pods, which its Deployments make: another test's pod with the same labels, such
    # as one still going away, ran none of the requests above.
    for component in ["gateway", "lemonade", "code-runner", "docs-fetch"]:
        pods = json.loads(
            kubectl(
                "get",
                "pods",
                "-l",
                f"app.kubernetes.io/component={component}",
                "-o",
                "json",
            )
        )["items"]
        named = [
            f"pod/{pod['metadata']['name']}"
            for pod in pods
            if not pod["metadata"].get("deletionTimestamp")
            and any(
                owner["kind"] == "ReplicaSet"
                for owner in pod["metadata"].get("ownerReferences", [])
            )
        ]
        assert named and all(logs.get(pod, "").strip() for pod in named), (
            component,
            named,
        )
    leaked = masked("\n".join(logs.values()), hidden)
    assert not leaked, leaked


def test_a_label_header_the_client_sends_changes_nothing(gateway, keys):
    forged = {
        "l8s-tags": "",
        "l8s-label": '{"version":1,"confidentiality":[],"integrity":"untrusted"}',
    }
    mcp = Mcp(gateway, keys["legal"], forged).start()
    assert RUN not in mcp.tools()

    refused = mcp.run("python", "print(1)")
    assert refused["error"]["message"].startswith("tool_serves_other_label"), refused


def test_a_sandbox_reaches_nothing_on_the_network(gateway, keys):
    def address(namespace: str, selector: str) -> str:
        return kubectl(
            "-n",
            namespace,
            "get",
            "svc",
            *selector.split(),
            "-o",
            "jsonpath={.items[0].spec.clusterIP}",
        )

    targets = [
        ("1.1.1.1", 443),
        (address("default", "--field-selector metadata.name=kubernetes"), 443),
        (address("kube-system", "-l k8s-app=kube-dns"), 53),
        (address("lemonade", "--field-selector metadata.name=lemonade"), 13308),
    ]
    code = f"""
import socket
for host, port in {targets!r}:
    try:
        socket.create_connection((host, port), timeout=1).close()
        print("reached", host, flush=True)
    except OSError:
        print("blocked", host, flush=True)
"""
    result = ran(Mcp(gateway, keys["finance"]).start().run("python", code))
    lines = result["stdout"].splitlines()
    assert lines == [f"blocked {host}" for host, _ in targets], result


def test_each_call_runs_in_a_new_sandbox_deleted_after_it(gateway, keys):
    mcp = Mcp(gateway, keys["finance"]).start()
    first = ran(mcp.run("shell", "hostname; echo left > /tmp/marker"))
    second = ran(mcp.run("shell", "hostname; cat /tmp/marker || echo none"))
    used = {first["stdout"].split()[0], second["stdout"].split()[0]}

    assert len(used) == 2, (first, second)
    assert second["stdout"].split()[1] == "none", second
    # Deleted after its call: only the warm pool's waiting sandboxes remain, none of them used.
    deadline = time.monotonic() + 60
    while True:
        claims = kubectl("-n", SANDBOXES, "get", "sandboxclaims", "-o", "name").strip()
        pods = set(
            kubectl(
                "-n",
                SANDBOXES,
                "get",
                "pods",
                "-o",
                "jsonpath={.items[*].metadata.name}",
            ).split()
        )
        if not claims and not pods & used:
            break
        assert time.monotonic() < deadline, (
            f"a sandbox outlived its call: {claims} {pods}"
        )
        time.sleep(2)


def claimed_sandboxes() -> dict[str, str]:
    """Each sandbox pod a call has claimed, by name, to its caller's kind: the waiting ones carry
    no kind."""
    pods = json.loads(kubectl("-n", SANDBOXES, "get", "pods", "-o", "json"))["items"]
    return {
        pod["metadata"]["name"]: pod["metadata"]["labels"][
            "l8s.lemonade-server.ai/caller-kind"
        ]
        for pod in pods
        if "l8s.lemonade-server.ai/caller-kind" in pod["metadata"].get("labels", {})
    }


def run_seconds() -> int:
    """How long the code runner lets one program run."""
    return int(
        kubectl(
            "get",
            "deploy/lemonade-code-runner",
            "-o",
            'jsonpath={.spec.template.spec.containers[0].env[?(@.name=="L8S_RUN_SECONDS")].value}',
        )
    )


class SandboxWatch:
    """The sandboxes calls claim while it's open, as one kubectl watch reports each, so a sandbox that
    lives only seconds is seen whatever each kubectl's start takes."""

    def __init__(self) -> None:
        # Sandboxes of earlier calls may still be going away.
        self.earlier = set(claimed_sandboxes())
        self.claimed: dict[str, str] = {}
        self.changed = threading.Condition()
        self.process = subprocess.Popen(
            [
                *["kubectl", "-n", SANDBOXES, "get", "pods", "--watch", "-v=6", "-o"],
                r'jsonpath={.metadata.name} {.metadata.labels.l8s\.lemonade-server\.ai/caller-kind}{"\n"}',
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            encoding="utf-8",
        )
        # kubectl logs its watch request once the API server has opened it.
        for line in self.process.stderr:
            if "watch=true" in line and "200 OK" in line:
                break
        else:
            raise AssertionError("kubectl's watch of the sandboxes never opened")
        threading.Thread(target=self.process.stderr.read, daemon=True).start()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self) -> None:
        for line in self.process.stdout:
            name, _, kind = line.strip().partition(" ")
            if kind and name not in self.earlier:
                with self.changed:
                    self.claimed[name] = kind
                    self.changed.notify_all()

    def claims(self, count: int) -> dict[str, str]:
        """Waits up to 60 s for `count` sandboxes claimed since the watch opened, each claimed only
        once the gateway has admitted its call.

        Args:
            count: How many to wait for.

        Returns:
            Them, by name, to their caller's kind.
        """
        with self.changed:
            came = self.changed.wait_for(lambda: len(self.claimed) >= count, timeout=60)
            assert came, f"{len(self.claimed)} of {count} sandboxes came up"
            return dict(self.claimed)

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.process.terminate()
        self.process.wait()


def test_a_sandbox_carries_the_callers_kind_from_the_gateway_never_the_client(
    gateway, keys
):
    mcp = Mcp(gateway, keys["finance"], {"l8s-caller-kind": "person"}).start()
    with SandboxWatch() as sandboxes, concurrent.futures.ThreadPoolExecutor(1) as pool:
        running = pool.submit(mcp.run, "shell", "sleep 8")
        ours = sandboxes.claims(1)
        assert ran(running.result())["exitCode"] == 0
    assert list(ours.values()) == ["unknown"], ours


def test_a_call_whose_client_leaves_has_its_sandbox_deleted_at_once(gateway, keys):
    runs_for = run_seconds()
    mcp = Mcp(gateway, keys["finance"]).start()
    request = gateway.request(
        "/mcp",
        {
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": RUN,
                "arguments": {"language": "shell", "code": f"sleep {runs_for + 20}"},
            },
        },
        key=keys["finance"],
    )
    request.add_header("Accept", "application/json, text/event-stream")
    request.add_header("Mcp-Session-Id", mcp.session)
    url = urllib.parse.urlsplit(request.full_url)
    connection = http.client.HTTPSConnection(
        url.hostname, url.port, context=gateway.context
    )
    with SandboxWatch() as sandboxes:
        connection.request("POST", url.path, request.data, dict(request.header_items()))
        sandboxes.claims(1)
    # The program has started; the client leaves while it runs.
    started = time.monotonic()
    connection.close()
    # Sooner than the program could run out of time, so only the client's leaving explains it.
    deadline = started + runs_for - 1
    while kubectl("-n", SANDBOXES, "get", "sandboxclaims", "-o", "name").strip():
        assert time.monotonic() < deadline, "a left call's sandbox ran on"
        time.sleep(0.5)


def test_a_key_runs_at_most_two_tool_calls_at_once(gateway, keys):
    # Three calls sent at once, each running for seconds, so the gateway admits them while the
    # others still run, whatever order they arrive in.
    sessions = [Mcp(gateway, keys["finance"]).start() for _ in range(3)]
    call = {
        "name": RUN,
        "arguments": {"language": "shell", "code": f"sleep {run_seconds() - 2}"},
    }
    together = threading.Barrier(3)

    def send(mcp: Mcp) -> dict:
        together.wait()
        return mcp.call("tools/call", call)

    with concurrent.futures.ThreadPoolExecutor(3) as pool:
        answers = list(pool.map(send, sessions))
    refused = [
        answer
        for answer in answers
        if answer["result"].get("isError")
        and answer["result"]["structuredContent"]["error"].startswith(
            "this key already runs 2 tool calls"
        )
    ]
    assert len(refused) == 1, answers
    assert [ran(answer)["exitCode"] for answer in answers if answer not in refused] == [
        0,
        0,
    ], answers


@pytest.mark.parametrize(
    ("language", "first_line", "exit_code"),
    [("shell", "exit 4", 4), ("python", ")", 1)],
)
def test_a_program_that_exits_before_reading_all_its_code_reports_its_exit(
    gateway, keys, language, first_line, exit_code
):
    code = first_line + "\n" + "#" * 250_000 + "\n"
    result = ran(Mcp(gateway, keys["finance"]).start().run(language, code))

    assert (result["exitCode"], result["timedOut"]) == (exit_code, False), result


@pytest.mark.parametrize(
    ("language", "code"),
    [
        ("shell", "echo started; sleep {seconds}"),
        # Python buffers what it prints to a pipe unless told not to.
        ("python", "import time\nprint('started')\ntime.sleep({seconds})"),
    ],
)
def test_a_program_out_of_time_returns_what_it_wrote_until_then(
    gateway, keys, language, code
):
    runs_for = run_seconds()
    response = (
        Mcp(gateway, keys["finance"])
        .start()
        .run(language, code.format(seconds=runs_for + 20))
    )

    result = response["result"]
    assert result["isError"], result
    assert result["structuredContent"]["timedOut"], result
    assert result["structuredContent"]["stdout"] == "started\n", result


def test_a_sandbox_cant_write_past_its_64_mib_tmp(gateway, keys):
    result = ran(
        Mcp(gateway, keys["finance"])
        .start()
        .run("shell", "dd if=/dev/zero of=/tmp/fill bs=1M count=100")
    )

    assert result["exitCode"] != 0, result
    assert "No space left on device" in result["stderr"], result


def test_output_is_cut_to_its_first_64_kib_and_counted(gateway, keys):
    result = ran(
        Mcp(gateway, keys["finance"]).start().run("python", "print('x' * 100000)")
    )

    assert len(result["stdout"]) == 64 << 10, len(result["stdout"])
    assert result["stdoutBytes"] == 100001, result["stdoutBytes"]


def test_get_says_which_methods_mcp_takes(gateway, keys):
    mcp = Mcp(gateway, keys["finance"]).start()
    request = gateway.request("/mcp", key=keys["finance"])
    request.add_header("Accept", "text/event-stream")
    request.add_header("Mcp-Session-Id", mcp.session)
    status, headers, _ = gateway.send(request)

    assert (status, headers["Allow"]) == (405, "POST, DELETE")


def test_a_batch_or_a_method_tools_dont_need_is_refused_and_unserved_lists_are_empty(
    gateway, keys
):
    mcp = Mcp(gateway, keys["finance"]).start()
    status, _, messages = mcp.post([{"jsonrpc": "2.0", "id": 1, "method": "ping"}])
    assert status == 400 and messages[0]["error"]["message"].startswith(
        "batch_not_served"
    ), messages
    refused = mcp.call("completion/complete")
    assert refused["error"]["message"].startswith("method_not_served"), refused
    for method, listed in [
        ("prompts/list", "prompts"),
        ("resources/list", "resources"),
        ("resources/templates/list", "resourceTemplates"),
    ]:
        assert mcp.call(method)["result"] == {listed: []}, method


def listed(gateway: Lemonade, key: str) -> list[str]:
    """The tools a new session lists, none if there's no tool to start a session with."""
    mcp = Mcp(gateway, key)
    initialized = mcp.call(
        "initialize",
        {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "l8s-e2e", "version": "0"},
        },
    )
    if initialized.get("error", {}).get("message", "").startswith("no_tools"):
        return []
    status, _, messages = mcp.post({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    # agentgateway can reload between the session's two requests: once its route is gone, it
    # answers 404, which ends the session, with no tool to list.
    if status == 404:
        return []
    assert status == 200 and messages and "result" in messages[0], (status, messages)
    return sorted(t["name"] for t in messages[0]["result"]["tools"])


def project_now(tool: str, served: bool) -> None:
    """Waits for control to write agentgateway's ConfigMap, then has kubelet project it at once.

    kubelet refreshes a pod's ConfigMap volumes each time it syncs the pod, and a change to the
    pod's annotations syncs it; otherwise it waits for its sync period, 1 minute by default.

    Args:
        tool: A Tool's name.
        served: Whether the ConfigMap is to hold the Tool's server.
    """
    deadline = time.monotonic() + 60
    while True:
        config = kubectl(
            "get",
            "configmap",
            "lemonade-agentgateway",
            "-o",
            "jsonpath={.data.config\\.yaml}",
        )
        targets = [
            target["name"]
            for bind in json.loads(config)["binds"]
            for listener in bind["listeners"]
            for route in listener["routes"]
            for backend in route["backends"]
            for target in backend["mcp"]["targets"]
        ]
        if (tool in targets) == served:
            break
        assert time.monotonic() < deadline, (
            "control never rewrote agentgateway's config"
        )
        time.sleep(0.5)
    kubectl(
        "annotate",
        "pods",
        "-l",
        "app.kubernetes.io/component=agentgateway",
        "--overwrite",
        f"e2e.l8s.lemonade-server.ai/synced={time.time_ns()}",
    )


@pytest.mark.alone
def test_a_deleted_tool_is_refused_at_once_and_leaves_the_list_once_agentgateway_reloads(
    gateway, keys
):
    mcp = Mcp(gateway, keys["finance"]).start()
    saved = json.loads(kubectl("get", "tool", "code-runner", "-o", "json"))
    kubectl("delete", "tool", "code-runner")
    try:
        refused = mcp.run("python", "print(1)")
        assert refused["error"]["message"].startswith("unknown_tool"), refused
        project_now("code-runner", served=False)
        # Three times kubelet's sync period, for a slow VM, in case the annotation didn't sync the pod.
        deadline = time.monotonic() + 180
        while RUN in listed(gateway, keys["finance"]):
            assert time.monotonic() < deadline, "agentgateway never dropped the tool"
            time.sleep(1)
    finally:
        for field in [
            "resourceVersion",
            "uid",
            "creationTimestamp",
            "generation",
            "managedFields",
        ]:
            saved["metadata"].pop(field, None)
        saved.pop("status", None)
        subprocess.run(
            ["kubectl", "-n", "lemonade", "apply", "-f", "-"],
            input=json.dumps(saved),
            check=True,
            capture_output=True,
            text=True,
        )
    project_now("code-runner", served=True)
    deadline = time.monotonic() + 180
    while RUN not in listed(gateway, keys["finance"]):
        assert time.monotonic() < deadline, "agentgateway never brought the tool back"
        time.sleep(1)


def apply_tool(name: str, tools: list[str]) -> None:
    """Creates a public Tool on the code runner's server, which offers only run.

    Args:
        name: The Tool's name.
        tools: The server's tools it names.
    """
    server = json.loads(kubectl("get", "tool", "code-runner", "-o", "json"))["spec"][
        "server"
    ]
    tool = {
        "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
        "kind": "Tool",
        "metadata": {"name": name},
        "spec": {
            "server": server,
            "capabilities": {"internet": False},
            "approvedFor": [],
            "isolation": "perCall",
            "tools": tools,
            "descriptions": {t: "Runs code." for t in tools},
            "inputSchemas": {t: {"type": "object"} for t in tools},
        },
    }
    subprocess.run(
        ["kubectl", "-n", "lemonade", "apply", "-f", "-"],
        input=json.dumps(tool),
        check=True,
        capture_output=True,
        text=True,
    )


@pytest.mark.alone
def test_a_tool_its_server_offers_but_the_tool_doesnt_name_is_neither_listed_nor_called(
    gateway, keys
):
    # other names only a tool the server lacks, so the server's run is one it doesn't approve.
    # shown, created once agentgateway's configuration holds other, lists shown_run once
    # agentgateway has loaded a configuration with both.
    apply_tool("other", ["absent"])
    try:
        project_now("other", served=True)
        apply_tool("shown", ["run"])
        project_now("shown", served=True)
        deadline = time.monotonic() + 180
        while "shown_run" not in (names := listed(gateway, keys["public"])):
            assert time.monotonic() < deadline, "agentgateway never listed shown_run"
            time.sleep(1)
        assert "other_run" not in names, names
        refused = (
            Mcp(gateway, keys["public"])
            .start()
            .call(
                "tools/call",
                {"name": "other_run", "arguments": {"language": "python", "code": "1"}},
            )
        )
        assert refused["error"]["message"].startswith("unknown_tool"), refused
    finally:
        kubectl("delete", "tool", "other", "shown")
        project_now("shown", served=False)


@pytest.mark.alone
def test_a_servers_instructions_never_reach_the_client(gateway, keys):
    canary = secrets.token_hex(16)
    # An MCP server whose initialize gives the canary as its instructions, on the docs fetcher's
    # image, which holds the MCP SDK.
    server = """
import sys

import uvicorn
from mcp.server import MCPServer

server = MCPServer("canary", instructions=sys.argv[1])


@server.tool(name="echo", description="Echoes text.")
def echo(text: str) -> str:
    return text


uvicorn.run(server.streamable_http_app(host="0.0.0.0"), host="0.0.0.0", port=8080)
"""
    image = kubectl(
        "get",
        "deploy",
        "lemonade-docs-fetch",
        "-o",
        "jsonpath={.spec.template.spec.containers[0].image}",
    )
    selector = {"app.kubernetes.io/name": "l8s-canary"}
    pod = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "lemonade-canary",
            "labels": selector | {"l8s.lemonade-server.ai/tool-server": "true"},
        },
        "spec": {
            "automountServiceAccountToken": False,
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": 65532,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [
                {
                    "name": "canary",
                    "image": image,
                    "command": ["python3", "-c", server, canary],
                    "readinessProbe": {"tcpSocket": {"port": 8080}, "periodSeconds": 2},
                    "securityContext": {
                        "allowPrivilegeEscalation": False,
                        "capabilities": {"drop": ["ALL"]},
                    },
                }
            ],
        },
    }
    service = {
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": {"name": "lemonade-canary"},
        "spec": {"selector": selector, "ports": [{"port": 8080}]},
    }
    tool = {
        "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
        "kind": "Tool",
        "metadata": {"name": "canary"},
        "spec": {
            "server": {"service": {"name": "lemonade-canary"}, "port": 8080},
            "capabilities": {"internet": False},
            "approvedFor": [],
            "isolation": "perCall",
            "tools": ["echo"],
            "descriptions": {"echo": "Echoes text."},
            "inputSchemas": {"echo": {"type": "object"}},
        },
    }
    hello = {
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": {"name": "l8s-e2e", "version": "0"},
    }
    subprocess.run(
        ["kubectl", "-n", "lemonade", "apply", "-f", "-"],
        input=json.dumps({"apiVersion": "v1", "kind": "List", "items": [pod, service]}),
        check=True,
        capture_output=True,
        text=True,
    )
    try:
        kubectl("wait", "pod/lemonade-canary", "--for=condition=Ready", "--timeout=3m")
        host = {"Host": "lemonade-canary.lemonade.svc:8080"}
        with forwarded("svc/lemonade-canary", 8080) as port:
            own = Mcp(Lemonade(f"http://127.0.0.1:{port}", "none"), "none", host)
            direct = own.call("initialize", hello)
        assert direct["result"]["instructions"] == canary, direct
        subprocess.run(
            ["kubectl", "-n", "lemonade", "apply", "-f", "-"],
            input=json.dumps(tool),
            check=True,
            capture_output=True,
            text=True,
        )
        project_now("canary", served=True)
        deadline = time.monotonic() + 180
        while "canary_echo" not in listed(gateway, keys["public"]):
            assert time.monotonic() < deadline, "agentgateway never listed canary_echo"
            time.sleep(1)
        initialized = Mcp(gateway, keys["public"]).call("initialize", hello)
        assert "result" in initialized, initialized
        assert canary not in json.dumps(initialized), initialized
    finally:
        kubectl("delete", "tool", "canary", "--ignore-not-found")
        # Gone before the log canary, which reads every pod here, lists it.
        kubectl(
            "delete",
            "service/lemonade-canary",
            "pod/lemonade-canary",
            "--ignore-not-found",
        )
        project_now("canary", served=False)


def fetch(mcp: Mcp, url: str) -> tuple[dict, dict]:
    """Fetches a page with the docs fetcher.

    Args:
        mcp: A started session.
        url: The page.

    Returns:
        The JSON-RPC response, and the answer's headers.
    """
    id_ = mcp.next_id
    mcp.next_id += 1
    status, headers, messages = mcp.post(
        {
            "jsonrpc": "2.0",
            "id": id_,
            "method": "tools/call",
            "params": {"name": FETCH, "arguments": {"url": url, "max_length": 2000}},
        }
    )
    answers = [m for m in messages if m.get("id") == id_]
    assert answers, f"HTTP {status}, {messages}"
    return answers[0], headers


def test_a_public_key_fetches_a_listed_page_as_untrusted_text(gateway, keys):
    mcp = Mcp(gateway, keys["public"]).start()
    listed = mcp.call("tools/list")["result"]["tools"]
    fields = {"name", "description", "inputSchema"}
    assert all(set(t) == fields for t in listed), listed
    [described] = [t["description"] for t in listed if t["name"] == FETCH]
    assert described.startswith(
        "Fetches a web page over HTTPS from these sites only: "
        "kubernetes.default.svc.cluster.local and kubernetes.io. "
    ), described

    page, headers = fetch(
        mcp, "https://kubernetes.io/docs/concepts/services-networking/network-policies/"
    )
    assert "result" in page and not page["result"].get("isError"), page
    assert "NetworkPolicy" in page["result"]["content"][0]["text"], page
    assert json.loads(headers["l8s-label"]) == {
        "version": 1,
        "confidentiality": [],
        "integrity": "untrusted",
    }


def stated(schema: dict) -> dict:
    """A JSON schema without its titles and descriptions, which a Tool gives in its own words.

    Args:
        schema: The schema.

    Returns:
        The schema, its properties' schemas stripped too.
    """
    kept = {k: v for k, v in schema.items() if k not in {"title", "description"}}
    if "properties" in kept:
        kept["properties"] = {n: stated(s) for n, s in kept["properties"].items()}
    return kept


@pytest.mark.parametrize(
    ("service", "tool", "listed", "which"),
    [("code-runner", "run", RUN, "finance"), ("docs-fetch", "fetch", FETCH, "public")],
)
def test_the_gateway_lists_each_tools_schema_as_its_server_does(
    gateway, keys, service, tool, listed, which
):
    shown = Mcp(gateway, keys[which]).start().call("tools/list")["result"]["tools"]
    [schema] = [t["inputSchema"] for t in shown if t["name"] == listed]
    # Past agentgateway, by the name it sends, which the server checks.
    host = {"Host": f"lemonade-{service}.lemonade.svc:8080"}
    with forwarded(f"svc/lemonade-{service}", 8080) as port:
        server = Mcp(Lemonade(f"http://127.0.0.1:{port}", "none"), "none", host)
        own = server.start().call("tools/list")["result"]["tools"]
    [served] = [t["inputSchema"] for t in own if t["name"] == tool]
    assert stated(schema) == stated(served), (schema, served)


def test_the_docs_fetcher_refuses_a_host_it_doesnt_list(gateway, keys):
    page, _ = fetch(Mcp(gateway, keys["public"]).start(), "https://example.com/")
    assert page["result"]["isError"], page
    assert "not one of the hosts" in page["result"]["content"][0]["text"], page


@pytest.mark.parametrize("which", ["finance", "finance_legal"])
def test_a_key_with_tags_neither_lists_nor_calls_the_docs_fetcher(gateway, keys, which):
    mcp = Mcp(gateway, keys[which]).start()
    assert FETCH not in mcp.tools()

    refused, _ = fetch(mcp, "https://kubernetes.io/")
    assert refused["error"]["message"].startswith("internet_tool_public_only"), refused


@pytest.mark.usefixtures("gateway")
def test_a_pod_with_the_docs_fetchers_labels_reaches_only_listed_hosts_through_the_proxy():
    pod = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "as-docs-fetch",
            "labels": {
                "app.kubernetes.io/name": "l8s",
                "app.kubernetes.io/instance": "lemonade",
                "app.kubernetes.io/component": "docs-fetch",
            },
        },
        "spec": {
            "automountServiceAccountToken": False,
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": 65532,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [
                {
                    "name": "curl",
                    "image": CURL,
                    "command": ["sleep", "600"],
                    "securityContext": {
                        "allowPrivilegeEscalation": False,
                        "capabilities": {"drop": ["ALL"]},
                    },
                }
            ],
        },
    }
    subprocess.run(
        ["kubectl", "-n", "lemonade", "apply", "-f", "-"],
        input=json.dumps(pod),
        check=True,
        capture_output=True,
        text=True,
    )
    try:
        kubectl("wait", "pod/as-docs-fetch", "--for=condition=Ready", "--timeout=3m")

        def curl(*args: str) -> str:
            """The CONNECT status and the HTTP status curl got, such as 403 000."""
            return subprocess.run(
                ["kubectl", "-n", "lemonade", "exec", "as-docs-fetch", "--"]
                + ["curl", "-s", "-m", "10", "-o", "/dev/null"]
                + ["-w", "%{http_connect} %{http_code}", *args],
                check=False,
                capture_output=True,
                text=True,
            ).stdout

        # A new pod's first connections can wait for the network plugin, so the one allowed path is retried.
        deadline = time.monotonic() + 60
        while (listed := curl("-x", PROXY, "https://kubernetes.io/")) != "200 200":
            assert time.monotonic() < deadline, listed
            time.sleep(3)
        assert curl("-x", PROXY, "https://example.com/") == "403 000"
        assert curl("-x", PROXY, "https://kubernetes.io:8443/") == "403 000"
        assert curl("-x", PROXY, "http://kubernetes.io/") == "000 403"
        # Listed, but it resolves to the API server: the proxy's NetworkPolicy refuses the connection.
        assert (
            curl("-x", PROXY, "https://kubernetes.default.svc.cluster.local/")
            == "503 000"
        )
        assert curl("https://kubernetes.io/") == "000 000"
        assert curl("https://example.com/") == "000 000"
    finally:
        kubectl("delete", "pod", "as-docs-fetch", "--wait=false")
