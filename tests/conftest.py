"""Fixtures for the end-to-end tests, which run against a live Lemonnetes install."""

import collections
import contextlib
import dataclasses
import datetime
import email.message
import http.client
import json
import os
import pathlib
import queue
import re
import shutil
import signal
import ssl
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Iterable, Iterator
from typing import Self

import pytest
import pytest_timeout

CHART = pathlib.Path(__file__).parents[1] / "deploy/chart/lemonnetes"
# Git's bash, as CI's steps run scripts: on Windows, the bash.exe in System32 and WindowsApps is WSL's.
BASH = shutil.which(
    "bash",
    path=os.pathsep.join(
        entry
        for entry in os.environ.get("PATH", "").split(os.pathsep)
        if pathlib.PureWindowsPath(entry).name.lower()
        not in {"system32", "windowsapps"}
    ),
)
NEEDS_BASH = pytest.mark.skipif(
    BASH is None,
    reason="no bash but WSL's on PATH; CI's steps run the script with Git's",
)


def server_sent(lines: Iterable[bytes]) -> Iterator[tuple[float, dict | str]]:
    """Each `data:` event of a streamed answer as it arrives, with its monotonic time: decoded, or `[DONE]` as is."""
    for line in lines:
        data = line.removeprefix(b"data:").strip()
        if line.startswith(b"data:") and data:
            yield time.monotonic(), "[DONE]" if data == b"[DONE]" else json.loads(data)


class Lemonade:
    """Lemonade's API as a client of the install reaches it: straight, or through the gateway."""

    def __init__(self, base_url: str, key: str, ca: str | None = None) -> None:
        self.base_url = base_url.rstrip("/") + "/"
        self.key = key
        self.context = ssl.create_default_context(cafile=ca) if ca else None

    def request(
        self,
        path: str,
        body: dict | None = None,
        *,
        data: bytes | None = None,
        content_type: str = "application/json",
        key: str | None = None,
        authorized: bool = True,
        method: str | None = None,
    ) -> urllib.request.Request:
        """One request to `path`, relative to the base URL, such as `health`, or from the server's root, such as
        `/internal/config`: a POST of `body` as JSON, or of `data`, or a GET, with `key` in place of the install's
        unless not `authorized`."""
        headers = {"Content-Type": content_type}
        if authorized:
            headers["Authorization"] = f"Bearer {key or self.key}"
        return urllib.request.Request(
            urllib.parse.urljoin(self.base_url, path),
            data=data if body is None else json.dumps(body).encode(),
            headers=headers,
            method=method,
        )

    def send(
        self, request: urllib.request.Request, *, timeout: float = 60
    ) -> tuple[int, email.message.Message, bytes]:
        """Sends one request, and returns its status, headers, and body as they came."""
        try:
            with urllib.request.urlopen(
                request, timeout=timeout, context=self.context
            ) as response:
                return response.status, response.headers, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.headers, error.read()

    def call(
        self,
        path: str,
        body: dict | None = None,
        *,
        key: str | None = None,
        authorized: bool = True,
        method: str | None = None,
        timeout: float = 60,
    ) -> tuple[int, dict, dict]:
        """Sends one request, as `request` builds it, and returns its status, decoded body, and headers."""
        request = self.request(
            path, body, key=key, authorized=authorized, method=method
        )
        status, headers, answer = self.send(request, timeout=timeout)
        return status, json.loads(answer or b"{}"), dict(headers)

    def retried(
        self, path: str, body: dict, *, key: str, seconds: float, timeout: float = 300
    ) -> tuple[int, dict, dict]:
        """Sends one request each second until it's answered 200, or for `seconds`, and returns the last answer, as
        `call` does."""
        deadline = time.monotonic() + seconds
        while True:
            status, answer, headers = self.call(path, body, key=key, timeout=timeout)
            if status == 200 or time.monotonic() > deadline:
                return status, answer, headers
            time.sleep(1)

    def gpu_gb_used(self) -> float | None:
        """The gigabytes in use on every GPU Lemonade sees, or `None` if it sees none."""
        status, stats, _ = self.call("system-stats")
        assert status == 200, stats
        used = [gpu["memory_used_gb"] for gpu in stats["gpus"]]
        assert None not in used, f"GPU memory not reported: {stats}"
        return sum(used) if used else None


@dataclasses.dataclass(frozen=True)
class Answered:
    """How one request of a `Load` went, by the monotonic clock."""

    started: float
    status: int | None
    first_event: float | None
    ended: float
    ending: str
    detail: str


class Load:
    """Chat completions through the gateway on several threads, each starting its next request as
    its last ends, with how each ended. Streamed, `whole` only for `[DONE]` after a chunk with a
    `finish_reason`, and `truncated` for any other end of a 200; not streamed, `whole` for a 200
    whose choice has a `finish_reason`; and `error` for anything else.
    """

    def __init__(
        self,
        gateway: Lemonade,
        key: str,
        model: str,
        threads: int,
        max_tokens: int = 64,
        name: str = "load",
        stream: bool = True,
    ) -> None:
        self.gateway = gateway
        self.key = key
        self.model = model
        self.max_tokens = max_tokens
        self.name = name
        self.stream = stream
        self.answered: list[Answered] = []
        self.lock = threading.Lock()
        self.stopping = threading.Event()
        self.threads = [
            threading.Thread(target=self.loop, daemon=True) for _ in range(threads)
        ]

    def __enter__(self) -> Self:
        for thread in self.threads:
            thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.stopping.set()
        for thread in self.threads:
            thread.join(timeout=900)
        folder = os.environ.get("RUNNER_TEMP")
        if folder:
            out = pathlib.Path(folder) / "load" / f"{self.name}.jsonl"
            out.parent.mkdir(exist_ok=True)
            out.write_text(
                "".join(json.dumps(dataclasses.asdict(a)) + "\n" for a in self.answered)
            )

    def loop(self) -> None:
        while not self.stopping.is_set():
            answered = self.one()
            with self.lock:
                self.answered.append(answered)

    def one(self) -> Answered:
        """Streams one answer, and returns how it went."""
        body = {
            "model": self.model,
            "messages": [{"role": "user", "content": "Count from 1 to 100."}],
            "max_tokens": self.max_tokens,
            "enable_thinking": False,
            "stream": self.stream,
        }
        request = self.gateway.request("/v1/chat/completions", body, key=self.key)
        started = time.monotonic()
        if not self.stream:
            try:
                status, _, answer = self.gateway.send(request, timeout=900)
            except (OSError, http.client.HTTPException) as error:
                return Answered(
                    started, None, None, time.monotonic(), "error", repr(error)
                )
            ended = time.monotonic()
            try:
                finished = (
                    status == 200
                    and bool(choices := json.loads(answer)["choices"])
                    and all(c.get("finish_reason") for c in choices)
                )
            except (ValueError, KeyError):
                finished = False
            ending = "whole" if finished else "error"
            detail = "" if finished else answer.decode(errors="replace")[:500]
            return Answered(started, status, ended, ended, ending, detail)
        first = None
        status = None
        finished = False
        done = False
        try:
            with urllib.request.urlopen(
                request, timeout=900, context=self.gateway.context
            ) as answer:
                status = answer.status
                for at, event in server_sent(answer):
                    first = first or at
                    if event == "[DONE]":
                        done = True
                    elif "error" in event:
                        return Answered(
                            started,
                            status,
                            first,
                            time.monotonic(),
                            "error",
                            json.dumps(event),
                        )
                    else:
                        finished |= any(
                            c.get("finish_reason") for c in event.get("choices", [])
                        )
        except urllib.error.HTTPError as error:
            return Answered(
                started,
                error.code,
                first,
                time.monotonic(),
                "error",
                error.read().decode(errors="replace"),
            )
        except (OSError, http.client.HTTPException, ValueError) as error:
            ending = "error" if first is None else "truncated"
            return Answered(
                started, status, first, time.monotonic(), ending, repr(error)
            )
        ending = "whole" if finished and done else "truncated"
        return Answered(started, status, first, time.monotonic(), ending, "")

    def whole(self, start: float, end: float) -> list[Answered]:
        """The requests open at any time from monotonic `start` to `end`, in the order they ended, checked all whole."""
        with self.lock:
            answered = [
                a for a in self.answered if a.started <= end and a.ended >= start
            ]
        broken = [a for a in answered if a.ending != "whole"]
        assert answered and not broken, (
            self.model,
            collections.Counter(a.ending for a in answered),
            broken[:5],
        )
        return answered


# How the gateway refuses a request whose only engine is going: not ready while Lemonade's list has dropped the engine
# and its ModelDeployment stands, then no engine for its tags once that's gone.
REMOVAL_REFUSALS = {(503, "not_ready"), (403, "no_deployment_for_label")}


def ended_as_a_removal_allows(answer: dict, removing: float) -> bool:
    """Whether an answer of a removed engine's key, as `long_answer` in test_download.py gives it with when it was
    asked, ended whole, or, asked once the removal began at monotonic `removing`, was refused as one of
    `REMOVAL_REFUSALS`."""
    return answer["whole"] or (
        answer["started"] >= removing
        and (answer["status"], answer["code"]) in REMOVAL_REFUSALS
    )


def rendered(template: str) -> str:
    """One of the chart's templates, as it renders on the CPU with the e2e models and their finance engine."""
    root = pathlib.Path(__file__).parents[1]
    engines = json.loads((root / "tests/e2e/engines.json").read_text())["engines"]
    finance = [e for e in engines if e["name"] == "finance"]
    sets = [
        "node=node-a",
        "devices=null",
        "backend=cpu",
        "tools.enabled=false",
        "gateway.image=example.com/l8s-gateway:test",
        "slimImage=example.com/l8s-lemonade:test",
        "clusterDNS.serviceIP=10.96.0.10",
        "gateway.apiServer.cidrs={192.0.2.1/32}",
        "gateway.apiServer.ports={6443}",
    ]
    return subprocess.run(
        ["helm", "template", "lemonade", str(root / "deploy/chart/lemonnetes")]
        + ["-f", str(root / "tests/e2e/models.yaml")]
        + ["--set-json", f"engines={json.dumps(finance)}"]
        + [arg for value in sets for arg in ("--set", value)]
        + ["--show-only", f"templates/{template}"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def masked(text: str, secrets: dict[str, str]) -> list[str]:
    """The lines of `text` that hold any of `secrets`' values, by number, each value replaced by its name, so a failure
    never prints one."""
    found = []
    for number, line in enumerate(text.splitlines(), start=1):
        held = [name for name, value in secrets.items() if value in line]
        for name in held:
            line = line.replace(secrets[name], f"<{name}>")
        if held:
            found.append(f"line {number}: {line}")
    return found


def kubectl(*args: str, stdin: str | None = None) -> str:
    """Runs kubectl in the install's namespace, with `stdin` as `apply -f -` reads its objects, and returns its standard
    output."""
    try:
        return subprocess.run(
            ["kubectl", "-n", "lemonade", *args],
            input=stdin,
            check=True,
            capture_output=True,
            encoding="utf-8",
        ).stdout
    except subprocess.CalledProcessError as failed:
        failed.add_note(f"kubectl said: {failed.stderr.strip()}")
        raise


def restricted(
    metadata: dict,
    image: str,
    command: list[str],
    user: int = 65534,
    container: dict | None = None,
    **spec: object,
) -> dict:
    """A Pod that restricted Pod Security admits, which runs `command` once in one container, with `spec`'s fields."""
    return {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": metadata,
        "spec": {
            "restartPolicy": "Never",
            **spec,
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": user,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [
                {
                    "name": "main",
                    "image": image,
                    "command": command,
                    "securityContext": {
                        "allowPrivilegeEscalation": False,
                        "capabilities": {"drop": ["ALL"]},
                    },
                    **(container or {}),
                }
            ],
        },
    }


def lemonade_api(
    path: str, body: dict | None = None, target: str = "deploy/lemonade"
) -> tuple[int, dict]:
    """Calls Lemonade's API at `path`, a GET or a POST of `body`, from inside `target`, a pod or a Deployment's, with
    Lemonade's key on curl's stdin rather than in its arguments, and returns the status and the decoded answer."""
    script = 'printf "Authorization: Bearer %s\\n" "$LEMONADE_API_KEY" | curl -s -w "\\n%{http_code}" -H @- "$@"'
    data = (
        []
        if body is None
        else ["-H", "Content-Type: application/json", "-d", json.dumps(body)]
    )
    answer, _, status = kubectl(
        "exec",
        target,
        "-c",
        "lemonade",
        "--",
        "sh",
        "-c",
        script,
        "sh",
        *data,
        f"http://127.0.0.1:13305{path}",
    ).rpartition("\n")
    return int(status), json.loads(answer) if answer.strip() else {}


def helm(*args: str) -> subprocess.CompletedProcess:
    """Runs helm in the install's namespace, and returns the command, which may have failed."""
    return subprocess.run(
        ["helm", "-n", "lemonade", *args], check=False, capture_output=True, text=True
    )


def upgrade(
    *flags: str, timeout: str = "20m", **values: object
) -> subprocess.CompletedProcess:
    """Upgrades the install from this checkout's chart, keeping its values but `values`, each set whole, and waits for
    what it changes; the upgrade may have failed."""
    sets = [
        arg
        for name, value in values.items()
        for arg in ("--set-json", f"{name}={json.dumps(value)}")
    ]
    return helm(
        "upgrade",
        "lemonade",
        str(CHART),
        "--reset-then-reuse-values",
        "--wait",
        f"--timeout={timeout}",
        *sets,
        *flags,
    )


def roll_back(revision: int | None = None) -> None:
    """Rolls the install back to `revision`, by default the one before the latest, and waits for what it changes."""
    rolled = helm(
        "rollback",
        "lemonade",
        *([] if revision is None else [str(revision)]),
        "--wait",
        "--timeout=20m",
    )
    assert rolled.returncode == 0, rolled.stderr


def values() -> dict:
    """The install's values, as Helm keeps them."""
    read = helm("get", "values", "lemonade", "-o", "json")
    assert read.returncode == 0, read.stderr
    return json.loads(read.stdout)


def release() -> dict:
    """The release, as helm status prints it."""
    read = helm("status", "lemonade", "-o", "json")
    assert read.returncode == 0, read.stderr
    return json.loads(read.stdout)


def gateway_metrics(path: str = "/metrics") -> str:
    """The gateway's metrics, or at `/metrics/lemonade` Lemonade's it relays, read through a port-forward to its metrics
    port."""
    with (
        forwarded("deploy/lemonade-gateway", 13310) as port,
        urllib.request.urlopen(
            f"http://127.0.0.1:{port}{path}", timeout=30
        ) as response,
    ):
        return response.read().decode()


@contextlib.contextmanager
def forwarded(target: str, port: int) -> Iterator[int]:
    """A kubectl port-forward to `target`'s `port` in the install's namespace, such as `svc/lemonade-code-runner`, open
    while the block runs; it yields the local port on 127.0.0.1."""
    with listening(
        ["kubectl", "-n", "lemonade", "port-forward", target, f":{port}"]
    ) as local:
        yield local


@contextlib.contextmanager
def listening(command: list[str]) -> Iterator[int]:
    """Runs `command`, a port-forward that prints "Forwarding from <address>:<port> " once it listens, while the block
    runs; it yields the local port."""
    # On Linux, a session of its own, so stopping its group stops what it started too.
    forward = subprocess.Popen(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        encoding="utf-8",
        start_new_session=True,
    )
    said: list[str] = []

    def keep_stderr() -> None:
        # Line by line, so a failure shows what came before a pipe that never closes.
        for text in forward.stderr:
            said.append(text)  # noqa: PERF402

    # Read on threads, since on Windows a process the forward started can hold its pipes open past it.
    errors = threading.Thread(target=keep_stderr, daemon=True)
    errors.start()
    first: queue.Queue[str] = queue.Queue()
    threading.Thread(
        target=lambda: first.put(forward.stdout.readline()), daemon=True
    ).start()
    try:
        try:
            line = first.get(timeout=60)
        except queue.Empty:
            line = ""
        # kubectl prints "Forwarding from 127.0.0.1:<port> -> <target's port>" once it listens,
        # or its IPv6 line first, with the same port.
        listened = re.search(r"Forwarding from (?:127\.0\.0\.1|\[::1\]):(\d+) ", line)
        if listened is None:
            stop_tree(forward)
            errors.join(timeout=10)
            still = (
                " (its stderr still open 10 s after it stopped)"
                if errors.is_alive()
                else ""
            )
            pytest.fail(
                f"the port-forward didn't come up: {line.strip()!r}, "
                f"{''.join(said).strip()!r}{still}"
            )
        yield int(listened[1])
    finally:
        stop_tree(forward)


def stop_tree(process: subprocess.Popen) -> None:
    """Stops a process, on Linux started in a session of its own, and the processes it started, and waits for it.

    On a Windows runner, kubectl is a Chocolatey shim that starts kubectl.exe, which a stopped shim leaves running."""
    if sys.platform == "win32":
        # PIDs are reused, so a process that has ended is left alone.
        if process.poll() is None:
            subprocess.run(
                ["taskkill", "/T", "/F", "/PID", str(process.pid)],
                capture_output=True,
                check=False,
            )
    else:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGTERM)
    process.wait(timeout=10)


def grants(
    since: datetime.datetime | None = None, label: str | None = None
) -> list[dict]:
    """The gateway's grants in control's audit, oldest first, from `since` on and at `label` if given. kubectl logs
    --since-time takes whole seconds, so each line's own timestamp drops the grants earlier in `since`'s second."""
    window = [f"--since-time={since.isoformat()}"] if since else []
    found = []
    for line in kubectl("logs", "deploy/lemonade-gateway", *window).splitlines():
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue
        fields = entry.get("fields", {})
        if (
            fields.get("l8s.action") == "granted"
            and label in (None, fields.get("l8s.label"))
            and (
                since is None
                or datetime.datetime.fromisoformat(entry["timestamp"]) >= since
            )
        ):
            found.append(fields)
    return found


def engine_cache(deployment: str) -> tuple[int, int]:
    """The prompt tokens of `deployment`'s latest request, and how many its prompt cache served, as Lemonade counts
    them."""
    counts = {}
    for line in gateway_metrics("/metrics/lemonade").splitlines():
        name, _, rest = line.partition("{")
        if name in ("lemonade_model_prompt_tokens", "lemonade_model_cache_tokens") and (
            f'model_name="{deployment}"' in rest
        ):
            counts[name] = int(float(rest.rsplit(" ", 1)[1]))
    assert len(counts) == 2, f"Lemonade reports no prompt for {deployment}"
    return counts["lemonade_model_prompt_tokens"], counts["lemonade_model_cache_tokens"]


def pinned(image: str) -> str:
    """An image, such as `docker.io/library/busybox`, with the tag and digest the pins file gives it, where Dependabot
    keeps them up to date."""
    pins = os.path.join(
        os.path.dirname(__file__), "..", ".github", "pins", "Dockerfile"
    )
    with open(pins, encoding="utf-8") as lines:
        return next(
            line.split()[1] for line in lines if line.startswith(f"FROM {image}:")
        )


class Keys(dict):
    """The keys issued for the tests, from each `KEY_<NAME>` set, by the person or state they stand for."""

    def __missing__(self, name: str) -> str:
        raise pytest.UsageError(f"set KEY_{name.upper()}")


@dataclasses.dataclass(frozen=True)
class LoadedModel:
    """A declared model the tests loaded, and the GPU memory loading it took."""

    entry: dict
    gpu_gb_gained: float | None


def pytest_addoption(parser: pytest.Parser) -> None:
    parser.addoption(
        "--backend", help="the llama.cpp backend the install runs, such as vulkan"
    )
    parser.addoption(
        "--model", default="Qwen3-0.6B", help="a model the install declares"
    )
    parser.addoption(
        "--gateway",
        help="the gateway's URL, such as https://localhost:13308, to test it too",
    )
    parser.addoption(
        "--hosts",
        action="store_true",
        help="test several hosts, against the k3d install of tests/e2e/hosts.yaml",
    )
    parser.addoption(
        "--upgrades",
        action="store_true",
        help="upgrade the install and roll it back, to test what an upgrade changes",
    )


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers", "slow: downloads more than 1 GB, so CI runs it in one job only"
    )
    config.addinivalue_line(
        "markers",
        "engines(*names): needs these engines; deselected where the install lacks any of them",
    )
    config.addinivalue_line(
        "markers",
        "load_balancer: reaches the gateway through its Service across a rollout, which a port-forward to one "
        "pod can't follow; deselected when --gateway is a port-forward's localhost",
    )
    config.addinivalue_line(
        "markers",
        "upgrades: upgrades the install and rolls it back, so it runs only with --upgrades",
    )
    config.addinivalue_line(
        "markers",
        "hosts: tests several hosts, so it runs only with --hosts, against the k3d install of tests/e2e/hosts.yaml",
    )
    config.addinivalue_line(
        "markers",
        "smoke: one check of a route, tool, or host behaviour, which every distribution's job runs",
    )
    config.addinivalue_line(
        "markers",
        "alone: takes away what other tests use, or an upgrade would undo it, so CI runs it with no other test at once",
    )
    config.addinivalue_line(
        "markers",
        "download_upgrade: a download test of a failed upgrade, its recovery, or a rollback; CI runs these in one job",
    )
    config.addinivalue_line(
        "markers",
        "download_change: a download test of a model, engine, settings, or build change Lemonade takes, or of its "
        "pin checks; CI runs these in another",
    )
    config.addinivalue_line(
        "markers",
        "download_files: a download test of a served file that changes, goes, or holds Lemonade's answer, and the "
        "registrar's checks of it; CI runs these in a third",
    )
    config.addinivalue_line(
        "markers",
        "download_removal: the download test of an engine removed while it answers, whose long answers fill a job of "
        "their own",
    )
    config.addinivalue_line(
        "markers",
        "download_rollback: the download test of a rollback while the changed engines answer, whose long answers fill "
        "a job of their own",
    )


def declared_engines() -> set[str] | None:
    """The names of the engines the install declares, or `None` without Helm, or if it can't read the install."""
    try:
        read = helm("get", "values", "lemonade", "-o", "json")
    except FileNotFoundError:
        return None
    if read.returncode != 0:
        return None
    return {engine["name"] for engine in json.loads(read.stdout).get("engines") or []}


def pytest_collection_modifyitems(
    config: pytest.Config, items: list[pytest.Item]
) -> None:
    # A thread, unlike a signal, also ends a hung test on Windows.
    for item in items:
        if item.get_closest_marker("timeout") is None:
            item.add_marker(pytest.mark.timeout(600, method="thread"))
        if item.get_closest_marker("upgrades") and not config.getoption("--upgrades"):
            item.add_marker(
                pytest.mark.skip(
                    reason="run with --upgrades, which upgrades the install and rolls it back"
                )
            )
        if item.get_closest_marker("hosts") and not config.getoption("--hosts"):
            item.add_marker(
                pytest.mark.skip(
                    reason="run with --hosts against the k3d install of tests/e2e/hosts.yaml"
                )
            )
    gateway = config.getoption("--gateway")
    if gateway and urllib.parse.urlsplit(gateway).hostname in (
        "localhost",
        "127.0.0.1",
    ):
        forwarded = [i for i in items if i.get_closest_marker("load_balancer")]
        config.hook.pytest_deselected(items=forwarded)
        items[:] = [item for item in items if item not in forwarded]
    needing = [item for item in items if item.get_closest_marker("engines")]
    declared = declared_engines() if needing else None
    if declared is None:
        return
    missing = [
        item
        for item in needing
        if not {name for m in item.iter_markers("engines") for name in m.args}
        <= declared
    ]
    if missing:
        config.hook.pytest_deselected(items=missing)
        items[:] = [item for item in items if item not in missing]


ANNOTATIONS = {"left": 10}
# pytest cuts a long value's repr with "...", so a key's halves are redacted wherever they show: a key, l8s- and
# 64 hex digits, and any run of 8 hex digits. Names such as l8s-ca stay.
KEYLIKE = re.compile(
    r"l8s[-_][0-9a-fA-F]{8,}|[0-9a-fA-F]{8,}|(?i:bearer)\s+\S+"
    r"|(?i:api[-_]?key)[\"']?\s*[:=]\s*[\"']?[^\"'\s,}]+"
)
# The arguments pytest prints for a failing frame, one name = value per line, such as the keys.
ARGUMENT = re.compile(r"^[A-Za-z_]\w* = .*$\n?", re.MULTILINE)


def annotate(title: str, text: str) -> None:
    """Shows `text`, a failure without its frames' arguments, on the GitHub Actions run's page as an error, which anyone
    can read signed out; only its last 3,000 characters, which end with the assertion, show."""
    if os.environ.get("GITHUB_ACTIONS") != "true" or ANNOTATIONS["left"] == 0:
        return
    ANNOTATIONS["left"] -= 1
    for name, value in os.environ.items():
        if name.startswith("KEY") or name == "OPENAI_API_KEY":
            for secret in value.split():
                text = text.replace(secret, f"<{name}>")
    text = KEYLIKE.sub("<redacted>", ARGUMENT.sub("", text))[-3000:]
    escape = {"%": "%25", "\r": "%0D", "\n": "%0A"}
    data = "".join(escape.get(c, c) for c in text)
    title = "".join({**escape, ":": "%3A", ",": "%2C"}.get(c, c) for c in title)
    print(f"\n::error title={title}::{data}", flush=True)


def pytest_runtest_logreport(report: pytest.TestReport) -> None:
    # A timeout ends the run before pytest's summary, so each failure also prints when it happens.
    if report.failed:
        print(f"\n{report.nodeid}\n{report.longreprtext}", flush=True)
        annotate(report.nodeid, report.longreprtext)


def pytest_timeout_set_timer(
    item: pytest.Item, settings: pytest_timeout.Settings
) -> bool | None:
    # pytest-timeout's own thread timer, with an annotation first, since its os._exit skips every report.
    if settings.method != "thread":
        return None

    def expire() -> None:
        annotate(
            f"Timeout: {item.nodeid}",
            f"{item.nodeid} ran past its {settings.timeout:g} s limit",
        )
        pytest_timeout.timeout_timer(item, settings)

    timer = threading.Timer(settings.timeout, expire)
    timer.name = f"pytest_timeout {item.nodeid}"

    def cancel() -> None:
        timer.cancel()
        timer.join()

    item.cancel_timeout = cancel
    timer.start()
    return True


@pytest.fixture(scope="session")
def backend(pytestconfig: pytest.Config) -> str:
    chosen = pytestconfig.getoption("--backend")
    if chosen is None:
        raise pytest.UsageError("--backend is required: the backend the install runs")
    return chosen


@pytest.fixture(scope="session")
def model(pytestconfig: pytest.Config) -> str:
    return pytestconfig.getoption("--model")


@pytest.fixture(scope="session")
def lemonade() -> Lemonade:
    base_url = os.environ.get("OPENAI_BASE_URL")
    key = os.environ.get("OPENAI_API_KEY")
    if not base_url or not key:
        raise pytest.UsageError(
            "set OPENAI_BASE_URL and OPENAI_API_KEY as the README does"
        )
    return Lemonade(base_url, key)


@pytest.fixture(scope="session")
def loaded_model(model: str, lemonade: Lemonade) -> LoadedModel:
    status, body, _ = lemonade.call("unload", {})
    assert status == 200, body
    before = lemonade.gpu_gb_used()
    status, body, _ = lemonade.call("load", {"model_name": model}, timeout=1800)
    assert status == 200, body
    after = lemonade.gpu_gb_used()
    status, health, _ = lemonade.call("health")
    assert status == 200, health
    entries = [m for m in health["all_models_loaded"] if m["model_name"] == model]
    assert entries, f"health doesn't list {model} as loaded: {health}"
    return LoadedModel(
        entry=entries[0],
        gpu_gb_gained=None if before is None else after - before,
    )


@pytest.fixture(scope="session")
def gateway(pytestconfig: pytest.Config) -> Lemonade:
    url = pytestconfig.getoption("--gateway")
    if not url:
        pytest.skip("run with --gateway URL against an install with the gateway")
    ca = os.environ.get("GATEWAY_CA")
    if not ca:
        raise pytest.UsageError("set GATEWAY_CA to the gateway's CA certificate")
    return Lemonade(url, "", ca)


@pytest.fixture(scope="session")
def keys() -> "Keys":
    return Keys(
        {
            name.removeprefix("KEY_").lower(): value
            for name, value in os.environ.items()
            if name.startswith("KEY_")
        }
    )
